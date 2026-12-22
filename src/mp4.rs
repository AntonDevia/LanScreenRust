use std::collections::VecDeque;
use std::io::{self, ErrorKind};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Instant;

use axum::body::{Body, Bytes};
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::broadcast,
};
use tokio_util::sync::CancellationToken;

const BOX_LIMIT: usize = 32 * 1024 * 1024;
const HISTORY_LIMIT: usize = 48 * 1024 * 1024;
const HISTORY_SECONDS: f64 = 3.0;

#[derive(Clone)]
struct Fragment {
    wire: Bytes,
    sync: bool,
    start: f64,
    end: f64,
    samples: u32,
}

#[derive(Default)]
struct History {
    init: Option<(Bytes, Bytes)>,
    fragments: VecDeque<Fragment>,
    bytes: usize,
    rate_sample: Option<(Instant, u32)>,
    rate: Option<(Instant, f64)>,
}

pub struct Track {
    history: Mutex<History>,
    updates: broadcast::Sender<Bytes>,
    pub stop: CancellationToken,
}

impl Track {
    pub fn new(stop: CancellationToken) -> Self {
        Self {
            history: Mutex::default(),
            updates: broadcast::channel(160).0,
            stop,
        }
    }

    fn push(&self, fragment: Fragment) {
        let mut history = self.history.lock().unwrap();
        let wire = fragment.wire.clone();
        let end = fragment.end;
        let now = Instant::now();
        let (measured_at, frames) = history.rate_sample.get_or_insert((now, 0));
        let elapsed = now.duration_since(*measured_at).as_secs_f64();
        *frames += fragment.samples;
        if elapsed >= 1.0 {
            history.rate = Some((now, *frames as f64 / elapsed));
            history.rate_sample = Some((now, 0));
        }
        history.bytes += wire.len();
        history.fragments.push_back(fragment);
        while let Some(first) = history.fragments.front() {
            if history.bytes <= HISTORY_LIMIT && end - first.start <= HISTORY_SECONDS {
                break;
            }
            history.bytes -= history.fragments.pop_front().unwrap().wire.len();
        }
        let _ = self.updates.send(wire);
    }

    pub fn fps(&self) -> Option<f64> {
        self.history.lock().unwrap().rate.map(|(at, fps)| {
            if at.elapsed().as_secs_f64() > 2.0 {
                0.0
            } else {
                fps
            }
        })
    }

    pub fn subscribe(&self, viewers: Option<Arc<AtomicUsize>>) -> Option<Body> {
        let history = self.history.lock().unwrap();
        let (header, init) = history.init.clone()?;
        let first = history
            .fragments
            .iter()
            .position(|fragment| fragment.sync)?;
        let bootstrap: Vec<_> = history
            .fragments
            .iter()
            .skip(first)
            .map(|fragment| fragment.wire.clone())
            .collect();
        let mut updates = self.updates.subscribe();
        let stop = self.stop.clone();
        let viewer = viewers.map(|count| {
            count.fetch_add(1, Ordering::Relaxed);
            Viewer(count)
        });
        Some(Body::from_stream(async_stream::stream! {
            let _viewer = viewer;
            for block in [header, init].into_iter().chain(bootstrap) {
                if stop.is_cancelled() { return; }
                yield Ok::<_, io::Error>(block);
            }
            loop {
                let message = tokio::select! {
                    biased;
                    _ = stop.cancelled() => break,
                    message = updates.recv() => message,
                };
                let Ok(bytes) = message else { break };
                yield Ok(bytes);
            }
        }))
    }
}

struct Viewer(Arc<AtomicUsize>);

impl Drop for Viewer {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn record(kind: u8, data: &[u8]) -> Bytes {
    let mut wire = Vec::with_capacity(data.len() + 5);
    wire.push(kind);
    wire.extend_from_slice(&(data.len() as u32).to_be_bytes());
    wire.extend_from_slice(data);
    wire.into()
}

async fn read_box(source: &mut (impl AsyncRead + Unpin)) -> io::Result<([u8; 4], Vec<u8>)> {
    let mut header = [0; 8];
    source.read_exact(&mut header).await?;
    let len = number(&header, 0).unwrap_or_default() as usize;
    if !(8..=BOX_LIMIT).contains(&len) {
        return Err(invalid("Некорректный размер блока MP4."));
    }
    let mut bytes = vec![0; len];
    bytes[..8].copy_from_slice(&header);
    source.read_exact(&mut bytes[8..]).await?;
    Ok((header[4..8].try_into().unwrap(), bytes))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}

fn number(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn child<'a>(mut data: &'a [u8], name: &[u8; 4]) -> Option<&'a [u8]> {
    while data.len() >= 8 {
        let size = number(data, 0)? as usize;
        if !(8..=data.len()).contains(&size) {
            return None;
        }
        if &data[4..8] == name {
            return data.get(8..size);
        }
        data = &data[size..];
    }
    None
}

fn timescale(moov: &[u8]) -> Option<f64> {
    let mdia = child(child(moov, b"trak")?, b"mdia")?;
    let header = child(mdia, b"mdhd")?;
    let offset = if *header.first()? == 1 { 20 } else { 12 };
    let scale = number(header, offset)?;
    (scale > 0).then_some(scale as f64)
}

