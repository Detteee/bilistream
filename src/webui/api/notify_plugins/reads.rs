use std::sync::Arc;

use super::*;

pub(crate) async fn read(permit: ResourceReadPermit, auth: Mutation, body: Read) -> Response {
    if !auth.current() {
        return learning_error(learning::Error::Revoked);
    }
    let store = auth.store();
    let query = match body {
        Read::Overview {} | Read::InitializePreview {} => plugins::Query::Registry,
        Read::Detail { plugin_id } => plugins::Query::Plugin { plugin_id },
        Read::Source {
            plugin_id,
            character_id,
        } => plugins::Query::Source {
            plugin_id,
            character_id,
        },
        Read::Selected {
            plugin_id,
            character_id,
            offset,
            limit,
        } => plugins::Query::Artworks {
            plugin_id: (!plugin_id.is_empty()).then_some(plugin_id),
            character_id: (!character_id.is_empty()).then_some(character_id),
            offset,
            limit,
        },
        Read::Artwork { id } => plugins::Query::Artwork { id },
        Read::Designs {
            character_id,
            offset,
            limit,
        } => plugins::Query::Designs {
            character_id,
            offset,
            limit,
        },
        Read::Design { id } => plugins::Query::Design { id },
        Read::Impact { plugin_id } => plugins::Query::Impact { plugin_id },
        Read::Market { url } if !url.is_empty() => {
            return catalogue::market(permit, auth, url).await
        }
        Read::Market { .. } => {
            return permit.reply(move || {
                respond(&auth, plugins::read(&store, &plugins::Query::Registry).map(|mut data| {
                    data["market"] = data["plugins"].clone();
                    data["source_health"] = json!({"configured":false,"ok":true,"note":"可管理随程序提供的插件；外部资料插件可从 ZIP 或已有 HTTPS 地址安装。"});
                    data
                }))
            }).await;
        }
        Read::Catalogue(query) => return browse(permit, auth, query, false).await,
        Read::Refresh(query) => return browse(permit, auth, query, true).await,
        Read::Work {
            plugin_id,
            source_id,
            work_id,
            catalogue_stamp,
        } => {
            return permit
                .reply(move || {
                    if !auth.current() {
                        return learning_error(learning::Error::Revoked);
                    }
                    let descriptor = match descriptor(&store, &plugin_id, &source_id) {
                        Ok(value) => value,
                        Err(problem) => return learning_error(problem),
                    };
                    match plugins::source::cached_detail(
                        &store,
                        &descriptor,
                        &work_id,
                        &catalogue_stamp,
                    ) {
                        Ok(detail) => respond(
                            &auth,
                            serde_json::to_value(detail)
                                .map_err(|_| learning::Error::Invalid("serialization")),
                        ),
                        Err(problem) => source_error(problem),
                    }
                })
                .await;
        }
        Read::Operation { operation } => {
            return permit
                .reply(move || respond(&auth, media::operation_status(&store, &operation)))
                .await;
        }
        Read::GalleryTargets {} => {
            return permit.reply(move || respond(&auth, crate::notify::stickers::library(&store)
                .map(|library| json!({
                    "revision":library.revision,
                    "packs":library.packs.iter().map(|pack| json!({"id":pack.manifest.id,"name":pack.manifest.name,"categories":pack.manifest.categories})).collect::<Vec<_>>(),
                    "saving_node":super::super::notify_shared::target(&store).ok(),
                }))
                .map_err(|_| learning::Error::Invalid("plugin_gallery_unavailable")))).await;
        }
        Read::DesignPreview { design, request } => {
            return permit.reply(move || {
                if !auth.current() { return learning_error(learning::Error::Revoked); }
                let mut checked = (*design).clone();
                checked.revision = checked.revision.max(1);
                checked.generation = checked.generation.max(1);
                if let Err(problem) = plugins::validate_record(&plugins::PluginRecord::Design(checked)) {
                    return learning_error(problem);
                }
                let labels = design.reference_bindings.iter().filter(|binding| binding.enabled).map(|binding| {
                    crate::notify::llm::image_generation::design_prompt::ReferenceLabel {
                        id: &binding.id,
                        purpose: match binding.purpose {
                            plugins::ReferencePurpose::Identity => "identity",
                            plugins::ReferencePurpose::Style => "style",
                            plugins::ReferencePurpose::Layout => "layout",
                            plugins::ReferencePurpose::Base => "base",
                        },
                    }
                }).collect::<Vec<_>>();
                match crate::notify::llm::image_generation::design_prompt::compose(&request, "", std::slice::from_ref(&*design), &labels) {
                    Ok(prompt) => respond(&auth, Ok(json!({"design":design,"prompt":prompt,"bytes":prompt.len(),"max_bytes":8192,"preview_only":true}))),
                    Err(problem) => reply(StatusCode::BAD_REQUEST, Some(json!({"code":"image_prompt_too_large","outcome":"not_sent"})), problem.message()),
                }
            }).await;
        }
    };
    permit
        .reply(move || {
            if !auth.current() {
                return learning_error(learning::Error::Revoked);
            }
            respond(&auth, plugins::read(&store, &query))
        })
        .await
}

fn respond(auth: &Mutation, result: Result<Value, learning::Error>) -> Response {
    if !auth.current() {
        return learning_error(learning::Error::Revoked);
    }
    match result {
        Ok(mut data) => match current_publication(&auth.store()) {
            Ok(publication) => {
                data["publication"] = json!(publication);
                reply(StatusCode::OK, Some(data), "")
            }
            Err(problem) => learning_error(problem),
        },
        Err(problem) => learning_error(problem),
    }
}

async fn browse(
    permit: ResourceReadPermit,
    auth: Mutation,
    body: protocol::Catalogue,
    refresh: bool,
) -> Response {
    let store = auth.store();
    let descriptor = match descriptor(&store, &body.plugin_id, &body.source_id) {
        Ok(descriptor) => descriptor,
        Err(problem) => return learning_error(problem),
    };
    let namespace = match super::super::notify_shared::learning_namespace(&store) {
        Ok(namespace) => namespace,
        Err(_) => return learning_error(learning::Error::Revoked),
    };
    let query = plugins::source::ArtworkQuery {
        character_id: (!body.character_id.is_empty()).then_some(body.character_id),
        query: body.query,
        types: body.types,
        tags: body.tags,
        author: body.author,
        sort: body.sort,
        cursor: body.cursor,
        limit: body.limit,
        ..Default::default()
    };
    let page =
        plugins::source::browse(Arc::clone(&store), descriptor, query, namespace, refresh).await;
    permit
        .reply(move || match page {
            Ok(page) => respond(
                &auth,
                serde_json::to_value(page).map_err(|_| learning::Error::Invalid("serialization")),
            ),
            Err(problem) => source_error(problem),
        })
        .await
}
