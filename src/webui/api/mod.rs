use axum::{
    extract::Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use futures_util::future::join_all;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use super::state::{
    get_logs, get_status_cache, platform_channel_configured, refresh_status_cache_config_from,
    update_status_cache_with, BiliStatus, NetworkStatus, NicoStatus, PriorityChannelStatus,
    StatusData, TwStatus, YtStatus,
};
use crate::cluster::{
    apply_cluster_node_mode_locally, apply_monitored_config, cache_active_monitor_state_from_peer,
    cluster_sync_config_from_config, finalize_cluster_node_switch,
    get_cluster_status as load_cluster_status, monitored_config_integrity_version_from_payload,
    monitored_config_version, push_active_monitor_state_to_peers, push_monitored_config_to_peers,
    sync_monitored_config_after_change, ClusterActiveMonitorStateRequest,
    ClusterApplyNodeModeRequest, ClusterDrainRequest, ClusterFailoverRequest,
    ClusterHeartbeatRequest, ClusterStatus, ClusterSyncConfigRequest,
};
use crate::config::{load_config, ClusterConfig, ClusterPeer, Config};
use crate::plugins::{
    bili_change_live_title, bili_start_live, bili_stop_live, bili_update_area, bilibili,
    get_bili_account_diagnostics, get_bili_live_status, get_bili_profile, get_bili_room_lock,
    get_ffmpeg_cache_speed, get_ffmpeg_network_stats, get_ffmpeg_speed, is_ffmpeg_hls_cache_active,
    set_config_updated,
};
use crate::updater;

pub(crate) mod admin_stream_list;
pub(crate) mod ai_usage;
pub(crate) mod bilibili_accounts;
mod cluster;
mod cluster_membership;
mod config;
mod crop;
pub(crate) mod danmaku_bot;
pub(crate) mod danmaku_bot_peer;
pub(crate) mod history;
pub(crate) mod holodex_auth;
pub(crate) mod live_frame;
mod manage;
pub(crate) mod notify;
pub(crate) mod notify_bili_stickers;
pub(crate) mod notify_knowledge;
pub(crate) mod notify_plugins;
pub(crate) mod notify_resources;
pub(crate) mod notify_shared;
pub(crate) mod notify_stickers;
pub(crate) mod notify_vision;
mod setup;
mod setup_data;
mod status;
mod storage;
mod stream_control;
pub(crate) mod stream_switch;
pub(crate) mod uploads;
pub(crate) mod youtube_api_status;

pub use cluster::*;
pub use cluster_membership::*;
pub use config::*;
pub use crop::*;
pub use manage::*;
pub(crate) use notify::get_notify;
pub(crate) mod notify_assistant;
pub(crate) mod notify_character_profiles;
pub(crate) mod notify_domain;
mod notify_learned;
mod notify_learning_runs;
pub(crate) mod notify_publication;
pub(crate) mod notify_rules;
pub(crate) use notify::fonts_api::{
    create_font, delete_font, get_fonts, install_font, patch_font, preview_font, select_fonts,
    upload_font,
};
pub(crate) use notify::llm_api::{
    bulk_llm_meme, community_llm_packs, create_llm_meme, delete_llm_knowledge, delete_llm_member,
    delete_llm_meme, delete_llm_memory, get_llm_sticker, import_llm_pack, install_llm_pack,
    install_persona_preset, list_llm_knowledge, list_llm_meme, list_llm_packs,
    list_llm_provider_models, list_persona_presets, preview_persona_preset, test_llm_decide,
    test_llm_search, unmute_llm_group, update_llm_decide, update_llm_member_name, update_llm_meme,
    update_llm_personas, update_llm_providers, update_llm_search, update_llm_sticker_tags,
    upload_llm_knowledge, upload_llm_sticker,
};
pub use notify::notify_status;
pub(crate) use notify::{
    notify_bind, notify_cancel_bind, notify_test, notify_unbind, peer_bot_text,
    peer_credentials_save, peer_openid_pull, peer_openid_push, update_notify, update_notify_groups,
};
pub use setup::*;
pub use setup_data::{get_area_catalog, preview_setup_favorites, resolve_youtube_channel};
pub use status::*;
pub use storage::*;
pub use stream_control::*;

fn config_save_status(error: Box<dyn std::error::Error>) -> StatusCode {
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
    {
        StatusCode::CONFLICT
    } else {
        tracing::error!(
            "配置保存失败：{}",
            crate::logging::safe_diagnostic(&error.to_string())
        );
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

#[derive(Serialize)]
pub struct ApiResponse<T> {
    success: bool,
    data: Option<T>,
    message: Option<String>,
}

impl<T: Serialize> IntoResponse for ApiResponse<T> {
    fn into_response(self) -> Response {
        Json(self).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::{
        all_monitor_toggles_off, apply_monitor_toggle_state_to_config,
        monitor_toggle_state_from_config, monitored_config_from_config,
        resolve_source_monitor_plan, resolve_source_monitor_plan_with_cache, ChannelTargetState,
        ClusterHealth, ClusterNodeRole, ClusterNodeSnapshot, MonitorToggleState,
    };
    use crate::config::ClusterPeer;
    use crate::StatusData;

    #[test]
    fn websub_settings_accept_only_http_urls_and_real_ports() {
        assert!(validate_websub(None, None).is_ok());
        assert!(validate_websub(Some(""), Some(3151)).is_ok());
        assert!(validate_websub(Some("https://yt.example.com/websub/youtube"), None).is_ok());
        assert!(validate_websub(Some("http://1.2.3.4:3151/websub/youtube"), None).is_ok());
        assert!(validate_websub(Some("ftp://example.com/x"), None).is_err());
        assert!(validate_websub(Some("example.com/websub"), None).is_err());
        assert!(validate_websub(None, Some(0)).is_err());
    }

    #[test]
    fn browser_edits_merge_unrelated_changes_but_reject_stale_fields() {
        let expected = HashMap::from([("interval".to_string(), json!(30))]);
        let patch = json!({"interval": 75, "auto_cover": null});
        assert!(validate_edit_preconditions(
            &json!({"interval": 30, "auto_cover": true}),
            &patch,
            Some(&expected)
        )
        .is_ok());
        assert_eq!(
            validate_edit_preconditions(
                &json!({"interval": 45, "auto_cover": true}),
                &patch,
                Some(&expected)
            ),
            Err(EDIT_CONFLICT)
        );
        assert_eq!(
            validate_edit_preconditions(
                &json!({"interval": 30, "auto_cover": true}),
                &json!({"interval": 75, "auto_cover": false}),
                Some(&expected)
            ),
            Err(EDIT_INVALID)
        );
        assert!(validate_edit_preconditions(&json!({}), &patch, None).is_ok());
    }

    #[test]
    fn keyword_preconditions_compare_array_contents() {
        let expected = HashMap::from([("streaming_banned_keywords".to_string(), json!(["old"]))]);
        let patch = json!({"streaming_banned_keywords": []});
        assert_eq!(
            validate_edit_preconditions(
                &json!({"streaming_banned_keywords": ["new"]}),
                &patch,
                Some(&expected)
            ),
            Err(EDIT_CONFLICT)
        );
        assert!(validate_edit_preconditions(
            &json!({"streaming_banned_keywords": ["old"]}),
            &patch,
            Some(&expected)
        )
        .is_ok());
    }

    #[test]
    fn qr_images_are_local_svg_and_oversized_payloads_fail() {
        use base64::Engine as _;
        let image = qr_code_data_url("https://example.invalid/login?token=测试").unwrap();
        let encoded = image.strip_prefix("data:image/svg+xml;base64,").unwrap();
        let svg = String::from_utf8(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
        )
        .unwrap();
        assert!(svg.contains("<svg"));
        assert!(!svg.contains("example.invalid"));
        assert!(qr_code_data_url(&"x".repeat(10000)).is_err());
    }

    #[test]
    fn active_owner_status_preserves_configured_monitor_toggles() {
        let expected = enabled_status_toggles();
        let mut status = expected.clone();

        apply_effective_local_monitor_state(&mut status, true);

        assert_eq!(
            status.bilibili.enable_danmaku_command,
            expected.bilibili.enable_danmaku_command
        );
        assert_eq!(
            status.youtube.as_ref().unwrap().enable_monitor,
            expected.youtube.as_ref().unwrap().enable_monitor
        );
        assert_eq!(
            status.twitch.as_ref().unwrap().enable_monitor,
            expected.twitch.as_ref().unwrap().enable_monitor
        );
        assert_eq!(
            status.niconico.as_ref().unwrap().enable_monitor,
            expected.niconico.as_ref().unwrap().enable_monitor
        );
        assert_eq!(
            status.priority_channel.as_ref().unwrap().enabled,
            expected.priority_channel.as_ref().unwrap().enabled
        );
        assert_eq!(
            status.priority_channel.as_ref().unwrap().auto_restart,
            expected.priority_channel.as_ref().unwrap().auto_restart
        );
    }

    #[test]
    fn standby_status_hides_every_runtime_monitor_toggle() {
        let mut status = enabled_status_toggles();

        apply_effective_local_monitor_state(&mut status, false);

        assert!(!status.bilibili.enable_danmaku_command);
        assert!(!status.youtube.unwrap().enable_monitor);
        assert!(!status.twitch.unwrap().enable_monitor);
        assert!(!status.niconico.unwrap().enable_monitor);
        let priority = status.priority_channel.unwrap();
        assert!(!priority.enabled);
        assert!(!priority.auto_restart);
    }

    fn enabled_status_toggles() -> StatusData {
        StatusData {
            bilibili: BiliStatus {
                enable_danmaku_command: true,
                ..BiliStatus::default()
            },
            youtube: Some(YtStatus {
                is_live: false,
                source_state: crate::webui::state::SourceState::Offline,
                enable_monitor: true,
                warning_held: false,
                title: None,
                topic: None,
                check_error: None,
                thumbnail: None,
                channel_name: "youtube".to_string(),
                channel_id: "youtube-id".to_string(),
                quality: "best".to_string(),
                area_id: 1,
                area_name: "area".to_string(),
                crop_enabled: false,
                ffmpeg_cache_enabled: false,
                ffmpeg_cache_latency_secs: 0,
            }),
            twitch: Some(TwStatus {
                is_live: false,
                source_state: crate::webui::state::SourceState::Offline,
                enable_monitor: true,
                warning_held: false,
                title: None,
                game: None,
                check_error: None,
                thumbnail: None,
                channel_name: "twitch".to_string(),
                channel_id: "twitch-id".to_string(),
                quality: "best".to_string(),
                area_id: 1,
                area_name: "area".to_string(),
                crop_enabled: false,
                ffmpeg_cache_enabled: false,
                ffmpeg_cache_latency_secs: 0,
            }),
            niconico: Some(NicoStatus {
                is_live: false,
                source_state: crate::webui::state::SourceState::Offline,
                enable_monitor: true,
                warning_held: false,
                title: None,
                check_error: None,
                channel_name: "niconico".to_string(),
                channel_id: "vspo".to_string(),
                live_id: None,
                thumbnail: None,
                scheduled_start: None,
                quality: "best".to_string(),
                area_id: 1,
                area_name: "area".to_string(),
                crop_enabled: false,
                ffmpeg_cache_enabled: false,
                ffmpeg_cache_latency_secs: 0,
            }),
            priority_channel: Some(PriorityChannelStatus {
                default_area_name: Some("测试分区".into()),
                enabled: true,
                source_state: crate::webui::state::SourceState::Offline,
                auto_restart: true,
                warning_held: false,
                channel_name: "priority".to_string(),
                is_live: false,
                platform: None,
                title: None,
                check_error: None,
                default_area: 1,
            }),
        }
    }

    #[test]
    fn monitor_target_reload_needed_only_for_enable_or_enabled_channel_change() {
        assert!(!monitor_target_reload_needed(
            true, true, "Channel", "Channel", "id", "id",
        ));
        assert!(monitor_target_reload_needed(
            true, false, "Channel", "Channel", "id", "id",
        ));
        assert!(monitor_target_reload_needed(
            false, true, "Channel", "Channel", "id", "id",
        ));
        assert!(monitor_target_reload_needed(
            true, true, "Channel", "Other", "id", "id",
        ));
        assert!(monitor_target_reload_needed(
            true, true, "Channel", "Channel", "id", "other-id",
        ));
        assert!(!monitor_target_reload_needed(
            false, false, "Channel", "Other", "id", "other-id",
        ));
    }

    #[test]
    fn crop_update_validation_rejects_incomplete_or_zero_size() {
        let disabled = UpdateCropRequest {
            platform: "youtube".to_string(),
            enabled: false,
            width: None,
            height: None,
            x: None,
            y: None,
            channel_id: None,
            episode_id: None,
        };
        assert!(crop_config_from_update(&disabled).unwrap().is_none());

        let missing = UpdateCropRequest {
            platform: "youtube".to_string(),
            enabled: true,
            width: Some(1920),
            height: None,
            x: Some(0),
            y: Some(0),
            channel_id: None,
            episode_id: None,
        };
        assert_eq!(
            crop_config_from_update(&missing).unwrap_err(),
            "启用裁剪时需要填写宽高与坐标"
        );

        let zero_width = UpdateCropRequest {
            platform: "youtube".to_string(),
            enabled: true,
            width: Some(0),
            height: Some(1080),
            x: Some(0),
            y: Some(0),
            channel_id: None,
            episode_id: None,
        };
        assert_eq!(
            crop_config_from_update(&zero_width).unwrap_err(),
            "裁剪宽高需大于 0"
        );

        let valid = UpdateCropRequest {
            platform: "youtube".to_string(),
            enabled: true,
            width: Some(1280),
            height: Some(720),
            x: Some(10),
            y: Some(20),
            channel_id: Some(" UCtest ".into()),
            episode_id: Some(" 316566340211 ".into()),
        };
        let crop = crop_config_from_update(&valid)
            .unwrap()
            .expect("valid crop should be returned");
        assert_eq!(crop.width, 1280);
        assert_eq!(crop.height, 720);
        assert_eq!(crop.x, 10);
        assert_eq!(crop.y, 20);
        assert_eq!(crop.channel_id.as_deref(), Some("UCtest"));
        assert_eq!(crop.episode_id.as_deref(), Some("316566340211"));
    }

    /// Monitor flags off and the channel names this module's cache tests
    /// assert on; everything else is the shared fixture.
    fn status_cache_test_config() -> Config {
        let mut config = crate::test_support::config("status-cache", 0);
        config.cluster = ClusterConfig::default();
        config.youtube.enable_monitor = false;
        config.twitch.enable_monitor = false;
        config.youtube.channel_name = "yt-channel".to_string();
        config.twitch.channel_name = "tw-channel".to_string();
        config.enable_youtube_monitor = false;
        config.enable_twitch_monitor = false;
        config
    }

    #[test]
    fn monitor_toggle_match_requires_top_level_and_platform_flags() {
        let mut cfg = status_cache_test_config();
        cfg.youtube.enable_monitor = true;
        cfg.enable_youtube_monitor = false;
        cfg.twitch.enable_monitor = false;
        cfg.enable_twitch_monitor = true;

        assert!(!youtube_monitor_toggle_matches(&cfg, true));
        assert!(!twitch_monitor_toggle_matches(&cfg, false));

        cfg.enable_youtube_monitor = true;
        cfg.enable_twitch_monitor = false;

        assert!(youtube_monitor_toggle_matches(&cfg, true));
        assert!(twitch_monitor_toggle_matches(&cfg, false));
    }

    fn healthy_cluster_node(
        node_id: &str,
        monitor_toggles: MonitorToggleState,
        channel_targets: ChannelTargetState,
    ) -> ClusterNodeSnapshot {
        ClusterNodeSnapshot {
            execution: None,
            monitor_revision: None,
            restart: None,
            self_check: None,
            node_id: node_id.to_string(),
            name: node_id.to_string(),
            api_url: format!("http://{}", node_id),
            priority: 0,
            last_seen: Some(1),
            is_local: false,
            role: ClusterNodeRole::Standby,
            execution_role: Default::default(),
            health: ClusterHealth {
                healthy: true,
                reason: "healthy".to_string(),
                stale: false,
                stream_degraded: false,
            },
            draining: false,
            network_unstable: false,
            ffmpeg_running: false,
            active_stream: None,
            relay: None,
            status: None,
            network: None,
            config_version: String::new(),
            failed_restarts: 0,
            monitor_toggles,
            channel_targets,
            yt_index_version: None,
            websub: None,
            yt_index: None,
            notify: None,
            notify_capable: false,
            notify_authority: false,
            notify_gateway_held: None,
            notify_appsecret_set: None,
            notify_appid_set: None,
            notify_openid_set: None,
            notify_credentials_generation: None,
            notify_openid_rebind: None,
            notify_bot_profile_sync_version: None,
            separate_historical_reviews: false,
            danmaku_bot_version: None,
            notify_bot_profile: None,
            notify_bot_owner: None,
            bili_live: None,
            warning_exempt_cooldown: None,
        }
    }

    fn cluster_status_with_node(node: ClusterNodeSnapshot) -> ClusterStatus {
        ClusterStatus {
            enabled: true,
            local_node_id: "local".to_string(),
            active_owner: Some(node.node_id.clone()),
            lease_until: Some(30),
            config_version: String::new(),
            auto_failover: true,
            public_status: crate::config::PublicStatusConfig::default(),
            nodes: vec![node],
        }
    }

    fn enabled_monitor_toggles() -> MonitorToggleState {
        MonitorToggleState {
            enable_danmaku_command: true,
            enable_youtube_monitor: true,
            enable_twitch_monitor: false,
            youtube_enable_monitor: true,
            twitch_enable_monitor: false,
            priority_channel_enabled: true,
            priority_channel_auto_restart: false,
            niconico_enable_monitor: true,
        }
    }

    fn channel_targets(label: &str) -> ChannelTargetState {
        ChannelTargetState {
            youtube_channel_name: format!("yt-{}", label),
            youtube_channel_id: format!("ytid-{}", label),
            youtube_video_id: None,
            twitch_channel_name: format!("tw-{}", label),
            twitch_channel_id: format!("twid-{}", label),
            priority_channel_name: format!("priority-{}", label),
            priority_youtube_channel_id: format!("priority-yt-{}", label),
            priority_twitch_channel_id: format!("priority-tw-{}", label),
        }
    }

    #[test]
    fn node_switch_toggle_resolution_prefers_authoritative_export_over_stale_snapshot() {
        let cfg = status_cache_test_config();
        let before = cluster_status_with_node(healthy_cluster_node(
            "source",
            enabled_monitor_toggles(),
            ChannelTargetState::default(),
        ));
        let exported = monitored_config_from_config(&status_cache_test_config());

        let resolved = resolve_source_monitor_plan(&cfg, &before, "source", &exported, true)
            .map(|plan| plan.0);

        assert_eq!(resolved, Some(all_monitor_toggles_off()));
    }

    #[test]
    fn node_switch_toggle_resolution_applies_freshly_enabled_export() {
        let cfg = status_cache_test_config();
        let before = cluster_status_with_node(healthy_cluster_node(
            "source",
            all_monitor_toggles_off(),
            ChannelTargetState::default(),
        ));
        let expected_toggles = enabled_monitor_toggles();
        let mut source_cfg = status_cache_test_config();
        apply_monitor_toggle_state_to_config(&mut source_cfg, &expected_toggles);
        let exported = monitored_config_from_config(&source_cfg);

        let resolved = resolve_source_monitor_plan(&cfg, &before, "source", &exported, true)
            .map(|plan| plan.0);

        assert_eq!(resolved, Some(expected_toggles));
    }

    #[test]
    fn node_switch_preserves_known_all_off_cache() {
        let cfg = status_cache_test_config();
        let before = cluster_status_with_node(healthy_cluster_node(
            "source",
            all_monitor_toggles_off(),
            ChannelTargetState::default(),
        ));
        let exported = monitored_config_from_config(&status_cache_test_config());

        let resolved = resolve_source_monitor_plan_with_cache(
            &cfg,
            &before,
            "source",
            &exported,
            false,
            Some((all_monitor_toggles_off(), ChannelTargetState::default())),
        )
        .map(|plan| plan.0);

        assert_eq!(resolved, Some(all_monitor_toggles_off()));
    }

    #[test]
    fn node_switch_toggle_resolution_uses_current_local_toggles() {
        let mut cfg = status_cache_test_config();
        cfg.cluster.node_id = "local".to_string();
        cfg.bililive.enable_danmaku_command = true;
        cfg.enable_youtube_monitor = true;
        cfg.youtube.enable_monitor = true;
        cfg.priority_channel.enabled = true;
        let before = ClusterStatus {
            enabled: true,
            local_node_id: "local".to_string(),
            active_owner: Some("local".to_string()),
            lease_until: Some(30),
            config_version: String::new(),
            auto_failover: true,
            public_status: crate::config::PublicStatusConfig::default(),
            nodes: Vec::new(),
        };
        let exported = monitored_config_from_config(&status_cache_test_config());

        let resolved =
            resolve_source_monitor_plan(&cfg, &before, "local", &exported, true).map(|plan| plan.0);

        assert_eq!(resolved, Some(monitor_toggle_state_from_config(&cfg)));
    }

    #[test]
    fn node_switch_without_source_evidence_does_not_invent_an_all_off_plan() {
        let cfg = status_cache_test_config();
        let before = ClusterStatus {
            enabled: true,
            local_node_id: "local".to_string(),
            active_owner: Some("source".to_string()),
            lease_until: Some(30),
            config_version: String::new(),
            auto_failover: true,
            public_status: crate::config::PublicStatusConfig::default(),
            nodes: Vec::new(),
        };
        let exported = monitored_config_from_config(&status_cache_test_config());

        let resolved =
            resolve_source_monitor_plan_with_cache(&cfg, &before, "source", &exported, false, None);

        assert_eq!(resolved, None);
    }

    #[test]
    fn node_switch_toggle_resolution_accepts_authoritative_exported_all_off() {
        let cfg = status_cache_test_config();
        let before = ClusterStatus {
            enabled: true,
            local_node_id: "local".to_string(),
            active_owner: Some("source".to_string()),
            lease_until: Some(30),
            config_version: String::new(),
            auto_failover: true,
            public_status: crate::config::PublicStatusConfig::default(),
            nodes: Vec::new(),
        };
        let exported = monitored_config_from_config(&status_cache_test_config());

        let resolved =
            resolve_source_monitor_plan_with_cache(&cfg, &before, "source", &exported, true, None);

        assert_eq!(resolved.map(|plan| plan.0), Some(all_monitor_toggles_off()));
    }

    #[test]
    fn cluster_failover_target_validation_rejects_unknown_nodes() {
        let mut cfg = status_cache_test_config();
        cfg.cluster.node_id = "local".to_string();
        cfg.cluster.peers = vec![ClusterPeer {
            node_id: "peer".to_string(),
            name: "Peer".to_string(),
            api_url: "http://peer".to_string(),
            priority: 1,
        }];

        assert_eq!(
            normalize_cluster_failover_target(&cfg, Some(" peer ".to_string())).unwrap(),
            Some("peer".to_string())
        );
        assert_eq!(normalize_cluster_failover_target(&cfg, None).unwrap(), None);
        assert!(normalize_cluster_failover_target(&cfg, Some(" ".to_string())).is_err());
        assert!(normalize_cluster_failover_target(&cfg, Some("missing".to_string())).is_err());
    }

    #[test]
    fn failover_without_an_owner_skips_handoff_and_can_force_recovery() {
        let status = ClusterStatus {
            enabled: true,
            local_node_id: "local".to_string(),
            active_owner: None,
            lease_until: None,
            config_version: String::new(),
            auto_failover: false,
            public_status: crate::config::PublicStatusConfig::default(),
            nodes: Vec::new(),
        };

        assert!(cluster_transfer_plan(status, "target").is_none());
    }

    #[test]
    fn failover_with_an_owner_prepares_normal_handoff() {
        let status = ClusterStatus {
            enabled: true,
            local_node_id: "local".to_string(),
            active_owner: Some("source".to_string()),
            lease_until: Some(30),
            config_version: String::new(),
            auto_failover: false,
            public_status: crate::config::PublicStatusConfig::default(),
            nodes: Vec::new(),
        };

        let (_, source, target) =
            cluster_transfer_plan(status, "target").expect("owner should produce a handoff");
        assert_eq!(source, "source");
        assert_eq!(target, "target");
    }

    #[test]
    fn node_switch_channel_resolution_prefers_current_exported_config() {
        let cfg = status_cache_test_config();
        let stale_targets = channel_targets("stale");
        let current_targets = channel_targets("current");
        let before = cluster_status_with_node(healthy_cluster_node(
            "source",
            MonitorToggleState::default(),
            stale_targets,
        ));
        let mut exported_cfg = status_cache_test_config();
        exported_cfg.youtube.channel_name = current_targets.youtube_channel_name.clone();
        exported_cfg.youtube.channel_id = current_targets.youtube_channel_id.clone();
        exported_cfg.twitch.channel_name = current_targets.twitch_channel_name.clone();
        exported_cfg.twitch.channel_id = current_targets.twitch_channel_id.clone();
        exported_cfg.priority_channel.channel_name = current_targets.priority_channel_name.clone();
        exported_cfg.priority_channel.youtube_channel_id =
            current_targets.priority_youtube_channel_id.clone();
        exported_cfg.priority_channel.twitch_channel_id =
            current_targets.priority_twitch_channel_id.clone();
        let exported = monitored_config_from_config(&exported_cfg);

        let resolved = resolve_source_monitor_plan(&cfg, &before, "source", &exported, true)
            .unwrap()
            .1;

        assert_eq!(resolved, current_targets);
    }

    #[test]
    fn disabled_platform_monitors_keep_configured_channel_status() {
        let mut status = StatusData::default();
        crate::webui::state::apply_status_cache_config(&mut status, &status_cache_test_config());
        let youtube = status.youtube.expect("youtube status should be present");
        let twitch = status.twitch.expect("twitch status should be present");

        assert!(!youtube.is_live);
        assert_eq!(youtube.channel_name, "yt-channel");
        assert_eq!(youtube.channel_id, "ytid");
        assert!(!twitch.is_live);
        assert_eq!(twitch.channel_name, "tw-channel");
        assert_eq!(twitch.channel_id, "twid");
    }

    #[test]
    fn monitor_toggle_sync_generation_rejects_stale_work() {
        let first = next_active_monitor_sync_generation();
        assert!(active_monitor_sync_generation_is_current(first));

        let second = next_active_monitor_sync_generation();
        assert!(!active_monitor_sync_generation_is_current(first));
        assert!(active_monitor_sync_generation_is_current(second));
    }

    #[test]
    fn screen_session_parser_matches_named_session() {
        let screen_list = "\
There is a screen on:
\t906.b\t(06/28/2026 11:22:57 PM)\t(Attached)
1 Socket in /run/screen/S-root.
";

        assert_eq!(
            find_screen_session_by_name(screen_list, "b"),
            Some("906.b".to_string())
        );
        assert_eq!(find_screen_session_by_name(screen_list, "bb"), None);
    }
}
