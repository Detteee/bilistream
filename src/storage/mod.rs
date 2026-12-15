//! Installation-local data. Secrets are encrypted before SQLite sees them.
mod crypto;
mod documents;
pub mod paths;
#[cfg(any(target_os = "linux", test))]
mod restart;
pub(crate) use documents::reject_legacy_channels;
pub(crate) use documents::validate as validate_document;
#[cfg(target_os = "linux")]
pub(crate) use restart::install_restart_lock;

use crypto::Key;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_DOCUMENT_BYTES: usize = 32 * 1024 * 1024;
const MAX_BACKUP_BYTES: usize = 128 * 1024 * 1024;
const SUPPORTED_SCHEMA_VERSION: u32 = 4;
// Every first protocol write must exclude binaries which do not enforce its hold.
const MANAGED_RECORDS: &[&str] = &[
    "cluster-identity",
    "cluster-membership",
    "cluster-local",
    "cluster-operations",
];
/// The document ids this installation can hold.
///
/// They keep their file-era spelling on purpose: the id is bound into the
/// encryption context and appears in backup exports, so renaming one is a data
/// migration, not a rename. No file by these names exists — the payload lives
/// in the `documents` table.
pub const NAMES: &[&str] = &[
    "config.json",
    "cookies.json",
    "channels.json",
    "areas.json",
    "cookies.txt",
    "invalid_words.txt",
    "youtube_quota.json",
    "youtube_golive_hours.json",
    "warning_exempt_cooldown.json",
];

/// Document ids an older build may still hold or put in a backup, which this
/// build never reads. A restore accepts and drops them; a leftover stored copy
/// is left untouched and never exported (only [`NAMES`] are).
pub(crate) const RETIRED_NAMES: &[&str] = &["niconico_cookies.txt"];

#[derive(Clone, Serialize, Deserialize)]
pub struct Document {
    pub value: Value,
    pub revision: u64,
    pub updated_at: u64,
    #[serde(skip)]
    pub(crate) predecessor: Option<u64>,
}

/// One atomic observation of a fixed set of committed document revisions.
/// Bodies are cloned only when the caller's previous revisions differ.
pub(crate) struct DocumentSnapshot<const N: usize> {
    pub revisions: [Option<u64>; N],
    pub documents: HashMap<String, Document>,
}

type Cache = Arc<RwLock<HashMap<String, Document>>>;
type Job = Box<dyn FnOnce(&mut Connection, &Key, &str, &Cache) + Send>;

pub struct Store {
    data_dir: PathBuf,
    runtime_dir: PathBuf,
    cache: Cache,
    sender: Mutex<Option<mpsc::SyncSender<Job>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    knowledge_connection: Mutex<Option<Connection>>,
    _instance: InstanceLock,
    restart_paused: AtomicBool,
}

struct InstanceLock(File);
impl Drop for InstanceLock {
    fn drop(&mut self) {
        // A concurrent fork can temporarily inherit the descriptor before exec.
        // Explicitly release the lock on initialization failure and shutdown.
        let _ = self.0.unlock();
    }
}

