use base64::Engine;
use sha2::{Digest, Sha256};

use super::protocol::{Action, Install};
use super::*;

pub(crate) async fn write(permit: ResourcePermit, auth: Mutation, body: Write) -> Response {
    if !auth.current() {
        return learning_error(learning::Error::Revoked);
    }
    let Write {
        operation,
        expected_revision,
        action,
    } = body;
    let command = match action {
        Action::Activate {
            expected_config_revision,
        } => plugins::Command::Initialize {
            expected_config_revision,
        },
        Action::Install(input) => {
            return install(permit, auth, operation, expected_revision, input).await
        }
        Action::Toggle {
            plugin_id,
            enabled,
            impact_hash,
        } => plugins::Command::Toggle {
            plugin_id,
            enabled,
            impact_hash,
        },
        Action::ImageSettings { settings, .. } => plugins::Command::ImageSettings { settings },
        Action::ResetImageSettings { .. } => plugins::Command::ResetImageSettings,
        Action::Adopt {
            plugin_id,
            characters,
        } => plugins::Command::AdoptCharacters {
            plugin_id,
            characters,
        },
        Action::Uninstall {
            plugin_id,
            impact_hash,
            mode,
            dispositions,
        } => plugins::Command::Uninstall {
            plugin_id,
            impact_hash,
            mode,
            dispositions,
        },
        Action::SelectionSave(selection) => {
            return permit
                .reply(move || {
                    if !auth.current() {
                        return learning_error(learning::Error::Revoked);
                    }
                    match catalogue::selection(&auth.store(), &selection) {
                        Ok(artwork) => execute(
                            &auth,
                            plugins::WriteRequest {
                                operation,
                                expected_revision,
                                command: plugins::Command::SaveArtwork {
                                    artwork: Box::new(artwork),
                                },
                            },
                        ),
                        Err(problem) => learning_error(problem),
                    }
                })
                .await;
        }
        Action::SelectionDelete { id } => plugins::Command::DeleteArtwork { id },
        Action::DesignSave { design } => plugins::Command::SaveDesign { design },
        Action::DesignDelete { id } => plugins::Command::DeleteDesign { id },
        Action::DesignDefault {
            character_id,
            design_id,
        } => plugins::Command::DefaultDesign {
            character_id,
            design_id,
        },
        Action::ReferenceBind(input) => {
            return media::save(
                permit,
                auth,
                operation,
                expected_revision,
                media::Save::Reference(input),
            )
            .await
        }
        Action::StickerImport(input) => {
            return media::save(
                permit,
                auth,
                operation,
                expected_revision,
                media::Save::Sticker(input),
            )
            .await
        }
        Action::ImportRecover { plugin_id } => {
            return media::recover(permit, auth, operation, expected_revision, plugin_id).await
        }
        Action::ImportCancel { plugin_id } => {
            return media::cancel(permit, auth, operation, expected_revision, plugin_id).await
        }
    };
    permit
        .reply(move || {
            execute(
                &auth,
                plugins::WriteRequest {
                    operation,
                    expected_revision,
                    command,
                },
            )
        })
        .await
}

fn execute(auth: &Mutation, request: plugins::WriteRequest) -> Response {
    match plugins::execute_guarded(&auth.store(), &request, &|| auth.current()) {
        Ok(receipt) => {
            let mut data = json!({"receipt":receipt});
            let cleanup = match &request.command {
                plugins::Command::Uninstall { plugin_id, .. } => Some(plugin_id.clone()),
                plugins::Command::DeleteArtwork { id } => knowledge::open(&auth.store())
                    .ok()
                    .and_then(|conn| plugins::artwork_in(&conn, id).ok().flatten())
                    .and_then(|artwork| artwork.plugin_id),
                _ => None,
            };
            if let Some(plugin_id) = cleanup {
                match crate::notify::stickers::plugin::reconcile(&auth.store(), &plugin_id, &|| {
                    auth.current()
                }) {
                    Ok(result) => data["local_cleanup"] = json!(result),
                    Err(_) => {
                        data["local_cleanup"] =
                            json!({"pending":true,"note":"共享状态已保存，本节点素材清理待处理"})
                    }
                }
            }
            reply(StatusCode::OK, Some(data), "插件操作已保存")
        }
        Err(problem) => learning_error(problem),
    }
}

async fn install(
    permit: ResourcePermit,
    auth: Mutation,
    operation: learning::OperationKey,
    expected_revision: u64,
    input: Install,
) -> Response {
    if input.expected_sha256.as_ref().is_some_and(|value| {
        value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) {
        return learning_error(learning::Error::Invalid("plugin_archive_request"));
    }
    let maximum = plugins::package::MAX_ARCHIVE_BYTES;
    let bytes = match (input.zip_base64, input.url) {
        (Some(encoded), None) if encoded.len() <= maximum.div_ceil(3) * 4 => {
            match base64::engine::general_purpose::STANDARD.decode(encoded) {
                Ok(bytes) if bytes.len() <= maximum => bytes,
                _ => return learning_error(learning::Error::Invalid("plugin_archive")),
            }
        }
        (None, Some(url)) => {
            if !catalogue::https_url(&url) {
                return learning_error(learning::Error::Invalid("plugin_archive_url"));
            }
            let client = match crate::plugins::http::public_media_client() {
                Ok(client) => client,
                Err(_) => {
                    return learning_error(learning::Error::Invalid("plugin_archive_network"))
                }
            };
            let response = match client.get(url).send().await {
                Ok(response) if response.status().is_success() => response,
                _ => {
                    return reply(
                        StatusCode::BAD_GATEWAY,
                        Some(json!({"code":"plugin_download","outcome":"not_sent"})),
                        "无法下载插件包，请检查来源后重试",
                    )
                }
            };
            match crate::plugins::http::response_bytes_limited(response, maximum).await {
                Ok(bytes) => bytes,
                Err(_) => {
                    return reply(
                        StatusCode::BAD_GATEWAY,
                        Some(json!({"code":"plugin_download","outcome":"not_sent"})),
                        "插件下载中断或超过容量上限",
                    )
                }
            }
        }
        _ => return learning_error(learning::Error::Invalid("plugin_archive")),
    };
    permit
        .reply(move || {
            if !auth.current() {
                return learning_error(learning::Error::Revoked);
            }
            if input.expected_sha256.as_ref().is_some_and(|expected| {
                !expected.eq_ignore_ascii_case(&format!("{:x}", Sha256::digest(&bytes)))
            }) {
                return learning_error(learning::Error::Invalid("plugin_archive_digest_changed"));
            }
            match plugins::package::parse(&bytes) {
                Ok(package) => execute(
                    &auth,
                    plugins::WriteRequest {
                        operation,
                        expected_revision,
                        command: plugins::Command::Install {
                            package: Box::new(package),
                        },
                    },
                ),
                Err(problem) => source_error(problem),
            }
        })
        .await
}
