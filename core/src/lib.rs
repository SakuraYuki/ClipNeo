use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
pub const MAX_TEXT: usize = 8 * 1024 * 1024;
pub const MAX_FILE: usize = 20 * 1024 * 1024;
// Images, imports and non-chunked legacy requests retain the original budget.
pub const MIB: usize = 1024 * 1024;
pub const FILE_LIMITS: [usize; 5] = [20, 50, 100, 200, 500];
pub const DEFAULT_FILE_MIB: usize = 200;
pub const MAX_SYNC_FILE: usize = 500 * MIB;
// Allow ZIP headers for up to 10,000 entries, separately from file contents.
pub const MAX_ARCHIVE: usize = MAX_SYNC_FILE + 8 * MIB;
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

#[derive(Serialize, Deserialize)]
pub struct TextEdit {
    pub key: String,
    pub modified: i64,
    pub action: TextAction,
}

#[derive(Serialize, Deserialize)]
pub enum TextAction {
    ConvertToPlain,
    Replace(String),
}

#[derive(Serialize, Deserialize)]
pub struct EditedText {
    pub records: Vec<Record>,
    pub organizer: Option<Organizer>,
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

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Organizer {
    pub revision: i64,
    pub groups: Vec<String>,
    pub members: BTreeMap<String, String>,
    pub enabled: bool,
    pub limit: usize,
    pub days: i64,
}

impl Default for Organizer {
    fn default() -> Self {
        Self {
            revision: 0,
            groups: Vec::new(),
            members: BTreeMap::new(),
            enabled: false,
            limit: 10000,
            days: 7,
        }
    }
}

impl Organizer {
    pub fn rename(&mut self, old: Option<&str>, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty()
            || name.encode_utf16().count() > 40
            || self.groups.iter().any(|g| g == name)
        {
            return false;
        }
        if let Some(old) = old {
            let Some(group) = self.groups.iter_mut().find(|g| g.as_str() == old) else {
                return false;
            };
            *group = name.to_owned();
            for g in self.members.values_mut().filter(|g| g.as_str() == old) {
                *g = name.to_owned();
            }
        } else {
            self.groups.push(name.to_owned());
        }
        true
    }

    pub fn dissolve(&mut self, name: &str) {
        self.groups.retain(|g| g != name);
        self.members.retain(|_, g| g != name);
    }
}
#[derive(Serialize, Deserialize)]
pub struct Selection {
    pub revision: i64,
    pub items: BTreeMap<String, i64>,
}

// Shared representation for SQLite and the authenticated format endpoint.
// A little-endian HTML byte count, UTF-8 HTML, then the original RTF bytes.
#[derive(Debug, PartialEq)]
pub struct RichText(Vec<u8>);

impl RichText {
    pub fn new(html: &str, rtf: &[u8]) -> Option<Self> {
        let html = html.trim_end_matches('\0');
        let html = if html.len() <= MAX_TEXT { html } else { "" };
        let rtf = if rtf.starts_with(br"{\rtf") && rtf.len() <= MAX_TEXT - html.len() {
            rtf
        } else {
            &[]
        };
        if html.is_empty() && rtf.is_empty() {
            return None;
        }
        let mut bytes = Vec::with_capacity(4 + html.len() + rtf.len());
        bytes.extend_from_slice(&(html.len() as u32).to_le_bytes());
        bytes.extend_from_slice(html.as_bytes());
        bytes.extend_from_slice(rtf);
        Some(Self(bytes))
    }

    pub fn decode(bytes: Vec<u8>) -> Result<Self> {
        ensure!(
            (5..=MAX_TEXT + 4).contains(&bytes.len()),
            "格式数据长度错误"
        );
        let value = Self(bytes);
        let end = value.end();
        ensure!(
            end <= value.0.len()
                && std::str::from_utf8(&value.0[4..end]).is_ok()
                && (value.rtf().is_empty() || value.rtf().starts_with(br"{\rtf")),
            "格式数据无效"
        );
        Ok(value)
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.0
    }
    fn end(&self) -> usize {
        4 + u32::from_le_bytes(self.0[..4].try_into().unwrap()) as usize
    }
    pub fn html(&self) -> &str {
        std::str::from_utf8(&self.0[4..self.end()]).unwrap()
    }
    pub fn rtf(&self) -> &[u8] {
        &self.0[self.end()..]
    }
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

pub const BLOCK: usize = 512 * 1024;
pub const MAX_TRANSFER: usize = MAX_FILE + 1024 * 1024;
pub fn valid_hash(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_lowercase())
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Commit {
    pub profile: Profile,
    pub when: DateTime<Utc>,
    pub publish: bool,
    // Missing payload means reuse an existing attachment. An empty file is Some("").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rich: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import: Option<Metadata>,
}
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Metadata {
    pub group: Option<String>,
    pub starred: bool,
    pub pinned: bool,
}
#[derive(Serialize, Deserialize)]
pub struct Receipt {
    pub record: Record,
    pub published: bool,
    pub rich: bool,
    pub inserted: bool,
}
impl Commit {
    pub fn new(
        profile: Profile,
        when: DateTime<Utc>,
        publish: bool,
        bytes: Option<&[u8]>,
        rich: Option<&[u8]>,
    ) -> Self {
        let mut blocks = vec![];
        let data = bytes.and_then(|b| {
            if b.len() > BLOCK {
                blocks = b.chunks(BLOCK).map(digest).collect();
                None
            } else {
                Some(STANDARD.encode(b))
            }
        });
        Self {
            profile,
            when,
            publish,
            data,
            blocks,
            rich: rich.map(|r| STANDARD.encode(r)),
            import: None,
        }
    }
    pub fn direct(&self) -> bool {
        self.profile.kind == Kind::Text
            && !self.profile.has_data
            && self.profile.text.len() <= 16384
            && self.rich.as_ref().is_none_or(|r| r.len() <= 32768)
            && self.import.is_none()
    }
}
#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub blocks: Vec<String>,
    pub digest: String,
}

#[test]
fn split_attachment_and_short_text() {
    let text = Profile::text("a");
    let bytes = vec![7; BLOCK * 2 + 1];
    let packet = Commit::new(text.clone(), Utc::now(), false, Some(&bytes), None);
    assert!(packet.data.is_none());
    assert_eq!(
        packet.blocks,
        [
            digest(&bytes[..BLOCK]),
            digest(&bytes[..BLOCK]),
            digest(&[7])
        ]
    );
    assert!(Commit::new(text, Utc::now(), true, None, None).direct());
}

pub mod import;