fn sql_error(error: rusqlite::Error) -> io::Error {
    // SQL errors never include bound parameters/secret payloads.
    io::Error::other(format!("本地数据库操作失败：{error}"))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn sensitive(name: &str) -> bool {
    !matches!(
        name,
        "channels.json"
            | "areas.json"
            | "invalid_words.txt"
            | "youtube_quota.json"
            | "youtube_golive_hours.json"
    )
}

fn context(id: &str, name: &str, revision: u64) -> Vec<u8> {
    format!("bilistream/v1/{id}/{name}/{revision}").into_bytes()
}

fn read_row(
    connection: &Connection,
    key: &Key,
    id: &str,
    name: &str,
) -> io::Result<Option<Document>> {
    let row: Option<(Vec<u8>, bool, u64, u64)> = connection
        .query_row(
            "SELECT payload, encrypted, revision, updated_at FROM documents WHERE name=?1",
            [name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(sql_error)?;
    let Some((bytes, encrypted, revision, updated_at)) = row else {
        return Ok(None);
    };
    if encrypted != sensitive(name) {
        return Err(invalid("数据库加密标记不匹配"));
    }
    let bytes = if encrypted {
        crypto::open(key, &context(id, name, revision), &bytes)?
    } else {
        bytes
    };
    let value = serde_json::from_slice(&bytes).map_err(|_| invalid("数据库记录格式无效"))?;
    Ok(Some(Document {
        value,
        revision,
        updated_at,
        predecessor: None,
    }))
}

fn load_rows(
    connection: &Connection,
    key: &Key,
    id: &str,
) -> io::Result<HashMap<String, Document>> {
    let mut stmt = connection
        .prepare("SELECT name FROM documents")
        .map_err(sql_error)?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    let mut rows = HashMap::new();
    for name in names {
        if let Some(doc) = read_row(connection, key, id, &name)? {
            rows.insert(name, doc);
        }
    }
    Ok(rows)
}

pub struct Transaction<'a> {
    sql: rusqlite::Transaction<'a>,
    key: &'a Key,
    id: &'a str,
    changed: HashMap<String, Document>,
}

impl Transaction<'_> {
    // Bind the separate upload login to this installation without making it
    // part of a Store backup, the live account, or a cluster settings export.
    pub(crate) fn seal_upload_login(&self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        crypto::seal(self.key, &context(self.id, "upload-login", 1), bytes)
    }

    pub(crate) fn open_upload_login(&self, bytes: &[u8]) -> io::Result<Vec<u8>> {
        crypto::open(self.key, &context(self.id, "upload-login", 1), bytes)
    }

    /// Upgrade in the same FULL-sync transaction as the first identity or hold.
    /// SQLite rolls the PRAGMA back together with the documents on failure.
    pub fn require_managed_schema(&mut self) -> io::Result<()> {
        self.require_schema(2)
    }

    /// A signed bounded-stop promise must survive restart without an older
    /// binary reusing the identity while ignoring the execution watchdog.
    pub fn require_fencing_schema(&mut self) -> io::Result<()> {
        self.require_schema(3)
    }

    fn require_schema(&mut self, minimum: u32) -> io::Result<()> {
        let current: u32 = self
            .sql
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(sql_error)?;
        if current < minimum {
            self.sql
                .pragma_update(None, "user_version", minimum)
                .map_err(sql_error)?;
        }
        Ok(())
    }

    pub fn read(&self, name: &str) -> io::Result<Option<Document>> {
        read_row(&self.sql, self.key, self.id, name)
    }

    /// Change detection inside a transaction does not need to decrypt and
    /// deserialize a potentially large document body.
    pub fn revision(&self, name: &str) -> io::Result<Option<u64>> {
        self.sql
            .query_row(
                "SELECT revision FROM documents WHERE name=?1",
                [name],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_error)
    }

    pub fn write(&mut self, name: &str, value: Value) -> io::Result<u64> {
        self.write_at(name, value, now())
    }

    pub fn write_at(&mut self, name: &str, value: Value, updated_at: u64) -> io::Result<u64> {
        if name.len() > 128 || name.contains(['/', '\\', '\0']) {
            return Err(invalid("数据记录名称无效"));
        }
        let bytes = serde_json::to_vec(&value).map_err(|_| invalid("数据记录格式无效"))?;
        if bytes.len() > MAX_DOCUMENT_BYTES {
            return Err(invalid("数据记录过大"));
        }
        if MANAGED_RECORDS.contains(&name) {
            self.require_managed_schema()?;
        }
        if name == "cluster-handoff" {
            self.require_schema(4)?;
        }
        let revision: u64 = self.sql.query_row("UPDATE meta SET value=CAST(value AS INTEGER)+1 WHERE name='revision' RETURNING CAST(value AS INTEGER)", [], |r| r.get(0)).map_err(sql_error)?;
        let encrypted = sensitive(name);
        let payload = if encrypted {
            crypto::seal(self.key, &context(self.id, name, revision), &bytes)?
        } else {
            bytes
        };
        self.sql.execute("INSERT INTO documents(name,payload,encrypted,revision,updated_at) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(name) DO UPDATE SET payload=excluded.payload, encrypted=excluded.encrypted, revision=excluded.revision, updated_at=excluded.updated_at", params![name, payload, encrypted, revision, updated_at]).map_err(sql_error)?;
        self.changed.insert(
            name.to_owned(),
            Document {
                value,
                revision,
                updated_at,
                predecessor: None,
            },
        );
        Ok(revision)
    }

    pub fn compare_exchange(&mut self, name: &str, expected: u64, value: Value) -> io::Result<u64> {
        let current = self.revision(name)?.unwrap_or(0);
        if current != expected {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "内容已更新，请刷新后重试",
            ));
        }
        self.write(name, value)
    }
}

