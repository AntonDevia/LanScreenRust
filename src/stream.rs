use crate::{
    ApiError, App,
    mp4::{self, Track},
    platform,
};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    sync::{mpsc, oneshot},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Source {
    Monitor { id: u64 },
    Monitors { ids: Vec<u64> },
    Cursor,
    Window { id: u64 },
    Test,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Settings {
    pub source: Source,
    pub height: u32,
    pub fps: u32,
    pub video_mbps: f64,
    pub system_kbps: u32,
    pub mic_kbps: u32,
    pub system: Option<String>,
    pub mic: Option<String>,
    pub encoder: String,
    pub auto: bool,
    #[serde(default = "default_buffer")]
    pub buffer_ms: u32,
}

pub const MAX_VIDEO_MBPS: f64 = 300.0;

pub const fn default_buffer() -> u32 {
    1200
}

pub fn validate_buffer(ms: u32) -> Result<(), ApiError> {
    if (100..=5000).contains(&ms) {
        Ok(())
    } else {
        Err(ApiError::bad("Буфер должен быть от 100 до 5000 мс."))
    }
}

impl Settings {
    pub fn validate(&self, diagnostics: bool) -> Result<(), ApiError> {
        validate_buffer(self.buffer_ms)?;
        if !matches!(self.height, 720 | 1080 | 1440 | 2160)
            || !matches!(self.fps, 30 | 60 | 120 | 200)
            || !(1.0..=MAX_VIDEO_MBPS).contains(&self.video_mbps)
            || !(64..=320).contains(&self.system_kbps)
            || !(32..=192).contains(&self.mic_kbps)
            || !matches!(
                self.encoder.as_str(),
                "auto" | "software" | "nvenc" | "qsv" | "amf"
            )
        {
            return Err(ApiError::bad(
                "Проверьте разрешение, FPS, кодировщик и битрейты.",
            ));
        }
        let monitors = platform::monitors();
        let exists = |id| monitors.iter().any(|monitor| monitor.id == id);
        let valid = match &self.source {
            Source::Monitor { id } => exists(*id),
            Source::Monitors { ids } => {
                !ids.is_empty() && ids.len() <= 8 && ids.iter().all(|id| exists(*id))
            }
            Source::Cursor => !monitors.is_empty(),
            Source::Window { id } => platform::windows().iter().any(|window| window.id == *id),
            Source::Test => diagnostics,
        };
        if !valid {
            return Err(ApiError::bad(
                "Источник недоступен. Обновите список экранов и окон.",
            ));
        }
        Ok(())
    }

    pub fn adjust(&mut self, weakest: f64) -> Result<(), ApiError> {
        let audio = (self.system.is_some() as u32 * self.system_kbps
            + self.mic.is_some() as u32 * self.mic_kbps) as f64
            / 1000.0;
        let budget = weakest * 0.65 - audio;
        if budget < 1.0 {
            return Err(ApiError::bad(
                "По замеру пропускной способности не хватает для выбранного звука и минимального видео. Уточните замер или выберите ручной режим.",
            ));
        }
        let profiles = [
            (2160, 200, 105.0),
            (2160, 120, 65.0),
            (2160, 60, 34.0),
            (2160, 30, 18.0),
            (1440, 200, 42.0),
            (1440, 120, 25.0),
            (1440, 60, 15.0),
            (1440, 30, 9.0),
            (1080, 200, 26.0),
            (1080, 120, 16.0),
            (1080, 60, 8.0),
            (1080, 30, 5.0),
            (720, 200, 14.0),
            (720, 120, 8.0),
            (720, 60, 3.0),
            (720, 30, 1.0),
        ];
        let maximum = budget.min(self.video_mbps);
        if let Some((height, fps, _)) = profiles.into_iter().find(|&(height, fps, bitrate)| {
            height <= self.height && fps <= self.fps && bitrate <= maximum
        }) {
            self.height = height;
            self.fps = fps;
        }
        self.video_mbps = (maximum * 10.0).floor() / 10.0;
        Ok(())
    }
}

pub struct Session {
    #[cfg(windows)]
    pub control: Mutex<crate::control::Control>,
    pub settings: Settings,
    pub epoch: Instant,
    pub stop: CancellationToken,
    pub viewers: Arc<AtomicUsize>,
    pub id: u64,
    buffer_ms: AtomicU32,
    video: Mutex<Option<Arc<Track>>>,
    system: Option<Arc<Track>>,
    mic: Option<Arc<Track>>,
    ready: AtomicBool,
    error: Mutex<Option<String>>,
    warnings: Mutex<Vec<String>>,
    encoder: Mutex<Option<String>>,
    capture: Mutex<Option<&'static str>>,
}

#[derive(Serialize)]
pub struct Summary {
    pub id: u64,
    pub state: &'static str,
    pub settings: Settings,
    pub encoder: Option<String>,
    pub capture: Option<&'static str>,
    pub encoded_fps: Option<f64>,
    pub viewers: usize,
    pub uptime: f64,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    pub audio_tracks: Vec<&'static str>,
}

impl Session {
    pub fn new(id: u64, settings: Settings) -> Self {
        let stop = CancellationToken::new();
        let system = settings
            .system
            .as_ref()
            .map(|_| Arc::new(Track::new(stop.child_token())));
        let mic = settings
            .mic
            .as_ref()
            .map(|_| Arc::new(Track::new(stop.child_token())));
        Self {
            #[cfg(windows)]
            control: Mutex::default(),
            buffer_ms: AtomicU32::new(settings.buffer_ms),
            settings,
            epoch: Instant::now(),
            stop,
            id,
            system,
            mic,
            viewers: Arc::new(AtomicUsize::new(0)),
            video: Mutex::default(),
            ready: AtomicBool::new(false),
            error: Mutex::default(),
            warnings: Mutex::default(),
            encoder: Mutex::default(),
            capture: Mutex::default(),
        }
    }

    pub fn is_live(&self) -> bool {
        self.ready.load(Ordering::Relaxed) && !self.stop.is_cancelled()
    }

    pub fn summary(&self) -> Summary {
        let error = self.error.lock().unwrap().clone();
        let state = if error.is_some() {
            "error"
        } else if self.is_live() {
            "live"
        } else {
            "starting"
        };
        let mut settings = self.settings.clone();
        settings.buffer_ms = self.buffer_ms.load(Ordering::Relaxed);
        Summary {
            id: self.id,
            state,
            settings,
            encoder: self.encoder.lock().unwrap().clone(),
            capture: *self.capture.lock().unwrap(),
            encoded_fps: self.track("video").and_then(|track| track.fps()),
            viewers: self.viewers.load(Ordering::Relaxed),
            uptime: self.epoch.elapsed().as_secs_f64(),
            warnings: self.warnings.lock().unwrap().clone(),
            audio_tracks: ["system", "mic"]
                .into_iter()
                .filter(|name| self.track(name).is_some())
                .collect(),
            error,
        }
    }

    pub fn set_buffer(&self, ms: u32) -> Result<(), ApiError> {
        validate_buffer(ms)?;
        self.buffer_ms.store(ms, Ordering::Relaxed);
        Ok(())
    }

    pub fn track(&self, name: &str) -> Option<Arc<Track>> {
        match name {
            "video" => self.video.lock().unwrap().clone(),
            "system" => self.system.clone(),
            "mic" => self.mic.clone(),
            _ => None,
        }
        .filter(|track| !track.stop.is_cancelled())
    }
}

pub fn ffmpeg_path(option: Option<PathBuf>) -> PathBuf {
    if let Some(path) = option.or_else(|| {
        std::env::var_os("LANSCREENRUST_FFMPEG")
            .or_else(|| std::env::var_os("LANPLAY_FFMPEG"))
            .map(PathBuf::from)
    }) {
        return path;
    }
    let exe_name = if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    };
    if let Ok(exe) = std::env::current_exe() {
        let adjacent = exe.with_file_name(exe_name);
        if adjacent.is_file() {
            return adjacent;
        }
    }
    if let Ok(entries) = std::fs::read_dir(".tools/ffmpeg") {
        for entry in entries.flatten() {
            let path = entry.path().join("bin").join(exe_name);
            if path.is_file() {
                return path;
            }
        }
    }
    PathBuf::from(exe_name)
}

