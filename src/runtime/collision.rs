use super::*;
use crate::config::ChannelsData;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Collision {
    platform: StreamPlatform,
    target: String,
    room: String,
    room_id: i32,
}

fn mentions(title: &str, name: &str) -> bool {
    !name.trim().is_empty() && title.contains(name)
}

fn multiple_channels(title: &str, channels: &ChannelsData) -> bool {
    let title = title.to_lowercase();
    channels
        .channels
        .iter()
        .filter(|channel| {
            std::iter::once(&channel.name)
                .chain(&channel.aliases)
                .any(|name| mentions(&title, &name.to_lowercase()))
        })
        .nth(1)
        .is_some()
}

pub(super) async fn collisions(
    cfg: &Config,
    targets: &[(StreamPlatform, &str)],
) -> Result<Vec<Collision>, String> {
    if targets.is_empty() || cfg.anti_collision_list.is_empty() {
        return Ok(Vec::new());
    }
    let channels = crate::config::channel_snapshot().map_err(|error| error.to_string())?;
    let mut remaining: Vec<_> = targets
        .iter()
        .map(|&(platform, name)| {
            let aliases = channels
                .channels
                .iter()
                .find(|channel| channel.name == name)
                .map_or(&[][..], |channel| channel.aliases.as_slice());
            (platform, name, aliases)
        })
        .collect();
    let mut hits = Vec::new();
    for (room, &room_id) in &cfg.anti_collision_list {
        let title = match get_bili_live_status(room_id).await {
            Ok(status) if status.is_live => status.title,
            Ok(_) => continue,
            Err(error) => {
                tracing::warn!(
                    "获取防撞直播间 {room_id} 状态失败，{}",
                    safe_diagnostic(&error.to_string())
                );
                continue;
            }
        };
        let mut multi = None;
        remaining.retain(|&(platform, name, aliases)| {
            let matched =
                mentions(&title, name) || aliases.iter().any(|alias| mentions(&title, alias));
            if !matched || *multi.get_or_insert_with(|| multiple_channels(&title, &channels)) {
                return true;
            }
            hits.push(Collision {
                platform,
                target: name.to_owned(),
                room: room.clone(),
                room_id,
            });
            false
        });
        if remaining.is_empty() {
            break;
        }
    }
    hits.sort_by_key(|hit| hit.platform == StreamPlatform::Twitch);
    Ok(hits)
}

fn exclude_collisions(hits: &[Collision], candidates: &mut RawCandidates) {
    for hit in hits {
        match hit.platform {
            StreamPlatform::Youtube => candidates.youtube.is_live = false,
            StreamPlatform::Twitch => candidates.twitch.is_live = false,
            StreamPlatform::Niconico => candidates.niconico.is_live = false,
        }
    }
}

pub(super) async fn handle_collisions(
    cfg: &Config,
    previous: &mut Vec<Collision>,
    candidates: &mut RawCandidates,
) -> Result<CollisionResult, Box<dyn Error>> {
    let mut targets = Vec::with_capacity(2);
    if candidates.youtube.is_live {
        targets.push((StreamPlatform::Youtube, cfg.youtube.channel_name.as_str()));
    }
    if candidates.twitch.is_live {
        targets.push((StreamPlatform::Twitch, cfg.twitch.channel_name.as_str()));
    }
    let hits = collisions(cfg, &targets).await?;
    if config_changed_since_pass(cfg) {
        return Ok(CollisionResult::Continue);
    }
    exclude_collisions(&hits, candidates);
    if hits.is_empty()
        || candidates.youtube.is_live
        || candidates.twitch.is_live
        || candidates.niconico.is_live
    {
        previous.clear();
        return Ok(CollisionResult::Proceed);
    }
    if *previous != hits {
        *previous = hits;
        let mut last_room = None;
        for hit in previous.iter() {
            if last_room == Some(hit.room_id) {
                continue;
            }
            last_room = Some(hit.room_id);
            let message = format!("{}({})正在转{}", hit.room, hit.room_id, hit.target);
            tracing::warn!("检测到撞车，{}", safe_text(&message, 128));
            if let Err(error) = send_danmaku(cfg, &message).await {
                tracing::error!(
                    "撞车提示弹幕发送失败，{}",
                    safe_diagnostic(&error.to_string())
                );
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        if cfg.bililive.enable_danmaku_command {
            if !is_danmaku_commands_enabled() {
                enable_danmaku_commands(true);
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            if let Err(error) = send_danmaku(cfg, "撞车：可使用弹幕指令进行换台").await
            {
                tracing::error!(
                    "撞车换台提示弹幕发送失败，{}",
                    safe_diagnostic(&error.to_string())
                );
            }
        }
    }
    wait_config_update_or_timeout(Duration::from_secs(30)).await;
    Ok(CollisionResult::Continue)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_name_on_two_platforms_blocks_only_the_observed_source() {
        let channels = serde_json::from_value(serde_json::json!({"channels":[
            {"name":"Channel", "aliases":["same"], "platforms":{"youtube":"UCone", "twitch":"one"}},
            {"name":"Second", "aliases":[""], "platforms":{}}
        ]}))
        .unwrap();
        assert!(!multiple_channels("Channel / same", &channels));
        assert!(multiple_channels("same / SECOND", &channels));
        let hit = Collision {
            platform: StreamPlatform::Twitch,
            target: "Channel".into(),
            room: "Other".into(),
            room_id: 1,
        };
        let mut cfg = crate::test_support::config("local", 1);
        cfg.youtube.channel_name = "Channel".into();
        cfg.twitch.channel_name = "Channel".into();
        let mut candidates = stream_candidates(
            &cfg,
            PassSources {
                youtube: Ok(Default::default()),
                twitch: Ok(SourceStatus {
                    is_live: true,
                    ..Default::default()
                }),
                niconico: Ok(SourceStatus {
                    is_live: true,
                    ..Default::default()
                }),
                nico_channel_id: "secondary".into(),
                nico_channel_name: "Another".into(),
                priority_youtube: Ok(Default::default()),
                priority_twitch: Ok(Default::default()),
            },
        );
        exclude_collisions(&[hit], &mut candidates);
        assert!(!candidates.twitch.is_live);
        assert!(candidates.niconico.is_live);
    }
}