impl Store {
    /// Open (creating when needed) the document store.
    ///
    /// There is no import from a pre-SQL data directory any more: a legacy
    /// directory beside the executable is simply ignored. An installation that
    /// still holds JSON files must be upgraded through a build that imports
    /// them, once.
    pub fn open(data_dir: PathBuf, key_file: PathBuf) -> io::Result<Arc<Self>> {
        if std::path::absolute(&key_file)?.starts_with(std::path::absolute(&data_dir)?) {
            return Err(invalid("密钥文件必须在数据库目录之外"));
        }
        paths::private_dir(&data_dir)?;
        let lock_path = data_dir.join("instance.lock");
        #[cfg(target_os = "linux")]
        let inherited = restart::take_restart_lock(&data_dir)?;
        #[cfg(not(target_os = "linux"))]
        let inherited: Option<File> = None;
        let instance = match inherited {
            Some(file) => file,
            None => match paths::create_private(&lock_path) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&lock_path)?,
                Err(e) => return Err(e),
            },
        };
        instance
            .try_lock()
            .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "此数据目录已有程序在运行"))?;
        let instance = InstanceLock(instance);
        let db_path = data_dir.join("bilistream.db");
        let existing = db_path.try_exists()?;
        let key = paths::load_key(&key_file, existing)?;
        if !existing {
            drop(paths::create_private(&db_path)?);
        }
        let mut connection = Connection::open(&db_path).map_err(sql_error)?;
        connection
            .busy_timeout(Duration::from_secs(5))
            .map_err(sql_error)?;
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY;").map_err(sql_error)?;
        let version: u32 = connection
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(sql_error)?;
        if version > SUPPORTED_SCHEMA_VERSION {
            return Err(invalid("数据库由更新版本创建，请升级程序"));
        }
        connection.execute_batch("CREATE TABLE IF NOT EXISTS meta(name TEXT PRIMARY KEY,value TEXT NOT NULL); CREATE TABLE IF NOT EXISTS documents(name TEXT PRIMARY KEY,payload BLOB NOT NULL,encrypted INTEGER NOT NULL,revision INTEGER NOT NULL,updated_at INTEGER NOT NULL); INSERT OR IGNORE INTO meta VALUES('revision','0');").map_err(sql_error)?;
        if version == 0 {
            connection
                .execute_batch("PRAGMA user_version=1")
                .map_err(sql_error)?;
        }
        let stored_id: Option<String> = connection
            .query_row("SELECT value FROM meta WHERE name='id'", [], |r| r.get(0))
            .optional()
            .map_err(sql_error)?;
        let id = match stored_id {
            Some(id) => id,
            None => paths::hex(&crypto::random::<16>()?),
        };
        connection
            .execute("INSERT OR IGNORE INTO meta VALUES('id',?1)", [&id])
            .map_err(sql_error)?;
        let check: Option<String> = connection
            .query_row("SELECT value FROM meta WHERE name='key_check'", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(sql_error)?;
        use base64::Engine;
        if let Some(check) = check {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(check)
                .map_err(|_| invalid("密钥校验记录无效"))?;
            if crypto::open(&key, id.as_bytes(), &bytes)? != b"bilistream-storage-key" {
                return Err(invalid("数据库密钥不匹配"));
            }
        } else {
            let check = crypto::seal(&key, id.as_bytes(), b"bilistream-storage-key")?;
            connection
                .execute(
                    "INSERT INTO meta VALUES('key_check',?1)",
                    [base64::engine::general_purpose::STANDARD.encode(check)],
                )
                .map_err(sql_error)?;
        }
        if !existing {
            // First-run default, not a migration: the player filter reads this
            // document and the settings page reports "过滤词不可用" when absent.
            connection
                .execute(
                    "INSERT OR IGNORE INTO documents(name,payload,encrypted,revision,updated_at) VALUES('invalid_words.txt',?1,0,0,?2)",
                    params![
                        serde_json::to_vec(&Value::String(String::new()))
                            .map_err(|_| invalid("默认文档无效"))?,
                        now()
                    ],
                )
                .map_err(sql_error)?;
        }
        let cache = Arc::new(RwLock::new(load_rows(&connection, &key, &id)?));
        let runtime_dir = data_dir.join("runtime");
        paths::private_dir(&runtime_dir)?;
        crate::plugins::youtube_cookies::cleanup_stale(&runtime_dir);
        let (sender, receiver) = mpsc::sync_channel::<Job>(32);
        let worker_cache = Arc::clone(&cache);
        let worker = std::thread::Builder::new()
            .name("bilistream-storage".into())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    job(&mut connection, &key, &id, &worker_cache);
                }
                let _ = connection.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
            })?;
        let store = Arc::new(Self {
            data_dir,
            runtime_dir,
            cache,
            sender: Mutex::new(Some(sender)),
            worker: Mutex::new(Some(worker)),
            _instance: instance,
            restart_paused: AtomicBool::new(false),
            knowledge_connection: Mutex::new(None),
        });
        if !existing {
            // Materialize the initial identity once, before the new database
            // becomes visible. Ordinary reads never create or repair it.
            store.transaction(|tx| crate::notify::persona::initialize_tx(tx, now()))?;
            crate::notify::assistant_state::initialize_fresh(&store)?;
        } else {
            crate::notify::assistant_state::validate_existing(&store)?;
        }
        Ok(store)
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub(crate) fn retain_knowledge_connection(&self, connection: Connection) {
        let previous = self
            .knowledge_connection
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .replace(connection);
        drop(previous);
    }
    pub fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }

    pub fn read(&self, name: &str) -> io::Result<Option<Document>> {
        let cache = self
            .cache
            .read()
            .map_err(|_| io::Error::other("数据库缓存不可用"))?;
        Ok(cache.get(name).cloned())
    }

    pub fn revision(&self, name: &str) -> io::Result<Option<u64>> {
        Ok(self
            .cache
            .read()
            .map_err(|_| io::Error::other("数据库缓存不可用"))?
            .get(name)
            .map(|doc| doc.revision))
    }

    pub(crate) fn revisions<const N: usize>(
        &self,
        names: &[&str; N],
    ) -> io::Result<[Option<u64>; N]> {
        let cache = self
            .cache
            .read()
            .map_err(|_| io::Error::other("数据库缓存不可用"))?;
        Ok(names.map(|name| cache.get(name).map(|doc| doc.revision)))
    }

    pub fn read_many(&self, names: &[&str]) -> io::Result<HashMap<String, Document>> {
        let cache = self
            .cache
            .read()
            .map_err(|_| io::Error::other("数据库缓存不可用"))?;
        Ok(names
            .iter()
            .filter_map(|name| cache.get(*name).map(|doc| (name.to_string(), doc.clone())))
            .collect())
    }

    pub(crate) fn read_many_if_changed<const N: usize>(
        &self,
        names: &[&str; N],
        previous: Option<&[Option<u64>; N]>,
    ) -> io::Result<Option<DocumentSnapshot<N>>> {
        let cache = self
            .cache
            .read()
            .map_err(|_| io::Error::other("数据库缓存不可用"))?;
        let revisions = names.map(|name| cache.get(name).map(|doc| doc.revision));
        if previous == Some(&revisions) {
            return Ok(None);
        }
        Ok(Some(DocumentSnapshot {
            revisions,
            documents: names
                .iter()
                .filter_map(|name| cache.get(*name).map(|doc| (name.to_string(), doc.clone())))
                .collect(),
        }))
    }

    pub fn snapshot(&self) -> io::Result<HashMap<String, Document>> {
        Ok(self
            .cache
            .read()
            .map_err(|_| io::Error::other("数据库缓存不可用"))?
            .clone())
    }

    pub fn transaction<T, F>(&self, edit: F) -> io::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Transaction<'_>) -> io::Result<T> + Send + 'static,
    {
        let (reply, answer) = mpsc::sync_channel(1);
        let job: Job = Box::new(move |connection, key, id, cache| {
            let result = (|| {
                let sql = connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .map_err(sql_error)?;
                let mut tx = Transaction {
                    sql,
                    key,
                    id,
                    changed: HashMap::new(),
                };
                let value = edit(&mut tx)?;
                let changed = std::mem::take(&mut tx.changed);
                // This worker is the only cache writer. Reserve publication
                // storage before COMMIT, then let readers keep observing the
                // previous complete generation throughout FULL-sync disk I/O.
                cache
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .reserve(changed.len());
                let mut retired = Vec::with_capacity(changed.len());
                tx.sql.commit().map_err(sql_error)?;
                {
                    // Publication cannot fail after a successful commit. No
                    // caller callback runs under this lock; recover poison and
                    // publish the whole set before acknowledging the write.
                    let mut published = cache
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    for (name, mut doc) in changed {
                        doc.predecessor = published.get(&name).map(|previous| previous.revision);
                        if let Some(old) = published.insert(name, doc) {
                            retired.push(old);
                        }
                    }
                    cache.clear_poison();
                }
                // Dropping large JSON documents must not delay cached reads.
                drop(retired);
                Ok(value)
            })();
            let _ = reply.send(result);
        });
        let sender = self
            .sender
            .lock()
            .map_err(|_| io::Error::other("数据库工作线程不可用"))?;
        if self.restart_paused.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "程序正在重启，请稍后重试",
            ));
        }
        sender
            .as_ref()
            .ok_or_else(|| io::Error::other("数据库已关闭"))?
            .send(job)
            .map_err(|_| io::Error::other("数据库工作线程已停止"))?;
        drop(sender);
        answer
            .recv()
            .map_err(|_| io::Error::other("数据库事务未完成"))?
    }

    pub fn write(&self, name: &str, value: Value) -> io::Result<u64> {
        let name = name.to_owned();
        self.transaction(move |tx| tx.write(&name, value))
    }

    pub fn compare_exchange(&self, name: &str, expected: u64, value: Value) -> io::Result<u64> {
        let name = name.to_owned();
        self.transaction(move |tx| tx.compare_exchange(&name, expected, value))
    }

    pub fn export_backup(&self, password: &str) -> io::Result<Vec<u8>> {
        let snapshot = self.portable_snapshot()?;
        let bytes = serde_json::to_vec(&snapshot).map_err(|_| invalid("无法生成备份"))?;
        crypto::export(password, &bytes)
    }

    pub fn restore_backup(&self, password: &str, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() > MAX_BACKUP_BYTES {
            return Err(invalid("备份文件过大"));
        }
        let plain = crypto::restore(password, bytes)?;
        let mut docs: HashMap<String, Document> =
            serde_json::from_slice(&plain).map_err(|_| invalid("备份内容无效"))?;
        docs.retain(|name, _| !RETIRED_NAMES.contains(&name.as_str()));
        for (name, doc) in &docs {
            documents::validate(name, &doc.value)?;
        }
        self.transaction(move |tx| {
            let protected = MANAGED_RECORDS.iter().try_fold(false, |found, name| {
                Ok::<_, io::Error>(tx.read(name)?.is_some() || found)
            })?;
            if protected {
                let local = tx.read("cluster-local")?;
                let lifecycle = local.as_ref().and_then(|d| d.value["lifecycle"].as_str());
                // Unknown or incomplete state fails closed. Pairing/managed may
                // have a prepared reservation even before config exists.
                if !matches!(lifecycle, Some("join_ready" | "left" | "incompatible_held"))
                    || tx.read("cluster-operations")?.is_some()
                    || tx.read("cluster-membership")?.is_some()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "集群正在运行或等待恢复，不能覆盖恢复备份",
                    ));
                }
            }
            if let Some(config) = docs.get_mut("config.json") {
                // An old backup carries no membership records. Sanitize before
                // publishing it, even when this running destination initialized
                // while empty: neither downgrade nor export may revive its peers.
                if protected || config.value["cluster"]["enabled"] == true {
                    sanitize_unjoined_config(&mut config.value)?;
                }
            }
            // Restore only into an unused installation. Live replacement would
            // race active refreshes/streams and is deliberately not exposed.
            if tx.read("config.json")?.is_some() || tx.read("cookies.json")?.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "请在空的数据目录中恢复备份",
                ));
            }
            for (name, doc) in docs {
                tx.write_at(&name, doc.value, doc.updated_at)?;
            }
            // Backups never carry notify records (not in NAMES), but the
            // target may hold an older plain `notify-config`: seal its openid
            Ok(())
        })
    }

    fn portable_snapshot(&self) -> io::Result<HashMap<String, Document>> {
        let (mut snapshot, protected) = {
            let cache = self
                .cache
                .read()
                .map_err(|_| io::Error::other("数据库缓存不可用"))?;
            let protected = MANAGED_RECORDS.iter().any(|name| cache.contains_key(*name));
            let selected: HashMap<String, Document> = NAMES
                .iter()
                .filter_map(|name| cache.get(*name).map(|doc| (name.to_string(), doc.clone())))
                .collect();
            (selected, protected)
        };
        if let Some(config) = snapshot.get_mut("config.json") {
            if protected || config.value["cluster"]["enabled"] == true {
                sanitize_unjoined_config(&mut config.value)?;
            }
        }
        // Internal records were never cloned into the portable snapshot.
        Ok(snapshot)
    }
}

