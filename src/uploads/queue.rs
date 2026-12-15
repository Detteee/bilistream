#[cfg(test)]
use super::model::Platform;
use super::model::{Job, Phase, Settings, WEEK};
use super::network::{Network, Route, MAX_CHUNKS};
use crate::storage::{now, paths};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

#[derive(Clone)]
pub(crate) struct Queue {
    /// Stable location for the queue database and its attached network DB.
    pub directory: PathBuf,
    data_directory: PathBuf,
    media_directory: Arc<RwLock<Option<PathBuf>>>,
    media_device: Arc<RwLock<Option<u64>>>,
    preview: bool,
    connection: Arc<Mutex<Connection>>,
}

pub(crate) fn settings_error_message(error: &anyhow::Error) -> &'static str {
    match error.to_string().as_str() {
        "录像存储路径须为空或有效的绝对目录路径" => {
            "录像存储路径须为空或有效的绝对目录路径"
        }
        "录像存储路径不存在或不可用，请先挂载目录并确认服务有写入权限" => {
            "录像存储路径不存在或不可用，请先挂载目录并确认服务有写入权限"
        }
        "录像存储路径不存在或不是目录" => "录像存储路径不存在或不是目录",
        "录像存储路径不能是文件系统根目录" => "录像存储路径不能是文件系统根目录",
        "录像存储路径不能是应用数据目录" => "录像存储路径不能是应用数据目录",
        "演练录像存储路径无效" => "演练录像存储路径无效",
        "仍有录像任务或保留文件，完成或清理队列后再更改存储路径" => {
            "仍有录像任务或保留文件，完成或清理队列后再更改存储路径"
        }
        _ => "投稿设置保存失败，请检查存储路径和待处理录像",
    }
}

fn resolve_media_directory(
    data_directory: &Path,
    queue_directory: &Path,
    storage_path: &str,
    preview: bool,
) -> Result<PathBuf> {
    if storage_path.is_empty() {
        return Ok(queue_directory.to_path_buf());
    }

    let configured = Path::new(storage_path);
    ensure!(
        configured.is_absolute() && configured.parent().is_some(),
        "录像存储路径须为空或有效的绝对目录路径"
    );
    let root = std::fs::canonicalize(configured).map_err(|_| {
        anyhow::anyhow!("录像存储路径不存在或不可用，请先挂载目录并确认服务有写入权限")
    })?;
    ensure!(root.is_dir(), "录像存储路径不存在或不是目录");
    ensure!(root.parent().is_some(), "录像存储路径不能是文件系统根目录");
    let data_root = std::fs::canonicalize(data_directory)?;
    ensure!(root != data_root, "录像存储路径不能是应用数据目录");

    if preview {
        let preview_root = root.join("uploads-preview");
        std::fs::create_dir_all(&preview_root)?;
        let preview_root = std::fs::canonicalize(preview_root)?;
        ensure!(
            preview_root != data_root && preview_root.parent().is_some(),
            "演练录像存储路径无效"
        );
        Ok(preview_root)
    } else {
        Ok(root)
    }
}

#[cfg(unix)]
fn media_device(path: &Path) -> Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(std::fs::metadata(path)?.dev())
}

#[cfg(not(unix))]
fn media_device(_path: &Path) -> Result<u64> {
    Ok(0)
}

fn settings(db: &Connection) -> Result<Settings> {
    let data: String = db.query_row("SELECT settings FROM local", [], |r| r.get(0))?;
    Ok(serde_json::from_str(&data)?)
}

fn jobs(db: &Connection, recent: bool) -> Result<Vec<Job>> {
    let mut stmt = db.prepare(
        "SELECT data FROM jobs WHERE submitted IS NULL OR submitted >= ?1 ORDER BY rowid",
    )?;
    let cutoff = recent.then(|| now().saturating_sub(WEEK));
    let rows = stmt.query_map([cutoff], |r| r.get::<_, String>(0))?;
    rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
}

fn update(db: &Connection, job: &mut Job) -> Result<()> {
    let expected = job.revision;
    job.revision += 1;
    let updated = db.execute(
        "UPDATE jobs SET data=?1,submitted=?2,rev=?3 WHERE id=?4 AND rev=?5",
        params![
            serde_json::to_string(job)?,
            job.submitted_at,
            job.revision,
            job.key,
            expected
        ],
    )?;
    ensure!(updated == 1, "录像状态已变化，请刷新");
    Ok(())
}

fn recover(db: &Connection) -> Result<()> {
    for mut job in jobs(db, false)? {
        let old = job.phase;
        job.recover();
        if old != job.phase {
            update(db, &mut job)?;
        }
    }
    Ok(())
}

