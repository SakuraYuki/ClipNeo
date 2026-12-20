use crate::organizer::{Mark, Organizer, Selection};
use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use reqwest::{
    Client, Url,
    header::{AUTHORIZATION, HeaderValue},
    multipart,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const TRANSFER_HASH: &str = "X-SyncClipboard-Transfer-Data-Hash";
pub const MAX_TEXT: usize = 8 * 1024 * 1024;
pub const MAX_FILE: usize = 20 * 1024 * 1024;
const INLINE: usize = 10240;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Text,
    Image,
    File,
    Group,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    #[serde(rename = "type")]
    pub kind: Kind,
    pub hash: String,
    pub text: String,
    pub size: Option<u64>,
    pub has_data: bool,
    pub data_name: Option<String>,
    pub transfer_data_hash: Option<String>,
    pub synced_at: Option<DateTime<Utc>>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    #[serde(flatten)]
    pub profile: Profile,
    pub last_accessed: DateTime<Utc>,
    pub last_modified: DateTime<Utc>,
    pub is_deleted: bool,
    pub starred: bool,
    pub pinned: bool,
}

pub fn digest(data: &[u8]) -> String {
    format!("{:X}", Sha256::digest(data))
}

impl Profile {
    pub fn id(&self) -> String {
        format!("{:?}-{}", self.kind, self.hash.to_ascii_uppercase())
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.hash.len() == 64 && self.hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "无效的记录标识"
        );
        if !self.has_data {
            ensure!(
                self.kind == Kind::Text
                    && digest(self.text.as_bytes()).eq_ignore_ascii_case(&self.hash),
                "文本校验失败"
            );
        }
        Ok(())
    }

    pub fn text(text: &str) -> Self {
        let size = text.encode_utf16().count();
        let hash = digest(text.as_bytes());
        let has_data = size > INLINE;
        let preview = if has_data {
            let mut n = 0;
            text.chars()
                .take_while(|c| {
                    n += c.len_utf16();
                    n <= INLINE
                })
                .collect()
        } else {
            text.to_owned()
        };
        Self {
            kind: Kind::Text,
            hash: hash.clone(),
            text: preview,
            size: Some(size as u64),
            has_data,
            data_name: has_data.then(|| format!("Text_{hash}.txt")),
            transfer_data_hash: has_data.then_some(hash),
            synced_at: None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    #[serde(rename = "RemoteURL")]
    address: String,
    #[serde(rename = "UserName")]
    pub(crate) username: String,
    #[serde(rename = "Password")]
    pub(crate) password: String,
}

impl Account {
    pub(crate) fn manual(address: &str, user: &str, password: &str) -> Result<Self> {
        let address = address.trim();
        let user = user.trim();
        ensure!(
            !address.is_empty()
                && !user.is_empty()
                && !user.contains([':', '\0'])
                && !password.is_empty(),
            "请填写地址、有效用户名和密码"
        );
        Ok(Self {
            address: address.into(),
            username: user.into(),
            password: password.into(),
        })
    }
    pub fn load() -> Result<Self> {
        if let Some(path) =
            std::env::var_os("CLIPNEO_CONFIG").or_else(|| std::env::var_os("CLIPNEON_CONFIG"))
        {
            return Self::from_path(Path::new(&path));
        }
        let path = dirs::data_dir()
            .context("找不到配置目录")?
            .join("SyncClipboard/SyncClipboard.json");
        Self::from_path(&path)
    }

    pub fn from_path(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        let mut data: Value =
            serde_json::from_slice(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes))?;
        ensure!(
            data["Account"]["AccountType"] == "SyncClipboard",
            "当前账号不使用官方服务器"
        );
        for flag in [
            "SyncSwitchOn",
            "PullSwitchOn",
            "PushSwitchOn",
            "EnableUploadText",
            "EnableUploadImage",
            "EnableUploadSingleFile",
            "EnableUploadMultiFile",
        ] {
            ensure!(
                data["SyncService"][flag] != false,
                "原配置未开启全部同步权限"
            );
        }
        ensure!(
            data["History"]["EnableSyncHistory"] != false,
            "原配置未启用历史同步"
        );
        let id = data["Account"]["AccountId"]
            .as_str()
            .context("缺少账号")?
            .to_owned();
        let account: Self =
            serde_json::from_value(data["SavedAccounts"]["SyncClipboard"][&id].take())?;
        ensure!(
            !account.username.is_empty() && !account.password.is_empty(),
            "账号信息不完整"
        );
        Ok(account)
    }
}

#[derive(Clone)]
pub struct Api {
    pub base: Url,
    pub auth: HeaderValue,
    http: Client,
    pub scope: String,
    pub(crate) username: String,
}

