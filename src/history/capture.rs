use serde_json::Value;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::OnceLock;

const MAX_FILES: usize = 128;
const MAX_FILE_BYTES: usize = 16 * 1024;
const MAX_TOTAL_BYTES: u64 = 2 * 1024 * 1024;

type Frame = (&'static str, Vec<u8>);

fn writer() -> Option<&'static SyncSender<Frame>> {
    static WRITER: OnceLock<Option<SyncSender<Frame>>> = OnceLock::new();
    WRITER
        .get_or_init(|| {
            let directory = PathBuf::from(std::env::var_os("BILISTREAM_HISTORY_CAPTURE_DIR")?);
            if !directory.is_absolute() {
                return None;
            }
            let (sender, receiver) = sync_channel::<Frame>(16);
            std::thread::Builder::new()
                .name("history-diagnostic".into())
                .spawn(move || {
                    let directory = match prepare_directory(&directory) {
                        Ok(directory) => directory,
                        Err(error) => {
                            tracing::debug!("诊断录制目录不可用：{error}");
                            return;
                        }
                    };
                    for (name, bytes) in receiver {
                        if let Err(error) = write_to(&directory, name, &bytes) {
                            tracing::debug!("诊断录制已停止：{error}");
                            break;
                        }
                    }
                })
                .ok()?;
            Some(sender)
        })
        .as_ref()
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "diagnostic capture bounds")
}

fn prepare_directory(directory: &Path) -> io::Result<PathBuf> {
    if !directory.is_absolute() {
        return Err(invalid());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = std::fs::symlink_metadata(directory)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(invalid());
    }
    let canonical = directory.canonicalize()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.mode() & 0o077 != 0
            || metadata.uid() != unsafe { libc::geteuid() }
            || canonical != directory
        {
            return Err(invalid());
        }
    }
    #[cfg(windows)]
    crate::storage::paths::private_dir(&canonical)?;
    Ok(canonical)
}

fn encode(value: &Value) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; MAX_FILE_BYTES];
    let mut remaining = bytes.as_mut_slice();
    serde_json::to_writer_pretty(&mut remaining, value)?;
    let length = MAX_FILE_BYTES - remaining.len();
    bytes.truncate(length);
    Ok(bytes)
}