impl Queue {
    pub fn open(data_dir: &Path, preview: bool) -> Result<Self> {
        let directory = data_dir.join(if preview {
            "uploads-preview"
        } else {
            "uploads"
        });
        paths::private_dir(&directory)?;
        let db = Connection::open(directory.join("uploads.sqlite"))?;
        // Only network preferences follow SG between preview and live mode.
        let path = data_dir.join("upload-network.sqlite");
        db.execute(
            "ATTACH DATABASE ?1 AS net",
            [path
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("上传网络配置路径无效"))?],
        )?;
        db.execute_batch("PRAGMA journal_mode=WAL;
            CREATE TABLE IF NOT EXISTS local(id INTEGER PRIMARY KEY CHECK(id=1),settings TEXT NOT NULL,login BLOB);
            CREATE TABLE IF NOT EXISTS net.upload_network(
                id INTEGER PRIMARY KEY CHECK(id=1), revision INTEGER NOT NULL, line TEXT NOT NULL,
                zone TEXT NOT NULL, probe_version INTEGER NOT NULL, chunk_limit INTEGER NOT NULL);
            INSERT OR IGNORE INTO net.upload_network VALUES(1,0,'alia','cs',20221109,8);
            CREATE TABLE IF NOT EXISTS pending_ends(channel TEXT PRIMARY KEY,ended INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS jobs(id TEXT PRIMARY KEY,rev INTEGER NOT NULL,data TEXT NOT NULL,submitted INTEGER,cleaned INTEGER DEFAULT 0);
            CREATE INDEX IF NOT EXISTS jobs_submitted ON jobs(submitted);")?;
        db.execute(
            "INSERT OR IGNORE INTO local(id,settings) VALUES(1,?1)",
            [serde_json::to_string(&Settings::default())?],
        )?;
        let current_settings = settings(&db)?;
        let media_directory = resolve_media_directory(
            data_dir,
            &directory,
            &current_settings.storage_path,
            preview,
        )
        .ok();
        let media_device = media_directory
            .as_deref()
            .and_then(|directory| media_device(directory).ok());
        if media_directory.is_none() {
            tracing::warn!("录像存储路径不可用，下载和投稿已暂停");
        }
        recover(&db)?;
        Ok(Self {
            directory,
            data_directory: data_dir.to_path_buf(),
            media_directory: Arc::new(RwLock::new(media_directory)),
            media_device: Arc::new(RwLock::new(media_device)),
            preview,
            connection: Arc::new(Mutex::new(db)),
        })
    }

    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let connection = self.connection.clone();
        tokio::task::spawn_blocking(move || {
            let mut db = connection
                .lock()
                .map_err(|_| anyhow::anyhow!("队列不可用"))?;
            work(&mut db)
        })
        .await?
    }

    pub async fn snapshot(&self, recent: bool) -> Result<(Settings, Vec<Job>, bool)> {
        let (settings, jobs, legacy_login) = self
            .run(move |db| {
                Ok((
                    settings(db)?,
                    jobs(db, recent)?,
                    db.query_row("SELECT login IS NOT NULL FROM local", [], |r| r.get(0))?,
                ))
            })
            .await?;
        let selected_login = if self.preview {
            false
        } else {
            crate::storage::global()
                .ok()
                .map(|store| {
                    crate::bilibili_accounts::is_role_assigned(
                        &store,
                        crate::bilibili_accounts::Role::Upload,
                    )
                })
                .transpose()?
                .unwrap_or(false)
        };
        Ok((settings, jobs, legacy_login || selected_login))
    }

    pub async fn settings(&self) -> Result<Settings> {
        self.run(|db| settings(db)).await
    }

    pub fn job_directory(&self, key: &str) -> Result<PathBuf> {
        ensure!(
            !key.is_empty()
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
            "录像目录标识无效"
        );
        let root = self
            .media_directory
            .read()
            .map_err(|_| anyhow::anyhow!("录像存储路径不可用"))?
            .clone()
            .ok_or_else(|| anyhow::anyhow!("录像存储路径不可用，请检查挂载目录后重试"))?;
        ensure!(root.is_dir(), "录像存储路径不可用，请检查挂载目录后重试");
        let expected_device = self
            .media_device
            .read()
            .map_err(|_| anyhow::anyhow!("录像存储路径不可用"))?
            .ok_or_else(|| anyhow::anyhow!("录像存储路径不可用"))?;
        ensure!(
            media_device(&root)? == expected_device,
            "录像存储盘已卸载或发生变化"
        );
        Ok(root.join(key))
    }