fn ffmpeg(path: &Path) -> Command {
    let mut command = Command::new(path);
    command
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    command
}

fn mux(command: &mut Command, fragment_us: u32) {
    command.args([
        "-f",
        "mp4",
        "-movflags",
        "+empty_moov+default_base_moof+frag_keyframe+skip_trailer",
        "-frag_duration",
        &fragment_us.to_string(),
        "-flush_packets",
        "1",
        "pipe:1",
    ]);
}

pub async fn available(path: &Path) -> bool {
    tokio::time::timeout(
        Duration::from_secs(3),
        ffmpeg(path).arg("-version").output(),
    )
    .await
    .is_ok_and(|result| result.is_ok_and(|output| output.status.success()))
}

pub async fn run(app: App, session: Arc<Session>) {
    #[cfg(windows)]
    tokio::spawn(crate::control::watch(session.clone()));
    for (name, device, track, bitrate, channels) in [
        (
            "Системный звук",
            &session.settings.system,
            &session.system,
            session.settings.system_kbps,
            2,
        ),
        (
            "Микрофон",
            &session.settings.mic,
            &session.mic,
            session.settings.mic_kbps,
            1,
        ),
    ] {
        if let (Some(device), Some(track)) = (device, track) {
            let session = session.clone();
            let path = app.ffmpeg.clone();
            let device = device.clone();
            let track = track.clone();
            tokio::spawn(async move {
                if let Err(message) =
                    audio(&path, &session, &track, device, bitrate, channels).await
                {
                    if !session.stop.is_cancelled() {
                        session
                            .warnings
                            .lock()
                            .unwrap()
                            .push(format!("{name} · {message}"));
                    }
                }
                track.stop.cancel();
            });
        }
    }
    if let Err(error) = video(&app.ffmpeg, &session).await {
        if !session.stop.is_cancelled() {
            *session.error.lock().unwrap() = Some(error);
        }
    }
    session.stop.cancel();
}

