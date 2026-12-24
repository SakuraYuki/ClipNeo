use crate::Store;
mod install;
use gpui::{App, Global};
pub use install::{run_helper, started};
use reqwest::Client;
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const LATEST: &str = "https://api.github.com/repos/SakuraYuki/ClipNeo/releases/latest";
const RELEASES: &str = "https://github.com/SakuraYuki/ClipNeo/releases";
const CHECK_ERROR: &str = "无法从 GitHub 检查更新，请检查网络后重试";
const DOWNLOAD_ERROR: &str = "下载中断，请检查网络后重试";
const DISK_ERROR: &str = "无法保存更新包，请检查磁盘空间和目录权限";
const INVALID: &str = "更新包校验失败，请重新下载";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Mode {
    Off,
    Check,
    Download,
    Install,
}

impl Mode {
    pub fn key(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Check => "check",
            Self::Download => "download",
            Self::Install => "install",
        }
    }
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Package {
    pub version: Version,
    name: String,
    pub size: u64,
    sha256: String,
}

fn platform() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok("macOS-arm64"),
        ("windows", "x86_64") => Ok("Windows-x64"),
        _ => Err("当前系统或架构暂无官方更新包"),
    }
}

impl Release {
    fn newer(self, current: &Version, platform: &str) -> Result<Option<Package>> {
        let version = Version::parse(self.tag_name.strip_prefix('v').ok_or(CHECK_ERROR)?)
            .map_err(|_| CHECK_ERROR)?;
        if self.draft || self.prerelease || !version.pre.is_empty() || !version.build.is_empty() {
            return Err("暂时无法确认最新正式版，请稍后重试");
        }
        if version <= *current {
            return Ok(None);
        }
        let name = format!("ClipNeo-{version}-{platform}.zip");
        let asset = self
            .assets
            .into_iter()
            .find(|a| a.name == name && a.state == "uploaded")
            .ok_or("新版暂未提供适用于本机的客户端，请稍后重试")?;
        let sha256 = asset
            .digest
            .as_deref()
            .and_then(|s| s.strip_prefix("sha256:"))
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("GitHub 未提供有效的校验值，已暂停下载")?;
        if !(1..=256 * 1024 * 1024).contains(&asset.size) {
            return Err("更新包大小异常，已暂停下载");
        }
        Ok(Some(Package {
            version,
            name,
            size: asset.size,
            sha256: sha256.to_ascii_lowercase(),
        }))
    }
}

fn client() -> Result<Client> {
    Client::builder()
        .https_only(true)
        .user_agent(concat!("ClipNeo/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(12))
        .build()
        .map_err(|_| "无法启动更新检查")
}

async fn latest(current: &Version) -> Result<Option<Package>> {
    let platform = platform()?;
    let release = client()?
        .get(LATEST)
        .timeout(Duration::from_secs(25))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|_| CHECK_ERROR)?
        .json::<Release>()
        .await
        .map_err(|_| "无法读取 GitHub 的版本信息")?;
    release.newer(current, platform)
}

fn cache_dir() -> Result<PathBuf> {
    Ok(dirs::cache_dir().ok_or(DISK_ERROR)?.join("ClipNeo/updates"))
}

fn digest(mut file: File) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

impl Package {
    fn valid(&self, path: &Path) -> bool {
        let Ok(file) = File::open(path) else {
            return false;
        };
        if !file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() == self.size)
        {
            return false;
        }
        digest(file).is_ok_and(|hash| hash == self.sha256)
    }

    async fn download(&self, dir: &Path) -> Result<PathBuf> {
        let path = dir.join(&self.name);
        if self.valid(&path) {
            return Ok(path);
        }
        fs::create_dir_all(dir).map_err(|_| DISK_ERROR)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|_| DISK_ERROR)?;
        let url = format!("{RELEASES}/download/v{}/{}", self.version, self.name);
        let mut response = client()?
            .get(url)
            .timeout(Duration::from_secs(300))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| DOWNLOAD_ERROR)?;
        let mut remaining = self.size;
        while let Some(bytes) = response.chunk().await.map_err(|_| DOWNLOAD_ERROR)? {
            remaining = remaining.checked_sub(bytes.len() as u64).ok_or(INVALID)?;
            temp.write_all(&bytes).map_err(|_| DISK_ERROR)?;
        }
        if !self.valid(temp.path()) {
            return Err(INVALID);
        }
        temp.persist(&path).map_err(|_| DISK_ERROR)?;
        Ok(path)
    }
}

pub(crate) enum Status {
    Idle,
    Current,
    Available(Package),
    Ready(Package, PathBuf),
}

pub(crate) struct Updater {
    pub mode: Mode,
    pub local: bool,
    pub can_install: bool,
    prepared: Option<install::Prepared>,
    pub status: Status,
    pub busy: Option<&'static str>,
    pub error: Option<&'static str>,
}
impl Global for Updater {}

