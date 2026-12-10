use super::*;

#[derive(Clone)]
pub(super) struct LolMonitor {
    pub(super) cfg: Config,
    pub(super) puuid: String,
    pub(super) riot_api_key: String,
}

pub(super) fn invalid_player_word(ids: &[String], words: &str) -> Option<String> {
    words
        .lines()
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .find(|word| ids.iter().any(|id| id.contains(word)))
        .map(str::to_owned)
}

impl LolMonitor {
    pub(super) fn new(cfg: &Config, puuid: String) -> Option<Self> {
        if puuid.is_empty() {
            return None;
        }
        let Some(riot_api_key) = normalized_api_key(cfg.riot_api_key.as_deref()) else {
            tracing::warn!("LOL 监控 跳过本次检测：Riot API Key 未配置");
            return None;
        };
        Some(Self {
            cfg: cfg.clone(),
            puuid,
            riot_api_key,
        })
    }

    pub(super) async fn invalid_word(&self) -> Option<String> {
        let ids = match current_game_riot_ids(&self.riot_api_key, &self.puuid)
            .await
            .map_err(|error| error.to_string())
        {
            Ok(Some(ids)) => ids,
            Ok(None) => return None,
            Err(error) => {
                tracing::warn!("LOL 监控查询失败；{}", safe_diagnostic(&error));
                return None;
            }
        };
        let words = crate::storage::read_text("invalid_words.txt").ok()?;
        invalid_player_word(&ids, &words)
    }

    pub(super) async fn run(self, session: ffmpeg::FfmpegSession, context: String) {
        let interval = Duration::from_secs(self.cfg.lol_monitor_interval.unwrap_or(1).max(1));
        loop {
            tokio::time::sleep(interval).await;
            if let Some(word) = self.invalid_word().await {
                let cfg = self.cfg.clone();
                // The supervisor validates the session and excludes replacement
                // startup until the remote stop has completed. Stale probes have
                // no global flag to mutate and cannot stop a replacement.
                ffmpeg::stop_ffmpeg_session_with(session, async move {
                    tracing::error!(
                        "{context} 玩家ID包含禁用词 {}，停止B站直播",
                        safe_text(&word, 32)
                    );
                    match bili_stop_live(&cfg).await {
                        Ok(()) => {
                            bilistream::notify::live_ended(BroadcastEndCause::ContentRejected)
                        }
                        Err(error) => {
                            tracing::error!(
                                "{context} 停止B站直播失败；{}",
                                safe_diagnostic(&error.to_string())
                            );
                        }
                    }
                    if let Err(error) = send_danmaku(&cfg, "检测到玩家ID存在违词汇，停止直播").await
                    {
                        tracing::error!(
                            "{context} 发送弹幕失败；{}",
                            safe_diagnostic(&error.to_string())
                        );
                    }
                    if cfg.bililive.enable_danmaku_command && !is_danmaku_commands_enabled() {
                        enable_danmaku_commands(true);
                    }
                })
                .await;
                break;
            }
        }
    }
}

pub(super) async fn update_area(current_area: u64, new_area: u64) -> Result<(), Box<dyn Error>> {
    if current_area != new_area {
        tracing::info!(
            "分区改变（{} → {}）",
            area_label(current_area),
            area_label(new_area)
        );
        let cfg = load_config().await?;
        bili_update_area(&cfg, new_area).await?;
    }
    Ok(())
}
