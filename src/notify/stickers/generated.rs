use super::*;
use sha2::{Digest, Sha256};

pub(crate) const TTL: u64 = 24 * 60 * 60;
const MAX_ARTIFACTS: usize = 64;
const MAX_GROUP_ARTIFACTS: usize = 8;
const MAX_ARTIFACT_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Membership {
    pub local_id: u32,
    pub operation_id: String,
    pub source: String,
    group_binding: String,
}

impl Membership {
    pub(super) fn valid(&self) -> bool {
        self.local_id != 0
            && operation_id_valid(&self.operation_id)
            && digest_valid(&self.group_binding)
            && safe_label(&self.source, 160) == self.source
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Planning,
    Dispatched,
    Ready,
    Sent,
    Consumed,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Artifact {
    pub operation_id: String,
    pub local_id: u32,
    pub group_binding: String,
    pub request_digest: String,
    pub created_at: u64,
    pub expires_at: u64,
    pub phase: Phase,
    pub model: String,
    pub provider_id: String,
    pub name: String,
    pub prompt_digest: Option<String>,
    pub references: Vec<Reference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub designs: Vec<DesignVersion>,
    pub(super) asset: Option<Asset>,
    handles: Vec<String>,
    item_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reference {
    pub id: String,
    pub sha256: String,
    pub character: Option<CharacterSource>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CharacterSource {
    pub id: String,
    pub profile_revision: u64,
    pub variant: String,
    pub association: Option<AssociationSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design: Option<DesignSource>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DesignSource {
    pub id: String,
    pub revision: u64,
    pub generation: u64,
    pub binding_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DesignVersion {
    pub character_id: String,
    pub id: String,
    pub revision: u64,
    pub generation: u64,
}

impl DesignVersion {
    fn valid(&self) -> bool {
        !self.character_id.is_empty()
            && bounded_identifier(&self.character_id, 128)
            && !self.id.is_empty()
            && bounded_identifier(&self.id, 128)
            && self.revision > 0
            && self.generation > 0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssociationSource {
    pub entry_id: String,
    pub revision: u64,
}

fn reference_valid(reference: &Reference) -> bool {
    !reference.id.is_empty()
        && safe_label(&reference.id, 32) == reference.id
        && digest_valid(&reference.sha256)
        && reference.character.as_ref().is_none_or(|character| {
            !character.id.is_empty()
                && bounded_identifier(&character.id, 128)
                && bounded_identifier(&character.variant, 256)
                && character.design.as_ref().is_none_or(|design| {
                    !design.id.is_empty()
                        && bounded_identifier(&design.id, 128)
                        && design.revision > 0
                        && design.generation > 0
                        && !design.binding_id.is_empty()
                        && bounded_identifier(&design.binding_id, 128)
                })
                && character.association.as_ref().is_none_or(|association| {
                    !association.entry_id.is_empty()
                        && association.revision > 0
                        && bounded_identifier(&association.entry_id, 128)
                })
        })
}

fn bounded_identifier(value: &str, maximum: usize) -> bool {
    value.trim() == value
        && value.chars().count() <= maximum
        && !value.chars().any(char::is_control)
}

pub(crate) fn operation_id(local_id: u32, group_binding: &str, message_id: &str) -> String {
    let digest = fingerprint(&(local_id, group_binding, message_id));
    format!("g{}", &digest[..32])
}

fn fingerprint(value: &impl Serialize) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(value).unwrap_or_default())
    )
}

fn operation_id_valid(value: &str) -> bool {
    value.len() == 33
        && value.starts_with('g')
        && value[1..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn digest_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn safe_label(value: &str, limit: usize) -> String {
    crate::notify::format::delink(&crate::notify::format::plain_text(value))
        .chars()
        .filter(|character| !character.is_control())
        .take(limit)
        .collect::<String>()
        .trim()
        .to_string()
}

pub(crate) fn binding(store: &Store, local_id: u32) -> Result<String, Error> {
    let settings = crate::notify::store::load_settings(store)?;
    let group = settings
        .groups
        .groups
        .iter()
        .find(|group| group.local_id == local_id && group.present && !group.openid.is_empty())
        .ok_or(Error::NotFound)?;
    let app_id = &settings.config.0.qq.app_id;
    if app_id.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(fingerprint(&(app_id, local_id, &group.openid)))
}

pub(crate) fn visible(store: &Store, scope: Option<&Membership>, local_id: Option<u32>) -> bool {
    scope.is_none_or(|scope| {
        Some(scope.local_id) == local_id
            && binding(store, scope.local_id).is_ok_and(|current| current == scope.group_binding)
    })
}

pub(super) fn validate(rows: &[Artifact]) -> Result<(), Error> {
    let mut operations = HashSet::new();
    for row in rows {
        if !operation_id_valid(&row.operation_id)
            || !operations.insert(&row.operation_id)
            || row.local_id == 0
            || !digest_valid(&row.group_binding)
            || !digest_valid(&row.request_digest)
            || row.expires_at != row.created_at.saturating_add(TTL)
            || row.model.is_empty()
            || safe_label(&row.model, 120) != row.model
            || row.provider_id.is_empty()
            || safe_label(&row.provider_id, 128) != row.provider_id
            || safe_label(&row.name, MAX_LABEL_CHARS) != row.name
            || row
                .prompt_digest
                .as_deref()
                .is_some_and(|digest| !digest_valid(digest))
            || row.references.len() > 4
            || row.designs.len() > 8
            || row.designs.iter().any(|design| !design.valid())
            || row
                .references
                .iter()
                .any(|reference| !reference_valid(reference))
            || row.asset.as_ref().is_some_and(|asset| !valid_asset(asset))
            || row.handles.len() > 2
            || row.handles.iter().any(|handle| !valid_handle(handle))
            || (matches!(row.phase, Phase::Ready | Phase::Sent) && row.asset.is_none())
            || (matches!(row.phase, Phase::Sent | Phase::Consumed) && row.handles.is_empty())
            || (matches!(row.phase, Phase::Consumed) != row.item_id.is_some())
        {
            return Err(Error::Corrupt);
        }
    }
    quota(rows)
}

pub(super) fn quota(rows: &[Artifact]) -> Result<(), Error> {
    let mut per_group = BTreeMap::new();
    let mut bytes = BTreeMap::new();
    for row in rows {
        *per_group.entry(row.local_id).or_insert(0usize) += 1;
        if let Some(asset) = &row.asset {
            bytes.insert(&asset.file, asset.bytes);
        }
    }
    if rows.len() > MAX_ARTIFACTS
        || per_group.values().any(|count| *count > MAX_GROUP_ARTIFACTS)
        || bytes.values().sum::<u64>() > MAX_ARTIFACT_BYTES
    {
        return Err(invalid("生成图片记录已满，请等待旧记录到期"));
    }
    Ok(())
}

fn valid_handle(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

#[derive(Clone)]
pub(crate) struct Reservation {
    pub operation_id: String,
    pub local_id: u32,
    pub group_binding: String,
    pub request_digest: String,
    pub model: String,
    pub provider_id: String,
}

pub(crate) fn reserve(
    store: &Store,
    request: Reservation,
    hourly: u32,
    at: u64,
    current: &dyn Fn() -> bool,
) -> Result<bool, Error> {
    if !operation_id_valid(&request.operation_id)
        || !digest_valid(&request.request_digest)
        || !(1..=30).contains(&hourly)
        || request.model.is_empty()
        || safe_label(&request.model, 120) != request.model
        || request.provider_id.is_empty()
        || safe_label(&request.provider_id, 128) != request.provider_id
    {
        return Err(invalid("生成参数无效"));
    }
    let _guard = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let _publication = crate::notify::llm::knowledge::replication::publication(store)?;
    if !current() || binding(store, request.local_id)? != request.group_binding {
        return Err(Error::RevisionConflict);
    }
    let old = library(store)?;
    if let Some(previous) = old
        .generated_artifacts
        .iter()
        .find(|row| row.operation_id == request.operation_id)
    {
        if previous.request_digest != request.request_digest
            || previous.group_binding != request.group_binding
        {
            return Err(Error::Conflict);
        }
        return Ok(false);
    }
    let mut next = old.clone();
    next.generated_artifacts.retain(|row| row.expires_at > at);
    if next
        .generated_artifacts
        .iter()
        .filter(|row| {
            row.local_id == request.local_id
                && row.group_binding == request.group_binding
                && at.saturating_sub(row.created_at) < 3600
        })
        .count()
        >= hourly as usize
    {
        return Err(invalid("本群本小时生图次数已用完"));
    }
    next.generated_artifacts.push(Artifact {
        operation_id: request.operation_id,
        local_id: request.local_id,
        group_binding: request.group_binding,
        request_digest: request.request_digest,
        created_at: at,
        expires_at: at.saturating_add(TTL),
        phase: Phase::Planning,
        model: request.model,
        provider_id: request.provider_id,
        name: String::new(),
        prompt_digest: None,
        references: Vec::new(),
        designs: Vec::new(),
        asset: None,
        handles: Vec::new(),
        item_id: None,
    });
    if !current() {
        return Err(Error::RevisionConflict);
    }
    publish_locked(store, &old, &mut next, &[])?;
    Ok(true)
}

fn update<T>(
    store: &Store,
    operation: &str,
    current: &dyn Fn() -> bool,
    change: impl FnOnce(&mut Artifact) -> Result<T, Error>,
) -> Result<T, Error> {
    mutate(store, |library| {
        let row = library
            .generated_artifacts
            .iter_mut()
            .find(|row| row.operation_id == operation && row.expires_at > now())
            .ok_or(Error::NotFound)?;
        if !current() || binding(store, row.local_id)? != row.group_binding {
            return Err(Error::RevisionConflict);
        }
        let result = change(row)?;
        if !current() {
            return Err(Error::RevisionConflict);
        }
        Ok(result)
    })
}

#[cfg(test)]
pub(crate) fn dispatch(
    store: &Store,
    operation: &str,
    prompt_digest: &str,
    references: Vec<Reference>,
    current: &dyn Fn() -> bool,
) -> Result<(), Error> {
    dispatch_with_designs(
        store,
        operation,
        prompt_digest,
        references,
        Vec::new(),
        current,
    )
}

pub(crate) fn dispatch_with_designs(
    store: &Store,
    operation: &str,
    prompt_digest: &str,
    references: Vec<Reference>,
    designs: Vec<DesignVersion>,
    current: &dyn Fn() -> bool,
) -> Result<(), Error> {
    if !digest_valid(prompt_digest)
        || designs.len() > 8
        || designs.iter().any(|design| !design.valid())
        || references.len() > 4
        || references
            .iter()
            .any(|reference| !reference_valid(reference))
    {
        return Err(invalid("生成摘要或参考来源无效"));
    }
    update(store, operation, current, |row| {
        if row.phase != Phase::Planning {
            return Err(Error::Conflict);
        }
        row.phase = Phase::Dispatched;
        row.prompt_digest = Some(prompt_digest.to_owned());
        row.references = references;
        row.designs = designs;
        Ok(())
    })
}

pub(crate) fn failed(
    store: &Store,
    operation: &str,
    current: &dyn Fn() -> bool,
) -> Result<(), Error> {
    update(store, operation, current, |row| {
        if matches!(row.phase, Phase::Planning | Phase::Dispatched) {
            row.phase = Phase::Failed;
        }
        Ok(())
    })
}

pub(crate) fn complete(
    store: &Store,
    operation: &str,
    name: &str,
    bytes: &[u8],
    current: &dyn Fn() -> bool,
) -> Result<String, Error> {
    if !matches!(
        image::guess_format(bytes),
        Ok(image::ImageFormat::Png | image::ImageFormat::Jpeg)
    ) {
        return Err(Error::Unsupported);
    }
    let asset = image_asset(bytes)?;
    let _guard = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let _publication = crate::notify::llm::knowledge::replication::publication(store)?;
    let old = library(store)?;
    let mut next = old.clone();
    let row = next
        .generated_artifacts
        .iter_mut()
        .find(|row| row.operation_id == operation && row.expires_at > now())
        .ok_or(Error::NotFound)?;
    if row.phase != Phase::Dispatched {
        return Err(Error::Conflict);
    }
    if !current() || binding(store, row.local_id)? != row.group_binding {
        return Err(Error::RevisionConflict);
    }
    row.phase = Phase::Ready;
    row.name = safe_label(name, MAX_LABEL_CHARS);
    if row.name.is_empty() {
        row.name = "生成图片".into();
    }
    row.asset = Some(asset.clone());
    let hash = asset.sha256.clone();
    if !current() {
        return Err(Error::RevisionConflict);
    }
    publish_locked(store, &old, &mut next, &[(asset, bytes.to_vec())])?;
    Ok(hash)
}

pub(crate) fn sent(
    store: &Store,
    operation: &str,
    handles: &[String],
    current: &dyn Fn() -> bool,
) -> Result<(), Error> {
    if handles.is_empty() || handles.len() > 2 || handles.iter().any(|handle| !valid_handle(handle))
    {
        return Err(invalid("生成图缺少可引用的消息回执"));
    }
    update(store, operation, current, |row| {
        if row.phase == Phase::Sent && row.handles == handles {
            return Ok(());
        }
        if row.phase != Phase::Ready {
            return Err(Error::Conflict);
        }
        row.handles = handles.to_vec();
        row.phase = Phase::Sent;
        Ok(())
    })
}

pub(crate) struct Adoption {
    pub inserted: bool,
    pub available: bool,
}

pub(crate) fn adopt(
    store: &Store,
    local_id: u32,
    handles: &[String],
    current: &dyn Fn() -> bool,
) -> Result<Adoption, Error> {
    if handles.is_empty() || handles.len() > 3 || handles.iter().any(|handle| !valid_handle(handle))
    {
        return Err(invalid("请引用机器人生成的那张图片"));
    }
    let _guard = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let _publication = crate::notify::llm::knowledge::replication::publication(store)?;
    let old = library(store)?;
    let group_binding = binding(store, local_id)?;
    let matches: Vec<usize> = old
        .generated_artifacts
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            row.local_id == local_id
                && row.group_binding == group_binding
                && row.expires_at > now()
                && matches!(row.phase, Phase::Sent | Phase::Consumed)
                && handles.iter().any(|handle| row.handles.contains(handle))
        })
        .map(|(index, _)| index)
        .collect();
    let [index] = matches.as_slice() else {
        return Err(Error::NotFound);
    };
    let row = &old.generated_artifacts[*index];
    if !current() {
        return Err(Error::RevisionConflict);
    }
    if let Some(item_id) = &row.item_id {
        return Ok(Adoption {
            inserted: false,
            available: old.items.iter().any(|item| &item.id == item_id),
        });
    }
    let asset = row.asset.as_ref().ok_or(Error::Corrupt)?;
    read_asset(store, asset).ok_or(Error::Corrupt)?;
    if !old.packs.iter().any(|pack| {
        pack.manifest.id == LOCAL_PACK && pack.manifest.categories.contains_key(DEFAULT_CATEGORY)
    }) {
        return Err(invalid("请先在图库建立本地收藏，现有使用规则不会自动改变"));
    }
    let item_id = format!("i{}", &row.operation_id[1..]);
    let mut next = old.clone();
    next.items.push(Item {
        id: item_id.clone(),
        name: row.name.clone(),
        file: asset.file.clone(),
        bytes: asset.bytes,
        sha256: asset.sha256.clone(),
        at: now(),
        tags: Vec::new(),
        pack_id: LOCAL_PACK.into(),
        category: DEFAULT_CATEGORY.into(),
        understanding: None,
        reference_only: false,
        disabled: false,
        state_revision: 0,
        plugin_owner: None,
        source_url: None,
        generated: Some(Membership {
            local_id,
            group_binding,
            operation_id: row.operation_id.clone(),
            source: safe_label(&format!("生成模型：{}", row.model), 160),
        }),
    });
    next.generated_artifacts[*index].phase = Phase::Consumed;
    next.generated_artifacts[*index].item_id = Some(item_id.clone());
    next.generated_artifacts[*index].asset = None;
    if !current() {
        return Err(Error::RevisionConflict);
    }
    publish_locked(store, &old, &mut next, &[])?;
    Ok(Adoption {
        inserted: true,
        available: pack_selected(&next, Some(local_id), LOCAL_PACK),
    })
}

#[cfg(test)]
mod tests;
