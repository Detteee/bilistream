use axum::{
    http::{header, HeaderValue, StatusCode},
    middleware,
    response::IntoResponse,
    routing::{delete, get, patch, post, put},
    Extension, Router,
};
use std::net::SocketAddr;
use tower::ServiceBuilder;
use tower_http::compression::CompressionLayer;
use tower_http::set_header::SetResponseHeaderLayer;

use super::listen::{auth_status, change_password, listen_bind, login, logout, require_webui_auth};
use super::{api, events};
use crate::AppState;

async fn health_check() -> impl IntoResponse {
    (StatusCode::OK, "OK")
}

pub async fn bind_webui(port: u16) -> std::io::Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind(SocketAddr::new(listen_bind(), port)).await
}

pub async fn start_webui(port: u16, state: AppState) -> Result<(), Box<dyn std::error::Error>> {
    let auth = super::listen::prepare_auth(listen_bind()).await?;
    serve_prepared(bind_webui(port).await?, state, auth).await
}

pub async fn start_webui_on_listener(
    listener: tokio::net::TcpListener,
    state: AppState,
) -> Result<(), Box<dyn std::error::Error>> {
    let auth = super::listen::prepare_auth(listener.local_addr()?.ip()).await?;
    serve_prepared(listener, state, auth).await
}

pub(crate) async fn serve_prepared(
    listener: tokio::net::TcpListener,
    state: AppState,
    auth: std::sync::Arc<super::listen::AuthState>,
) -> Result<(), Box<dyn std::error::Error>> {
    let addr = listener.local_addr()?;
    let port = addr.port();
    let required = auth.sessions.snapshot()?.password.is_some();
    state.init_log_buffer();
    let _status_worker = api::start_status_refresh_worker();
    let _discovery_worker = crate::plugins::youtube_discovery::start_discovery_worker();
    let _store_worker = crate::plugins::youtube_index::start_store_refresh_worker();
    let _list_worker = super::stream_list::start_stream_list_worker();
    let _twitch_live_worker = crate::plugins::twitch_live::start_twitch_live_worker();
    let _niconico_session_worker = crate::plugins::niconico_session::start_session_worker();
    let _niconico_live_worker = crate::plugins::niconico_live::start_niconico_live_worker();
    crate::plugins::youtube_websub::set_webui_port(port);
    let _websub_worker = crate::plugins::youtube_websub::start_websub_worker();
    let _cluster_worker = crate::cluster::start_cluster_worker();
    let _membership_worker = crate::cluster::membership::start_recovery_worker();
    let _public_supervisor = crate::webui::public::start_public_status_supervisor();
    // Warm the official 分区 catalogue once at boot, so the first 统计 request
    // finds the names already cached (see `plugins::areas`).
    tokio::spawn(crate::plugins::areas::refresh_official_area_names());
    let app = build_app(state, auth);

    println!("\nWeb UI 服务已启动");
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!("监听地址：{}", addr);
    println!("本地访问：http://127.0.0.1:{}", port);
    if required {
        println!("网页需密码登录");
    }

    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!("提示：在浏览器中打开上述地址访问\n");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await?;

    Ok(())
}

fn base_routes() -> Router<AppState> {
    Router::new()
        .route("/health", get(health_check))
        .route("/auth", get(auth_status))
        .route("/auth/password", post(change_password))
        .route("/login", post(login))
        .route("/logout", post(logout))
        .route("/version", get(api::get_version))
        .route(
            "/uploads",
            get(api::uploads::list).post(api::uploads::change),
        )
        .route("/uploads/{key}/cover", get(api::uploads::cover))
}

pub(crate) fn uploads_app(
    state: AppState,
    auth: std::sync::Arc<super::listen::AuthState>,
) -> Router {
    admin_router(
        base_routes().route("/manage/channels", get(api::get_channels_manage)),
        state,
        auth,
    )
}