    pub fn media_path_available(&self) -> bool {
        let directory = self
            .media_directory
            .read()
            .ok()
            .and_then(|path| path.clone());
        let expected_device = self.media_device.read().ok().and_then(|device| *device);
        directory
            .zip(expected_device)
            .is_some_and(|(path, device)| path.is_dir() && media_device(&path).ok() == Some(device))
    }

    pub async fn network(&self) -> Result<Network> {
        self.run(|db| {
            let network = db.query_row(
                "SELECT revision, line, zone, probe_version, chunk_limit
                 FROM net.upload_network WHERE id=1",
                [],
                |row| {
                    Ok(Network {
                        revision: row.get(0)?,
                        route: Route {
                            line: row.get(1)?,
                            zone: row.get(2)?,
                            probe_version: row.get(3)?,
                        },
                        limit: row.get(4)?,
                    })
                },
            )?;
            ensure!(
                (1..=MAX_CHUNKS).contains(&network.limit),
                "无效的分片并发数"
            );
            Ok(network)
        })
        .await
    }

    pub async fn save_network(&self, network: Network) -> Result<bool> {
        ensure!(
            (1..=MAX_CHUNKS).contains(&network.limit),
            "无效的分片并发数"
        );
        self.run(move |db| {
            let route = network.route;
            let updated = db.execute(
                "UPDATE net.upload_network SET revision=revision+1, line=?1, zone=?2,
                 probe_version=?3, chunk_limit=?4 WHERE id=1 AND revision=?5",
                params![
                    route.line,
                    route.zone,
                    route.probe_version,
                    network.limit,
                    network.revision
                ],
            )?;
            Ok(updated == 1)
        })
        .await
    }

    pub async fn recover(&self) -> Result<()> {
        self.run(|db| recover(db)).await
    }

    pub async fn source_ended(&self, channel: String, ended: u64) -> Result<()> {
        self.run(move |db| {
            db.execute("INSERT INTO pending_ends VALUES(?1, ?2) ON CONFLICT(channel) DO UPDATE SET ended=max(ended,excluded.ended)",params![channel,ended])?;
            Ok(())
        }).await
    }

    pub async fn pending_end(&self, channel: String) -> Result<Option<u64>> {
        self.run(move |db| {
            Ok(db
                .query_row(
                    "SELECT ended FROM pending_ends WHERE channel=?1 AND ended>=?2",
                    params![channel, now().saturating_sub(WEEK)],
                    |row| row.get(0),
                )
                .optional()?)
        })
        .await
    }

