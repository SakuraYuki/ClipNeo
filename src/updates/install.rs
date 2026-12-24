// Prepare everything beside the installed client before asking it to exit.
// The helper runs from that private directory, so Windows can replace the EXE.
use super::{DISK_ERROR, INVALID, Package, Result, Version, digest};
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const PREFIX: &str = ".clipneo-update-";
const HELPER: &str = if cfg!(windows) {
    "update.exe"
} else {
    "update"
};
const TARGET: &str = if cfg!(windows) {
    "ClipNeo.exe"
} else {
    "ClipNeo.app"
};
const STAGE: &str = "CLIPNEO_UPDATE_STAGE";
const RESTART_ERROR: &str = "无法启动更新程序，当前版本仍可使用";
const NOT_WRITABLE: &str = "无法写入安装目录，请手动更新";
const INVALID_APP: &str = "更新包中的客户端或版本不正确，已取消安装";

fn executable(target: &Path) -> PathBuf {
    if cfg!(windows) {
        target.into()
    } else {
        target.join("Contents/MacOS/ClipNeo")
    }
}

fn installed() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let path = exe.ancestors().nth(if cfg!(windows) { 0 } else { 3 })?;
    (path.file_name()? == TARGET && exe == executable(path)).then(|| path.to_owned())
}

#[cfg(target_os = "macos")]
fn public_bundle(path: &Path) -> bool {
    let Ok(output) = Command::new("/usr/bin/codesign")
        .arg("-dv")
        .arg(path)
        .output()
    else {
        return false;
    };
    let info = String::from_utf8_lossy(&output.stderr);
    output.status.success()
        && info.lines().any(|line| line == "Signature=adhoc")
        && info
            .lines()
            .any(|line| line == "Identifier=local.clipneo.desktop")
}

pub(super) fn supported() -> bool {
    let Some(target) = installed() else {
        return false;
    };
    #[cfg(target_os = "macos")]
    {
        public_bundle(&target)
    }
    #[cfg(windows)]
    {
        option_env!("CLIPNEO_PUBLIC_BUILD") == Some("1") && target.is_file()
    }
}

#[cfg(target_os = "macos")]
fn verify_bundle(path: &Path, version: &Version) -> bool {
    if !public_bundle(path) {
        return false;
    }
    let plist = path.join("Contents/Info.plist");
    let Ok(info) = Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print :CFBundleShortVersionString"])
        .arg(plist)
        .output()
    else {
        return false;
    };
    info.status.success()
        && String::from_utf8_lossy(&info.stdout).trim() == version.to_string()
        && Command::new("/usr/bin/codesign")
            .args(["--verify", "--strict", "--deep"])
            .arg(path)
            .output()
            .is_ok_and(|o| o.status.success())
}

// Only write the expected client files. Never interpret an archive path as a
// destination, a symlink, or an instruction to replace adjacent user files.
fn extract(file: File, dir: &Path) -> Result<()> {
    let mut zip = zip::ZipArchive::new(file).map_err(|_| INVALID_APP)?;
    #[cfg(windows)]
    let files = ["ClipNeo.exe"];
    #[cfg(target_os = "macos")]
    let files = [
        "ClipNeo.app/Contents/Info.plist",
        "ClipNeo.app/Contents/MacOS/ClipNeo",
        "ClipNeo.app/Contents/Resources/ClipNeo.icns",
        "ClipNeo.app/Contents/Resources/file-icons-LICENSE.txt",
        "ClipNeo.app/Contents/Resources/gpui-platform-apple-LICENSE.txt",
        "ClipNeo.app/Contents/_CodeSignature/CodeResources",
    ];
    for name in files {
        let mut entry = zip.by_name(name).map_err(|_| INVALID_APP)?;
        let dest = dir.join(name);
        fs::create_dir_all(dest.parent().unwrap()).map_err(|_| NOT_WRITABLE)?;
        let mut out = File::create_new(&dest).map_err(|_| NOT_WRITABLE)?;
        let size = entry.size();
        if size == 0 || size > 256 * 1024 * 1024 || !entry.is_file() || entry.is_symlink() {
            return Err(INVALID_APP);
        }
        if io::copy(&mut (&mut entry).take(size + 1), &mut out).map_err(|_| DISK_ERROR)? != size {
            return Err(INVALID_APP);
        }
        out.sync_all().map_err(|_| DISK_ERROR)?;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            executable(&dir.join(TARGET)),
            fs::Permissions::from_mode(0o755),
        )
        .map_err(|_| NOT_WRITABLE)?;
    }
    Ok(())
}

pub(super) struct Prepared {
    dir: TempDir,
    version: Version,
    exe_hash: String,
}

pub(super) fn prepare(pkg: &Package, path: &Path) -> Result<Prepared> {
    let target = installed().filter(|_| supported()).ok_or(INVALID_APP)?;
    stage(pkg, path, &target)
}