#[derive(Clone)]
pub(crate) enum Input {
    Single(platform::Monitor),
    Tiled(Vec<platform::Monitor>),
    Window(u64),
    Test,
}

fn current_input(source: &Source, cursor: Option<u64>) -> Result<Input, String> {
    let monitors = platform::monitors();
    let find = |id| {
        monitors
            .iter()
            .find(|monitor| monitor.id == id)
            .cloned()
            .ok_or_else(|| "Монитор отключён.".to_owned())
    };
    match source {
        Source::Monitor { id } => find(*id).map(Input::Single),
        Source::Monitors { ids } if ids.len() == 1 => find(ids[0]).map(Input::Single),
        Source::Monitors { ids } => ids
            .iter()
            .map(|&id| find(id))
            .collect::<Result<Vec<_>, _>>()
            .map(Input::Tiled),
        Source::Cursor => find(cursor.ok_or("Курсор вне доступных мониторов.")?).map(Input::Single),
        Source::Window { id } => Ok(Input::Window(*id)),
        Source::Test => Ok(Input::Test),
    }
}

async fn video(path: &Path, session: &Session) -> Result<(), String> {
    let follow = matches!(session.settings.source, Source::Cursor);
    loop {
        let cursor = follow.then(platform::cursor_monitor).flatten();
        let input = current_input(&session.settings.source, cursor)?;
        #[cfg(windows)]
        session.control.lock().unwrap().set_source(input.clone());
        let cancelled = session.stop.child_token();
        let capture = run_video(path, session, &input, &cancelled);
        if !follow {
            return capture.await;
        }
        let result = tokio::select! {
            result = capture => Some(result),
            _ = cursor_changed(cursor, &session.stop) => None,
        };
        cancelled.cancel();
        if let Some(result) = result {
            return result;
        }
        if session.stop.is_cancelled() {
            return Ok(());
        }
    }
}

async fn cursor_changed(old: Option<u64>, stop: &CancellationToken) {
    loop {
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_millis(90)) => {}
        }
        let now = platform::cursor_monitor();
        if now.is_some() && now != old {
            return;
        }
    }
}

