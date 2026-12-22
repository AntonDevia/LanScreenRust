use reqwest::{Client, StatusCode};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};
use tokio::io::AsyncWriteExt;
use windows_sys::Win32::{
    Foundation::{CloseHandle, WAIT_OBJECT_0},
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};

const REPO: &str = "AntonDevia/LanScreenRust";
pub const RELEASES_PAGE: &str = "https://github.com/AntonDevia/LanScreenRust/releases";
const ASSET: &str = "lanscreenrust.exe";
const MAX_EXECUTABLE: u64 = 128 * 1024 * 1024;
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Clone)]
pub struct Release {
    pub version: Version,
    url: String,
    digest: String,
    size: u64,
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
    size: u64,
}

fn client() -> Result<Client, String> {
    Client::builder()
        .https_only(true)
        .user_agent(concat!("LanScreenRust/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|error| error.to_string())
}

pub async fn check() -> Result<Option<Release>, String> {
    let response = client()?
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        ))
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| format!("GitHub не ответил: {error}"))?;
    if response.status() == StatusCode::NOT_FOUND {
        return Err("GitHub пока не показывает публичный релиз LanScreenRust.".into());
    }
    let release: GitHubRelease = response
        .error_for_status()
        .map_err(|error| error.to_string())?
        .json()
        .await
        .map_err(|error| error.to_string())?;
    let version = Version::parse(release.tag_name.trim_start_matches('v'))
        .map_err(|error| error.to_string())?;
    if version <= Version::parse(env!("CARGO_PKG_VERSION")).unwrap() {
        return Ok(None);
    }
    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name == ASSET)
        .ok_or("В релизе отсутствует исполняемый файл Windows.")?;
    let digest = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or("GitHub не вернул SHA-256 файла обновления.")?
        .to_ascii_lowercase();
    let url = format!("{RELEASES_PAGE}/download/v{version}/{ASSET}");
    if url != asset.browser_download_url || !(1..=MAX_EXECUTABLE).contains(&asset.size) {
        return Err("Проверьте ссылку и размер файла в релизе GitHub.".into());
    }
    Ok(Some(Release {
        version,
        size: asset.size,
        url,
        digest,
    }))
}

pub async fn install(release: &Release) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let directory = executable
        .parent()
        .ok_or("Не найдена папка LanScreenRust.")?;
    let filename = executable
        .file_name()
        .ok_or("Не найден исполняемый файл LanScreenRust.")?;
    let pid = std::process::id();
    let helper = helper_path(directory, pid);
    let pending = pending_path(directory, pid);
    stage(release, &pending).await?;
    let mut launch_args: Vec<_> = std::env::args_os().skip(1).collect();
    if launch_args
        .first()
        .is_some_and(|arg| arg == "--clean-update-helper")
    {
        launch_args.drain(..2);
    }
    if let Err(error) = fs::copy(&executable, &helper).and_then(|_| {
        Command::new(&helper)
            .arg("--apply-update")
            .arg(pid.to_string())
            .arg(filename)
            .args(launch_args)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
    }) {
        let _ = fs::remove_file(pending);
        let _ = fs::remove_file(helper);
        return Err(format!("Не удалось запустить обновление: {error}"));
    }
    Ok(())
}

async fn stage(release: &Release, pending: &Path) -> Result<(), String> {
    let mut response = client()?
        .get(&release.url)
        .send()
        .await
        .map_err(|error| error.to_string())?
        .error_for_status()
        .map_err(|error| error.to_string())?;
    let mut file = tokio::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(pending)
        .await
        .map_err(|error| format!("Не удалось создать файл обновления: {error}"))?;
    let result = async {
        let mut digest = Sha256::new();
        let mut size = 0u64;
        while let Some(bytes) = response.chunk().await.map_err(|error| error.to_string())? {
            size += bytes.len() as u64;
            if size > release.size {
                return Err("Размер обновления превышает значение из релиза.".into());
            }
            digest.update(&bytes);
            file.write_all(&bytes)
                .await
                .map_err(|error| error.to_string())?;
        }
        if size != release.size || format!("{:x}", digest.finalize()) != release.digest {
            return Err("Файл обновления не совпадает с SHA-256 из релиза GitHub.".into());
        }
        file.sync_all().await.map_err(|error| error.to_string())
    }
    .await;
    drop(file);
    if result.is_err() {
        let _ = tokio::fs::remove_file(pending).await;
    }
    result
}

fn helper_path(directory: &Path, pid: u32) -> PathBuf {
    directory.join(format!(".lanscreenrust-updater-{pid}.exe"))
}
fn pending_path(directory: &Path, pid: u32) -> PathBuf {
    directory.join(format!(".lanscreenrust-update-{pid}.download"))
}

pub fn clean_helper() {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(OsStr::new("--clean-update-helper"))
        && let Some(pid) = args
            .next()
            .and_then(|arg| arg.to_str()?.parse::<u32>().ok())
        && let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let helper = helper_path(parent, pid);
        std::thread::spawn(move || {
            for _ in 0..15 {
                match fs::remove_file(&helper) {
                    Ok(()) => break,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        });
    }
}

pub fn run_if_helper() -> Option<Result<(), String>> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new("--apply-update")) {
        return None;
    }
    let result = (|| {
        let pid = args
            .next()
            .and_then(|value| value.to_str()?.parse::<u32>().ok())
            .ok_or("Не указан процесс для обновления.")?;
        let name = args.next().ok_or("Не указан файл для обновления.")?;
        let name = Path::new(&name);
        if name.file_name() != Some(name.as_os_str())
            || name.extension().and_then(OsStr::to_str) != Some("exe")
        {
            return Err("Недопустимое имя файла обновления.".into());
        }
        let helper = std::env::current_exe().map_err(|error| error.to_string())?;
        let dir = helper.parent().ok_or("Не найдена папка обновления.")?;
        if helper != helper_path(dir, pid) {
            return Err("Неверный запуск программы обновления.".into());
        }
        wait_for_exit(pid)?;
        replace(dir, name, pid, args.collect())
    })();
    Some(result)
}

fn wait_for_exit(pid: u32) -> Result<(), String> {
    // The existing client closes its window and releases the installed executable.
    let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        let error = io::Error::last_os_error();
        return if error.raw_os_error() == Some(87) {
            Ok(())
        } else {
            Err(error.to_string())
        };
    }
    let wait = unsafe { WaitForSingleObject(process, 30_000) };
    unsafe { CloseHandle(process) };
    if wait == WAIT_OBJECT_0 {
        Ok(())
    } else {
        Err("Старая версия не закрылась вовремя.".into())
    }
}

fn replace(dir: &Path, name: &Path, pid: u32, launch_args: Vec<OsString>) -> Result<(), String> {
    let executable = dir.join(name);
    let pending = pending_path(dir, pid);
    let backup = dir.join(format!(".lanscreenrust-backup-{pid}.exe"));
    fs::rename(&executable, &backup).map_err(|error| error.to_string())?;
    let installed = fs::rename(&pending, &executable).and_then(|_| {
        Command::new(&executable)
            .arg("--clean-update-helper")
            .arg(pid.to_string())
            .args(&launch_args)
            .spawn()
    });
    match installed {
        Ok(_) => {
            let _ = fs::remove_file(backup);
            Ok(())
        }
        Err(error) => {
            let _ = fs::remove_file(&executable);
            fs::rename(backup, &executable)
                .map_err(|restore| format!("{error} · восстановление: {restore}"))?;
            let _ = Command::new(executable).args(launch_args).spawn();
            Err(error.to_string())
        }
    }
}