/// Exact production router and response layers; tests serve this too.
pub(crate) fn build_app(state: AppState, auth: std::sync::Arc<super::listen::AuthState>) -> Router {
    let api_router = base_routes()
        .route("/status", get(api::get_status))
        .route("/events", get(events::sse_events))
        .route("/network-status", get(api::get_network_status))
        .route("/cluster/status", get(api::get_cluster_status))
        .route("/cluster/heartbeat", post(api::cluster_heartbeat))
        .route(
            crate::cluster::SELF_CHECK_API_PATH,
            post(api::cluster_self_check).layer(axum::extract::DefaultBodyLimit::max(1024)),
        )
        .route("/cluster/drain", post(api::cluster_drain))
        .route(
            "/cluster/auto-failover",
            post(api::cluster_set_auto_failover),
        )
        .route("/cluster/failover", post(api::cluster_failover))
        .route("/cluster/restart-node", post(api::cluster_restart_node))
        .route(
            "/cluster/public-status",
            post(api::cluster_set_public_status),
        )
        .route(
            api::APPLY_PUBLIC_STATUS_ROUTE,
            post(api::cluster_apply_public_status),
        )
        .route("/cluster/notify-node", post(api::cluster_set_notify_node))
        .route("/cluster/export-config", get(api::cluster_export_config))
        .route(crate::cluster::YT_INDEX_ROUTE, get(api::cluster_yt_index))
        .route(
            "/cluster/apply-node-mode",
            post(api::cluster_apply_node_mode),
        )
        .route("/cluster/handoff", post(api::cluster_handoff))
        .route("/cluster/sync-config", post(api::cluster_sync_config))
        .route(
            "/cluster/cache-active-monitor-state",
            post(api::cluster_cache_active_monitor_state),
        )
        .route("/cluster/push-config", post(api::cluster_push_config))
        .route("/history/status", get(api::history::status))
        .route("/history/summary", get(api::history::summary))
        .route("/history/sessions", get(api::history::sessions))
        .route("/history/events", get(api::history::events))
        .route("/history/stats", get(api::history::stats))
        .route("/history/ai-usage", get(api::ai_usage::summary))
        .route("/history/ai-usage/requests", get(api::ai_usage::requests))
        .route("/history/ai-usage/context", get(api::ai_usage::context))
        .route("/history/clean", post(api::history::clean))
        .route(
            "/cluster/v1/history",
            post(api::history::peer_history).layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/cluster/v1/history/clean", post(api::history::peer_clean))
        .route("/cluster/membership", get(api::get_membership))
        .route("/cluster/create", post(api::create_cluster))
        .route("/cluster/prepare-join", post(api::prepare_join))
        .route(
            "/cluster/membership/operations",
            post(api::submit_operation),
        )
        .route(
            "/cluster/membership/operations/{id}",
            get(api::get_operation),
        )
        .route(
            "/cluster/membership/operations/{id}/retry",
            post(api::retry_operation),
        )
        .route("/cluster/membership/leave", post(api::leave_cluster))
        .route(
            "/cluster/v1/hello",
            post(api::peer_hello).layer(axum::extract::DefaultBodyLimit::max(
                crate::cluster::peer_auth::HELLO_REQUEST_BYTES,
            )),
        )
        .route(
            "/cluster/v1/pairing/reserve",
            post(api::peer_reserve).layer(axum::extract::DefaultBodyLimit::max(
                crate::cluster::peer_auth::PAIRING_BODY_BYTES,
            )),
        )
        .route("/cluster/v1/settings", post(api::cluster_apply_settings))
        .route("/cluster/v1/membership/forward", post(api::peer_forward))
        .route(
            "/cluster/v1/notify/openid",
            get(api::peer_openid_pull)
                .post(api::peer_openid_push)
                .layer(axum::extract::DefaultBodyLimit::max(
                    crate::notify::bot_profile::WIRE_LIMIT,
                )),
        )
        .route(
            "/cluster/v1/notify/text",
            post(api::peer_bot_text).layer(axum::extract::DefaultBodyLimit::max(8192)),
        )
        .route(
            "/cluster/v1/danmaku-bot",
            get(api::danmaku_bot_peer::head)
                .post(api::danmaku_bot_peer::pull)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/cluster/v1/danmaku-bot/live-frame",
            post(api::live_frame::capture).layer(axum::extract::DefaultBodyLimit::max(
                crate::cluster::live_frame::REQUEST_BYTES,
            )),
        )
        .route(
            "/cluster/v1/notify/credentials",
            post(api::peer_credentials_save),
        )
        .route("/cluster/v1/operation/prepare", post(api::peer_prepare))
        .route("/cluster/v1/operation/decision", post(api::peer_decision))
        .route("/cluster/v1/operation/abort", post(api::peer_abort))
        .route("/cluster/v1/operation/finish", post(api::peer_finish))
        .route("/cluster/v1/operation/status", post(api::peer_status))
        .route(
            "/cluster/v1/membership/recognition",
            post(api::peer_recognition).layer(axum::extract::DefaultBodyLimit::max(
                crate::cluster::peer_auth::OPERATION_BODY_BYTES,
            )),
        )
        .route("/config", get(api::get_config).post(api::update_config))
        .route("/notify", get(api::get_notify).put(api::update_notify))
        .route(
            "/notify/shared/read",
            post(api::notify_shared::read).layer(axum::extract::DefaultBodyLimit::max(
                api::notify_shared::REQUEST_BYTES,
            )),
        )
        .route(
            "/notify/shared/write",
            post(api::notify_shared::write).layer(axum::extract::DefaultBodyLimit::max(
                api::notify_shared::REQUEST_BYTES,
            )),
        )
        .route(
            "/cluster/v1/notify/shared",
            post(api::notify_shared::peer).layer(axum::extract::DefaultBodyLimit::max(
                api::notify_shared::REQUEST_BYTES,
            )),
        )
        .route("/notify/groups", put(api::update_notify_groups))
        .route("/notify/llm/providers", put(api::update_llm_providers))
        .route(
            "/notify/llm/providers/models",
            post(api::list_llm_provider_models),
        )
        .route("/notify/llm/search", put(api::update_llm_search))
        .route("/notify/llm/decide", put(api::update_llm_decide))
        .route("/notify/llm/decide/test", post(api::test_llm_decide))
        .route("/notify/llm/search/test", post(api::test_llm_search))
        .route(
            "/notify/llm/vision/test",
            post(api::notify_vision::test).layer(axum::extract::DefaultBodyLimit::max(
                api::notify_vision::BODY_LIMIT,
            )),
        )
        .route(
            "/notify/llm/knowledge",
            get(api::list_llm_knowledge)
                .post(api::upload_llm_knowledge)
                .layer(axum::extract::DefaultBodyLimit::max(
                    crate::notify::llm::knowledge::MAX_DOC_BYTES + 4096,
                )),
        )
        .route(
            "/notify/llm/knowledge/{id}",
            get(api::notify_knowledge::get_document)
                .put(api::notify_knowledge::save_document)
                .delete(api::delete_llm_knowledge)
                .layer(axum::extract::DefaultBodyLimit::max(
                    crate::notify::llm::knowledge::MAX_DOC_BYTES * 6 + 8192,
                )),
        )
        .route(
            "/notify/llm/knowledge/documents",
            post(api::notify_knowledge::create_document).layer(
                axum::extract::DefaultBodyLimit::max(
                    crate::notify::llm::knowledge::MAX_DOC_BYTES * 6 + 8192,
                ),
            ),
        )
        .route(
            "/notify/llm/knowledge/{id}/file",
            get(api::notify_knowledge::download_document),
        )
        .route("/notify/llm/preview", post(api::notify_knowledge::preview))
        .route(
            "/notify/llm/meme",
            get(api::list_llm_meme).post(api::create_llm_meme),
        )
        .route(
            "/notify/llm/meme/{id}",
            put(api::update_llm_meme).delete(api::delete_llm_meme),
        )
        .route("/notify/llm/meme/bulk", post(api::bulk_llm_meme))
        .route("/notify/llm/packs", get(api::list_llm_packs))
        .route("/notify/llm/packs/import", post(api::import_llm_pack))
        .route("/notify/llm/packs/install", post(api::install_llm_pack))
        .route("/notify/llm/packs/community", get(api::community_llm_packs))
        .route("/notify/llm/memory", delete(api::delete_llm_memory))
        .route("/notify/llm/members", delete(api::delete_llm_member))
        .route(
            "/notify/llm/members/name",
            post(api::update_llm_member_name),
        )
        .route(
            "/notify/llm/administrators",
            get(api::notify_assistant::list_administrators)
                .put(api::notify_assistant::administrators)
                .delete(api::notify_assistant::remove_administrator),
        )
        .route(
            "/notify/llm/characters",
            get(api::notify_assistant::characters).put(api::notify_assistant::save_character),
        )
        .route("/notify/llm/personas", put(api::update_llm_personas))
        .route(
            "/notify/llm/personas/presets",
            get(api::list_persona_presets),
        )
        .route(
            "/notify/llm/personas/presets/preview",
            post(api::preview_persona_preset),
        )
        .route(
            "/notify/llm/personas/presets/install",
            post(api::install_persona_preset),
        )
        .route("/notify/llm/unmute", put(api::unmute_llm_group))
        .route(
            "/notify/llm/stickers",
            get(api::notify_stickers::list)
                .post(api::upload_llm_sticker)
                .layer(axum::extract::DefaultBodyLimit::max(
                    crate::notify::stickers::MAX_FILE_BYTES as usize,
                )),
        )
        .route(
            "/notify/llm/stickers/bilibili",
            get(api::notify_bili_stickers::list).put(api::notify_bili_stickers::edit),
        )
        .route(
            "/notify/llm/stickers/bilibili/refresh",
            post(api::notify_bili_stickers::refresh),
        )
        .route(
            "/notify/llm/stickers/bilibili/recognize",
            post(api::notify_bili_stickers::recognize),
        )
        .route(
            "/notify/llm/stickers/packs",
            post(api::notify_stickers::create_pack),
        )
        .route(
            "/notify/llm/stickers/packs/{id}",
            put(api::notify_stickers::edit_pack).delete(api::notify_stickers::delete_pack),
        )
        .route(
            "/notify/llm/stickers/packs/{id}/categories",
            post(api::notify_stickers::create_category),
        )
        .route(
            "/notify/llm/stickers/packs/{id}/categories/{category}",
            put(api::notify_stickers::edit_category).delete(api::notify_stickers::delete_category),
        )
        .route(
            "/notify/llm/stickers/packs/{id}/export",
            get(api::notify_stickers::export),
        )
        .route(
            "/notify/llm/stickers/items/bulk",
            post(api::notify_stickers::bulk),
        )
        .route(
            "/notify/llm/stickers/review",
            get(api::notify_stickers::review),
        )
        .route(
            "/notify/llm/stickers/review/{id}",
            put(api::notify_stickers::approve_review).delete(api::notify_stickers::reject_review),
        )
        .route(
            "/notify/llm/stickers/items/{id}/meaning",
            put(api::notify_stickers::edit_meaning),
        )
        .route(
            "/notify/llm/stickers/rules",
            put(api::notify_stickers::rules),
        )
        .route(
            "/notify/llm/stickers/community",
            get(api::notify_stickers::community),
        )
        .route(
            "/notify/llm/stickers/install",
            post(api::notify_stickers::install),
        )
        .route(
            "/notify/llm/stickers/import",
            post(api::notify_stickers::import).layer(axum::extract::DefaultBodyLimit::max(
                crate::notify::stickers::MAX_ARCHIVE_BYTES,
            )),
        )
        .route(
            "/notify/llm/stickers/tags",
            put(api::update_llm_sticker_tags),
        )
        .route("/notify/llm/stickers/{file}", get(api::get_llm_sticker))
        .route("/notify/fonts", get(api::get_fonts).post(api::create_font))
        .route("/notify/fonts/selection", put(api::select_fonts))
        .route(
            "/notify/fonts/{id}",
            patch(api::patch_font).delete(api::delete_font),
        )
        .route("/notify/fonts/{id}/install", post(api::install_font))
        .route(
            "/notify/fonts/{id}/file",
            post(api::upload_font).layer(axum::extract::DefaultBodyLimit::max(40 * 1024 * 1024)),
        )
        .route("/notify/fonts/{id}/preview", get(api::preview_font))
        .route("/notify/status", get(api::notify_status))
        .route(
            "/danmaku-bot",
            get(api::danmaku_bot::get)
                .put(api::danmaku_bot::save)
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
        .nest(
            "/danmaku-bot",
            Router::new()
                .route("/account", delete(api::danmaku_bot::clear))
                .route("/account/check", post(api::danmaku_bot::check))
                .route("/account/login", post(api::danmaku_bot::login_begin))
                .route("/account/login/poll", post(api::danmaku_bot::login_poll))
                .route(
                    "/account/login/commit",
                    post(api::danmaku_bot::login_commit),
                )
                .route(
                    "/account/login/cancel",
                    post(api::danmaku_bot::login_cancel),
                )
                .route("/sources", get(api::danmaku_bot::sources))
                .route(
                    "/memory",
                    get(api::danmaku_bot::memory).delete(api::danmaku_bot::clear_memory),
                )
                .route(
                    "/memory/member-name",
                    post(api::danmaku_bot::set_member_name),
                )
                .route("/preview", post(api::danmaku_bot::preview))
                .layer(axum::extract::DefaultBodyLimit::max(16 * 1024)),
        )
        .route("/notify/test", post(api::notify_test))
        .route("/notify/openid", delete(api::notify_unbind))
        .route(
            "/notify/bind",
            post(api::notify_bind).delete(api::notify_cancel_bind),
        )
        .route("/storage", get(api::storage_status))
        .route("/storage/backup", post(api::export_storage_backup))
        .route(
            "/storage/restore",
            post(api::restore_storage_backup)
                .layer(axum::extract::DefaultBodyLimit::max(48 * 1024 * 1024)),
        )
        .route("/cluster/capabilities", get(api::storage_sync_capabilities))
        .route(
            "/youtube/cookies",
            get(api::youtube_cookie_status)
                .post(api::import_youtube_cookies)
                .delete(api::clear_youtube_cookies),
        )
        .route(
            "/player-filter",
            get(api::get_player_filter).post(api::save_player_filter),
        )
        .route("/priority-channel", post(api::update_priority_channel))
        .route(
            "/priority-channel/release-warning",
            post(api::release_priority_warning),
        )
        .route("/start", post(api::start_stream))
        .route("/stop", post(api::stop_stream))
        .route("/restart", post(api::restart_stream))
        .route("/server/restart", post(api::restart_server_process))
        .route("/danmaku", post(api::send_danmaku))
        .route("/cover", post(api::update_cover))
        .route("/area", post(api::update_area))
        .route("/title", post(api::update_title))
        .route("/channels", get(api::get_channels))
        .route(
            "/channels/resolve-youtube",
            post(api::resolve_youtube_channel),
        )
        .route("/niconico/session", get(api::niconico_session_status))
        .route("/niconico/session/check", post(api::check_niconico_session))
        .route("/areas", get(api::get_areas))
        .route("/areas/catalog", get(api::get_area_catalog))
        .route("/channel", post(api::update_channel))
        .route("/setup-status", get(api::check_setup))
        .route("/logs", get(api::get_logs_endpoint))
        .route("/setup/save-config", post(api::save_setup_config))
        .route(
            "/setup/holodex-favorites",
            post(api::preview_setup_favorites),
        )
        .route("/setup/login-status", get(api::check_login_status))
        .route("/setup/login", post(api::trigger_login))
        .route("/setup/qrcode", get(api::get_qr_code))
        .route("/setup/poll-login", post(api::poll_login))
        .route("/setup/bili-room", get(api::resolve_bili_room))
        .route("/update/check", get(api::check_updates))
        .route("/update/status", get(api::update_status))
        .route("/update/download", post(api::download_update))
        .route("/deps/status", get(api::get_deps_status))
        .route(
            "/holodex/streams",
            get(api::admin_stream_list::get_stream_list),
        )
        .route("/holodex/auth/status", get(api::holodex_auth::auth_status))
        .route("/youtube/keys", get(api::youtube_api_status::get_status))
        .route("/holodex/switch", post(api::stream_switch::switch_stream))
        .route("/refresh/youtube", get(api::refresh_youtube_status))
        .route("/refresh/twitch", get(api::refresh_twitch_status))
        .route("/refresh/niconico", get(api::refresh_niconico_status))
        .route(
            "/refresh/priority-channel",
            get(api::refresh_priority_channel_status),
        )
        .route("/banned-keywords", get(api::get_banned_keywords))
        .route("/banned-keywords", post(api::update_banned_keywords))
        .route("/toggle-youtube-monitor", post(api::toggle_youtube_monitor))
        .route("/toggle-twitch-monitor", post(api::toggle_twitch_monitor))
        .route(
            "/toggle-niconico-monitor",
            post(api::toggle_niconico_monitor),
        )
        .route("/manage/areas", get(api::get_areas_manage))
        .route("/manage/areas", post(api::add_area))
        .route("/manage/areas", put(api::update_area_manage))
        .route("/manage/areas/{id}", delete(api::delete_area))
        .route("/manage/channels", get(api::get_channels_manage))
        .route("/manage/channels", post(api::add_channel))
        .route("/manage/channels", put(api::update_channel_manage))
        .route("/manage/channels/{name}", delete(api::delete_channel))
        .route(
            "/manage/bilibili-accounts",
            get(api::bilibili_accounts::list),
        )
        .route(
            "/manage/bilibili-accounts/login",
            post(api::bilibili_accounts::login_begin),
        )
        .route(
            "/manage/bilibili-accounts/poll",
            post(api::bilibili_accounts::login_poll),
        )
        .route(
            "/manage/bilibili-accounts/save",
            post(api::bilibili_accounts::login_save),
        )
        .route(
            "/manage/bilibili-accounts/login/cancel",
            post(api::bilibili_accounts::login_cancel),
        )
        .route(
            "/manage/bilibili-accounts/assign",
            post(api::bilibili_accounts::assign),
        )
        .route(
            "/manage/bilibili-accounts/remove",
            post(api::bilibili_accounts::remove),
        )
        .route("/crop/capture/{platform}", post(api::capture_frame))
        .route("/crop/update", post(api::update_crop))
        .route("/ffmpeg-cache/update", post(api::update_ffmpeg_cache))
        .route(
            "/crop/{platform}",
            get(
                |axum::extract::Path(platform): axum::extract::Path<String>| async move {
                    match api::get_crop(platform).await {
                        Ok(response) => response.into_response(),
                        Err(status) => status.into_response(),
                    }
                },
            ),
        )
        .route(
            "/ffmpeg-cache/{platform}",
            get(
                |axum::extract::Path(platform): axum::extract::Path<String>| async move {
                    match api::get_ffmpeg_cache(platform).await {
                        Ok(response) => response.into_response(),
                        Err(status) => status.into_response(),
                    }
                },
            ),
        );
    admin_router(api_router, state, auth)
}

fn admin_router(
    routes: Router<AppState>,
    state: AppState,
    auth: std::sync::Arc<super::listen::AuthState>,
) -> Router {
    let api_router = routes
        .layer(middleware::from_fn(require_webui_auth))
        .layer(Extension(auth));

    let response_layers = ServiceBuilder::new()
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'self'; script-src 'self'; style-src 'self'; \
                 connect-src 'self' https://holodex.net; img-src 'self' https: http: data: blob:; \
                 object-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'",
            ),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::REFERRER_POLICY,
            HeaderValue::from_static("no-referrer"),
        ))
        .layer(SetResponseHeaderLayer::if_not_present(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-cache, no-store, must-revalidate"),
        ))
        .layer(CompressionLayer::new().compress_when(crate::cluster::peer_auth::PeerCompression));

    Router::new()
        .nest("/api", api_router)
        .fallback_service(super::static_assets::router(false))
        .layer(response_layers)
        .with_state(state)
}

/// Installed assets live beside the executable. The manifest directory is a
/// development fallback and does not depend on the shell's working directory.
pub(crate) fn static_asset_dir(relative: &str) -> std::path::PathBuf {
    if let Ok(executable) = std::env::current_exe() {
        if let Some(parent) = executable.parent() {
            let installed = parent.join(relative);
            if installed.is_dir() {
                return installed;
            }
        }
    }
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}