async fn run_video(
    path: &Path,
    session: &Session,
    input: &Input,
    stop: &CancellationToken,
) -> Result<(), String> {
    let encoders: &[&str] = match session.settings.encoder.as_str() {
        "auto" if matches!(input, Input::Test) => &["software"],
        "auto" => &["nvenc", "qsv", "amf", "software"],
        "nvenc" => &["nvenc"],
        "qsv" => &["qsv"],
        "amf" => &["amf"],
        _ => &["software"],
    };
    let mut captures = Vec::new();
    if matches!(input, Input::Single(_) | Input::Window(_)) {
        captures.push(Capture::Wgc);
    }
    if let Input::Single(monitor) = input
        && let Some((adapter, output)) = platform::dxgi_output(monitor.id)
    {
        captures.push(Capture::Dxgi { adapter, output });
    }
    captures.push(if matches!(input, Input::Test) {
        Capture::Test
    } else {
        Capture::Gdi
    });
    let mut errors = Vec::new();
    let mut plans: Vec<_> = captures
        .into_iter()
        .flat_map(|mode| encoders.iter().map(move |&encoder| (mode, encoder)))
        .collect();
    plans.sort_by_key(|&(_, encoder)| encoder == "software");
    for (mode, encoder) in plans {
        let track = Arc::new(Track::new(stop.child_token()));
        let command = video_command(path, &session.settings, input, mode, encoder);
        let (tx, rx) = oneshot::channel();
        let read = encode(command, &track, session.epoch, true, None, tx, None);
        tokio::pin!(read);
        let startup = tokio::select! {
            biased;
            _ = stop.cancelled() => return Ok(()),
            result = &mut read => result,
            ready = rx => {
                if ready.is_ok() {
                    *session.video.lock().unwrap() = Some(track.clone());
                    *session.encoder.lock().unwrap() = Some(encoder.to_owned());
                    *session.capture.lock().unwrap() = Some(mode.label());
                    session.ready.store(true, Ordering::Relaxed);
                    return read.await;
                }
                read.await
            }
            _ = tokio::time::sleep(Duration::from_secs(5)) => Err("Кодировщик не выдал кадры за 5 секунд.".into()),
        };
        if let Err(error) = startup {
            errors.push(format!("{} / {encoder} · {error}", mode.label()));
        }
    }
    Err(format!(
        "Не удалось запустить захват. {}",
        errors
            .into_iter()
            .rev()
            .take(2)
            .collect::<Vec<_>>()
            .join(" / ")
    ))
}

#[derive(Clone, Copy)]
enum Capture {
    Wgc,
    Dxgi { adapter: u32, output: u32 },
    Gdi,
    Test,
}

impl Capture {
    fn label(self) -> &'static str {
        match self {
            Self::Wgc => "WGC",
            Self::Dxgi { .. } => "DXGI",
            Self::Gdi => "GDI",
            Self::Test => "Тест",
        }
    }
}

fn gdi(command: &mut Command, source: &str, monitor: Option<&platform::Monitor>, fps: &str) {
    command.args(["-f", "gdigrab", "-framerate", fps]);
    if let Some(monitor) = monitor {
        command.args([
            "-offset_x",
            &monitor.x.to_string(),
            "-offset_y",
            &monitor.y.to_string(),
            "-video_size",
            &format!("{}x{}", monitor.width, monitor.height),
        ]);
    }
    command.args(["-i", source]);
}

fn letterbox(width: u32, height: u32) -> String {
    format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease:force_divisible_by=2:flags=fast_bilinear,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1,format=yuv420p"
    )
}

pub(crate) fn tile_size(count: usize, width: u32, height: u32) -> (u32, u32, u32) {
    let columns = 2.max((count as f64).sqrt().ceil() as u32);
    let rows = (count as u32).div_ceil(columns);
    (columns, width / columns / 2 * 2, height / rows / 2 * 2)
}

