use serde::Serialize;
use std::time::Instant;
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Serialize)]
pub struct Monitor {
    pub id: u64,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Serialize)]
pub struct Window {
    pub id: u64,
    pub name: String,
}

#[derive(Serialize)]
pub struct Device {
    pub id: String,
    pub name: String,
}

#[derive(Serialize)]
pub struct Sources {
    pub monitors: Vec<Monitor>,
    pub windows: Vec<Window>,
    pub outputs: Vec<Device>,
    pub microphones: Vec<Device>,
    pub audio_error: Option<String>,
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{collections::VecDeque, ptr::null_mut, thread, time::Duration};
    use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};
    use windows_sys::Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::{
            EnumDisplayMonitors, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromPoint,
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            WindowsAndMessaging::{
                EnumWindows, GetCursorPos, GetWindowTextLengthW, GetWindowTextW, IsIconic,
                IsWindowVisible,
            },
        },
    };
    use windows_sys::core::BOOL;

    pub fn dpi_aware() {
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    }

    pub fn monitors() -> Vec<Monitor> {
        unsafe extern "system" fn collect(
            monitor: HMONITOR,
            _: HDC,
            rect: *mut RECT,
            data: LPARAM,
        ) -> BOOL {
            let list = unsafe { &mut *(data as *mut Vec<Monitor>) };
            let rect = unsafe { *rect };
            list.push(Monitor {
                id: monitor as usize as u64,
                name: String::new(),
                x: rect.left,
                y: rect.top,
                width: rect.right - rect.left,
                height: rect.bottom - rect.top,
            });
            1
        }
        let mut list = Vec::<Monitor>::new();
        unsafe {
            EnumDisplayMonitors(
                null_mut(),
                std::ptr::null(),
                Some(collect),
                &mut list as *mut _ as LPARAM,
            )
        };
        list.sort_by_key(|monitor| (monitor.x != 0 || monitor.y != 0, monitor.x, monitor.y));
        for (index, monitor) in list.iter_mut().enumerate() {
            monitor.name = format!(
                "Монитор {} · {} × {}",
                index + 1,
                monitor.width,
                monitor.height
            );
        }
        list
    }

    pub fn cursor_monitor() -> Option<u64> {
        let mut point = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return None;
        }
        let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
        (!monitor.is_null()).then_some(monitor as usize as u64)
    }

    pub fn windows() -> Vec<Window> {
        unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> BOOL {
            if unsafe { IsWindowVisible(window) } == 0 || unsafe { IsIconic(window) } != 0 {
                return 1;
            }
            let len = unsafe { GetWindowTextLengthW(window) }.clamp(0, 511);
            if len > 0 {
                let mut title = [0u16; 512];
                let read = unsafe { GetWindowTextW(window, title.as_mut_ptr(), len + 1) };
                if read > 0 {
                    let list = unsafe { &mut *(data as *mut Vec<Window>) };
                    list.push(Window {
                        id: window as usize as u64,
                        name: String::from_utf16_lossy(&title[..read as usize]),
                    });
                }
            }
            1
        }
        let mut list = Vec::<Window>::new();
        unsafe { EnumWindows(Some(collect), &mut list as *mut _ as LPARAM) };
        list
    }

    pub fn sources() -> Sources {
        let mut result = Sources {
            monitors: monitors(),
            windows: windows(),
            outputs: Vec::new(),
            microphones: Vec::new(),
            audio_error: None,
        };
        if let Err(error) = audio_sources(&mut result) {
            result.audio_error = Some(error.to_string());
        }
        result
    }

    fn audio_sources(result: &mut Sources) -> Result<(), Box<dyn std::error::Error>> {
        wasapi::initialize_mta().ok()?;
        let _com = ComGuard;
        let enumerator = DeviceEnumerator::new()?;
        for (direction, devices) in [
            (Direction::Render, &mut result.outputs),
            (Direction::Capture, &mut result.microphones),
        ] {
            for device in &enumerator.get_device_collection(direction)? {
                let device = device?;
                devices.push(Device {
                    id: device.get_id()?,
                    name: device.get_friendlyname()?,
                });
            }
        }
        Ok(())
    }

    struct ComGuard;

    impl Drop for ComGuard {
        fn drop(&mut self) {
            // The guard is created after successful COM initialization on this thread.
            unsafe { wasapi::deinitialize() };
        }
    }

    pub fn capture_audio(
        id: &str,
        loopback: bool,
        channels: u16,
        tx: Sender<(Instant, Vec<u8>)>,
        stop: CancellationToken,
    ) -> Result<(), String> {
        record(id, loopback, channels, tx, stop).map_err(|error| error.to_string())
    }

    fn record(
        id: &str,
        loopback: bool,
        channels: u16,
        tx: Sender<(Instant, Vec<u8>)>,
        stop: CancellationToken,
    ) -> Result<(), Box<dyn std::error::Error>> {
        wasapi::initialize_mta().ok()?;
        let _com = ComGuard;
        let direction = if loopback {
            Direction::Render
        } else {
            Direction::Capture
        };
        let enumerator = DeviceEnumerator::new()?;
        let device = if id.is_empty() || id == "default" {
            enumerator.get_default_device(direction)?
        } else {
            enumerator.get_device(id)?
        };
        let mut client = device.get_iaudioclient()?;
        let format = WaveFormat::new(32, 32, SampleType::Float, 48_000, channels as usize, None);
        client.initialize_client(
            &format,
            Direction::Capture,
            StreamMode::PollingShared {
                autoconvert: true,
                buffer_duration_hns: 500_000,
            },
            None,
        )?;
        let capture = client.get_audiocaptureclient()?;
        client.start_stream()?;

        let block = 480 * channels as usize * 4;
        let mut queue = VecDeque::with_capacity(block * 10);
        // A fixed PCM clock keeps silent loopback and microphone gaps on the timeline.
        // Give the driver two blocks to deliver the first timestamped batch.
        let mut timestamp = Instant::now();
        let mut wake = timestamp + Duration::from_millis(20);
        let tick = Duration::from_millis(10);
        while !stop.is_cancelled() {
            if let Some(wait) = wake.checked_duration_since(Instant::now()) {
                thread::sleep(wait);
            }
            while capture.get_next_packet_size()?.unwrap_or(0) > 0 {
                capture.read_from_device_to_deque(&mut queue)?;
                if queue.len() > block * 6 {
                    let discard = (queue.len() - block * 4) / block * block;
                    queue.drain(..discard);
                }
            }
            let mut pcm = vec![0; block];
            for sample in pcm.chunks_exact_mut(channels as usize * 4) {
                if queue.len() < sample.len() {
                    break;
                }
                for byte in sample {
                    *byte = queue.pop_front().unwrap_or_default();
                }
            }
            if tx.blocking_send((timestamp, pcm)).is_err() {
                break;
            }
            wake += tick;
            timestamp += tick;
        }
        client.stop_stream()?;
        Ok(())
    }
}

#[cfg(windows)]
pub use windows::{capture_audio, cursor_monitor, dpi_aware, monitors, sources, windows};

#[cfg(not(windows))]
pub fn dpi_aware() {}
#[cfg(not(windows))]
pub fn monitors() -> Vec<Monitor> {
    Vec::new()
}
#[cfg(not(windows))]
pub fn cursor_monitor() -> Option<u64> {
    None
}
#[cfg(not(windows))]
pub fn windows() -> Vec<Window> {
    Vec::new()
}
#[cfg(not(windows))]
pub fn sources() -> Sources {
    Sources {
        monitors: Vec::new(),
        windows: Vec::new(),
        outputs: Vec::new(),
        microphones: Vec::new(),
        audio_error: Some("WASAPI доступен в Windows.".into()),
    }
}
#[cfg(not(windows))]
pub fn capture_audio(
    _: &str,
    _: bool,
    _: u16,
    _: Sender<(Instant, Vec<u8>)>,
    _: CancellationToken,
) -> Result<(), String> {
    Err("WASAPI доступен в Windows.".into())
}