fn video_mime(moov: &[u8]) -> Option<String> {
    let mdia = child(child(moov, b"trak")?, b"mdia")?;
    let minf = child(mdia, b"minf")?;
    let description = child(child(minf, b"stbl")?, b"stsd")?;
    let avc1 = child(description.get(8..)?, b"avc1")?;
    let avc = child(avc1.get(78..)?, b"avcC")?;
    Some(format!(
        "video/mp4; codecs=\"avc1.{:02X}{:02X}{:02X}\"",
        avc.get(1)?,
        avc.get(2)?,
        avc.get(3)?
    ))
}

fn timing(moof: &[u8]) -> Option<(u64, u64, bool, u32)> {
    let traf = child(moof, b"traf")?;
    let decode_time = child(traf, b"tfdt")?;
    let start = if *decode_time.first()? == 1 {
        u64::from_be_bytes(decode_time.get(4..12)?.try_into().ok()?)
    } else {
        number(decode_time, 4)? as u64
    };

    let track = child(traf, b"tfhd")?;
    let flags = number(track, 0)?;
    let duration_pos = 8 + (flags & 1 != 0) as usize * 8 + (flags & 2 != 0) as usize * 4;
    let default_duration = if flags & 8 != 0 {
        number(track, duration_pos)?
    } else {
        0
    };
    let flag_pos = duration_pos + (flags & 8 != 0) as usize * 4 + (flags & 16 != 0) as usize * 4;
    let default_flags = if flags & 32 != 0 {
        number(track, flag_pos)?
    } else {
        0
    };

    let run = child(traf, b"trun")?;
    let flags = number(run, 0)? & 0x00ff_ffff;
    let samples = number(run, 4)? as usize;
    if samples == 0 || samples > 100_000 {
        return None;
    }
    let first_flag_pos = 8 + (flags & 1 != 0) as usize * 4;
    let entry = first_flag_pos + (flags & 4 != 0) as usize * 4;
    let explicit_duration = flags & 0x100 != 0;
    let size_pos = entry + explicit_duration as usize * 4;
    let sample_flag_pos = size_pos + (flags & 0x200 != 0) as usize * 4;
    let sample_flags = if flags & 4 != 0 {
        number(run, first_flag_pos)?
    } else if flags & 0x400 != 0 {
        number(run, sample_flag_pos)?
    } else {
        default_flags
    };
    let stride = ((flags & 0xf00).count_ones() * 4) as usize;
    let duration = if explicit_duration {
        (0..samples).try_fold(0u64, |total, index| {
            Some(total + number(run, entry + index * stride)? as u64)
        })?
    } else {
        default_duration as u64 * samples as u64
    };
    Some((
        start,
        start + duration,
        sample_flags & 0x10000 == 0,
        samples as u32,
    ))
}

#[derive(Serialize)]
struct TrackHeader {
    mime: String,
    offset: f64,
}

pub async fn receive(
    source: &mut (impl AsyncRead + Unpin),
    track: &Track,
    epoch: Instant,
    video: bool,
    audio_start: Option<tokio::sync::oneshot::Receiver<Instant>>,
    ready: impl FnOnce(),
) -> io::Result<()> {
    let mut init = Vec::new();
    let (scale, mime) = loop {
        let (kind, bytes) = read_box(source).await?;
        if init.len() + bytes.len() > BOX_LIMIT {
            return Err(invalid("Слишком большой заголовок MP4."));
        }
        init.extend_from_slice(&bytes);
        if &kind == b"moov" {
            let moov = &bytes[8..];
            let scale = timescale(moov).ok_or_else(|| invalid("Не найден масштаб времени MP4."))?;
            let mime = if video {
                video_mime(moov).ok_or_else(|| invalid("Поток не содержит H.264."))?
            } else {
                "audio/mp4; codecs=\"mp4a.40.2\"".to_owned()
            };
            break (scale, mime);
        }
    };
    let audio_start = match audio_start {
        Some(start) => Some(
            start
                .await
                .map_err(|_| invalid("Источник аудио не ответил."))?,
        ),
        None => None,
    };
    let mut ready = Some(ready);
    let mut pending = None;
    loop {
        let (kind, mut bytes) = read_box(source).await?;
        match &kind {
            b"moof" => {
                let time = timing(&bytes[8..])
                    .ok_or_else(|| invalid("Не найдена метка времени фрагмента MP4."))?;
                pending = Some((time, bytes));
            }
            b"mdat" => {
                let Some(((start, end, sync, samples), mut moof)) = pending.take() else {
                    continue;
                };
                let start = start as f64 / scale;
                let end = end as f64 / scale;
                if ready.is_some() {
                    let offset = match audio_start {
                        Some(first) => first.saturating_duration_since(epoch).as_secs_f64(),
                        None => (epoch.elapsed().as_secs_f64() - end).max(0.0),
                    };
                    let header = serde_json::to_vec(&TrackHeader {
                        mime: mime.clone(),
                        offset,
                    })
                    .map_err(io::Error::other)?;
                    track.history.lock().unwrap().init =
                        Some((record(0, &header), record(1, &init)));
                }
                moof.append(&mut bytes);
                track.push(Fragment {
                    wire: record(1, &moof),
                    start,
                    end,
                    samples,
                    sync: sync || !video,
                });
                if let Some(notify) = ready.take() {
                    notify();
                }
            }
            _ => {}
        }
    }
}
