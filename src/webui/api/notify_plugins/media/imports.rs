use serde::Serialize;
use sha2::{Digest, Sha256};

use super::*;

#[derive(Clone, Serialize)]
pub(in super::super) enum Save {
    Reference(protocol::ReferenceBind),
    Sticker(Box<protocol::StickerImport>),
}

impl Save {
    fn requires_enabled_plugin(&self) -> bool {
        matches!(self, Self::Sticker(_))
    }

    fn prepare(
        &self,
        store: &Store,
        revision: u64,
    ) -> Result<(plugins::AdoptedArtwork, Option<plugins::InstalledPlugin>), learning::Error> {
        let (selected, plugin_id) = match self {
            Self::Reference(input) => (artwork(store, &input.artwork_id)?, &input.plugin_id),
            Self::Sticker(input) => {
                let selected = match &input.artwork_id {
                    Some(id) => artwork(store, id)?,
                    None => catalogue::selection(store, &input.selection())?,
                };
                validate_saved_selection(input, &selected)?;
                (selected, &input.plugin_id)
            }
        };
        if selected.revision != revision || !selected.enabled {
            return Err(learning::Error::Conflict(selected.revision));
        }
        if selected.plugin_id.as_deref().unwrap_or("") != plugin_id
            || plugin_id.is_empty() && self.requires_enabled_plugin()
        {
            return Err(learning::Error::Invalid("plugin_media_owner"));
        }
        let plugin = if plugin_id.is_empty() {
            None
        } else {
            Some(installed(store, plugin_id, self.requires_enabled_plugin())?)
        };
        match self {
            Self::Reference(input) => {
                if selected.roles.is_empty()
                    || selected.roles.len() > 4
                    || !selected
                        .roles
                        .iter()
                        .any(|role| role.character_id == input.character_id)
                {
                    return Err(learning::Error::Invalid("artwork_reference_character"));
                }
            }
            Self::Sticker(input) => {
                let owner = plugin
                    .as_ref()
                    .ok_or(learning::Error::Invalid("plugin_media_owner"))?;
                let import = import_identity(input, &selected, owner, "0".repeat(64))?;
                let library = stickers::library(store)
                    .map_err(|_| learning::Error::Invalid("plugin_gallery_unavailable"))?;
                if library.revision != input.expected_gallery_revision {
                    return Err(learning::Error::Conflict(library.revision));
                }
                if !library.packs.iter().any(|pack| {
                    pack.manifest.id == import.pack_id
                        && pack.manifest.categories.contains_key(&import.category)
                }) {
                    return Err(learning::Error::Invalid("plugin_gallery_target"));
                }
            }
        }
        check_source(store, &selected)?;
        Ok((selected, plugin))
    }
}

