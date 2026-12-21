use super::Account;
use anyhow::{Context, Result, ensure};
use std::{
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

#[cfg_attr(target_os = "macos", path = "local/macos.rs")]
#[cfg_attr(target_os = "windows", path = "local/windows.rs")]
mod platform;

pub(super) fn path() -> Result<PathBuf> {
    let dir = dirs::data_local_dir()
        .context("找不到配置目录")?
        .join("ClipNeo");
    platform::prepare(&dir)?;
    Ok(dir.join("clipneo-account.json"))
}

// A JSON null records an explicit switch back to SyncClipboard. Only a missing
// file may trigger migration, never a malformed file or a permissions failure.
pub(super) async fn load(
    path: &Path,
    legacy: impl Future<Output = Result<Option<Account>>>,
) -> Result<Option<Account>> {
    let file = match platform::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let account = legacy.await?;
            if let Some(value) = &account {
                write(path, Some(value), false)?;
            }
            return Ok(account);
        }
        Err(e) => return Err(e.into()),
    };
    platform::check(&file)?;
    let account: Option<Account> = serde_json::from_reader(file)?;
    if let Some(a) = &account {
        ensure!(
            !a.username.is_empty() && !a.password.is_empty(),
            "账号不完整"
        );
    }
    Ok(account)
}

pub(super) fn write(path: &Path, account: Option<&Account>, replace: bool) -> Result<()> {
    let mut tmp = platform::temporary(path.parent().context("找不到配置目录")?)?;
    serde_json::to_writer_pretty(&mut tmp, &account)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    if replace {
        tmp.persist(path)?;
    } else {
        tmp.persist_noclobber(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[cfg(target_os = "macos")]
    use std::{
        fs::Permissions,
        os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    };

    async fn no_system_credentials() -> Result<Option<Account>> {
        panic!("existing local configuration must bypass system credentials")
    }

    #[tokio::test]
    async fn migrates_once_and_keeps_replacements_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        let first = Account::manual("https://example.org", "first", " 带空格\" ").unwrap();
        load(&path, async { Ok(Some(first)) }).await.unwrap();
        let saved = load(&path, no_system_credentials()).await.unwrap().unwrap();
        assert_eq!(saved.password, " 带空格\" ");
        assert_eq!(saved.username, "first");
        #[cfg(target_os = "macos")]
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        let second = Account::manual("https://example.org", "second", "updated").unwrap();
        assert!(write(&path, Some(&second), false).is_err());
        assert_eq!(
            load(&path, no_system_credentials())
                .await
                .unwrap()
                .unwrap()
                .username,
            "first"
        );
        write(&path, Some(&second), true).unwrap();
        assert_eq!(
            load(&path, no_system_credentials())
                .await
                .unwrap()
                .unwrap()
                .password,
            "updated"
        );
        #[cfg(target_os = "macos")]
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        write(&path, None, true).unwrap();
        assert!(
            load(&path, no_system_credentials())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(target_os = "windows")]
    #[tokio::test]
    async fn refuses_inherited_windows_permissions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        // A regular file inherits its ACL, unlike a ClipNeo-created private file.
        fs::write(&path, b"null").unwrap();
        assert!(load(&path, no_system_credentials()).await.is_err());
        assert_eq!(fs::read(path).unwrap(), b"null");
    }

    #[tokio::test]
    async fn no_fallback_or_overwrite_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("account.json");
        assert!(
            load(&path, async { anyhow::bail!("denied") })
                .await
                .is_err()
        );
        assert!(!path.exists());
        assert!(load(&path, async { Ok(None) }).await.unwrap().is_none());
        assert!(!path.exists());
        write(&path, None, false).unwrap();
        #[cfg(target_os = "macos")]
        {
            fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
            assert!(load(&path, no_system_credentials()).await.is_err());
            fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
            let link = dir.path().join("link");
            symlink(&path, &link).unwrap();
            assert!(load(&link, no_system_credentials()).await.is_err());
        }
        let alias = dir.path().join("alias");
        fs::hard_link(&path, &alias).unwrap();
        assert!(load(&path, no_system_credentials()).await.is_err());
        fs::remove_file(alias).unwrap();
        fs::write(&path, b"broken").unwrap();
        assert!(load(&path, no_system_credentials()).await.is_err());
        assert_eq!(fs::read(path).unwrap(), b"broken");
    }
}
