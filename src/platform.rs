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
    pub refresh_hz: Option<u32>,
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
            DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW,
            GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW,
            MonitorFromPoint,
        },
        System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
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
                refresh_hz: monitor_refresh(monitor),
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

    fn monitor_refresh(monitor: HMONITOR) -> Option<u32> {
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } == 0 {
            return None;
        }
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if unsafe { EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode) }
            == 0
        {
            return None;
        }
        match mode.dmDisplayFrequency {
            59 | 119 | 143 | 199 | 239 => Some(mode.dmDisplayFrequency + 1),
            hz @ 24..=1000 => Some(hz),
            _ => None,
        }
    }

    pub fn cursor_monitor() -> Option<u64> {
        let mut point = POINT { x: 0, y: 0 };
        if unsafe { GetCursorPos(&mut point) } == 0 {
            return None;
        }
        let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
        (!monitor.is_null()).then_some(monitor as usize as u64)
    }

    pub fn dxgi_output(id: u64) -> Option<(u32, u32)> {
        use ::windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.ok()?;
        for adapter_index in 0.. {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(adapter_index) }) else {
                break;
            };
            for output_index in 0.. {
                let Ok(output) = (unsafe { adapter.EnumOutputs(output_index) }) else {
                    break;
                };
                let Ok(desc) = (unsafe { output.GetDesc() }) else {
                    continue;
                };
                if desc.AttachedToDesktop.as_bool() && desc.Monitor.0 as usize as u64 == id {
                    return Some((adapter_index, output_index));
                }
            }
        }
        None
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
                buffer_duration_hns: 2_000_000,
            },
            None,
        )?;
        let capture = client.get_audiocaptureclient()?;
        let clock = CaptureClock::new()?;
        client.start_stream()?;

        const FRAMES: i64 = 480;
        const TICK: Duration = Duration::from_millis(10);
        const CAPTURE_RESERVE: Duration = Duration::from_millis(100);
        let stride = channels as usize * size_of::<f32>();
        let mut timeline = PcmTimeline::new(stride);
        let mut packet = VecDeque::new();
        let mut timestamp = clock.instant;
        while !stop.is_cancelled() {
            while capture.get_next_packet_size()?.unwrap_or(0) > 0 {
                let info = capture.read_from_device_to_deque(&mut packet)?;
                let frames = (packet.len() / stride) as i64;
                let now = clock.elapsed_frames();
                let measured = (!info.flags.timestamp_error && info.timestamp != 0)
                    .then(|| clock.packet_frame(info.timestamp))
                    .filter(|start| *start <= now + FRAMES);
                timeline.push(
                    measured,
                    now - frames,
                    info.flags.data_discontinuity,
                    &mut packet,
                );
            }
            if let Some(wait) = (timestamp + CAPTURE_RESERVE).checked_duration_since(Instant::now())
            {
                // Poll between writes so a driver can deliver several packets before a block is due.
                thread::sleep(wait.min(Duration::from_millis(5)));
                continue;
            }
            if tx
                .blocking_send((timestamp, timeline.take(FRAMES)))
                .is_err()
            {
                break;
            }
            timestamp += TICK;
        }
        client.stop_stream()?;
        Ok(())
    }

    struct CaptureClock {
        instant: Instant,
        start_hns: i64,
    }

    impl CaptureClock {
        fn new() -> std::io::Result<Self> {
            let (mut counter, mut frequency) = (0, 0);
            if unsafe { QueryPerformanceFrequency(&mut frequency) } == 0
                || unsafe { QueryPerformanceCounter(&mut counter) } == 0
            {
                return Err(std::io::Error::last_os_error());
            }
            let start_hns = (counter as i128 * 10_000_000 / frequency as i128) as i64;
            Ok(Self {
                instant: Instant::now(),
                start_hns,
            })
        }

        fn packet_frame(&self, timestamp: u64) -> i64 {
            ((timestamp as i128 - self.start_hns as i128) * 48_000 / 10_000_000) as i64
        }

        fn elapsed_frames(&self) -> i64 {
            (self.instant.elapsed().as_micros() * 48 / 1000) as i64
        }
    }

    struct PcmTimeline {
        stride: usize,
        bytes: VecDeque<u8>,
        position: i64,
        packet_end: Option<i64>,
    }

    impl PcmTimeline {
        fn new(stride: usize) -> Self {
            Self {
                stride,
                bytes: VecDeque::new(),
                position: 0,
                packet_end: None,
            }
        }

        fn push(
            &mut self,
            measured: Option<i64>,
            fallback: i64,
            discontinuity: bool,
            packet: &mut VecDeque<u8>,
        ) {
            let frames = (packet.len() / self.stride) as i64;
            if frames == 0 {
                return;
            }
            let start = match (self.packet_end, measured) {
                (Some(previous), Some(measured))
                    if !discontinuity && (previous - measured).abs() <= 240 =>
                {
                    previous
                }
                (_, Some(measured)) => measured,
                (Some(previous), None)
                    if !discontinuity && (previous - fallback).abs() <= 4_800 =>
                {
                    previous
                }
                _ => fallback,
            };
            self.packet_end = Some(start + frames);
            let tail = self.position + (self.bytes.len() / self.stride) as i64;
            let overlap = (tail - start).clamp(0, frames) as usize * self.stride;
            if overlap < packet.len() {
                let gap = (start - tail).max(0) as usize * self.stride;
                self.bytes.resize(self.bytes.len() + gap, 0);
                self.bytes.extend(packet.drain(overlap..));
            }
            packet.clear();
        }

        fn take(&mut self, frames: i64) -> Vec<u8> {
            let size = frames as usize * self.stride;
            let mut pcm = Vec::with_capacity(size);
            pcm.extend(self.bytes.drain(..size.min(self.bytes.len())));
            pcm.resize(size, 0);
            self.position += frames;
            pcm
        }
    }

    #[cfg(test)]
    mod tests {
        use super::PcmTimeline;

        #[test]
        fn late_delivery_with_continuous_timestamps_does_not_insert_silence() {
            let mut pcm = PcmTimeline::new(1);
            pcm.push(Some(0), 480, false, &mut vec![1; 480].into());
            pcm.push(Some(482), 1440, false, &mut vec![2; 480].into());
            assert_eq!(pcm.take(480), vec![1; 480]);
            assert_eq!(pcm.take(480), vec![2; 480]);
        }

        #[test]
        fn a_reported_gap_preserves_timestamps_and_expired_samples_are_discarded() {
            let mut pcm = PcmTimeline::new(1);
            pcm.push(Some(0), 0, false, &mut vec![1; 480].into());
            assert_eq!(pcm.take(960), [vec![1; 480], vec![0; 480]].concat());
            pcm.push(Some(720), 720, true, &mut vec![2; 480].into());
            assert_eq!(pcm.take(480), [vec![2; 240], vec![0; 240]].concat());
        }
    }
}

#[cfg(windows)]
pub use windows::{
    capture_audio, cursor_monitor, dpi_aware, dxgi_output, monitors, sources, windows,
};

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
pub fn dxgi_output(_: u64) -> Option<(u32, u32)> {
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
