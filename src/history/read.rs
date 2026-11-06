use rusqlite::Connection;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(crate) const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
const QUERY_ADMISSION_TIMEOUT: Duration = Duration::from_millis(750);
pub(crate) static QUERIES: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));

pub(crate) fn install_query_deadline(
    connection: &Connection,
    deadline: Instant,
) -> rusqlite::Result<()> {
    connection.progress_handler(1000, Some(move || Instant::now() >= deadline))
}

pub(crate) async fn acquire_db_slot(
    queries: &Arc<Semaphore>,
) -> Result<OwnedSemaphorePermit, String> {
    tokio::time::timeout(QUERY_ADMISSION_TIMEOUT, Arc::clone(queries).acquire_owned())
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(|| "统计查询繁忙".to_string())
}

pub(crate) async fn query<ResultValue: Send + 'static>(
    read: impl FnOnce(Option<&Connection>) -> rusqlite::Result<ResultValue> + Send + 'static,
) -> Result<ResultValue, String> {
    let Some(shared) = super::shared() else {
        return read(None).map_err(|error| error.to_string());
    };
    read_database(shared.path.clone(), &QUERIES, read).await
}

pub(crate) async fn read_database<ResultValue: Send + 'static>(
    path: PathBuf,
    queries: &Arc<Semaphore>,
    read: impl FnOnce(Option<&Connection>) -> rusqlite::Result<ResultValue> + Send + 'static,
) -> Result<ResultValue, String> {
    let permit = acquire_db_slot(queries).await?;
    let deadline = Instant::now() + QUERY_TIMEOUT;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if !path.exists() {
            return read(None).map_err(|error| error.to_string());
        }
        let connection = super::schema::open_ro(&path).map_err(|error| error.to_string())?;
        if Instant::now() >= deadline {
            return Err("统计查询超时".into());
        }
        install_query_deadline(&connection, deadline).map_err(|error| error.to_string())?;
        let _ = sender.send(connection.get_interrupt_handle());
        read(Some(&connection)).map_err(|error| {
            if error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) {
                "统计查询超时".into()
            } else {
                error.to_string()
            }
        })
    });
    let interrupt = tokio::time::timeout(QUERY_TIMEOUT, receiver)
        .await
        .ok()
        .and_then(Result::ok);
    match tokio::time::timeout(deadline.saturating_duration_since(Instant::now()), task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("统计查询失败".into()),
        Err(_) => {
            if let Some(handle) = interrupt {
                handle.interrupt();
            }
            Err("统计查询超时".into())
        }
    }
}
