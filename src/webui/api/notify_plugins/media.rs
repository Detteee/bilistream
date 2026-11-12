use super::*;
use crate::notify::stickers;

mod imports;
mod recovery;
pub(super) use imports::{save, Save};
pub(super) use recovery::{cancel, recover};

#[cfg(test)]
mod tests;

pub(super) fn operation_view(store: &Store, receipt: learning::OperationReceipt) -> Value {
    let item = stickers::plugin::status(
        store,
        &learning::OperationKey {
            epoch: receipt.epoch,
            id: receipt.operation_id.clone(),
        },
    )
    .ok()
    .flatten();
    let available = item
        .as_ref()
        .is_some_and(|item| stickers::read(store, &item.file).is_some());
    let phase = item
        .as_ref()
        .map(|item| {
            if item.plugin_owner.as_ref().is_some_and(|owner| owner.ready) {
                "ready"
            } else {
                "pending"
            }
        })
        .or_else(|| {
            matches!(
                &receipt.result,
                learning::OperationResult::PluginChanged {
                    import: Some(_),
                    ..
                }
            )
            .then_some("unavailable")
        });
    json!({"receipt":receipt,"local_import":{"item":item,"available":available,"phase":phase},
        "gallery_revision":stickers::library(store).ok().map(|library|library.revision),
        "saving_node":super::super::notify_shared::target(store).ok()})
}

pub(super) fn operation_status(
    store: &Store,
    operation: &learning::OperationKey,
) -> Result<Value, learning::Error> {
    match learning::operation_receipt(store, operation) {
        Ok(receipt) => Ok(operation_view(store, receipt)),
        Err(learning::Error::NotFound) => {
            let lifecycle =
                learning::lifecycle_state(store)?.ok_or(learning::Error::LifecycleInactive)?;
            if lifecycle.operation_epoch != operation.epoch {
                return Err(learning::Error::ReceiptExpired);
            }
            let item = stickers::plugin::status(store, operation)
                .map_err(|_| learning::Error::Invalid("plugin_gallery_unavailable"))?;
            if item
                .as_ref()
                .is_some_and(|item| item.plugin_owner.as_ref().is_none_or(|owner| owner.ready))
            {
                return Err(learning::Error::ReceiptExpired);
            }
            let available = item
                .as_ref()
                .is_some_and(|item| stickers::read(store, &item.file).is_some());
            let phase = if item.is_some() {
                "staged_uncommitted"
            } else {
                "absent"
            };
            Ok(
                json!({"receipt":null,"operation":operation,"outcome":"not_committed",
                "local_import":{"item":item,"available":available,"phase":phase},
                "gallery_revision":stickers::library(store).ok().map(|library|library.revision),
                "saving_node":super::super::notify_shared::target(store).ok()}),
            )
        }
        Err(problem) => Err(problem),
    }
}

fn artwork(store: &Store, id: &str) -> Result<plugins::AdoptedArtwork, learning::Error> {
    let conn = knowledge::open(store)?;
    match plugins::record_in(&conn, &plugins::artwork_key(id))? {
        Some(plugins::PluginRecord::Artwork(value)) if !value.deleted => Ok(*value),
        _ => Err(learning::Error::NotFound),
    }
}

fn installed(
    store: &Store,
    id: &str,
    enabled: bool,
) -> Result<plugins::InstalledPlugin, learning::Error> {
    plugins::registry(store)?
        .and_then(|registry| registry.plugins.get(id).cloned())
        .filter(|plugin| plugin.installed && (!enabled || plugin.enabled))
        .ok_or(learning::Error::Revoked)
}

async fn download(url: &str, maximum: usize) -> Result<Vec<u8>, Response> {
    let client = crate::plugins::http::public_media_client()
        .map_err(|_| learning_error(learning::Error::Invalid("plugin_media_network")))?;
    download_with(&client, url, maximum).await
}

async fn download_with(
    client: &reqwest::Client,
    url: &str,
    maximum: usize,
) -> Result<Vec<u8>, Response> {
    let response = client.get(url).send().await.map_err(|_| download_error())?;
    if !response.status().is_success() {
        return Err(download_error());
    }
    crate::plugins::http::response_bytes_limited(response, maximum)
        .await
        .map_err(|_| download_error())
}

fn download_error() -> Response {
    reply(
        StatusCode::BAD_GATEWAY,
        Some(json!({"code":"plugin_media_download","outcome":"not_sent"})),
        "原图下载失败或超过容量上限；已有选择保留",
    )
}

fn check_source(store: &Store, artwork: &plugins::AdoptedArtwork) -> Result<(), learning::Error> {
    let result = match artwork.plugin_id.as_deref() {
        Some(id) => descriptor(store, id, &artwork.source_id)?.media_url(&artwork.original_url),
        None => plugins::source::retained_media_url(&artwork.original_url),
    };
    result
        .map(|_| ())
        .map_err(|_| learning::Error::Invalid("plugin_media_origin"))
}

fn media_current(
    store: &Store,
    plugin: Option<&plugins::InstalledPlugin>,
    selected: &plugins::AdoptedArtwork,
    enabled: bool,
) -> bool {
    let owner_current = if let Some(plugin) = plugin {
        installed(store, &plugin.id, enabled)
            .is_ok_and(|current| current.generation == plugin.generation)
    } else {
        selected.plugin_id.is_none()
    };
    owner_current
        && knowledge::open(store).is_ok_and(|conn| {
            match plugins::record_in(&conn, &plugins::artwork_key(&selected.id)) {
                Ok(None) => selected.revision == 0,
                Ok(Some(plugins::PluginRecord::Artwork(current))) => {
                    !current.deleted
                        && current.enabled
                        && current.revision == selected.revision
                        && current.generation == selected.generation
                        && current.plugin_id == selected.plugin_id
                }
                _ => false,
            }
        })
}

fn validate_saved_selection(
    input: &protocol::StickerImport,
    selected: &plugins::AdoptedArtwork,
) -> Result<(), learning::Error> {
    if input.source_id != selected.source_id
        || input.work_id != selected.work_id
        || input.catalogue_stamp != selected.catalogue_stamp
        || input.work_digest != selected.content_digest
        || input
            .roles
            .as_ref()
            .is_some_and(|roles| *roles != selected.roles)
    {
        return Err(learning::Error::Invalid("plugin_media_selection_changed"));
    }
    Ok(())
}