pub(super) fn stage(pkg: &Package, path: &Path, target: &Path) -> Result<Prepared> {
    let mut builder = tempfile::Builder::new();
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let dir = builder
        .prefix(PREFIX)
        .suffix(".noindex")
        .tempdir_in(target.parent().unwrap())
        .map_err(|_| NOT_WRITABLE)?;
    // Verify a private snapshot. A cache file replaced mid-check cannot change
    // what we later extract.
    let mut snapshot = tempfile::tempfile_in(dir.path()).map_err(|_| NOT_WRITABLE)?;
    let source = File::open(path).map_err(|_| INVALID)?;
    let mut data = source.take(pkg.size + 1);
    if io::copy(&mut data, &mut snapshot).map_err(|_| DISK_ERROR)? != pkg.size {
        return Err(INVALID);
    }
    snapshot.rewind().map_err(|_| DISK_ERROR)?;
    if digest(snapshot.try_clone().map_err(|_| DISK_ERROR)?).map_err(|_| DISK_ERROR)? != pkg.sha256
    {
        return Err(INVALID);
    }
    snapshot.rewind().map_err(|_| DISK_ERROR)?;
    extract(snapshot, dir.path())?;
    #[cfg(target_os = "macos")]
    if !verify_bundle(&dir.path().join(TARGET), &pkg.version) {
        return Err(INVALID_APP);
    }
    let exe_hash = File::open(executable(&dir.path().join(TARGET)))
        .and_then(digest)
        .map_err(|_| INVALID_APP)?;
    fs::copy(executable(target), dir.path().join(HELPER)).map_err(|_| NOT_WRITABLE)?;
    Ok(Prepared {
        dir,
        version: pkg.version.clone(),
        exe_hash,
    })
}

impl Prepared {
    pub(super) fn launch(self) -> Result<()> {
        Command::new(self.dir.path().join(HELPER))
            .arg("--apply-update")
            .arg(std::process::id().to_string())
            .arg(self.version.to_string())
            .arg(&self.exe_hash)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| RESTART_ERROR)?;
        let _ = self.dir.keep();
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn wait_for_exit(pid: u32) -> bool {
    let start = Instant::now();
    // getppid has no preconditions. Once orphaned, the helper is reparented.
    while unsafe { libc::getppid() } as u32 == pid {
        if start.elapsed() >= Duration::from_secs(30) {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    }
    true
}

#[cfg(windows)]
fn wait_for_exit(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };
    // Hold only a synchronization handle to the launching process.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return io::Error::last_os_error().raw_os_error()
                == Some(ERROR_INVALID_PARAMETER as i32);
        }
        let result = WaitForSingleObject(handle, 30000);
        CloseHandle(handle);
        result == WAIT_OBJECT_0
    }
}