    pub async fn finish_scan(&self, channel: String, ended: u64, key: String) -> Result<()> {
        self.run(move |db| {
            let tx = db.transaction()?;
            let matched = tx.execute(
                "DELETE FROM pending_ends WHERE channel=?1 AND ended=?2",
                params![channel, ended],
            )?;
            if matched == 1 {
                let data: String =
                    tx.query_row("SELECT data FROM jobs WHERE id=?1", [key], |row| row.get(0))?;
                let mut job: Job = serde_json::from_str(&data)?;
                if job.channel == channel && job.phase == Phase::Waiting && job.next_check_at > 0 {
                    job.next_check_at = 0;
                    update(&tx, &mut job)?;
                }
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn save_settings(&self, mut config: Settings) -> Result<bool> {
        let data_directory = self.data_directory.clone();
        let queue_directory = self.directory.clone();
        let media_directory = Arc::clone(&self.media_directory);
        let media_device_state = Arc::clone(&self.media_device);
        let preview = self.preview;
        self.run(move |db| {
            let mut current_media = media_directory
                .write()
                .map_err(|_| anyhow::anyhow!("录像存储路径不可用"))?;
            let mut current_device = media_device_state
                .write()
                .map_err(|_| anyhow::anyhow!("录像存储路径不可用"))?;
            let tx = db.transaction()?;
            let current = settings(&tx)?;
            if current.revision != config.revision {
                return Ok(false);
            }

            let same_path = current.storage_path == config.storage_path;
            let next_storage = if same_path && (!config.enabled || current_media.is_some()) {
                // Keep the established device across ordinary edits. A missing
                // mount must still allow pausing the queue.
                None
            } else {
                let next_media = resolve_media_directory(
                    &data_directory,
                    &queue_directory,
                    &config.storage_path,
                    preview,
                )?;
                if !same_path && current_media.as_ref() != Some(&next_media) {
                    let unfinished: i64 =
                        tx.query_row("SELECT count(*) FROM jobs WHERE cleaned=0", [], |row| {
                            row.get(0)
                        })?;
                    ensure!(
                        unfinished == 0,
                        "仍有录像任务或保留文件，完成或清理队列后再更改存储路径"
                    );
                }
                let next_device = media_device(&next_media)?;
                Some((next_media, next_device))
            };

            config.revision += 1;
            tx.execute(
                "UPDATE local SET settings=?1",
                [serde_json::to_string(&config)?],
            )?;
            for mut job in jobs(&tx, false)? {
                if job.phase == Phase::Queued && !job.can_submit(&config) {
                    job.phase = Phase::Review;
                    update(&tx, &mut job)?;
                }
            }
            tx.commit()?;
            if let Some((next_media, next_device)) = next_storage {
                *current_media = Some(next_media);
                *current_device = Some(next_device);
            }
            Ok(true)
        })
        .await
    }

    pub async fn insert(&self, new: Vec<Job>) -> Result<usize> {
        self.run(move |db| {
            let tx = db.transaction()?;
            let mut count = 0;
            for job in new {
                count += tx.execute(
                    "INSERT INTO jobs(id,rev,data) VALUES(?1,0,?2) ON CONFLICT(id) DO NOTHING",
                    params![job.key, serde_json::to_string(&job)?],
                )?;
            }
            tx.commit()?;
            Ok(count)
        })
        .await
    }

    pub async fn get(&self, key: String) -> Result<Option<Job>> {
        self.run(move |db| {
            let data: Option<String> = db
                .query_row("SELECT data FROM jobs WHERE id=?1", [key], |r| r.get(0))
                .optional()?;
            Ok(data.map(|data| serde_json::from_str(&data)).transpose()?)
        })
        .await
    }

    pub async fn save(&self, job: &mut Job) -> Result<()> {
        let mut snapshot = job.clone();
        *job = self
            .run(move |db| {
                if snapshot.phase == Phase::Queued && !snapshot.can_submit(&settings(db)?) {
                    snapshot.phase = Phase::Review;
                }
                update(db, &mut snapshot)?;
                Ok(snapshot)
            })
            .await?;
        Ok(())
    }

    pub async fn begin_submission(&self, job: &mut Job) -> Result<()> {
        let mut snapshot = job.clone();
        *job = self
            .run(move |db| {
                ensure!(
                    snapshot.phase == Phase::Uploading && snapshot.can_submit(&settings(db)?),
                    "投稿已暂停"
                );
                snapshot.phase = Phase::Submitting;
                update(db, &mut snapshot)?;
                Ok(snapshot)
            })
            .await?;
        Ok(())
    }

    pub async fn save_login(&self, login: Vec<u8>) -> Result<()> {
        self.run(move |db| {
            db.execute("UPDATE local SET login=?1", [login])?;
            Ok(())
        })
        .await
    }

    pub async fn login(&self) -> Result<crate::config::Credentials> {
        if !self.preview {
            if let Ok(store) = crate::storage::global() {
                if let Some(credentials) = crate::bilibili_accounts::credentials_for_role(
                    &store,
                    crate::bilibili_accounts::Role::Upload,
                )? {
                    return Ok(credentials);
                }
            }
        }
        self.legacy_login().await
    }

    pub(crate) async fn legacy_login(&self) -> Result<crate::config::Credentials> {
        self.run(|db| {
            let sealed: Vec<u8> = db.query_row("SELECT login FROM local", [], |r| r.get(0))?;
            let login =
                crate::storage::global()?.transaction(move |tx| tx.open_upload_login(&sealed))?;
            Ok(serde_json::from_slice(&login)?)
        })
        .await
    }

    pub async fn cleanup(&self) -> Result<()> {
        let root = self
            .media_directory
            .read()
            .map_err(|_| anyhow::anyhow!("录像存储路径不可用"))?
            .clone()
            .ok_or_else(|| anyhow::anyhow!("录像存储路径不可用，请检查挂载目录后重试"))?;
        ensure!(root.is_dir(), "录像存储路径不可用，请检查挂载目录后重试");
        let expected_device = self
            .media_device
            .read()
            .map_err(|_| anyhow::anyhow!("录像存储路径不可用"))?
            .ok_or_else(|| anyhow::anyhow!("录像存储路径不可用"))?;
        ensure!(
            media_device(&root)? == expected_device,
            "录像存储盘已卸载或发生变化"
        );
        self.run(move |db| {
            let mut stmt =
                db.prepare("SELECT data FROM jobs WHERE submitted < ?1 AND cleaned=0")?;
            let rows = stmt.query_map([now().saturating_sub(WEEK)], |r| r.get::<_, String>(0))?;
            for row in rows {
                let job: Job = serde_json::from_str(&row?)?;
                if job.phase != Phase::Submitted || !job.platform.valid_video(&job.video) {
                    continue;
                }
                let dir = root.join(format!("{:?}-{}", job.platform, job.video));
                if dir.try_exists()? {
                    std::fs::remove_dir_all(&dir)?;
                }
                db.execute("UPDATE jobs SET cleaned=1 WHERE id=?1", [job.key])?;
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Local;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temporary_directory() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "bilistream-upload-storage-{}-{nonce}",
            std::process::id()
        ))
    }

    #[tokio::test]
    async fn media_path_changes_are_blocked_while_jobs_rely_on_existing_files() {
        let root = temporary_directory();
        let data = root.join("data");
        let first_media = root.join("mounted-a");
        let next_media = root.join("mounted-b");
        fs::create_dir_all(&first_media).unwrap();
        fs::create_dir_all(&next_media).unwrap();

        let queue = Queue::open(&data, false).unwrap();
        let mut config = queue.settings().await.unwrap();
        config.storage_path = first_media.to_string_lossy().into_owned();
        assert!(queue.save_settings(config).await.unwrap());
        assert_eq!(
            queue.job_directory("Twitch-123").unwrap(),
            first_media.join("Twitch-123")
        );

        queue
            .insert(vec![Job::new(
                Platform::Twitch,
                "kamito_jp",
                "123",
                "recording",
                Local::now(),
            )
            .unwrap()])
            .await
            .unwrap();

        let mut config = queue.settings().await.unwrap();
        config.storage_path = next_media.to_string_lossy().into_owned();
        assert!(queue.save_settings(config).await.is_err());
        assert_eq!(
            queue.settings().await.unwrap().storage_path,
            first_media.to_string_lossy()
        );
        assert_eq!(
            queue.job_directory("Twitch-123").unwrap(),
            first_media.join("Twitch-123")
        );

        drop(queue);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn custom_media_root_survives_restart_and_keeps_preview_files_separate() {
        let root = temporary_directory();
        let data = root.join("data");
        let mounted = root.join("mounted");
        fs::create_dir_all(&mounted).unwrap();

        for preview in [false, true] {
            let queue = Queue::open(&data, preview).unwrap();
            let mut config = queue.settings().await.unwrap();
            config.storage_path = mounted.to_string_lossy().into_owned();
            assert!(queue.save_settings(config).await.unwrap());
        }

        let live = Queue::open(&data, false).unwrap();
        let preview = Queue::open(&data, true).unwrap();
        assert_eq!(
            live.job_directory("Twitch-123").unwrap(),
            mounted.join("Twitch-123")
        );
        assert_eq!(
            preview.job_directory("Twitch-123").unwrap(),
            mounted.join("uploads-preview/Twitch-123")
        );
        assert!(data.join("uploads/uploads.sqlite").is_file());
        assert!(data.join("uploads-preview/uploads.sqlite").is_file());
        assert!(!mounted.join("uploads.sqlite").exists());
        assert!(live.media_path_available());
        assert!(preview.media_path_available());

        drop(live);
        drop(preview);
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn unavailable_media_can_be_paused_without_replacing_the_saved_device() {
        let root = temporary_directory();
        let data = root.join("data");
        let mounted = root.join("mounted");
        fs::create_dir_all(&mounted).unwrap();
        let queue = Queue::open(&data, false).unwrap();
        let mut config = queue.settings().await.unwrap();
        config.storage_path = mounted.to_string_lossy().into_owned();
        config.twitch = "kamito_jp".into();
        config.enabled = true;
        assert!(queue.save_settings(config).await.unwrap());

        fs::remove_dir(&mounted).unwrap();
        let device = *queue.media_device.read().unwrap();
        let mut config = queue.settings().await.unwrap();
        config.enabled = false;
        assert!(queue.save_settings(config).await.unwrap());
        assert_eq!(*queue.media_device.read().unwrap(), device);
        assert!(!queue.media_path_available());
        assert!(!queue.settings().await.unwrap().enabled);

        drop(queue);
        let queue = Queue::open(&data, false).unwrap();
        assert!(!queue.media_path_available());
        let config = queue.settings().await.unwrap();
        assert!(queue.save_settings(config).await.unwrap());
        drop(queue);
        fs::remove_dir_all(root).unwrap();
    }
}
