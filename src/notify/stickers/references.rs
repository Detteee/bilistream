use super::*;

pub(crate) const MAX_UPLOAD_BYTES: usize = 3 * 1024 * 1024 - 4096;

pub(crate) fn operation_valid(operation: &str) -> bool {
    operation.len() == 65
        && operation.starts_with('r')
        && operation[1..]
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn uploaded(store: &Store, operation: &str) -> Result<Option<Item>, Error> {
    if !operation_valid(operation) {
        return Err(invalid("参考图上传标识无效"));
    }
    Ok(library(store)?
        .items
        .into_iter()
        .find(|item| item.reference_only && item.id == operation && item.sha256 == operation[1..]))
}

pub(crate) fn add(
    store: &Store,
    operation: &str,
    name: &str,
    bytes: &[u8],
    current: &dyn Fn() -> bool,
) -> Result<Item, Error> {
    if !operation_valid(operation) || bytes.len() > MAX_UPLOAD_BYTES {
        return Err(invalid("共享参考图最多 3 MiB，上传标识必须对应原图摘要"));
    }
    let name = check_text(name, MAX_LABEL_CHARS, "参考图名称需要 1–64 个字")?;
    let asset = image_asset(bytes)?;
    if asset.sha256 != operation[1..] {
        return Err(invalid("参考图内容摘要不匹配"));
    }
    let _mutation = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let _publication = crate::notify::llm::knowledge::replication::publication(store)?;
    if !current() {
        return Err(Error::RevisionConflict);
    }
    let old = library(store)?;
    if let Some(item) = old.items.iter().find(|item| item.id == operation) {
        if !item.reference_only || item.sha256 != asset.sha256 {
            return Err(Error::Conflict);
        }
        read_asset(store, &Asset::from(item)).ok_or(Error::Corrupt)?;
        return Ok(item.clone());
    }
    let mut next = old.clone();
    if !next.packs.iter().any(|pack| pack.manifest.id == LOCAL_PACK) {
        next.packs.push(local_default());
    }
    let pack = next
        .packs
        .iter_mut()
        .find(|pack| pack.manifest.id == LOCAL_PACK)
        .ok_or(Error::NotFound)?;
    if !pack.manifest.categories.contains_key(DEFAULT_CATEGORY) {
        let category = local_default()
            .manifest
            .categories
            .remove(DEFAULT_CATEGORY)
            .ok_or(Error::Corrupt)?;
        pack.manifest
            .categories
            .insert(DEFAULT_CATEGORY.into(), category);
    }
    let item = Item {
        name,
        file: asset.file.clone(),
        bytes: asset.bytes,
        sha256: asset.sha256.clone(),
        at: now(),
        tags: Vec::new(),
        id: operation.into(),
        pack_id: LOCAL_PACK.into(),
        category: DEFAULT_CATEGORY.into(),
        understanding: None,
        generated: None,
        reference_only: true,
        disabled: false,
        state_revision: 0,
        plugin_owner: None,
        source_url: None,
    };
    next.items.push(item.clone());
    if !current() {
        return Err(Error::RevisionConflict);
    }
    publish_iter_locked(store, &old, &mut next, [Ok((&asset, bytes))])?;
    Ok(item)
}

pub(super) fn protect_pins(store: &Store, old: &Library, next: &Library) -> Result<(), Error> {
    let removed: HashSet<_> = old
        .items
        .iter()
        .filter(|item| !next.items.contains(item))
        .map(|item| item.sha256.as_str())
        .collect();
    if removed.is_empty() {
        return Ok(());
    }
    let pins = crate::notify::llm::characters::assets::pins(store)
        .map_err(|_| invalid("角色引用暂不可核对，请稍后重试"))?;
    let affected: Vec<_> = pins
        .iter()
        .filter(|pin| {
            removed.contains(pin.sha256.as_str())
                && !crate::notify::llm::characters::assets::pin_present(store, next, pin)
        })
        .collect();
    if affected.is_empty() {
        return Ok(());
    }
    let names = affected
        .iter()
        .take(4)
        .map(|pin| pin.characters.join(" / "))
        .collect::<Vec<_>>()
        .join("、");
    Err(invalid(&format!(
        "图片仍用于角色参考：{names}。请先停用或移除对应角色关联，再删除图库素材"
    )))
}