/// Sanitize a copy only: never change the source installation's streaming choices.
fn sanitize_unjoined_config(config: &mut Value) -> io::Result<()> {
    let object = config
        .as_object_mut()
        .ok_or_else(|| invalid("配置格式无效"))?;
    for platform in ["youtube", "twitch", "niconico"] {
        let settings = object
            .entry(platform)
            .or_insert_with(|| serde_json::json!({}));
        settings
            .as_object_mut()
            .ok_or_else(|| invalid("配置格式无效"))?
            .insert("enable_monitor".into(), Value::Bool(false));
    }
    let priority = object
        .entry("priority_channel")
        .or_insert_with(|| serde_json::json!({}));
    let priority = priority
        .as_object_mut()
        .ok_or_else(|| invalid("配置格式无效"))?;
    priority.insert("enabled".into(), Value::Bool(false));
    priority.insert("auto_restart".into(), Value::Bool(false));
    let cluster = object
        .entry("cluster")
        .or_insert_with(|| serde_json::json!({}));
    let cluster = cluster
        .as_object_mut()
        .ok_or_else(|| invalid("配置格式无效"))?;
    cluster.insert("enabled".into(), Value::Bool(false));
    cluster.insert("peers".into(), serde_json::json!([]));
    for field in ["node_id", "node_name", "public_api_url"] {
        cluster.insert(field.into(), Value::String(String::new()));
    }
    let public = cluster
        .entry("public_status")
        .or_insert_with(|| serde_json::json!({}));
    public
        .as_object_mut()
        .ok_or_else(|| invalid("配置格式无效"))?
        .insert("node_id".into(), Value::String(String::new()));
    Ok(())
}