fn video_command(
    path: &Path,
    settings: &Settings,
    input: &Input,
    mode: Capture,
    encoder: &str,
) -> Command {
    let mut command = ffmpeg(path);
    let width = settings.height * 16 / 9;
    let height = settings.height;
    let refresh = match input {
        Input::Single(monitor) => monitor.refresh_hz,
        Input::Tiled(monitors) => monitors
            .iter()
            .map(|monitor| monitor.refresh_hz)
            .collect::<Option<Vec<_>>>()
            .and_then(|rates| rates.into_iter().max()),
        _ => None,
    };
    let frame_rate = refresh.map_or(settings.fps, |hz| settings.fps.min(hz));
    let fps = frame_rate.to_string();
    let gpu = matches!(encoder, "nvenc" | "amf");
    let mut add_wgc = |source: &str| {
        let mut filter = format!(
            "gfxcapture={source}:width={width}:height={height}:resize_mode=scale_aspect:max_framerate={fps}"
        );
        if !gpu {
            filter.push_str(",hwdownload,format=bgra,format=yuv420p");
        }
        filter.push_str("[video]");
        command.args(["-filter_complex", &filter, "-map", "[video]"]);
    };
    match input {
        Input::Single(monitor) if matches!(mode, Capture::Wgc) => {
            add_wgc(&format!("hmonitor={}", monitor.id))
        }
        Input::Window(id) if matches!(mode, Capture::Wgc) => add_wgc(&format!("hwnd={id}")),
        Input::Single(monitor) => {
            if let Capture::Dxgi { adapter, output } = mode {
                let conversion =
                    if gpu && monitor.width as u32 == width && monitor.height as u32 == height {
                        String::new()
                    } else {
                        format!(",hwdownload,format=bgra,{}", letterbox(width, height))
                    };
                let filter =
                    format!("ddagrab=output_idx={output}:framerate={fps}{conversion}[video]");
                command.args([
                    "-init_hw_device",
                    &format!("d3d11va=capture:{adapter}"),
                    "-filter_hw_device",
                    "capture",
                    "-filter_complex",
                    &filter,
                    "-map",
                    "[video]",
                ]);
            } else {
                gdi(&mut command, "desktop", Some(monitor), &fps);
                command.args(["-vf", &letterbox(width, height)]);
            }
        }
        Input::Window(id) => {
            gdi(&mut command, &format!("hwnd={id}"), None, &fps);
            command.args(["-vf", &letterbox(width, height)]);
        }
        Input::Tiled(monitors) => {
            let (columns, tile_w, tile_h) = tile_size(monitors.len(), width, height);
            let mut filters = String::new();
            let mut labels = String::new();
            let mut layout = Vec::new();
            for (index, monitor) in monitors.iter().enumerate() {
                let i = index as u32;
                gdi(&mut command, "desktop", Some(monitor), &fps);
                filters.push_str(&format!("[{i}:v]{}[m{i}];", letterbox(tile_w, tile_h)));
                labels.push_str(&format!("[m{i}]"));
                layout.push(format!("{}_{}", i % columns * tile_w, i / columns * tile_h));
            }
            filters.push_str(&format!(
                "{labels}xstack=inputs={}:layout={}:fill=black,pad={width}:{height}:0:0[video]",
                monitors.len(),
                layout.join("|")
            ));
            command.args(["-filter_complex", &filters, "-map", "[video]"]);
        }
        Input::Test => {
            command.args([
                "-re",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=size={width}x{height}:rate={fps}"),
            ]);
        }
    }
    let rate = format!("{}k", (settings.video_mbps * 1000.0).round());
    let buffer = format!("{}k", (settings.video_mbps * 500.0).round());
    command.args([
        "-an",
        "-r",
        &fps,
        "-fps_mode",
        "cfr",
        "-g",
        &(frame_rate / 2).to_string(),
        "-bf",
        "0",
        "-profile:v",
        if settings.video_mbps > 180.0 {
            "high"
        } else {
            "main"
        },
        "-b:v",
        &rate,
        "-maxrate",
        &rate,
        "-bufsize",
        &buffer,
    ]);
    match encoder {
        "nvenc" => command.args([
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p1",
            "-tune",
            "ull",
            "-rc",
            "cbr",
            "-zerolatency",
            "1",
            "-forced-idr",
            "1",
        ]),
        "amf" => command.args([
            "-c:v",
            "h264_amf",
            "-usage",
            "ultralowlatency",
            "-quality",
            "speed",
            "-rc",
            "cbr",
        ]),
        "qsv" => command.args([
            "-c:v",
            "h264_qsv",
            "-preset",
            "veryfast",
            "-async_depth",
            "1",
            "-look_ahead",
            "0",
        ]),
        _ => command.args([
            "-c:v",
            "libx264",
            "-threads",
            "4",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
            "-sc_threshold",
            "0",
            "-pix_fmt",
            "yuv420p",
        ]),
    };
    mux(&mut command, 40_000);
    command
}