// The worker owns its runtime, so neither a hidden panel nor a slow download
// holds up clipboard polling or the sync runtime.
async fn worker<T: Send + 'static>(
    job: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    let (tx, rx) = async_channel::bounded(1);
    let failed = "无法启动更新任务";
    std::thread::Builder::new()
        .name("clipneo-update".into())
        .spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                let _ = tx.try_send(rt.block_on(job));
            }
        })
        .map_err(|_| failed)?;
    rx.recv().await.map_err(|_| failed)?
}

pub fn start(cx: &mut App, store: &Store, local: bool) {
    let can_install = !local && install::supported();
    let rolled_back = std::env::args().any(|a| a == "--update-rolled-back");
    if rolled_back {
        let _ = store.lock().unwrap().set_update_mode(Mode::Download.key());
    }
    let mode = match store.lock().unwrap().update_mode().as_deref() {
        Ok("install") if can_install && !rolled_back => Mode::Install,
        Ok("download" | "install") => Mode::Download,
        Ok("check") => Mode::Check,
        _ => Mode::Off,
    };
    cx.set_global(Updater {
        mode,
        local,
        can_install,
        prepared: None,
        status: Status::Idle,
        busy: None,
        error: rolled_back.then_some("新版启动或替换失败，已恢复旧版并暂停自动安装"),
    });
    if !local {
        cx.spawn(async move |cx| {
            let delay = if rolled_back { 24 * 3600 } else { 10 };
            cx.background_executor()
                .timer(Duration::from_secs(delay))
                .await;
            loop {
                cx.update(|cx| {
                    if cx.global::<Updater>().mode != Mode::Off {
                        check(cx);
                    }
                });
                cx.background_executor()
                    .timer(Duration::from_secs(24 * 3600))
                    .await;
            }
        })
        .detach();
    }
}

pub(crate) fn check(cx: &mut App) {
    let updater = cx.global_mut::<Updater>();
    if updater.busy.is_some() {
        return;
    }
    updater.busy = Some("正在检查更新…");
    updater.prepared = None;
    updater.error = None;
    cx.spawn(async |cx| {
        let result = worker(async {
            let current = Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
            let Some(pkg) = latest(&current).await? else {
                return Ok(Status::Current);
            };
            if let Ok(dir) = cache_dir() {
                let path = dir.join(&pkg.name);
                if pkg.valid(&path) {
                    return Ok(Status::Ready(pkg, path));
                }
            }
            Ok(Status::Available(pkg))
        })
        .await;
        cx.update(|cx| {
            let u = cx.global_mut::<Updater>();
            u.busy = None;
            match result {
                Err(e) => u.error = Some(e),
                Ok(status) => {
                    u.status = status;
                    if matches!(u.status, Status::Available(_))
                        && !u.local
                        && matches!(u.mode, Mode::Download | Mode::Install)
                    {
                        download(cx);
                    }
                }
            }
        });
    })
    .detach();
}

pub(crate) fn download(cx: &mut App) {
    let updater = cx.global_mut::<Updater>();
    if updater.busy.is_some() {
        return;
    }
    let (package, reveal) = match &updater.status {
        Status::Available(pkg) => (pkg.clone(), None),
        Status::Ready(pkg, path) => (pkg.clone(), Some(path.clone())),
        _ => return,
    };
    let show = reveal.is_some();
    updater.busy = Some(if show {
        "正在校验更新包…"
    } else {
        "正在下载并校验更新包…"
    });
    updater.error = None;
    cx.spawn(async move |cx| {
        let job = package.clone();
        let result = worker(async move {
            if let Some(path) = reveal {
                return job
                    .valid(&path)
                    .then_some(path)
                    .ok_or("更新包已被移动或更改，请重新下载");
            }
            job.download(&cache_dir()?).await
        })
        .await;
        cx.update(|cx| {
            let u = cx.global_mut::<Updater>();
            u.busy = None;
            match result {
                Ok(path) if show => cx.reveal_path(&path),
                Ok(path) => u.status = Status::Ready(package, path),
                Err(e) => {
                    u.status = Status::Available(package);
                    u.error = Some(e);
                }
            }
        });
    })
    .detach();
}

pub(crate) fn change_mode(cx: &mut App, mode: Mode) {
    let u = cx.global_mut::<Updater>();
    if u.mode == mode {
        return;
    }
    u.mode = mode;
    u.prepared = None;
    if mode != Mode::Off {
        check(cx);
    }
}

