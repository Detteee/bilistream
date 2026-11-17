use crate::notify::assistant_operations as operations;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use super::*;
use crate::notify::llm::knowledge::replication::valid_receipt as valid_digest;
use crate::storage::Store;

const CACHE_FILES_BYTES: u64 = 32 * 1024 * 1024;
const MAX_CACHE_SLOTS: usize = 16;
const CACHE_DIRECTORY: &str = "assistant-plugin-catalogues";

struct Cached {
    path: PathBuf,
    descriptor: String,
    catalogue: Arc<Catalogue>,
    health: SourceHealth,
    encoded_bytes: usize,
    file_version: (u64, Option<std::time::SystemTime>),
}

static CACHES: LazyLock<Mutex<Vec<Cached>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static REFRESHING: LazyLock<Mutex<BTreeSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(BTreeSet::new()));

struct Refreshing(PathBuf);

impl Drop for Refreshing {
    fn drop(&mut self) {
        REFRESHING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.0);
    }
}

fn path(store: &Store, descriptor: &SourceDescriptor) -> PathBuf {
    store.data_dir().join(CACHE_DIRECTORY).join(format!(
        "{}.json",
        operations::hash_json(&(&descriptor.id, &descriptor.base_url))
    ))
}

fn health(catalogue: &Catalogue) -> SourceHealth {
    SourceHealth {
        ok: true,
        cached: true,
        fetched_at: Some(catalogue.fetched_at),
        refreshed_at: None,
        error: None,
    }
}

fn memory(
    path: &Path,
    descriptor: &str,
    file_version: &(u64, Option<std::time::SystemTime>),
) -> Option<(Arc<Catalogue>, SourceHealth)> {
    CACHES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .find(|entry| {
            entry.path == path
                && entry.descriptor == descriptor
                && &entry.file_version == file_version
        })
        .map(|entry| (Arc::clone(&entry.catalogue), entry.health.clone()))
}

fn publish(
    path: PathBuf,
    catalogue: Arc<Catalogue>,
    source_health: SourceHealth,
    encoded_bytes: usize,
    file_version: (u64, Option<std::time::SystemTime>),
) {
    let replaced = {
        let mut entries = CACHES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let index = entries.iter().position(|entry| entry.path == path);
        let replaced = index.map(|index| entries.remove(index));
        let mut evicted = Vec::new();
        while !entries.is_empty()
            && (entries.len() >= MAX_CACHE_SLOTS
                || entries
                    .iter()
                    .map(|entry| entry.encoded_bytes)
                    .sum::<usize>()
                    .saturating_add(encoded_bytes)
                    > CACHE_FILES_BYTES as usize)
        {
            evicted.push(entries.remove(0));
        }
        entries.push(Cached {
            path,
            descriptor: catalogue.descriptor_digest.clone(),
            catalogue,
            health: source_health,
            encoded_bytes,
            file_version,
        });
        (replaced, evicted)
    };
    drop(replaced);
}

fn load(
    store: &Store,
    descriptor: &SourceDescriptor,
) -> Result<(Arc<Catalogue>, SourceHealth), Error> {
    descriptor
        .validate()
        .map_err(|_| Error::Invalid("插件来源声明无效"))?;
    let path = path(store, descriptor);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Err(Error::Invalid("作品缓存不是普通文件")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(Error::NotFound),
        Err(error) => return Err(error.into()),
    };
    let file_version = (metadata.len(), metadata.modified().ok());
    if let Some(value) = memory(&path, &descriptor.digest(), &file_version) {
        return Ok(value);
    }
    let mut file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(Error::NotFound),
        Err(error) => return Err(error.into()),
    };
    if file.metadata()?.len() > MAX_CATALOGUE_BYTES as u64 {
        return Err(Error::Capacity("作品缓存超过容量上限"));
    }
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_CATALOGUE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CATALOGUE_BYTES {
        return Err(Error::Capacity("作品缓存超过容量上限"));
    }
    let catalogue: Catalogue =
        serde_json::from_slice(&bytes).map_err(|_| Error::Invalid("作品缓存损坏，请刷新来源"))?;
    validate_cached(&catalogue, descriptor)?;
    let source_health = health(&catalogue);
    let catalogue = Arc::new(catalogue);
    publish(
        path,
        Arc::clone(&catalogue),
        source_health.clone(),
        bytes.len(),
        file_version,
    );
    Ok((catalogue, source_health))
}