fn write_to(directory: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    if !matches!(name, "stoplivedata" | "warning_frame" | "room_get_info")
        || bytes.len() > MAX_FILE_BYTES
    {
        return Err(invalid());
    }
    let mut total = bytes.len() as u64;
    let mut count = 0;
    for entry in std::fs::read_dir(directory)? {
        let metadata = std::fs::symlink_metadata(entry?.path())?;
        count += 1;
        total = total.saturating_add(metadata.len());
        if !metadata.is_file() || count >= MAX_FILES || total > MAX_TOTAL_BYTES {
            return Err(invalid());
        }
    }
    let id = crate::cluster::peer_auth::random_id().map_err(io::Error::other)?;
    let path = directory.join(format!("{name}-{id}.json"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    if let Err(error) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

pub(crate) fn stop_live_data(reply: &Value) {
    if let Some(sender) = writer() {
        enqueue(
            sender,
            "stoplivedata",
            super::enrich::redact_stop_live_data(reply),
        );
    }
}

fn enqueue(sender: &SyncSender<Frame>, name: &'static str, value: Value) {
    if let Ok(bytes) = encode(&value) {
        let _ = sender.try_send((name, bytes));
    }
}

fn warning_frame_value(cmd: &str, data_keys: &[String], reason: Option<&str>) -> Value {
    let mut value = serde_json::json!({ "cmd": cmd, "data_keys": data_keys });
    if let Some(reason) = reason.filter(|reason| !reason.is_empty()) {
        value["violation_reason"] = Value::String(reason.to_owned());
    }
    value
}

pub(crate) fn warning_frame(cmd: &str, data_keys: &[String], reason: Option<&str>) {
    if let Some(sender) = writer() {
        enqueue(
            sender,
            "warning_frame",
            warning_frame_value(cmd, data_keys, reason),
        );
    }
}

pub(crate) fn room_info(reply: &Value) {
    if let Some(sender) = writer() {
        enqueue(
            sender,
            "room_get_info",
            super::enrich::redact_room_info(reply),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostic_capture_is_bounded_private_and_preserves_existing_files() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "bilistream-diagnostic-{}",
            crate::cluster::peer_auth::random_id().unwrap()
        ));
        let reply = serde_json::json!({"code":0,"data":{"live_status":1,"live_key":"synthetic-secret","room_id":42}});
        let root = prepare_directory(&root).unwrap();
        let value = encode(&super::super::enrich::redact_room_info(&reply)).unwrap();
        let first = write_to(&root, "room_get_info", &value).unwrap();
        let bytes = std::fs::read(&first).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("synthetic-secret"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&first).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        assert!(write_to(&root, "../outside", &value).is_err());
        assert!(encode(&Value::String("x".repeat(MAX_FILE_BYTES))).is_err());
        let quota_file = root.join("existing.json");
        std::fs::write(&quota_file, vec![b' '; MAX_TOTAL_BYTES as usize]).unwrap();
        assert!(write_to(&root, "room_get_info", &value).is_err());
        assert_eq!(
            std::fs::metadata(&quota_file).unwrap().len(),
            MAX_TOTAL_BYTES
        );
        std::fs::remove_file(quota_file).unwrap();
        for _ in 1..MAX_FILES {
            write_to(&root, "room_get_info", &value).unwrap();
        }
        assert!(write_to(&root, "room_get_info", &value).is_err());
        assert_eq!(std::fs::read(first).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), MAX_FILES);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn oversized_frames_never_enter_the_bounded_queue() {
        let (sender, receiver) = sync_channel(1);
        enqueue(
            &sender,
            "warning_frame",
            Value::String("x".repeat(MAX_FILE_BYTES)),
        );
        assert!(receiver.try_recv().is_err());
        enqueue(
            &sender,
            "warning_frame",
            serde_json::json!({"cmd":"WARNING"}),
        );
        enqueue(
            &sender,
            "warning_frame",
            serde_json::json!({"cmd":"CUT_OFF"}),
        );
        let (_, bytes) = receiver.try_recv().unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["cmd"],
            "WARNING"
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    #[cfg(unix)]
    fn shared_or_linked_directories_are_refused_without_changing_them() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        assert!(prepare_directory(Path::new("captures")).is_err());
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "bilistream-diagnostic-{}",
            crate::cluster::peer_auth::random_id().unwrap()
        ));
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(prepare_directory(&root).is_err());
        assert_eq!(
            std::fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o755
        );
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let linked = root.with_extension("link");
        symlink(&root, &linked).unwrap();
        assert!(prepare_directory(&linked).is_err());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_file(linked).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn warning_frame_shape_keeps_only_the_command_keys_and_reason() {
        let value = warning_frame_value(
            "CUT_OFF_V2",
            &["cut_off_data".to_string(), "room_id".to_string()],
            Some("您本场直播存在挂机、录播等消极直播行为"),
        );
        assert_eq!(value["cmd"], "CUT_OFF_V2");
        assert_eq!(
            value["data_keys"],
            serde_json::json!(["cut_off_data", "room_id"])
        );
        assert_eq!(
            value["violation_reason"],
            "您本场直播存在挂机、录播等消极直播行为"
        );
        // Only key names travel, never a room id, uid or link value.
        assert!(value.get("room_id").is_none());
        assert!(value.get("uid").is_none());
        assert!(value.get("link_url").is_none());

        let mask = warning_frame_value("FULL_SCREEN_MASK_OPEN", &["title".to_string()], None);
        assert!(mask.get("violation_reason").is_none());
    }
}
