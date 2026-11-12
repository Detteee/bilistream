//! Bounded review intake and group-private meanings inside the existing gallery.
//! Image facts have no group input; review adds a separate, fixed group scope.

use super::{Asset, Error, Item, Library, Store};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};

pub const MAX_PENDING: usize = 128;
pub const MAX_PENDING_PER_GROUP: usize = 16;
pub const MAX_PENDING_BYTES: u64 = 32 * 1024 * 1024;
pub const PENDING_TTL: u64 = 7 * 24 * 60 * 60;
pub const REVIEW_PAGE_SIZE: usize = 24;
pub const MAX_LEARNED_CANDIDATES: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Perspective {
    #[serde(rename = "self")]
    SelfTarget,
    Other,
    Neutral,
    #[default]
    Unknown,
}
impl Perspective {
    pub fn label(self) -> &'static str {
        match self {
            Self::SelfTarget => "自己",
            Self::Other => "对方",
            Self::Neutral => "中性",
            Self::Unknown => "不明",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageFacts {
    pub visible_text: String,
    pub visual: String,
    pub suggested_usage: String,
    pub perspective: Perspective,
}
impl ImageFacts {
    /// A malformed/empty image-only response is not a fact-cache entry.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        if raw.len() > 8192 {
            return Err(super::invalid("图片描述超过上限"));
        }
        let facts: Self = serde_json::from_str(raw)
            .map_err(|_| super::invalid("Image View 未返回有效的结构化图片描述"))?;
        facts.cleaned()
    }

    fn cleaned(&self) -> Result<Self, Error> {
        let facts = Self {
            visible_text: safe_text(&self.visible_text, 240),
            visual: safe_text(&self.visual, 160),
            suggested_usage: safe_text(&self.suggested_usage, 80),
            perspective: self.perspective,
        };
        if facts.visible_text.is_empty() && facts.visual.is_empty() {
            return Err(super::invalid("图片没有可确认的文字或画面描述"));
        }
        Ok(facts)
    }

    pub fn render(&self) -> String {
        // E's reference budget is 400 characters. Allocate each field its own
        // share so long OCR cannot clip away the perspective or usage.
        format!(
            "图中文字：{}；画面：{}；图内视角：{}；可能用途（未确认）：{}",
            self.visible_text.chars().take(160).collect::<String>(),
            self.visual.chars().take(100).collect::<String>(),
            self.perspective.label(),
            self.suggested_usage.chars().take(64).collect::<String>(),
        )
    }

