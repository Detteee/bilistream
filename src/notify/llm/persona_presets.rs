//! ChatLuna public persona preset browse / preview-convert / install (G2).
//!
//! Remote index = browse only. Install writes a **new** local `PersonaCard`
//! (editable via existing PUT personas). Never sets `default_id` (安装≠启用).
//! Dead raw URL → fail closed. No AGPL paste — format shape only.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::notify::config::{LLM_CARD_CONTENT_MAX, LLM_CARD_NAME_MAX, LLM_MAX_CARDS};
use crate::notify::store::{self, PersonaCard, Personas};
use crate::storage::Store;

/// Foreman-locked ChatLuna publish index (2026-11-03).
pub const PRESETS_INDEX_URL: &str =
    "https://raw.githubusercontent.com/ChatLunaLab/awesome-chatluna-presets/preset/presets.json";
const SOURCE_ID: &str = "chatluna-presets";
const SOURCE_LABEL: &str = "ChatLuna 公开预设";
const SOURCE_HOST: &str = "raw.githubusercontent.com";
const FETCH_LIMIT: usize = 2 * 1024 * 1024;
const RAW_LIMIT: usize = 512 * 1024;

#[derive(Debug, Clone)]
pub enum Error {
    Network(String),
    Invalid(String),
    DeadRaw(String),
    Full,
    Refused(crate::notify::Refusal),
    Committed(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Network(m) | Self::Invalid(m) | Self::DeadRaw(m) | Self::Committed(m) => {
                f.write_str(m)
            }
            Self::Full => write!(f, "人格卡最多 {LLM_MAX_CARDS} 张，请先删掉不用的再安装"),
            Self::Refused(refusal) => f.write_str(&refusal.message),
        }
    }
}