// Called from the clipboard command loop after the latest copy is recorded.
// Preparation and handoff run on separate ticks so that opening a panel or
// copying something during extraction postpones the restart.
pub fn install_if_idle(cx: &mut App, store: &Store) -> bool {
    let Some(u) = cx.try_global::<Updater>() else {
        return false;
    };
    let Status::Ready(..) = &u.status else {
        return false;
    };
    if !u.can_install
        || u.mode != Mode::Install
        || u.busy.is_some()
        || u.error.is_some()
        || !cx.windows().is_empty()
    {
        return false;
    }
    let Ok(db) = store.try_lock() else {
        return false;
    };
    if db.uploads_pending().unwrap_or(true) {
        return false;
    }
    let u = cx.global_mut::<Updater>();
    if let Some(prepared) = u.prepared.take() {
        match prepared.launch() {
            Ok(()) => return true,
            Err(e) => u.error = Some(e),
        }
    } else {
        let Status::Ready(pkg, path) = &u.status else {
            return false;
        };
        let (pkg, path) = (pkg.clone(), path.clone());
        cx.global_mut::<Updater>().busy = Some("正在准备安装…");
        cx.spawn(async move |cx| {
            let result = worker(async move { install::prepare(&pkg, &path) }).await;
            cx.update(|cx| {
                let u = cx.global_mut::<Updater>();
                u.busy = None;
                if u.mode == Mode::Install {
                    match result {
                        Ok(prepared) => u.prepared = Some(prepared),
                        Err(e) => u.error = Some(e),
                    }
                }
            });
        })
        .detach();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::History;

    fn release() -> Release {
        Release {
            tag_name: "v0.7.11".into(),
            draft: false,
            prerelease: false,
            assets: [
                "ClipNeo-Server-0.7.11-Windows-x64.zip",
                "ClipNeo-0.7.11-macOS-arm64.zip",
                "ClipNeo-0.7.11-Windows-x64.zip",
            ]
            .into_iter()
            .map(|name| Asset {
                name: name.into(),
                state: "uploaded".into(),
                size: 3,
                digest: Some(format!("sha256:{:x}", Sha256::digest(b"abc"))),
            })
            .collect(),
        }
    }

    #[test]
    fn stable_newer_client_for_this_platform_only() {
        let old = Version::new(0, 7, 9);
        for platform in ["macOS-arm64", "Windows-x64"] {
            let pkg = release().newer(&old, platform).unwrap().unwrap();
            assert_eq!(pkg.name, format!("ClipNeo-0.7.11-{platform}.zip"));
            for version in [Version::new(0, 7, 11), Version::new(0, 8, 0)] {
                assert!(release().newer(&version, platform).unwrap().is_none());
            }
        }
        let mut missing = release();
        missing.assets.pop();
        assert!(missing.newer(&old, "Windows-x64").is_err());
        let mut bad = release();
        bad.assets[2].digest = None;
        assert!(bad.newer(&old, "Windows-x64").is_err());
        for tag in ["v0.8.0-rc.1", "v../../0.8.0", "v1.2.3+build"] {
            let mut candidate = release();
            candidate.tag_name = tag.into();
            assert!(candidate.newer(&old, "Windows-x64").is_err());
        }
        let mut pre = release();
        pre.prerelease = true;
        assert!(pre.newer(&old, "Windows-x64").is_err());
    }

    #[tokio::test]
    async fn cache_must_match_size_and_digest() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = release()
            .newer(&Version::new(0, 7, 9), "macOS-arm64")
            .unwrap()
            .unwrap();
        let path = dir.path().join(&pkg.name);
        for invalid in ["ab", "abd", "abcd"] {
            fs::write(&path, invalid).unwrap();
            assert!(!pkg.valid(&path));
        }
        fs::write(&path, b"abc").unwrap();
        assert!(pkg.valid(&path));
        assert_eq!(pkg.download(dir.path()).await.unwrap(), path);
    }

    #[test]
    fn preferences_survive_restart_and_account_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.sqlite3");
        let db = History::open(&path).unwrap();
        assert_eq!(db.update_mode().unwrap(), Mode::Download.key());
        db.set_update_mode(Mode::Off.key()).unwrap();
        drop(db);
        let mut db = History::open(&path).unwrap();
        db.bind("different").unwrap();
        assert_eq!(db.update_mode().unwrap(), Mode::Off.key());
    }

    #[tokio::test]
    #[ignore = "downloads the latest public GitHub client to a temporary directory"]
    async fn github_download() {
        let dir = tempfile::tempdir().unwrap();
        let pkg = latest(&Version::new(0, 7, 0)).await.unwrap().unwrap();
        let path = pkg.download(dir.path()).await.unwrap();
        assert!(pkg.valid(&path));
        let previous = dir.path().join(if cfg!(windows) {
            "ClipNeo.exe"
        } else {
            "ClipNeo.app"
        });
        let executable = if cfg!(windows) {
            previous.clone()
        } else {
            previous.join("Contents/MacOS/ClipNeo")
        };
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(&executable, b"old").unwrap();
        let _prepared = install::stage(&pkg, &path, &previous).unwrap();
        assert_eq!(fs::read(&executable).unwrap(), b"old");
        println!("Verified {} ({} bytes)", pkg.name, pkg.size);
    }
}
