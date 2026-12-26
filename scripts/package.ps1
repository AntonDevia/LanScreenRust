param(
    [string]$FfmpegDirectory,
    [string]$OutputDirectory = 'dist'
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$project = Split-Path -Parent $PSScriptRoot
$version = [regex]::Match((Get-Content -Raw (Join-Path $project 'Cargo.toml')), '(?m)^version = "(.*?)"').Groups[1].Value
if (!$version) { throw 'Cargo package version is missing.' }
$exe = Join-Path $project 'target/release/lanscreenrust.exe'
if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'Run cargo build --release --locked first.' }

if (!$FfmpegDirectory) {
    $ffmpegVersion = '9.1'
    $tools = Join-Path $project '.tools'
    $archive = Join-Path $tools "ffmpeg-$ffmpegVersion-essentials_build.zip"
    $unpacked = Join-Path $tools "ffmpeg-$ffmpegVersion-release"
    New-Item -ItemType Directory -Force $tools | Out-Null
    $uri = "https://www.gyan.dev/ffmpeg/builds/packages/ffmpeg-$ffmpegVersion-essentials_build.zip"
    if (!(Test-Path -LiteralPath $archive)) { Invoke-WebRequest -Uri $uri -OutFile $archive }
    $expectedSha256 = 'B9BBBB3ACECE000CBEEC994F856649354E52C773807841E78908374B24D658FD'
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $expectedSha256) {
        throw 'The downloaded FFmpeg archive differs from the pinned SHA-256.'
    }
    Expand-Archive -LiteralPath $archive -DestinationPath $unpacked -Force
    $FfmpegDirectory = Join-Path $unpacked "ffmpeg-$ffmpegVersion-essentials_build"
}

$output = New-Item -ItemType Directory -Force $OutputDirectory
$name = "LanScreenRust-v$version-Windows-x64"
$package = New-Item -ItemType Directory -Force (Join-Path $output.FullName $name)
Copy-Item -LiteralPath $exe -Destination (Join-Path $package.FullName 'lanscreenrust.exe') -Force
$loader = Join-Path (Split-Path -Parent $exe) 'WebView2Loader.dll'
if (Test-Path -LiteralPath $loader -PathType Leaf) {
    Copy-Item -LiteralPath $loader -Destination (Join-Path $package.FullName 'WebView2Loader.dll') -Force
}
Copy-Item -LiteralPath (Join-Path $FfmpegDirectory 'bin/ffmpeg.exe') -Destination (Join-Path $package.FullName 'ffmpeg.exe') -Force
Copy-Item -LiteralPath (Join-Path $FfmpegDirectory 'LICENSE') -Destination (Join-Path $package.FullName 'FFmpeg-LICENSE.txt') -Force
Copy-Item -LiteralPath (Join-Path $FfmpegDirectory 'README.txt') -Destination (Join-Path $package.FullName 'FFmpeg-README.txt') -Force
Copy-Item -LiteralPath (Join-Path $project 'README.md') -Destination (Join-Path $package.FullName 'README.md') -Force
Copy-Item -LiteralPath (Join-Path $project 'README.en.md') -Destination (Join-Path $package.FullName 'README.en.md') -Force
Copy-Item -LiteralPath (Join-Path $project 'assets') -Destination $package.FullName -Recurse -Force
Compress-Archive -LiteralPath $package.FullName -DestinationPath (Join-Path $output.FullName "$name.zip") -CompressionLevel Optimal -Force