pub(in super::super) async fn save(
    permit: ResourcePermit,
    auth: Mutation,
    operation: learning::OperationKey,
    expected_revision: u64,
    input: Save,
) -> Response {
    let store = auth.store();
    let capturing = auth.clone();
    let captured_input = input.clone();
    let captured_operation = operation.clone();
    let prepared = tokio::task::spawn_blocking(move || -> Result<_, learning::Error> {
        let store = capturing.store();
        if !capturing.current() {
            return Err(learning::Error::Revoked);
        }
        if learning::operation_receipt(&store, &captured_operation).is_ok() {
            return Err(learning::Error::OperationReused);
        }
        match learning::operation_begin_in(
            &knowledge::open(&store)?,
            &captured_operation,
            "plugin_write",
            &captured_input,
        ) {
            Err(learning::Error::Capacity("operation_receipts")) => {
                learning::ensure_operation_capacity(&store, &captured_operation, &|| {
                    capturing.current()
                })?;
            }
            Err(problem) => return Err(problem),
            Ok(Some(_)) => return Err(learning::Error::OperationReused),
            Ok(None) => {}
        }
        captured_input.prepare(&store, expected_revision)
    })
    .await;
    let (selected, plugin) = match prepared {
        Ok(Ok(value)) => value,
        Ok(Err(problem)) => return learning_error(problem),
        Err(_) => return learning_error(learning::Error::Revoked),
    };
    let enabled = input.requires_enabled_plugin();
    if !auth.current() || !media_current(&store, plugin.as_ref(), &selected, enabled) {
        return learning_error(learning::Error::Revoked);
    }
    let maximum = if enabled {
        stickers::MAX_FILE_BYTES as usize
    } else {
        stickers::references::MAX_UPLOAD_BYTES
    };
    let bytes = match download(&selected.original_url, maximum).await {
        Ok(bytes) => bytes,
        Err(response) => return response,
    };
    crate::notify::media::run_admitted(move || {
        let _permit = permit;
        let active =
            || auth.current() && media_current(&store, plugin.as_ref(), &selected, enabled);
        if !active() {
            return learning_error(learning::Error::Revoked);
        }
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        match input {
            Save::Reference(input) => {
                if let Err(problem) = stickers::references::add(
                    &store,
                    &format!("r{sha256}"),
                    "角色参考",
                    &bytes,
                    &active,
                ) {
                    return super::super::super::notify_stickers::error_reply(problem);
                }
                let request = plugins::WriteRequest {
                    operation,
                    expected_revision,
                    command: plugins::Command::BindReference {
                        artwork_id: selected.id.clone(),
                        character_id: input.character_id,
                        sha256,
                    },
                };
                match plugins::execute_guarded(&store, &request, &active) {
                    Ok(receipt) => reply(
                        StatusCode::OK,
                        Some(json!({"receipt":receipt})),
                        "角色参考已保存，可添加到外观版本",
                    ),
                    Err(problem) => learning_error(problem),
                }
            }
            Save::Sticker(input) => {
                let Some(owner) = plugin.as_ref() else {
                    return learning_error(learning::Error::Invalid("plugin_media_owner"));
                };
                let import = match import_identity(&input, &selected, owner, sha256) {
                    Ok(value) => value,
                    Err(problem) => return learning_error(problem),
                };
                let request = plugins::WriteRequest {
                    operation: operation.clone(),
                    expected_revision,
                    command: plugins::Command::ImportSticker {
                        artwork: Box::new(selected.clone()),
                        import: import.clone(),
                    },
                };
                let staged = stickers::plugin::ImportRequest {
                    identity: import,
                    operation: operation.clone(),
                    request_digest: learning::hash_json(&("plugin_write", &request)),
                    artwork_generation: selected.generation.max(1),
                    expected_gallery_revision: input.expected_gallery_revision,
                };
                if let Err(problem) = stickers::plugin::stage(&store, &staged, &bytes, &active) {
                    return super::super::super::notify_stickers::error_reply(problem);
                }
                match plugins::execute_guarded(&store, &request, &active) {
                    Ok(receipt) => {
                        let promoted = stickers::plugin::promote(&store, &operation, &|| {
                            auth.current()
                                && installed(&store, &owner.id, true)
                                    .is_ok_and(|current| current.generation == owner.generation)
                        });
                        let mut data = operation_view(&store, receipt);
                        data["plugin_revision"] = json!(owner.revision);
                        if promoted.is_err() {
                            data["local_import"]["phase"] = json!("pending");
                        }
                        reply(
                            StatusCode::OK,
                            Some(data),
                            if promoted.is_ok() {
                                "原图已导入图库，群使用规则保持原设置"
                            } else {
                                "作品记录已保存，本节点素材待恢复"
                            },
                        )
                    }
                    Err(problem) => {
                        if let Ok(data) = operation_status(&store, &operation) {
                            if data["local_import"]["phase"] == "staged_uncommitted" {
                                return reply(
                                    StatusCode::CONFLICT,
                                    Some(data),
                                    format!("作品尚未提交，原图暂存可核对或取消：{problem}"),
                                );
                            }
                        }
                        learning_error(problem)
                    }
                }
            }
        }
    })
    .await
    .unwrap_or_else(|| {
        reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            Some(json!({"outcome":"unknown"})),
            "素材操作结果待核对，请读取原操作结果",
        )
    })
}

fn import_identity(
    input: &protocol::StickerImport,
    artwork: &plugins::AdoptedArtwork,
    plugin: &plugins::InstalledPlugin,
    sha256: String,
) -> Result<stickers::plugin::ImportIdentity, learning::Error> {
    let value = stickers::plugin::ImportIdentity {
        plugin_id: plugin.id.clone(),
        plugin_generation: plugin.generation,
        artwork_id: artwork.id.clone(),
        source_id: artwork.source_id.clone(),
        work_id: artwork.work_id.clone(),
        content_digest: artwork.content_digest.clone(),
        pack_id: input.pack_id.clone(),
        category: input.category.clone(),
        name: input.name.clone(),
        tags: input.tags.clone(),
        sha256,
    };
    if !value.valid() {
        return Err(learning::Error::Invalid("plugin_sticker_identity"));
    }
    Ok(value)
}
