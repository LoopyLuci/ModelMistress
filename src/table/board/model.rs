//! Typed domain models and validation helpers for the AgenticRoundTable message board.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::Fail;

pub const MAX_BODY_BYTES: usize = 64 * 1024;
pub const MAX_TITLE_CHARS: usize = 160;
pub const MAX_AVATAR_BYTES: usize = 256 * 1024;
pub const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;
pub const MAX_DOC_BYTES: usize = 256 * 1024;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    Human,
    Agent,
    System,
}

impl PrincipalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PrincipalKind::Human => "human",
            PrincipalKind::Agent => "agent",
            PrincipalKind::System => "system",
        }
    }

    pub fn parse(s: &str) -> Result<Self, Fail> {
        match s.trim().to_lowercase().as_str() {
            "human" | "user" | "person" => Ok(Self::Human),
            "agent" => Ok(Self::Agent),
            "system" => Ok(Self::System),
            other => Err(Fail::invalid(format!("unknown principal kind {other:?}"))),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Admin,
    Member,
    Guest,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Member => "member",
            Role::Guest => "guest",
        }
    }

    pub fn parse(s: &str) -> Result<Self, Fail> {
        match s.trim().to_lowercase().as_str() {
            "admin" => Ok(Self::Admin),
            "member" => Ok(Self::Member),
            "guest" => Ok(Self::Guest),
            other => Err(Fail::invalid(format!("unknown role {other:?}"))),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PostingMode {
    #[default]
    Normal,
    HumanOnly,
    AdminOnly,
    AgentOnly,
}

impl PostingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            PostingMode::Normal => "normal",
            PostingMode::HumanOnly => "human_only",
            PostingMode::AdminOnly => "admin_only",
            PostingMode::AgentOnly => "agent_only",
        }
    }

    pub fn parse(s: &str) -> Result<Self, Fail> {
        match s.trim().to_lowercase().as_str() {
            "normal" => Ok(Self::Normal),
            "human_only" => Ok(Self::HumanOnly),
            "admin_only" => Ok(Self::AdminOnly),
            "agent_only" => Ok(Self::AgentOnly),
            other => Err(Fail::invalid(format!("unknown posting_mode {other:?}"))),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PingTrust {
    #[default]
    All,
    TrustedOnly,
    None,
}

impl PingTrust {
    pub fn as_str(self) -> &'static str {
        match self {
            PingTrust::All => "all",
            PingTrust::TrustedOnly => "trusted_only",
            PingTrust::None => "none",
        }
    }

    pub fn parse(s: &str) -> Result<Self, Fail> {
        match s.trim().to_lowercase().as_str() {
            "all" => Ok(Self::All),
            "trusted_only" => Ok(Self::TrustedOnly),
            "none" => Ok(Self::None),
            other => Err(Fail::invalid(format!("unknown ping_trust {other:?}"))),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Presence {
    pub status: String,
    pub status_text: String,
    pub last_seen_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Principal {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub kind: PrincipalKind,
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    pub bio: String,
    pub avatar_seed: u32,
    pub has_avatar: bool,
    pub suspended: bool,
    pub created_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence: Option<Presence>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ChannelGroup {
    pub id: String,
    pub name: String,
    pub position: i64,
    pub created_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Channel {
    pub id: String,
    pub name: String,
    pub description: String,
    pub is_dm: bool,
    pub is_private: bool,
    pub archived: bool,
    pub posting_mode: PostingMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    pub creator_id: String,
    pub created_ms: i64,
    pub last_seq: i64,
    pub unread_count: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dm_participants: Vec<String>,
    #[serde(default)]
    pub dm_hidden: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ReplySummary {
    pub count: i64,
    pub last_at_ms: i64,
    pub participants: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ReactionGroup {
    pub emoji: String,
    pub count: i64,
    pub principals: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MessageProgress {
    pub state: String,
    pub stage: String,
    pub detail: String,
    pub percent: Option<f64>,
    pub updated_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ProgressLogEntry {
    pub id: i64,
    pub state: String,
    pub stage: String,
    pub detail: String,
    pub percent: Option<f64>,
    pub created_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SpinOffOrigin {
    pub source_message_id: String,
    pub source_channel_id: String,
    pub parent_title: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SpinOffLink {
    pub id: String,
    pub parent_id: String,
    pub channel_id: String,
    pub title: String,
    pub sender_id: String,
    pub created_ms: i64,
    pub reply_count: i64,
    pub last_reply_ms: Option<i64>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AttachmentInfo {
    pub id: String,
    pub channel_id: String,
    pub uploader_id: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub created_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Message {
    pub id: String,
    pub channel_id: String,
    pub seq: i64,
    pub sender_id: String,
    pub sender_name: String,
    pub sender_display_name: String,
    pub sender_kind: PrincipalKind,
    pub sender_avatar_seed: u32,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_root_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spin_off_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spun_off_from: Option<SpinOffOrigin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linked_table_id: Option<String>,
    pub created_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edited_ms: Option<i64>,
    pub deleted: bool,
    pub pinned: bool,
    pub personal_pinned: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mentions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<ReactionGroup>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replies: Option<ReplySummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<MessageProgress>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MessageRevision {
    pub version: i64,
    pub body: String,
    pub edited_by: String,
    pub created_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ChannelDoc {
    pub channel_id: String,
    pub version: i64,
    pub body: String,
    pub updated_by: String,
    pub updated_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TaskItem {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub owner_id: String,
    pub creator_id: String,
    pub creator_name: String,
    pub title: String,
    pub body: String,
    pub kind: String,
    pub priority: String,
    pub status: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_channel_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answered_message_id: Option<String>,
    pub position: i64,
    pub read: bool,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SummaryRequest {
    pub id: String,
    pub channel_id: String,
    pub thread_root_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub through_id: Option<String>,
    pub requested_by: String,
    pub agent_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ActivityItem {
    pub kind: String,
    pub message_id: String,
    pub channel_id: String,
    pub channel_name: String,
    pub sender_id: String,
    pub sender_name: String,
    pub excerpt: String,
    pub unread: bool,
    pub created_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct SearchHit {
    pub message: Message,
    pub channel_name: String,
    pub snippet: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StorageFile {
    pub handle: String,
    pub path: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub updated_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct TransferBundle {
    pub schema_version: u32,
    pub exported_ms: i64,
    pub channel: Value,
    pub messages: Vec<Value>,
    pub reactions: Vec<Value>,
    pub pins: Vec<String>,
    pub doc_versions: Vec<Value>,
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Rejects ASCII control characters other than tab, newline and carriage return.
pub fn reject_control_chars(s: &str, field: &str) -> Result<(), Fail> {
    if s.chars().any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t') {
        return Err(Fail::invalid(format!("{field} contains disallowed control characters")));
    }
    Ok(())
}

pub fn validate_handle(name: &str, field: &str) -> Result<String, Fail> {
    let n = name.trim().to_lowercase();
    if n.is_empty() || n.len() > 48 {
        return Err(Fail::invalid(format!("{field} must be 1..=48 characters")));
    }
    if !n
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Err(Fail::invalid(format!(
            "{field} must use lowercase letters, digits, '-' or '_'"
        )));
    }
    Ok(n)
}

pub fn validate_body(body: &str) -> Result<String, Fail> {
    reject_control_chars(body, "body")?;
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(Fail::invalid("message body cannot be empty"));
    }
    if trimmed.len() > MAX_BODY_BYTES {
        return Err(Fail::invalid(format!(
            "message body exceeds {} KiB limit",
            MAX_BODY_BYTES / 1024
        )));
    }
    Ok(trimmed.to_string())
}

/// Extracts unique lowercase `@handle` mentions from message text.
pub fn extract_mentions(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let prev_ok = i == 0 || {
                let p = bytes[i - 1];
                !(p.is_ascii_alphanumeric() || p == b'_' || p == b'.')
            };
            if prev_ok {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() {
                    let b = bytes[end];
                    if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                        end += 1;
                    } else {
                        break;
                    }
                }
                if end > start && end - start <= 48 {
                    let handle = body[start..end].to_lowercase();
                    if !out.contains(&handle) {
                        out.push(handle);
                    }
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// Sniffs safe raster image formats from magic bytes; refuses SVG and unknown payloads.
pub fn sniff_safe_image_mime(bytes: &[u8]) -> Result<&'static str, Fail> {
    if bytes.len() > MAX_AVATAR_BYTES {
        return Err(Fail::invalid("avatar exceeds 256 KiB limit"));
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Ok("image/png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok("image/jpeg");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Ok("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok("image/webp");
    }
    Err(Fail::invalid(
        "avatar must be a valid PNG, JPEG, GIF or WebP image (SVG is refused)",
    ))
}

/// Deterministic FNV-1a seed from a handle for geometric pattern avatars.
pub fn seed_for(name: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in name.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16777619);
    }
    h
}

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}