fn validate_cached(catalogue: &Catalogue, descriptor: &SourceDescriptor) -> Result<(), Error> {
    if catalogue.descriptor_digest != descriptor.digest()
        || catalogue.works.len() > MAX_WORKS
        || !valid_digest(&catalogue.stamp)
        || catalogue.stamp != catalogue_digest(catalogue)
        || catalogue.types.is_empty()
        || catalogue.types.len() > 64
        || catalogue.characters.is_empty()
        || catalogue.characters.len() > 256
    {
        return Err(Error::Invalid("作品缓存来源或容量无效"));
    }
    let types = catalogue
        .types
        .iter()
        .map(|value| value.id.as_str())
        .collect::<BTreeSet<_>>();
    let characters = catalogue
        .characters
        .iter()
        .map(|value| value.id.as_str())
        .collect::<BTreeSet<_>>();
    if types.len() != catalogue.types.len()
        || characters.len() != catalogue.characters.len()
        || catalogue
            .types
            .iter()
            .chain(&catalogue.characters)
            .any(|value| !token(&value.id, 64) || !text(&value.name, 128, false))
    {
        return Err(Error::Invalid("作品缓存分类无效"));
    }
    let mut seen = BTreeSet::new();
    let mut slugs = BTreeSet::new();
    for work in &catalogue.works {
        work.validate(descriptor)?;
        if !seen.insert(&work.id)
            || !slugs.insert(&work.slug)
            || work.types.iter().any(|kind| !types.contains(kind.as_str()))
            || work
                .source_character_ids
                .iter()
                .any(|role| !characters.contains(role.as_str()))
        {
            return Err(Error::Invalid("作品缓存包含重复或未知分类"));
        }
    }
    Ok(())
}

fn record_failure(store: &Store, descriptor: &SourceDescriptor, problem: &Error) -> SourceHealth {
    let path = path(store, descriptor);
    let mut entries = CACHES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(entry) = entries
        .iter_mut()
        .find(|entry| entry.path == path && entry.descriptor == descriptor.digest())
    {
        entry.health.ok = false;
        entry.health.cached = true;
        entry.health.refreshed_at = Some(crate::storage::now());
        entry.health.error = Some(problem.to_string());
        return entry.health.clone();
    }
    SourceHealth {
        ok: false,
        cached: false,
        fetched_at: None,
        refreshed_at: Some(crate::storage::now()),
        error: Some(problem.to_string()),
    }
}

fn save(
    store: &Store,
    descriptor: &SourceDescriptor,
    catalogue: Catalogue,
) -> Result<SourceHealth, Error> {
    let path = path(store, descriptor);
    let root = path.parent().ok_or(Error::Invalid("作品缓存目录无效"))?;
    fs::create_dir_all(root)?;
    let bytes = serde_json::to_vec(&catalogue).map_err(|_| Error::Invalid("作品缓存无法编码"))?;
    if bytes.len() > MAX_CATALOGUE_BYTES {
        return Err(Error::Capacity("规范化目录超过缓存容量"));
    }
    let previous = fs::metadata(&path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if previous.saturating_add(bytes.len() as u64) > CACHE_FILES_BYTES {
        return Err(Error::Capacity("来源缓存与暂存总量超过 32 MiB"));
    }
    crate::config::write_file_atomic(&path, &bytes)?;
    #[cfg(unix)]
    fs::File::open(root)?.sync_all()?;
    let source_health = SourceHealth {
        ok: true,
        cached: true,
        fetched_at: Some(catalogue.fetched_at),
        refreshed_at: Some(catalogue.fetched_at),
        error: None,
    };
    let metadata = fs::metadata(&path)?;
    let file_version = (metadata.len(), metadata.modified().ok());
    publish(
        path,
        Arc::new(catalogue),
        source_health.clone(),
        bytes.len(),
        file_version,
    );
    Ok(source_health)
}

#[cfg(test)]
pub(crate) fn cache_fixture(
    store: &Store,
    descriptor: &SourceDescriptor,
    bytes: &[u8],
) -> Result<String, Error> {
    let catalogue = parse_catalogue(descriptor, bytes, crate::storage::now())?;
    let stamp = catalogue.stamp.clone();
    save(store, descriptor, catalogue)?;
    Ok(stamp)
}

async fn fetch(descriptor: &SourceDescriptor) -> Result<Vec<u8>, Error> {
    let client = crate::plugins::http::public_media_client()
        .map_err(|_| Error::Unavailable("目录下载连接未建立".into()))?;
    let response = client
        .get(&descriptor.catalogue_url)
        .header(reqwest::header::USER_AGENT, "bilistream-character-source/1")
        .send()
        .await
        .map_err(|error| {
            Error::Unavailable(if error.is_timeout() {
                "作品来源下载超时，请重试".into()
            } else {
                "无法连接作品来源，请重试".into()
            })
        })?;
    if !response.status().is_success() {
        return Err(Error::Unavailable(format!(
            "作品来源返回 HTTP {}",
            response.status().as_u16()
        )));
    }
    crate::plugins::http::response_bytes_limited(response, MAX_CATALOGUE_BYTES)
        .await
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::InvalidData {
                Error::Capacity("作品目录超过 16 MiB，已保留原缓存")
            } else {
                Error::Unavailable("作品目录下载中断，已保留原缓存".into())
            }
        })
}