async fn audio(
    path: &Path,
    session: &Session,
    track: &Track,
    device: String,
    kbps: u32,
    channels: u16,
) -> Result<(), String> {
    let (pcm_tx, mut pcm_rx) = mpsc::channel(24);
    let loopback = channels == 2;
    let stop = track.stop.clone();
    let test = matches!(session.settings.source, Source::Test);
    let capture = tokio::task::spawn_blocking(move || {
        if test {
            return test_tone(channels, pcm_tx, stop);
        }
        platform::capture_audio(&device, loopback, channels, pcm_tx, stop)
    });
    let mut command = ffmpeg(path);
    command.args([
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-f",
        "f32le",
        "-ar",
        "48000",
        "-ac",
        &channels.to_string(),
        "-i",
        "pipe:0",
        "-vn",
        "-c:a",
        "aac",
        "-b:a",
        &format!("{kbps}k"),
    ]);
    mux(&mut command, 40_000);
    let (timestamp_tx, timestamp_rx) = oneshot::channel();
    let (ready, _) = oneshot::channel();
    let (writer_tx, writer_rx) = oneshot::channel();
    let writer = async move {
        let Ok(mut stdin): Result<tokio::process::ChildStdin, _> = writer_rx.await else {
            return;
        };
        if let Some((timestamp, bytes)) = pcm_rx.recv().await {
            let _ = timestamp_tx.send(timestamp);
            if stdin.write_all(&bytes).await.is_err() {
                return;
            }
        }
        while let Some((_, bytes)) = pcm_rx.recv().await {
            if stdin.write_all(&bytes).await.is_err() {
                break;
            }
        }
    };
    let read = encode(
        command,
        track,
        session.epoch,
        false,
        Some(timestamp_rx),
        ready,
        Some(writer_tx),
    );
    tokio::pin!(writer, read);
    tokio::select! {
        result = &mut read => result,
        _ = &mut writer => {
            match capture.await {
                Ok(Err(message)) => Err(message),
                _ if track.stop.is_cancelled() => Ok(()),
                _ => Err("Захват аудио завершился.".into()),
            }
        }
    }
}

fn test_tone(
    channels: u16,
    tx: mpsc::Sender<(Instant, Vec<u8>)>,
    stop: CancellationToken,
) -> Result<(), String> {
    let mut timestamp = Instant::now();
    let frequency = if channels == 2 { 440.0 } else { 660.0 };
    let mut frame = 0u64;
    while !stop.is_cancelled() {
        let mut bytes = Vec::with_capacity(480 * channels as usize * 4);
        for _ in 0..480 {
            let value = (frame as f32 * frequency * std::f32::consts::TAU / 48_000.0).sin() * 0.04;
            for _ in 0..channels {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            frame += 1;
        }
        if tx.blocking_send((timestamp, bytes)).is_err() {
            break;
        }
        timestamp += Duration::from_millis(10);
        if let Some(wait) = timestamp.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
    }
    Ok(())
}

async fn encode(
    mut command: Command,
    track: &Track,
    epoch: Instant,
    video: bool,
    audio_start: Option<oneshot::Receiver<Instant>>,
    ready: oneshot::Sender<()>,
    writer: Option<oneshot::Sender<tokio::process::ChildStdin>>,
) -> Result<(), String> {
    command.stdin(if writer.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command
        .spawn()
        .map_err(|error| format!("FFmpeg не запустился: {error}"))?;
    if let Some(writer) = writer {
        let _ = writer.send(child.stdin.take().unwrap());
    }
    let mut stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let stderr = async move {
        let mut first = String::new();
        while let Ok(Some(line)) = lines.next_line().await {
            if first.is_empty() && !line.is_empty() {
                first = line.chars().take(300).collect();
            }
        }
        first
    };
    tokio::pin!(stderr);
    let read = mp4::receive(&mut stdout, track, epoch, video, audio_start, || {
        let _ = ready.send(());
    });
    tokio::pin!(read);
    let mut detail = None;
    let result = tokio::select! {
        _ = track.stop.cancelled() => return Ok(()),
        result = &mut read => result,
        last = &mut stderr => {
            detail = Some(last);
            read.await
        }
    };
    let status = tokio::time::timeout(Duration::from_millis(350), child.wait())
        .await
        .ok();
    let detail = match detail {
        Some(last) => last,
        None => tokio::time::timeout(Duration::from_millis(200), &mut stderr)
            .await
            .unwrap_or_default(),
    };
    if detail.is_empty() {
        Err(format!(
            "FFmpeg завершил поток ({})",
            result
                .err()
                .map(|error| error.to_string())
                .or_else(|| status.and_then(Result::ok).map(|status| status.to_string()))
                .unwrap_or_default()
        ))
    } else {
        Err(detail)
    }
}