impl Api {
    pub fn new(a: Account) -> Result<Self> {
        let base = Url::parse(&format!("{}/", a.address.trim_end_matches('/')))?;
        ensure!(
            base.scheme() == "https"
                || (base.scheme() == "http" && base.host_str() == Some("127.0.0.1")),
            "服务器必须使用 HTTPS"
        );
        ensure!(
            base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none(),
            "服务器地址无效"
        );
        let mut auth = HeaderValue::from_str(&format!(
            "Basic {}",
            STANDARD.encode(format!("{}:{}", a.username, a.password))
        ))?;
        auth.set_sensitive(true);
        let http = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(100))
            .build()?;
        Ok(Self {
            scope: format!("{base}|{}", a.username),
            username: a.username,
            base,
            auth,
            http,
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, self.base.join(path).expect("固定接口路径"))
            .header(AUTHORIZATION, self.auth.clone())
    }

    pub async fn formats(&self) -> Result<Option<Vec<String>>> {
        let response = self
            .request(reqwest::Method::GET, "api/clipneo/formats")
            .send()
            .await?;
        if response.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(response.error_for_status()?.json().await?))
    }

    pub async fn set_format(&self, p: &Profile, bytes: Option<Vec<u8>>) -> Result<()> {
        p.validate()?;
        let bytes = bytes.unwrap_or_default();
        let response = self
            .request(
                reqwest::Method::PUT,
                &format!("api/clipneo/formats/{}", p.hash),
            )
            .header(reqwest::header::CONTENT_LENGTH, bytes.len())
            .body(bytes)
            .send()
            .await?
            .error_for_status()?;
        ensure!(
            response.status() == reqwest::StatusCode::NO_CONTENT,
            "未保存富文本格式"
        );
        Ok(())
    }

    pub async fn format(&self, p: &Profile) -> Result<Option<super::content::RichText>> {
        p.validate()?;
        let mut response = self
            .request(
                reqwest::Method::GET,
                &format!("api/clipneo/formats/{}", p.hash),
            )
            .send()
            .await?
            .error_for_status()?;
        if response.status() == reqwest::StatusCode::NO_CONTENT {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= MAX_TEXT + 4,
                "格式数据超出限制"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(Some(super::content::RichText::decode(bytes)?))
    }

    pub async fn organizer(&self) -> Result<Option<Organizer>> {
        let res = self
            .request(reqwest::Method::GET, "api/clipneo")
            .send()
            .await?;
        if res.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(res.error_for_status()?.json().await?))
    }

    pub async fn save_organizer(&self, value: &Organizer) -> Result<Organizer> {
        Ok(self
            .request(reqwest::Method::PUT, "api/clipneo")
            .json(value)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    pub async fn set_mark(&self, key: &str, mark: Mark) -> Result<Record> {
        let (kind, hash) = key.split_once('-').context("缺少历史标识")?;
        ensure!(
            matches!(kind, "Text" | "Image" | "Group" | "File")
                && hash.len() == 64
                && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "历史标识无效"
        );
        self.request(
            reqwest::Method::PATCH,
            &format!("api/history/{kind}/{hash}"),
        )
        .json(&match mark {
            Mark::Pin(value) => serde_json::json!({"pinned":value}),
            Mark::Star(value) => serde_json::json!({"starred":value}),
        })
        .send()
        .await?
        .error_for_status()?;
        let record: Record = self
            .request(reqwest::Method::GET, &format!("api/history/{key}"))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(
            record.profile.id() == key
                && !record.is_deleted
                && match mark {
                    Mark::Pin(value) => record.pinned == value,
                    Mark::Star(value) => record.starred == value,
                },
            "服务器上的记录标记已变化"
        );
        Ok(record)
    }

    pub async fn delete_selected(&self, selection: &Selection) -> Result<usize> {
        Ok(self
            .request(reqwest::Method::POST, "api/clipneo/delete")
            .json(selection)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    pub async fn time(&self) -> Result<DateTime<Utc>> {
        Ok(self
            .request(reqwest::Method::GET, "api/time")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    pub async fn current(&self) -> Result<Profile> {
        let p: Profile = self
            .request(reqwest::Method::GET, "SyncClipboard.json")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        p.validate()?;
        Ok(p)
    }

    pub async fn page(&self, page: u32, after: Option<DateTime<Utc>>) -> Result<Vec<Record>> {
        let mut form = vec![
            ("page", page.to_string()),
            ("sortByLastAccessed", "false".into()),
        ];
        if let Some(t) = after {
            form.push(("modifiedAfter", t.to_rfc3339()));
        }
        Ok(self
            .request(reqwest::Method::POST, "api/history/query")
            .form(&form)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    pub async fn thumbnail(&self, p: &Profile) -> Result<Vec<u8>> {
        p.validate()?;
        ensure!(p.kind == Kind::Image, "仅支持图片");
        let mut response = self
            .request(
                reqwest::Method::GET,
                &format!("api/clipneo/thumbnail/{}", p.hash),
            )
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while let Some(part) = response.chunk().await? {
            ensure!(bytes.len() + part.len() <= 192 * 1024, "缩略图过大");
            bytes.extend_from_slice(&part);
        }
        Ok(bytes)
    }

    pub async fn image_dimensions(&self, p: &Profile) -> Result<(u32, u32)> {
        p.validate()?;
        ensure!(p.kind == Kind::Image, "仅支持图片");
        // The thumbnail endpoint omits the original dimensions. Limit the read even
        // when the server ignores Range and responds with a full stream.
        let mut response = self
            .request(
                reqwest::Method::GET,
                &format!("api/history/{}/data", p.id()),
            )
            .header(reqwest::header::RANGE, "bytes=0-8191")
            .timeout(Duration::from_secs(4))
            .send()
            .await?
            .error_for_status()?;
        let mut bytes = Vec::new();
        while bytes.len() < 8192
            && let Some(part) = response.chunk().await?
        {
            bytes.extend_from_slice(&part[..part.len().min(8192 - bytes.len())]);
        }
        Ok(image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()?
            .into_dimensions()?)
    }

    pub async fn download(&self, p: &Profile) -> Result<Vec<u8>> {
        p.validate()?;
        let max = if p.kind == Kind::Text {
            MAX_TEXT
        } else {
            MAX_FILE + 1024 * 1024
        };
        let mut response = self
            .request(
                reqwest::Method::GET,
                &format!("api/history/{}/data", p.id()),
            )
            .send()
            .await?
            .error_for_status()?;
        let expected = response
            .headers()
            .get(TRANSFER_HASH)
            .context("缺少传输校验值")?
            .to_str()?
            .to_owned();
        let mut bytes = Vec::new();
        while let Some(part) = response.chunk().await? {
            ensure!(bytes.len() + part.len() <= max, "文件超出大小限制");
            bytes.extend_from_slice(&part);
        }
        let hash = digest(&bytes);
        ensure!(hash.eq_ignore_ascii_case(&expected), "下载校验失败");
        if p.kind == Kind::Text {
            ensure!(hash.eq_ignore_ascii_case(&p.hash), "长文本校验失败");
        }
        Ok(bytes)
    }

    pub async fn ensure_history(
        &self,
        p: &Profile,
        bytes: Option<Vec<u8>>,
        when: DateTime<Utc>,
        republish: bool,
    ) -> Result<Record> {
        // Existing records may be pinned or starred. Never overwrite their metadata with defaults.
        let response = self
            .request(reqwest::Method::GET, &format!("api/history/{}", p.id()))
            .send()
            .await?;
        if response.status() != reqwest::StatusCode::NOT_FOUND {
            let old: Record = response.error_for_status()?.json().await?;
            if !old.is_deleted
                || !republish
                || old.last_modified > when
                || (p.has_data && bytes.is_none())
            {
                return Ok(old);
            }
        }
        let stamp = when.to_rfc3339();
        let mut form = multipart::Form::new()
            .text("hash", p.hash.clone())
            .text("type", format!("{:?}", p.kind))
            .text("text", p.text.clone())
            .text("size", p.size.unwrap_or_default().to_string())
            .text("createTime", stamp.clone())
            .text("lastModified", stamp.clone())
            .text("lastAccessed", stamp)
            .text("hasData", p.has_data.to_string());
        let mut req = self.request(reqwest::Method::POST, "api/history");
        if p.has_data {
            let data = bytes.context("缺少上传数据")?;
            req = req.header(TRANSFER_HASH, digest(&data));
            form = form.part(
                "data",
                multipart::Part::bytes(data)
                    .file_name("data.bin")
                    .mime_str("application/octet-stream")?,
            );
        }
        let saved: Record = req
            .multipart(form)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(
            !saved.is_deleted && saved.profile.id() == p.id(),
            "服务器未保存记录"
        );
        Ok(saved)
    }

    pub async fn publish(&self, p: &Profile) -> Result<()> {
        let response = self
            .request(reqwest::Method::PUT, "SyncClipboard.json")
            .json(p)
            .send()
            .await?
            .error_for_status()?;
        ensure!(response.status().is_success(), "服务器未更新当前剪贴板");
        Ok(())
    }
}