impl Error {
    pub fn code(&self) -> &str {
        match self {
            Self::Network(_) => "persona_preset_network",
            Self::Invalid(_) | Self::Committed(_) => "persona_preset_invalid",
            Self::DeadRaw(_) => "persona_preset_dead",
            Self::Full => "persona_preset_full",
            Self::Refused(refusal) => refusal.code(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PresetEntry {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default, rename = "rawPath")]
    pub raw_path: String,
    #[serde(default, rename = "relativePath")]
    pub relative_path: String,
    #[serde(default)]
    pub rating: f64,
    #[serde(default)]
    pub modified: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConversionReportItem {
    pub field: String,
    /// `mapped` | `folded` | `dropped`
    pub action: String,
    pub note_zh: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConvertedPreset {
    pub name: String,
    pub content: String,
    pub conversion_report: Vec<ConversionReportItem>,
    pub raw_url: String,
    pub source_name: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PresetSourceMeta {
    pub id: String,
    pub label: String,
    pub url_host: String,
    pub pack_count: usize,
    pub refreshed_at: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_zh: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PresetIndexMeta {
    pub sources: Vec<PresetSourceMeta>,
    pub total: usize,
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

async fn fetch_bytes(url: &str, limit: usize) -> Result<Vec<u8>, Error> {
    let parsed = reqwest::Url::parse(url).map_err(|_| Error::Invalid("预设地址无效".into()))?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(Error::Invalid("只接受公开 HTTPS 预设地址".into()));
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(3))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .user_agent("bilistream-persona-presets")
        .build()
        .map_err(|_| Error::Network("下载连接未建立".into()))?;
    let response = client.get(parsed).send().await.map_err(|error| {
        Error::Network(if error.is_timeout() {
            "下载超时，请重试".into()
        } else {
            "无法连接预设源，请重试".into()
        })
    })?;
    if !response.status().is_success() {
        let code = response.status().as_u16();
        return Err(Error::DeadRaw(format!("资源失效（HTTP {code}），无法安装")));
    }
    crate::plugins::http::response_bytes_limited(response, limit)
        .await
        .map_err(|_| Error::Network("下载未完成或超过容量上限".into()))
}

pub fn parse_index_bytes(bytes: &[u8]) -> Result<Vec<PresetEntry>, Error> {
    let entries: Vec<PresetEntry> =
        serde_json::from_slice(bytes).map_err(|_| Error::Invalid("预设索引格式无效".into()))?;
    if entries.len() > 2000 {
        return Err(Error::Invalid("预设索引条目过多".into()));
    }
    for entry in &entries {
        if entry.name.trim().is_empty() || entry.raw_path.trim().is_empty() {
            return Err(Error::Invalid("预设索引条目不完整".into()));
        }
        if !entry.raw_path.starts_with("https://") {
            return Err(Error::Invalid("预设索引含非 HTTPS 地址".into()));
        }
    }
    Ok(entries)
}

/// Index view for the panel. Failures return empty list + `ok: false` meta.
pub async fn presets_index_view() -> (Vec<PresetEntry>, PresetIndexMeta) {
    let refreshed_at = now_rfc3339();
    match fetch_bytes(PRESETS_INDEX_URL, FETCH_LIMIT).await {
        Ok(bytes) => match parse_index_bytes(&bytes) {
            Ok(entries) => {
                let total = entries.len();
                (
                    entries,
                    PresetIndexMeta {
                        sources: vec![PresetSourceMeta {
                            id: SOURCE_ID.into(),
                            label: SOURCE_LABEL.into(),
                            url_host: SOURCE_HOST.into(),
                            pack_count: total,
                            refreshed_at,
                            ok: true,
                            error_zh: None,
                        }],
                        total,
                    },
                )
            }
            Err(error) => (
                Vec::new(),
                PresetIndexMeta {
                    sources: vec![PresetSourceMeta {
                        id: SOURCE_ID.into(),
                        label: SOURCE_LABEL.into(),
                        url_host: SOURCE_HOST.into(),
                        pack_count: 0,
                        refreshed_at,
                        ok: false,
                        error_zh: Some(error.to_string()),
                    }],
                    total: 0,
                },
            ),
        },
        Err(error) => (
            Vec::new(),
            PresetIndexMeta {
                sources: vec![PresetSourceMeta {
                    id: SOURCE_ID.into(),
                    label: SOURCE_LABEL.into(),
                    url_host: SOURCE_HOST.into(),
                    pack_count: 0,
                    refreshed_at,
                    ok: false,
                    error_zh: Some(error.to_string()),
                }],
                total: 0,
            },
        ),
    }
}

pub fn preset_entry_json(entry: &PresetEntry) -> Value {
    json!({
        "name": entry.name,
        "description": entry.description,
        "type": entry.kind,
        "tags": entry.tags,
        "keywords": entry.keywords,
        "raw_path": entry.raw_path,
        "relative_path": entry.relative_path,
        "rating": entry.rating,
        "modified": entry.modified,
    })
}

#[derive(Debug, Default, Deserialize)]
struct RawPrompt {
    #[serde(default)]
    role: String,
    #[serde(default)]
    content: String,
    #[serde(default, rename = "type")]
    kind: String,
}

#[derive(Debug, Default, Deserialize)]
struct RawPresetDoc {
    #[serde(default)]
    keywords: Vec<String>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    personality: String,
    #[serde(default)]
    prompts: Vec<RawPrompt>,
    #[serde(default)]
    messages: Vec<RawPrompt>,
    #[serde(default)]
    format_user_prompt: String,
    #[serde(default)]
    world_lores: Value,
    #[serde(default, rename = "loreBooks")]
    lore_books: Value,
    #[serde(default)]
    knowledge: Value,
}

fn push_report(
    report: &mut Vec<ConversionReportItem>,
    field: &str,
    action: &str,
    note_zh: impl Into<String>,
) {
    report.push(ConversionReportItem {
        field: field.into(),
        action: action.into(),
        note_zh: note_zh.into(),
    });
}

fn truncate_chars(s: &str, max: usize) -> (String, bool) {
    if s.chars().count() <= max {
        return (s.to_string(), false);
    }
    let trimmed: String = s.chars().take(max.saturating_sub(1)).collect();
    (format!("{trimmed}…"), true)
}

/// Convert a ChatLuna-ish YAML/JSON body into local name+content + report.
pub fn convert_preset_bytes(
    bytes: &[u8],
    index_hint: Option<&PresetEntry>,
    raw_url: &str,
) -> Result<ConvertedPreset, Error> {
    let text = std::str::from_utf8(bytes).map_err(|_| Error::Invalid("预设不是 UTF-8".into()))?;
    let doc: RawPresetDoc = if text.trim_start().starts_with('{') {
        serde_json::from_str(text).map_err(|_| Error::Invalid("预设 JSON 无效".into()))?
    } else {
        serde_yaml::from_str(text).map_err(|_| Error::Invalid("预设 YAML 无效".into()))?
    };

    let mut report = Vec::new();
    let mut sections: Vec<(String, String)> = Vec::new();

    if !doc.personality.trim().is_empty() {
        sections.push(("【人设】".into(), doc.personality.trim().to_string()));
        push_report(&mut report, "personality", "folded", "人设全文已折入正文");
    }

    let mut msgs = doc.prompts;
    if msgs.is_empty() {
        msgs = doc.messages;
    }
    let mut system_parts = Vec::new();
    let mut other_parts: Vec<(String, String)> = Vec::new();
    for msg in &msgs {
        let role = msg.role.trim().to_ascii_lowercase();
        let kind = msg.kind.trim().to_ascii_lowercase();
        let content = msg.content.trim();
        if content.is_empty() {
            continue;
        }
        let is_system = role == "system" || kind == "system";
        if is_system {
            system_parts.push(content.to_string());
        } else {
            let label = if role.is_empty() {
                "【其他】".into()
            } else {
                format!("【{role}】")
            };
            other_parts.push((label, content.to_string()));
        }
    }
    if !system_parts.is_empty() {
        sections.push(("【系统】".into(), system_parts.join("\n\n")));
        push_report(
            &mut report,
            "prompts.system",
            "folded",
            "系统设定 / 人设消息已写入正文",
        );
    }

    let description = if !doc.description.trim().is_empty() {
        doc.description.trim().to_string()
    } else if let Some(hint) = index_hint {
        hint.description.trim().to_string()
    } else {
        String::new()
    };
    if !description.is_empty() {
        sections.push(("【简介】".into(), description));
        push_report(&mut report, "description", "folded", "简介已折入正文");
    }

    for (label, body) in other_parts {
        let field = label.trim_matches(['【', '】']).to_string();
        sections.push((label.clone(), body));
        push_report(
            &mut report,
            &format!("prompts.{field}"),
            "folded",
            format!("{label} 消息已折入正文"),
        );
    }

    if !doc.format_user_prompt.trim().is_empty() {
        push_report(
            &mut report,
            "format_user_prompt",
            "dropped",
            "模板变量仅 ChatLuna 可用，已跳过",
        );
    }
    if !doc.world_lores.is_null()
        && doc.world_lores != Value::Null
        && doc.world_lores != json!([])
        && doc.world_lores != json!({})
    {
        push_report(
            &mut report,
            "world_lores",
            "dropped",
            "world lore 不进人格卡，也不进知识库",
        );
    }
    if !doc.lore_books.is_null()
        && doc.lore_books != Value::Null
        && doc.lore_books != json!([])
        && doc.lore_books != json!({})
    {
        push_report(
            &mut report,
            "loreBooks",
            "dropped",
            "loreBooks 不进人格卡，也不进知识库",
        );
    }
    if !doc.knowledge.is_null()
        && doc.knowledge != Value::Null
        && doc.knowledge != json!([])
        && doc.knowledge != json!({})
    {
        push_report(
            &mut report,
            "knowledge",
            "dropped",
            "knowledge 附件不作为知识包安装",
        );
    }

    let mut name = if !doc.name.trim().is_empty() {
        doc.name.trim().to_string()
    } else if let Some(kw) = doc.keywords.iter().find(|k| !k.trim().is_empty()) {
        kw.trim().to_string()
    } else if let Some(hint) = index_hint {
        if let Some(kw) = hint.keywords.iter().find(|k| !k.trim().is_empty()) {
            kw.trim().to_string()
        } else if !hint.name.trim().is_empty() {
            hint.name.trim().to_string()
        } else {
            "导入预设".into()
        }
    } else {
        "导入预设".into()
    };
    push_report(&mut report, "name", "mapped", format!("名称 ← {name}"));
    let (name_trimmed, name_cut) = truncate_chars(&name, LLM_CARD_NAME_MAX);
    name = name_trimmed;
    if name_cut {
        push_report(
            &mut report,
            "name",
            "folded",
            format!("名称超过 {LLM_CARD_NAME_MAX} 字，已截断"),
        );
    }

    let content = if sections.is_empty() {
        push_report(&mut report, "content", "dropped", "预设无可写入正文的字段");
        String::new()
    } else {
        sections
            .into_iter()
            .map(|(title, body)| format!("{title}\n{body}"))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let (content, cut) = truncate_chars(&content, LLM_CARD_CONTENT_MAX);
    if cut {
        push_report(
            &mut report,
            "content",
            "folded",
            format!("正文超过 {LLM_CARD_CONTENT_MAX} 字，已截断"),
        );
    }
    if content.trim().is_empty() {
        return Err(Error::Invalid("转换后正文为空，无法安装".into()));
    }

    let source_name = index_hint
        .map(|h| h.name.clone())
        .unwrap_or_else(|| name.clone());

    Ok(ConvertedPreset {
        name,
        content,
        conversion_report: report,
        raw_url: raw_url.to_string(),
        source_name,
    })
}

/// Fetch raw preset + convert. Dead URL fails closed (no half install).
pub async fn preview_raw_url(
    raw_url: &str,
    index_hint: Option<&PresetEntry>,
) -> Result<ConvertedPreset, Error> {
    let bytes = fetch_bytes(raw_url, RAW_LIMIT).await?;
    convert_preset_bytes(&bytes, index_hint, raw_url)
}

pub async fn preview_from_index_name(name: &str) -> Result<ConvertedPreset, Error> {
    let (entries, meta) = presets_index_view().await;
    if !meta.sources.iter().any(|s| s.ok) {
        let err = meta
            .sources
            .first()
            .and_then(|s| s.error_zh.clone())
            .unwrap_or_else(|| "预设索引不可用".into());
        return Err(Error::Network(err));
    }
    let entry = entries
        .iter()
        .find(|e| e.name == name)
        .ok_or_else(|| Error::Invalid("索引里没有这个预设".into()))?;
    preview_raw_url(&entry.raw_path, Some(entry)).await
}

fn unique_card_name(desired: &str, existing: &[PersonaCard]) -> String {
    let names: Vec<&str> = existing.iter().map(|c| c.name.as_str()).collect();
    if !names.contains(&desired) {
        return desired.to_string();
    }
    let suffixed = format!("{desired}（导入）");
    if !names.contains(&suffixed.as_str()) {
        return suffixed;
    }
    for n in 2..1000 {
        let candidate = format!("{desired}（导入{n}）");
        if !names.contains(&candidate.as_str()) {
            return candidate;
        }
    }
    format!("{desired}（导入{})", crate::storage::now())
}

/// Install converted preset as a **new** editable card. Does **not** set default_id.
#[cfg(test)]
pub fn install_converted(
    store: &Store,
    converted: &ConvertedPreset,
) -> Result<(PersonaCard, Personas, Option<u64>), Error> {
    install_converted_checked(store, converted, std::sync::Arc::new(|| true))
}

pub(crate) fn install_converted_checked(
    store: &Store,
    converted: &ConvertedPreset,
    current: crate::notify::bot_profile::MutationCheck,
) -> Result<(PersonaCard, Personas, Option<u64>), Error> {
    let (mut personas, revision) =
        store::load_personas(store).map_err(|e| Error::Invalid(e.to_string()))?;
    let non_builtin = personas
        .cards
        .iter()
        .filter(|c| c.id != store::BUILTIN_CARD_ID)
        .count();
    if non_builtin >= LLM_MAX_CARDS {
        return Err(Error::Full);
    }
    let name = unique_card_name(&converted.name, &personas.cards);
    personas.cards.push(PersonaCard {
        id: String::new(), // assigned by save_personas
        name: name.clone(),
        content: converted.content.clone(),
        aliases: Vec::new(),
        depiction: None,
        updated_at: 0,
    });
    // Preserve default_id unchanged (安装 ≠ 启用).
    let default_before = personas.default_id.clone();
    let revision = store::save_personas_checked(
        store,
        &personas,
        revision,
        "preset-install",
        crate::storage::now(),
        current,
    )
    .map_err(|error| match crate::notify::bot_profile::refusal(&error) {
        Some(refusal) => Error::Refused(refusal),
        None => Error::Invalid(error.to_string()),
    })?;
    installed_readback(store, converted, &name, &default_before, revision)
}

fn installed_readback(
    store: &Store,
    converted: &ConvertedPreset,
    name: &str,
    default_before: &Option<String>,
    revision: u64,
) -> Result<(PersonaCard, Personas, Option<u64>), Error> {
    let (after, observed) = store::load_personas(store)
        .map_err(|_| Error::Committed("人格已安装，但回读失败，请重新读取核对".into()))?;
    if observed != Some(revision) {
        return Err(Error::Committed(
            "人格已安装，之后又有更改，请重新读取核对".into(),
        ));
    }
    if &after.default_id != default_before {
        return Err(Error::Committed("安装不应改动默认人格".into()));
    }
    let installed = after
        .cards
        .iter()
        .find(|c| c.name == name && c.content == converted.content)
        .cloned()
        .ok_or_else(|| Error::Committed("人格已安装，但回读未找到原卡片，请重新读取核对".into()))?;
    Ok((installed, after, Some(revision)))
}

pub fn converted_json(c: &ConvertedPreset) -> Value {
    json!({
        "name": c.name,
        "content": c.content,
        "conversion_report": c.conversion_report,
        "raw_url": c.raw_url,
        "source_name": c.source_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    #[test]
    fn installed_card_removed_before_readback_is_still_a_committed_installation() {
        let temp = TempStore::new("preset-install-readback");
        let converted = ConvertedPreset {
            name: "fixture".into(),
            content: "fixture content".into(),
            conversion_report: Vec::new(),
            raw_url: String::new(),
            source_name: String::new(),
        };
        let (card, after, revision) = install_converted(&temp.1, &converted).unwrap();
        let mut removed = after.clone();
        removed.cards.retain(|held| held.id != card.id);
        store::save_personas(&temp.1, &removed, revision, "panel", 2).unwrap();
        let result = installed_readback(
            &temp.1,
            &converted,
            &card.name,
            &after.default_id,
            revision.unwrap(),
        );
        assert!(matches!(result, Err(Error::Committed(_))));
        assert!(store::load_personas(&temp.1)
            .unwrap()
            .0
            .card(&card.id)
            .is_none());
    }

    struct TempStore(PathBuf, Arc<Store>);
    impl TempStore {
        fn new(tag: &str) -> Self {
            let mut bytes = [0u8; 8];
            getrandom::fill(&mut bytes).unwrap();
            let root = std::env::temp_dir().join(format!(
                "bilistream-presets-{tag}-{}",
                bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
            ));
            let store = Store::open(root.join("data"), root.join("keys/master.key")).unwrap();
            Self(root, store)
        }
    }
    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const SAMPLE_YAML: &str = r#"
keywords:
  - 文文
prompts:
  - role: system
    content: |-
      你是文文，一位仿生猫娘女仆。
  - role: assistant
    content: 您好，我是文文喵。
format_user_prompt: '用户{sender}说: {prompt}'
world_lores:
  - name: town
    content: secret lore
knowledge:
  files: [a.md]
"#;

    #[test]
    fn convert_folds_system_and_drops_lore_template_knowledge() {
        let hint = PresetEntry {
            name: "wenwen".into(),
            description: "陪伴猫娘".into(),
            kind: "main".into(),
            tags: vec![],
            keywords: vec!["文文".into()],
            raw_path: "https://example.com/wenwen.yml".into(),
            relative_path: String::new(),
            rating: 0.0,
            modified: 0,
        };
        let converted =
            convert_preset_bytes(SAMPLE_YAML.as_bytes(), Some(&hint), &hint.raw_path).unwrap();
        assert_eq!(converted.name, "文文");
        assert!(converted.content.contains("【系统】"));
        assert!(converted.content.contains("仿生猫娘女仆"));
        assert!(converted.content.contains("【简介】"));
        assert!(converted.content.contains("【assistant】"));
        let actions: Vec<_> = converted
            .conversion_report
            .iter()
            .map(|r| (r.field.as_str(), r.action.as_str()))
            .collect();
        assert!(actions
            .iter()
            .any(|(f, a)| *f == "world_lores" && *a == "dropped"));
        assert!(actions
            .iter()
            .any(|(f, a)| *f == "format_user_prompt" && *a == "dropped"));
        assert!(actions
            .iter()
            .any(|(f, a)| *f == "knowledge" && *a == "dropped"));
        assert!(actions
            .iter()
            .any(|(f, a)| *f == "prompts.system" && *a == "folded"));
    }

    #[test]
    fn install_does_not_set_default_and_suffixes_conflict() {
        let temp = TempStore::new("install");
        let store = &temp.1;
        let converted =
            convert_preset_bytes(SAMPLE_YAML.as_bytes(), None, "https://example.com/a.yml")
                .unwrap();
        let (first, after, _) = install_converted(store, &converted).unwrap();
        assert_eq!(after.default_id.as_deref(), Some(store::BUILTIN_CARD_ID));
        assert_eq!(first.name, "文文");

        // A second install keeps the already selected identity.
        let (second, after2, _) = install_converted(store, &converted).unwrap();
        assert_eq!(after2.default_id, after.default_id);
        assert_eq!(second.name, "文文（导入）");
        assert_eq!(
            after2
                .cards
                .iter()
                .filter(|c| c.id != store::BUILTIN_CARD_ID)
                .count(),
            2
        );
    }

    #[test]
    fn empty_body_fails_closed() {
        let err = convert_preset_bytes(
            b"keywords: [x]\nformat_user_prompt: '{prompt}'\n",
            None,
            "https://example.com/empty.yml",
        )
        .unwrap_err();
        assert!(matches!(err, Error::Invalid(_)));
    }

    #[test]
    fn index_url_stays_foreman_pinned() {
        assert!(PRESETS_INDEX_URL.contains("ChatLunaLab/awesome-chatluna-presets"));
        assert!(PRESETS_INDEX_URL.ends_with("preset/presets.json"));
    }

    #[test]
    fn parse_index_rejects_non_https() {
        let bad = br#"[{"name":"x","rawPath":"http://evil.example/x.yml"}]"#;
        assert!(parse_index_bytes(bad).is_err());
    }
}