impl Drop for Store {
    fn drop(&mut self) {
        self.sender
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(worker) = self
            .worker
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            let _ = worker.join();
        }
    }
}

static GLOBAL: OnceLock<Arc<Store>> = OnceLock::new();
static INITIALIZING: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) fn install_test_store(store: Arc<Store>) {
    assert!(
        GLOBAL.set(store).is_ok(),
        "isolated process Store already initialized"
    );
}

pub fn global() -> io::Result<Arc<Store>> {
    if let Some(store) = GLOBAL.get() {
        return Ok(Arc::clone(store));
    }
    let _guard = INITIALIZING
        .lock()
        .map_err(|_| io::Error::other("数据库初始化不可用"))?;
    if let Some(store) = GLOBAL.get() {
        return Ok(Arc::clone(store));
    }
    #[cfg(not(test))]
    let (data, key) = paths::global_paths()?;
    #[cfg(test)]
    let (data, key) = {
        let root =
            std::env::temp_dir().join(format!("bilistream-unit-store-{}", std::process::id()));
        (root.join("data"), root.join("keys/master.key"))
    };
    let store = Store::open(data, key)?;
    let _ = GLOBAL.set(Arc::clone(&store));
    Ok(store)
}

pub fn cache_file(name: &str) -> io::Result<PathBuf> {
    if !matches!(name, "cover.jpg" | "pic_for_crop.jpg") {
        return Err(invalid("缓存文件名称无效"));
    }
    let directory = global()?.data_dir().join("cache");
    paths::private_dir(&directory)?;
    Ok(directory.join(name))
}

/// Read one document by its record id (e.g. `"areas.json"`).
pub fn read_document<T: serde::de::DeserializeOwned>(name: &str) -> io::Result<T> {
    let doc = global()?
        .read(name)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("尚未配置 {name}")))?;
    serde_json::from_value(doc.value).map_err(|_| invalid(&format!("{name} 数据格式无效")))
}

pub fn read_text(name: &str) -> io::Result<String> {
    read_document(name)
}
pub fn contains(name: &str) -> io::Result<bool> {
    Ok(global()?.revision(name)?.is_some())
}
/// Write one document by its record id (e.g. `"areas.json"`), returning the new revision.
pub fn write_document<T: Serialize>(name: &str, value: &T) -> io::Result<u64> {
    global()?.write(
        name,
        serde_json::to_value(value).map_err(|_| invalid("数据格式无效"))?,
    )
}

#[cfg(test)]
pub(crate) mod tests;
