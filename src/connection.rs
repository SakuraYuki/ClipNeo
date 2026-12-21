use crate::sync::{
    api::{Account, Api},
    hub::Hub,
};
use std::time::Duration;

mod local;

const CREDENTIAL: &str = "ClipNeo.SyncClipboard.v1";

#[derive(Copy, Clone, PartialEq)]
pub enum Source {
    Original,
    Custom,
    Locked,
    Local,
}
impl gpui::Global for Source {}

impl Source {
    pub fn load(saved: anyhow::Result<Option<Account>>) -> (Self, anyhow::Result<Account>) {
        match saved {
            Ok(None) => (Self::Original, Account::load()),
            Ok(Some(account)) => (Self::Custom, Ok(account)),
            Err(err) => (Self::Locked, Err(err)),
        }
    }
}

async fn system_account(cx: &mut gpui::AsyncApp) -> anyhow::Result<Option<Account>> {
    cx.update(|cx| cx.read_credentials(CREDENTIAL))
        .await?
        .map(|(_, bytes)| serde_json::from_slice(&bytes))
        .transpose()
        .map_err(Into::into)
}

pub async fn saved(cx: &mut gpui::AsyncApp) -> anyhow::Result<Option<Account>> {
    let path = local::path()?;
    local::load(&path, system_account(cx)).await
}

pub(crate) async fn save(
    cx: &mut gpui::AsyncApp,
    account: Option<Account>,
) -> Result<(), &'static str> {
    cx.background_executor().spawn(async move {
        local::path().and_then(|path| local::write(&path, account.as_ref(), true))
    }).await.map_err(|_| "无法保存本地账号，请检查 ClipNeo 配置目录权限")
}

pub fn check(api: Api) -> Result<(), &'static str> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "无法启动网络检查")?;
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(15), async {
            api.time().await.map_err(|e| {
                match e
                    .downcast_ref::<reqwest::Error>()
                    .and_then(reqwest::Error::status)
                {
                    Some(reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN) => {
                        "认证失败，请检查用户名和密码"
                    }
                    _ => "无法连接，请检查服务器地址、证书和网络",
                }
            })?;
            api.page(1, None)
                .await
                .map_err(|_| "无法读取历史，请检查账号权限和服务器版本")?;
            Hub::connect(&api)
                .await
                .map_err(|_| "实时连接失败，请检查 WebSocket 配置")?;
            Ok(())
        })
        .await
        .map_err(|_| "测试超时，请检查服务器和网络")?
    })
}

/// One-shot migration before uninstalling SyncClipboard. Never replace a saved account.
#[cfg(target_os = "macos")]
pub async fn import_account(cx: &mut gpui::AsyncApp) -> Result<(), &'static str> {
    if saved(cx).await.map_err(|_| "独立账号读取失败")?.is_some() {
        return Err("已有独立账号，未覆盖");
    }
    let account = Account::load().map_err(|_| "无法读取原版账号")?;
    let api = Api::new(account.clone()).map_err(|_| "服务器配置无效")?;
    cx.background_executor()
        .spawn(async move { check(api) })
        .await?;
    let path = local::path().map_err(|_| "无法访问本地配置目录")?;
    local::write(&path, Some(&account), false).map_err(|_| "配置文件已存在或无法写入，未覆盖")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn saved_account_is_independent_of_original() {
        let user = Account::manual(" https://example.com/sync/ ", " alice ", " pw ").unwrap();
        let bytes = serde_json::to_vec(&user).unwrap();
        assert_eq!(
            serde_json::from_slice::<Account>(&bytes).unwrap().password,
            " pw "
        );
        let (source, account) = Source::load(Ok(Some(serde_json::from_slice(&bytes).unwrap())));
        assert!(source == Source::Custom);
        assert_eq!(
            Api::new(account.unwrap()).unwrap().scope,
            "https://example.com/sync/|alice"
        );
        let (source, account) = Source::load(Err(anyhow::anyhow!("locked")));
        assert!(source == Source::Locked && account.is_err());
    }

    #[test]
    fn rejects_incomplete_or_unsafe_account() {
        for address in [
            "",
            "http://example.com",
            "https://a:b@example.com",
            "https://example.com?x",
            "https://example.com/#x",
        ] {
            assert!(
                Account::manual(address, "alice", "pw")
                    .and_then(Api::new)
                    .is_err()
            );
        }
        assert!(Account::manual("https://example.com", "alice", "").is_err());
        assert!(Account::manual("https://example.com", "a:b", "pw").is_err());
    }
}