#[cfg(target_os = "macos")]
fn swap(target: &Path, dir: &Path, _rollback: bool) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let installed = CString::new(target.as_os_str().as_bytes())?;
    let staged = CString::new(dir.join(TARGET).as_os_str().as_bytes())?;
    // Both paths are NUL-terminated and live on the same volume. The exchange
    // keeps a complete bundle at the original path even during replacement.
    if unsafe { libc::renamex_np(installed.as_ptr(), staged.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(windows)]
fn swap(target: &Path, dir: &Path, rollback: bool) -> io::Result<()> {
    let backup = dir.join("previous.exe");
    if rollback {
        return fs::rename(backup, target);
    }
    fs::copy(target, backup)?;
    fs::rename(dir.join(TARGET), target)
}

fn stage_name(name: &str) -> bool {
    name.strip_prefix(PREFIX)
        .and_then(|v| v.strip_suffix(".noindex"))
        .is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn launch(target: &Path, dir: &Path, rollback: bool) -> io::Result<Child> {
    let mut cmd = Command::new(executable(target));
    cmd.arg("--background").env(STAGE, dir.file_name().unwrap());
    if rollback {
        cmd.arg("--update-rolled-back");
    }
    cmd.spawn()
}

fn replace(target: &Path, dir: &Path, version: &Version) -> io::Result<()> {
    if swap(target, dir, false).is_err() {
        launch(target, dir, true)?;
        return Ok(());
    }
    if let Ok(mut child) = launch(target, dir, false) {
        let start = Instant::now();
        let expected = version.to_string();
        while start.elapsed() < Duration::from_secs(30) {
            if child.try_wait()?.is_some() {
                break;
            }
            if let Ok(value) = fs::read_to_string(dir.join("ready"))
                && !value.is_empty()
            {
                if value != expected {
                    break;
                }
                thread::sleep(Duration::from_secs(1));
                if child.try_wait()?.is_none() {
                    return Ok(());
                }
                break;
            }
            thread::sleep(Duration::from_millis(150));
        }
        if child.try_wait()?.is_none() {
            child.kill()?;
            child.wait()?;
        }
    }
    swap(target, dir, true)?;
    launch(target, dir, true)?;
    Ok(())
}

pub fn run_helper() -> bool {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() != Some("--apply-update".as_ref()) {
        return false;
    }
    let Some((pid, version)) = args
        .next()
        .and_then(|a| a.to_str()?.parse::<u32>().ok())
        .zip(
            args.next()
                .and_then(|a| a.to_str()?.parse::<Version>().ok()),
        )
    else {
        return true;
    };
    let Some(expected_hash) = args.next().and_then(|a| a.into_string().ok()) else {
        return true;
    };
    let Ok(exe) = env::current_exe() else {
        return true;
    };
    let dir = exe.parent().unwrap();
    if exe.file_name() != Some(HELPER.as_ref())
        || !dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(stage_name)
    {
        return true;
    }
    let target = dir.parent().unwrap().join(TARGET);
    if !wait_for_exit(pid) {
        return true;
    }
    let staged = dir.join(TARGET);
    let verified = File::open(executable(&staged))
        .and_then(digest)
        .is_ok_and(|hash| hash == expected_hash);
    #[cfg(target_os = "macos")]
    let verified = verified && public_bundle(&target) && verify_bundle(&staged, &version);
    if !verified {
        let _ = launch(&target, dir, true);
    }
    if !verified || replace(&target, dir, &version).is_ok() {
        #[cfg(target_os = "macos")]
        let _ = fs::remove_dir_all(dir);
        #[cfg(windows)]
        {
            let _ = fs::remove_file(dir.join("previous.exe"));
            let _ = fs::remove_file(dir.join(TARGET));
            let _ = fs::remove_file(dir.join("ready"));
        }
    }
    true
}

// A regular start can fall back to an in-memory database. A newly installed
// client must instead let the helper restore the previous version.
pub fn started(history_opened: bool) -> bool {
    let Ok(name) = env::var(STAGE) else {
        return true;
    };
    let Some(target) = installed().filter(|_| stage_name(&name)) else {
        return true;
    };
    let dir = target.parent().unwrap().join(name);
    if !dir.join(HELPER).is_file() {
        return true;
    }
    if !env::args().any(|a| a == "--update-rolled-back") {
        use std::io::Write;
        if !history_opened
            || File::create_new(dir.join("ready"))
                .and_then(|mut f| f.write_all(env!("CARGO_PKG_VERSION").as_bytes()))
                .is_err()
        {
            return false;
        }
    }
    #[cfg(windows)]
    thread::spawn(move || {
        // The running helper can't remove its own image on Windows.
        for _ in 0..60 {
            thread::sleep(Duration::from_secs(1));
            if fs::remove_file(dir.join(HELPER)).is_ok() {
                let _ = fs::remove_dir(dir);
                break;
            }
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_name_cannot_reference_another_directory() {
        assert!(stage_name(".clipneo-update-a0X1.noindex"));
        for name in [
            ".",
            "../other",
            ".clipneo-update-../other.noindex",
            ".clipneo-update-a\\b.noindex",
        ] {
            assert!(!stage_name(name));
        }
    }

    #[test]
    fn tampered_package_never_replaces_current_app() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join(TARGET);
        let client = executable(&target);
        fs::create_dir_all(client.parent().unwrap()).unwrap();
        fs::write(&client, b"old").unwrap();
        let zip = root.path().join("test.zip");
        fs::write(&zip, b"changed").unwrap();
        let pkg = Package {
            version: Version::new(1, 2, 3),
            name: "test.zip".into(),
            size: 7,
            sha256: "0".repeat(64),
        };
        assert!(matches!(stage(&pkg, &zip, &target), Err(INVALID)));
        assert_eq!(fs::read(&client).unwrap(), b"old");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn exchange_and_rollback_in_isolated_directory() {
        use std::os::unix::fs::PermissionsExt;
        for success in [true, false] {
            let root = tempfile::Builder::new()
                .prefix("升级 test ")
                .tempdir()
                .unwrap();
            let dir = root.path().join(".clipneo-update-test.noindex");
            let target = root.path().join(TARGET);
            let original = executable(&target);
            let next = executable(&dir.join(TARGET));
            for path in [&original, &next] {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
            }
            let old = r#"#!/bin/sh
test "$2" = "--update-rolled-back" && touch "$(dirname "$0")/restored"
"#;
            let new = if success {
                r#"#!/bin/sh
cd "$(dirname "$0")/../../.." || exit 1
printf 1.2.3 > "$CLIPNEO_UPDATE_STAGE/ready"
sleep 2
"#
            } else {
                "#!/bin/sh\nexit 1\n"
            };
            for (path, body) in [(&original, old), (&next, new)] {
                fs::write(path, body).unwrap();
                fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            replace(&target, &dir, &Version::new(1, 2, 3)).unwrap();
            assert_eq!(
                fs::read_to_string(&original).unwrap(),
                if success { new } else { old }
            );
            if !success {
                let restored = original.with_file_name("restored");
                for _ in 0..50 {
                    if restored.exists() {
                        break;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                assert!(restored.exists());
            }
        }
    }
}