pub(crate) async fn refresh(
    store: Arc<Store>,
    descriptor: SourceDescriptor,
) -> Result<SourceHealth, Error> {
    descriptor
        .validate()
        .map_err(|_| Error::Invalid("插件来源声明无效"))?;
    let path = path(&store, &descriptor);
    {
        let mut running = REFRESHING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if running.len() >= MAX_CACHE_SLOTS || !running.insert(path.clone()) {
            return Err(Error::Busy);
        }
    }
    let owner = Refreshing(path);
    let bytes = match fetch(&descriptor).await {
        Ok(bytes) => bytes,
        Err(error) => {
            record_failure(&store, &descriptor, &error);
            return Err(error);
        }
    };
    let capture_store = Arc::clone(&store);
    let capture_descriptor = descriptor.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _owner = owner;
        let catalogue = parse_catalogue(&capture_descriptor, &bytes, crate::storage::now())?;
        save(&capture_store, &capture_descriptor, catalogue)
    })
    .await
    .map_err(|_| Error::Unavailable("目录处理未完成，请重新读取".into()))?;
    if let Err(error) = &result {
        record_failure(&store, &descriptor, error);
    }
    result
}

pub(crate) async fn browse(
    store: Arc<Store>,
    descriptor: SourceDescriptor,
    query: ArtworkQuery,
    namespace: String,
    force_refresh: bool,
) -> Result<ArtworkPage, Error> {
    let capture_store = Arc::clone(&store);
    let capture_descriptor = descriptor.clone();
    let cached = tokio::task::spawn_blocking(move || load(&capture_store, &capture_descriptor))
        .await
        .map_err(|_| Error::Unavailable("目录读取未完成".into()))?;
    if force_refresh || cached.is_err() {
        if let Err(error) = refresh(Arc::clone(&store), descriptor.clone()).await {
            if cached.is_err() {
                return Err(error);
            }
        }
    }
    tokio::task::spawn_blocking(move || {
        let (catalogue, source_health) = load(&store, &descriptor)?;
        page(&catalogue, &query, &namespace, source_health)
    })
    .await
    .map_err(|_| Error::Unavailable("作品查询未完成".into()))?
}

pub(crate) fn cached_detail(
    store: &Store,
    descriptor: &SourceDescriptor,
    work_id: &str,
    catalogue_stamp: &str,
) -> Result<ArtworkDetail, Error> {
    let (catalogue, source_health) = load(store, descriptor)?;
    if catalogue.stamp != catalogue_stamp {
        return Err(Error::Changed);
    }
    let work = catalogue
        .works
        .iter()
        .find(|work| work.id == work_id)
        .cloned()
        .ok_or(Error::NotFound)?;
    Ok(ArtworkDetail {
        work,
        catalogue_stamp: catalogue.stamp.clone(),
        source_health,
    })
}

pub(crate) fn cached_work(
    store: &Store,
    descriptor: &SourceDescriptor,
    work_id: &str,
    catalogue_stamp: &str,
    work_digest: &str,
) -> Result<Work, Error> {
    let detail = cached_detail(store, descriptor, work_id, catalogue_stamp)?;
    if detail.work.work_digest != work_digest {
        return Err(Error::Changed);
    }
    Ok(detail.work)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;

    #[test]
    fn persisted_catalogue_and_exact_work_survive_memory_eviction_with_failed_refresh_health() {
        let fixture = TestStore::new("plugin-catalogue-cache");
        let descriptor = super::super::tests::descriptor();
        let bytes = serde_json::to_vec(&super::super::tests::fixture(30)).unwrap();
        let catalogue = parse_catalogue(&descriptor, &bytes, 123).unwrap();
        let stamp = catalogue.stamp.clone();
        let expected = catalogue.works[29].clone();
        save(&fixture.1, &descriptor, catalogue).unwrap();
        let failure = Error::Unavailable("来源超时".into());
        let failed = record_failure(&fixture.1, &descriptor, &failure);
        assert!(!failed.ok && failed.cached);
        assert_eq!(failed.fetched_at, Some(123));
        assert_eq!(
            cached_work(
                &fixture.1,
                &descriptor,
                &expected.id,
                &stamp,
                &expected.work_digest
            )
            .unwrap(),
            expected
        );
        assert!(matches!(
            cached_work(
                &fixture.1,
                &descriptor,
                &expected.id,
                &stamp,
                &"0".repeat(64)
            ),
            Err(Error::Changed)
        ));
        assert!(parse_catalogue(&descriptor, b"broken", 456).is_err());
        let cached = load(&fixture.1, &descriptor).unwrap();
        assert_eq!(cached.0.stamp, stamp);
        assert_eq!(cached.0.works.len(), 30);
        let path = path(&fixture.1, &descriptor);
        CACHES.lock().unwrap().retain(|entry| entry.path != path);
        let restored = cached_detail(&fixture.1, &descriptor, &expected.id, &stamp).unwrap();
        assert_eq!(restored.work, expected);
        assert_eq!(restored.source_health.fetched_at, Some(123));
    }
}