    pub(crate) fn valid(&self) -> bool {
        self.cleaned().is_ok_and(|cleaned| cleaned == *self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Current,
    Quote,
    Previous,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImageSource {
    pub kind: SourceKind,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewedMeaning {
    pub local_id: u32,
    pub facts: ImageFacts,
    pub usage: String,
    pub perspective: Perspective,
}
impl ReviewedMeaning {
    pub(super) fn valid(&self) -> bool {
        self.local_id != 0
            && self.facts.valid()
            && !self.usage.is_empty()
            && safe_text(&self.usage, 160) == self.usage
    }

    pub fn render(&self) -> String {
        format!(
            "本群用途：{}；视角：{}",
            self.usage,
            self.perspective.label()
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingImage {
    pub id: String,
    pub local_id: u32,
    /// Local-only provenance. Pending review cannot reinterpret an old local
    /// group number after a canonical roster has replaced its binding.
    #[serde(default)]
    group_binding: String,
    pub(super) asset: Asset,
    pub first_seen_at: u64,
    pub expires_at: u64,
    pub facts: ImageFacts,
    pub source: ImageSource,
    pub suggested_name: String,
}
impl PendingImage {
    pub fn file(&self) -> &str {
        &self.asset.file
    }
    pub fn bytes(&self) -> u64 {
        self.asset.bytes
    }
    pub(crate) fn binding_matches(&self, roster: &crate::notify::groups::Roster) -> bool {
        binding_for(roster, self.local_id).is_ok_and(|binding| self.group_binding == binding)
    }
}

pub struct CaptureInput {
    pub local_id: u32,
    pub facts: ImageFacts,
    pub source: ImageSource,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    Disabled,
    Cancelled,
    Duplicate,
    Full,
    Queued(String),
}

/// The caller has already admitted this reply and obtained pixel-only facts.
/// OFF returns before image decoding or any filesystem read/write.
pub fn capture_pending(
    store: &Store,
    enabled: bool,
    input: CaptureInput,
    bytes: &[u8],
    at: u64,
) -> Result<CaptureOutcome, Error> {
    if !enabled {
        return Ok(CaptureOutcome::Disabled);
    }
    if bytes.len() as u64 > super::MAX_FILE_BYTES {
        return Err(Error::TooLarge);
    }
    let sha256 = super::hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref());
    capture_pending_hashed(store, true, input, bytes, &sha256, at, || true)
}

/// The admitted turn already hashed these exact original bytes for its fact
/// cache. This internal entry reuses that trusted digest, while retaining all
/// gallery image validation and the same serialized mutation path.
pub(crate) fn capture_pending_hashed(
    store: &Store,
    enabled: bool,
    input: CaptureInput,
    bytes: &[u8],
    sha256: &str,
    at: u64,
    can_publish: impl Fn() -> bool,
) -> Result<CaptureOutcome, Error> {
    if !enabled {
        return Ok(CaptureOutcome::Disabled);
    }
    if input.local_id == 0 {
        return Err(super::invalid("选择有效的助手群"));
    }
    let facts = input.facts.cleaned()?;
    let source = ImageSource {
        kind: input.source.kind,
        text: safe_text(&input.source.text, 240),
    };
    let asset = super::image_asset_hashed(bytes, Some(sha256))?;
    let _guard = super::MUTATION
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let _publication = crate::notify::llm::knowledge::replication::publication(store)?;
    if !can_publish() {
        return Ok(CaptureOutcome::Cancelled);
    }
    let old = super::library(store)?;
    let mut next = old.clone();
    next.pending.retain(|pending| pending.expires_at > at);
    let binding = group_binding(store, input.local_id)?;
    let duplicate = next.pending.iter().any(|pending| {
        pending.local_id == input.local_id
            && pending.group_binding == binding
            && pending.asset.sha256 == asset.sha256
    }) || next.items.iter().any(|item| {
        item.sha256 == asset.sha256
            && item
                .understanding
                .as_ref()
                .is_some_and(|meaning| meaning.local_id == input.local_id)
    });
    let mut outcome = if duplicate {
        CaptureOutcome::Duplicate
    } else {
        CaptureOutcome::Full
    };
    if !duplicate {
        let pending = PendingImage {
            id: random_id("r")?,
            local_id: input.local_id,
            group_binding: binding,
            asset: asset.clone(),
            first_seen_at: at,
            expires_at: at.saturating_add(PENDING_TTL),
            suggested_name: if facts.visible_text.is_empty() {
                "待审图片".into()
            } else {
                facts
                    .visible_text
                    .chars()
                    .take(super::MAX_LABEL_CHARS)
                    .collect()
            },
            facts,
            source,
        };
        let id = pending.id.clone();
        next.pending.push(pending);
        if super::quota(&next).is_ok() {
            outcome = CaptureOutcome::Queued(id);
        } else {
            next.pending.pop();
        }
    }
    let queued = matches!(outcome, CaptureOutcome::Queued(_));
    let pruned = old.pending.len() != next.pending.len();
    if (queued || pruned) && !can_publish() {
        return Ok(CaptureOutcome::Cancelled);
    }
    if queued {
        super::publish_locked(store, &old, &mut next, &[(asset, bytes.to_vec())])?;
    } else if pruned {
        super::publish_locked(store, &old, &mut next, &[])?;
    }
    Ok(outcome)
}

fn random_id(prefix: &str) -> Result<String, Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Io(std::io::Error::other("图片身份未生成")))?;
    Ok(format!("{prefix}{}", super::hex(&bytes)))
}

fn group_binding(store: &Store, local_id: u32) -> Result<String, Error> {
    let roster = crate::notify::groups::load(store)?;
    binding_for(&roster, local_id)
}

fn binding_for(roster: &crate::notify::groups::Roster, local_id: u32) -> Result<String, Error> {
    let openid = roster
        .groups
        .iter()
        .find(|group| group.local_id == local_id)
        .map(|group| group.openid.as_str());
    let bytes = serde_json::to_vec(&(local_id, openid)).map_err(|_| Error::Corrupt)?;
    Ok(super::hex(
        ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref(),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub expected_revision: u64,
    pub pack_id: String,
    pub category: String,
    pub name: String,
    pub tags: Vec<String>,
    pub usage: String,
    pub perspective: Perspective,
}

pub fn approve(store: &Store, id: &str, approval: Approval) -> Result<Item, Error> {
    let name = super::check_text(
        &approval.name,
        super::MAX_LABEL_CHARS,
        "图片名字需要 1–64 个字",
    )?;
    let tags = super::check_tags(&approval.tags)?;
    let usage = checked_usage(&approval.usage)?;
    super::mutate(store, |lib| {
        expect_revision(lib, approval.expected_revision)?;
        let index = lib
            .pending
            .iter()
            .position(|p| p.id == id && p.expires_at > super::now())
            .ok_or(Error::NotFound)?;
        if !lib.packs.iter().any(|pack| {
            pack.manifest.id == approval.pack_id
                && pack.manifest.categories.contains_key(&approval.category)
        }) {
            return Err(Error::NotFound);
        }
        let pending = &lib.pending[index];
        if pending.group_binding != group_binding(store, pending.local_id)? {
            return Err(super::invalid(
                "这条待审图片的群绑定已变化，请忽略后重新收录",
            ));
        }
        if super::read_asset(store, &pending.asset).is_none() {
            return Err(Error::Corrupt);
        }
        let item = Item {
            id: random_id("i")?,
            name,
            tags,
            pack_id: approval.pack_id,
            category: approval.category,
            file: pending.asset.file.clone(),
            bytes: pending.asset.bytes,
            sha256: pending.asset.sha256.clone(),
            at: super::now(),
            understanding: Some(ReviewedMeaning {
                local_id: pending.local_id,
                facts: pending.facts.clone(),
                usage,
                perspective: approval.perspective,
            }),
            generated: None,
            reference_only: false,
            disabled: false,
            state_revision: 0,
            plugin_owner: None,
            source_url: None,
        };
        lib.pending.remove(index);
        lib.items.push(item.clone());
        Ok(item)
    })
}

pub fn reject(store: &Store, id: &str, expected_revision: u64) -> Result<(), Error> {
    super::mutate(store, |lib| {
        expect_revision(lib, expected_revision)?;
        let index = lib
            .pending
            .iter()
            .position(|p| p.id == id)
            .ok_or(Error::NotFound)?;
        lib.pending.remove(index);
        Ok(())
    })
}

pub fn edit_meaning(
    store: &Store,
    id: &str,
    expected_revision: u64,
    usage: &str,
    perspective: Perspective,
) -> Result<Item, Error> {
    let usage = checked_usage(usage)?;
    super::mutate(store, |lib| {
        expect_revision(lib, expected_revision)?;
        let item = lib
            .items
            .iter_mut()
            .find(|item| item.id == id)
            .ok_or(Error::NotFound)?;
        let meaning = item.understanding.as_mut().ok_or(Error::NotFound)?;
        meaning.usage = usage;
        meaning.perspective = perspective;
        Ok(item.clone())
    })
}

fn checked_usage(raw: &str) -> Result<String, Error> {
    super::check_note(raw, 160, "本群用途需要 1–160 个字")?;
    let text = safe_text(raw, 160);
    if text.is_empty() {
        return Err(super::invalid("请填写本群用途"));
    }
    Ok(text)
}

fn expect_revision(lib: &Library, expected: u64) -> Result<(), Error> {
    if lib.revision != expected {
        Err(Error::RevisionConflict)
    } else {
        Ok(())
    }
}

pub(super) fn validate_pending(pending: &[PendingImage]) -> Result<(), Error> {
    let mut ids = HashSet::new();
    let mut scopes = HashSet::new();
    for row in pending {
        if row.id.len() != 33
            || !row.id.starts_with('r')
            || !row.id[1..].bytes().all(|b| b.is_ascii_hexdigit())
            || !ids.insert(&row.id)
            || !scopes.insert((row.local_id, &row.group_binding, &row.asset.sha256))
            || row.local_id == 0
            || (!row.group_binding.is_empty()
                && (row.group_binding.len() != 64
                    || !row
                        .group_binding
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit())))
            || !super::valid_asset(&row.asset)
            || !row.facts.valid()
            || row.expires_at != row.first_seen_at.saturating_add(PENDING_TTL)
            || safe_text(&row.source.text, 240) != row.source.text
            || super::check_text(&row.suggested_name, super::MAX_LABEL_CHARS, "图片名称无效")
                .is_err()
        {
            return Err(Error::Corrupt);
        }
    }
    Ok(())
}

pub(super) fn pending_quota(pending: &[PendingImage]) -> Result<(), Error> {
    let mut groups = BTreeMap::<u32, usize>::new();
    let mut assets = BTreeMap::new();
    for row in pending {
        *groups.entry(row.local_id).or_default() += 1;
        assets.insert(&row.asset.file, row.asset.bytes);
    }
    if pending.len() > MAX_PENDING
        || groups.values().any(|count| *count > MAX_PENDING_PER_GROUP)
        || assets.values().sum::<u64>() > MAX_PENDING_BYTES
    {
        return Err(super::invalid("待审图片已达容量上限，请先审核或丢弃"));
    }
    Ok(())
}

pub fn pending_bytes(pending: &[PendingImage]) -> u64 {
    pending
        .iter()
        .map(|row| (&row.asset.file, row.asset.bytes))
        .collect::<BTreeMap<_, _>>()
        .values()
        .sum()
}

pub fn reviewed_for_hash(store: &Store, local_id: u32, sha256: &str) -> Option<ReviewedMeaning> {
    let lib = super::library(store).ok()?;
    lib.items.iter().find_map(|item| {
        item.understanding
            .as_ref()
            .filter(|meaning| {
                meaning.local_id == local_id
                    && item.sha256 == sha256
                    && super::pack_selected(&lib, Some(local_id), &item.pack_id)
            })
            .cloned()
    })
}

/// Safe optional text; callers store no URL or platform markup in a review row.
fn safe_text(raw: &str, max: usize) -> String {
    let plain = crate::notify::format::plain_text(raw)
        .chars()
        .map(|ch| match ch {
            '<' => '＜',
            '>' => '＞',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>();
    let without_urls = plain
        .split_whitespace()
        .map(|word| {
            if word.contains("://") {
                "[链接]"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    crate::notify::format::delink(&without_urls)
        .chars()
        .take(max)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// Small deterministic text overlap: words and adjacent non-ASCII characters.
/// A blank or unrelated query offers no learned image.
pub(super) fn score(item: &Item, query: &BTreeSet<String>) -> usize {
    let Some(meaning) = item.understanding.as_ref() else {
        return 0;
    };
    let text = format!(
        "{} {} {} {}",
        item.name,
        item.tags.join(" "),
        meaning.usage,
        meaning.facts.visible_text
    );
    let terms = terms(&text);
    query.intersection(&terms).count()
}

pub(super) fn terms(raw: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut ascii = String::new();
    let mut previous = None;
    for ch in raw.chars().take(512).flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            previous = None;
            ascii.push(ch);
        } else {
            if ascii.len() >= 2 {
                out.insert(std::mem::take(&mut ascii));
            }
            ascii.clear();
            if ch.is_alphanumeric() {
                if let Some(before) = previous {
                    out.insert(format!("{before}{ch}"));
                }
                previous = Some(ch);
            } else {
                previous = None;
            }
        }
        if out.len() >= 128 {
            break;
        }
    }
    if ascii.len() >= 2 && out.len() < 128 {
        out.insert(ascii);
    }
    out
}
