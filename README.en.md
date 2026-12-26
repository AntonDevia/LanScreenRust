<p align="center"><img src="assets/banner.png" alt="LanScreenRust" width="100%"></p>

<p align="center">
  <a href="https://github.com/AntonDevia/LanScreenRust/releases/latest"><strong>Download for Windows x64</strong></a> ·
  <a href="README.md">Русский</a> ·
  <a href="#remote-control">Remote control</a>
</p>

<img src="assets/icon.png" alt="" width="90" align="right">

**LanScreenRust** streams your screen, system audio and microphone within one local IPv4 subnet. Watch from a browser or the Windows client. The host can give a viewer control of the mouse and keyboard.

| Broadcast | Watch | Network |
| --- | --- | --- |
| One display, multiple displays, a game window or the display under the cursor | Fullscreen video and separate volume controls for both audio tracks | Speed tests and automatic quality selection |
| Up to 4K, 30–200 FPS, adjustable bitrates and buffer | Remote control with host approval | Direct connections using local addresses |

## Quick start

1. Extract the entire Windows x64 ZIP. Keep `ffmpeg.exe` and the bundled libraries next to `lanscreenrust.exe`.
2. Launch the app on the host. If Windows Firewall prompts for access, select the private network.
3. Open **Трансляция** (Broadcast). Choose a source under **Источник**, configure video and buffer under **Видео**, and select audio devices and bitrates under **Звук**. Click **Начать трансляцию** (Start broadcast).
4. Open the viewer link, such as `http://192.168.1.15:42040`, in Edge or Chrome on another computer. Alternatively, enter the address under **Просмотр** (Watch) in the Windows app. The embedded player requires [WebView2 Runtime](https://developer.microsoft.com/microsoft-edge/webview2/).
5. Adjust the two volume sliders independently. The native player supports output selection when WebView2 exposes the device list. The HTTP browser player uses the default audio output.

The Russian-language desktop interface opens at 340 × 670. Widen the window to see all broadcast settings together. Use **Полный экран** (Fullscreen) or double-click the video to fill the display. Press Esc to exit. Fullscreen preserves the aspect ratio and crops the edges when necessary.

## Remote control

1. The viewer clicks **Управление** (Control) in the app or browser.
2. The host checks the IP address and the matching request code in LanScreenRust, then clicks **Разрешить** (Allow). One viewer can control the host at a time.
3. Click the video to focus keyboard input. Mouse movement, three buttons, dragging and scrolling are supported. The host's keyboard layout determines which characters appear.
4. The host clicks **Отозвать управление** (Revoke control) to stop. The viewer can use **Завершить управление** (End control) or Ctrl+Shift+F12. Esc exits fullscreen and releases control.

Control expires about five seconds after a connection loss. Each new stream requires fresh approval. Use a trusted local network because the connection uses plain HTTP. Windows and browsers may reserve system shortcuts. A shared window needs to be visible for mouse input and in the foreground for keyboard input. Local preview and the diagnostic stream disable control.

## Video, audio and buffering

Choose 720p, 1080p, 1440p or 2160p at 30, 60, 120 or 200 FPS. The maximum setting is 300 Mbps. Display refresh rate, capture, encoding and playback hardware determine the actual frame rate. The host displays the encoder output rate in the wide layout. The viewer shows playback FPS and dropped frames.

The host sets a 100–5000 ms buffer, defaulting to 1200 ms. Changes take effect during playback. When the reserve runs low, the player holds the last frame and resumes once the available tracks have buffered enough data.

The **Сеть** (Network) tab discovers clients over UDP 42039 and measures bandwidth in both directions and round-trip time. You can override a result or restore the original measurement. Automatic quality selection uses 65% of the slowest measured downstream connection, minus audio bitrates. The selected quality settings act as upper bounds for the shared stream.

## Build and update

The Windows 10/11 x64 app uses Rust and egui for its interface, Windows Graphics Capture, DXGI and GDI for video, WASAPI for audio, FFmpeg for encoding and WebView2 for playback. Browsers need H.264, AAC and Media Source Extensions.

Install Rust for `x86_64-pc-windows-msvc` and Visual Studio Build Tools with Desktop development with C++. Run the build in Developer PowerShell with `llvm-rc` or the Windows SDK's `rc.exe` on PATH.

```powershell
cargo build --release --locked
./scripts/package.ps1
```

By default the LAN stream uses TCP 42040 and the local panel uses loopback TCP 42041. Use `--port` and `--local-port` to change them. Settings are stored in `%LOCALAPPDATA%/LanScreenRust/settings.json`. Use `--diagnostics` for a test signal and `--no-open` for server mode. Release builds launch without a console.

The **Обновления** (Updates) button checks [GitHub Releases](https://github.com/AntonDevia/LanScreenRust/releases). The updater verifies the executable's SHA-256 digest and restarts the app. Each version tag triggers a Windows build, tests and publication of both a ZIP and the standalone executable.
