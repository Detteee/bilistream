//! Crop lasts for one source episode.
//!
//! A Bilibili cut (挂机判定), ffmpeg restart, or cluster handoff does not
//! drop it. It is dropped only when that channel's live (video id / live id)
//! ends, a different broadcast starts, or the restream target moves to
//! another channel.

use crate::config::{Config, CropConfig};

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

impl CropConfig {
    pub fn ffmpeg_rect(&self) -> (u32, u32, u32, u32) {
        (self.width, self.height, self.x, self.y)
    }

    /// True when this crop is still for `channel_id` / `episode_id`.
    ///
    /// A missing channel bind matches any channel (legacy config). A missing
    /// episode bind matches any episode until the first push fills it in.
    pub fn applies_to(&self, channel_id: &str, episode_id: Option<&str>) -> bool {
        if let Some(bound) = nonempty(self.channel_id.as_deref()) {
            if bound != channel_id.trim() {
                return false;
            }
        }
        if let Some(bound) = nonempty(self.episode_id.as_deref()) {
            if let Some(episode) = nonempty(episode_id) {
                if bound != episode {
                    return false;
                }
            }
        }
        true
    }
}

pub fn slot<'a>(cfg: &'a mut Config, platform: &str) -> Option<&'a mut Option<CropConfig>> {
    match platform {
        "YT" | "youtube" => Some(&mut cfg.youtube.crop),
        "TW" | "twitch" => Some(&mut cfg.twitch.crop),
        "NC" | "niconico" => Some(&mut cfg.niconico.crop),
        _ => None,
    }
}

/// Fill missing identity when this crop is actually used on a live.
/// Returns whether the stored crop changed.
pub fn bind_if_applies(
    crop: &mut Option<CropConfig>,
    channel_id: &str,
    episode_id: Option<&str>,
) -> bool {
    let Some(crop) = crop.as_mut() else {
        return false;
    };
    if !crop.applies_to(channel_id, episode_id) {
        return false;
    }
    let mut changed = false;
    if nonempty(crop.channel_id.as_deref()).is_none() {
        if let Some(channel) = nonempty(Some(channel_id)) {
            crop.channel_id = Some(channel.to_string());
            changed = true;
        }
    }
    if nonempty(crop.episode_id.as_deref()).is_none() {
        if let Some(episode) = nonempty(episode_id) {
            crop.episode_id = Some(episode.to_string());
            changed = true;
        }
    }
    changed
}

/// Ready crop for this push. A new live on the same channel drops the old
/// rectangle; a different channel leaves it stored.
/// Returns whether the stored crop changed.
pub fn prepare_for_push(
    crop: &mut Option<CropConfig>,
    channel_id: &str,
    episode_id: Option<&str>,
) -> bool {
    if crop
        .as_ref()
        .is_some_and(|current| current.applies_to(channel_id, episode_id))
    {
        return bind_if_applies(crop, channel_id, episode_id);
    }
    let Some(current) = crop.as_ref() else {
        return false;
    };
    let same_channel = match nonempty(current.channel_id.as_deref()) {
        Some(bound) => bound == channel_id.trim(),
        None => true,
    };
    let new_live = matches!(
        (nonempty(current.episode_id.as_deref()), nonempty(episode_id)),
        (Some(bound), Some(episode)) if bound != episode
    );
    if same_channel && new_live {
        *crop = None;
        return true;
    }
    false
}

pub fn ffmpeg_rect_for(
    crop: &Option<CropConfig>,
    channel_id: &str,
    episode_id: Option<&str>,
) -> Option<(u32, u32, u32, u32)> {
    crop.as_ref()
        .filter(|crop| crop.applies_to(channel_id, episode_id))
        .map(CropConfig::ffmpeg_rect)
}

/// The live we were pushing ended or became a different broadcast.
/// Crop for a different channel is left alone (priority overlay, etc.).
pub fn on_source_over(
    crop: &mut Option<CropConfig>,
    channel_id: &str,
    episode_id: Option<&str>,
) -> bool {
    let Some(current) = crop.as_ref() else {
        return false;
    };
    let same_channel = match nonempty(current.channel_id.as_deref()) {
        Some(bound) => bound == channel_id.trim(),
        None => true,
    };
    if !same_channel {
        return false;
    }
    let same_episode = match (
        nonempty(current.episode_id.as_deref()),
        nonempty(episode_id),
    ) {
        (Some(bound), Some(episode)) => bound == episode,
        (Some(_), None) => false,
        _ => true,
    };
    if !same_episode {
        return false;
    }
    *crop = None;
    true
}

/// Operator changed the restream target. Keep crop only if it was saved for
/// the new identity (裁剪切换 writes that bind before the switch).
pub fn on_target_change(
    crop: &mut Option<CropConfig>,
    previous_channel: &str,
    previous_episode: Option<&str>,
    new_channel: &str,
    new_episode: Option<&str>,
) -> bool {
    let prev_ch = nonempty(Some(previous_channel));
    let new_ch = nonempty(Some(new_channel));
    let prev_ep = nonempty(previous_episode);
    let new_ep = nonempty(new_episode);
    let channel_changed = prev_ch != new_ch;
    let episode_changed = matches!((prev_ep, new_ep), (Some(a), Some(b)) if a != b);
    if !channel_changed && !episode_changed {
        return false;
    }
    if crop.as_ref().is_some_and(|current| {
        let bound_ch = nonempty(current.channel_id.as_deref());
        let bound_ep = nonempty(current.episode_id.as_deref());
        let channel_ok = bound_ch == new_ch;
        // Unbound episode is a 裁剪切换 (channel written, live id binds on
        // the first push). A bound episode must still match the new live.
        let episode_ok = match (bound_ep, new_ep) {
            (Some(bound), Some(episode)) => bound == episode,
            (None, _) => true,
            (Some(_), None) => true,
        };
        channel_ok && episode_ok
    }) {
        return false;
    }
    if crop.is_some() {
        *crop = None;
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crop(channel: Option<&str>, episode: Option<&str>) -> CropConfig {
        CropConfig {
            width: 1280,
            height: 720,
            x: 10,
            y: 20,
            channel_id: channel.map(str::to_string),
            episode_id: episode.map(str::to_string),
        }
    }

    #[test]
    fn bili_cut_keeps_crop_for_the_same_episode() {
        let mut stored = Some(crop(Some("UCtest"), Some("video-1")));
        assert!(!on_source_over(
            &mut stored,
            "other-channel",
            Some("video-1")
        ));
        assert!(stored.is_some());
        assert_eq!(
            ffmpeg_rect_for(&stored, "UCtest", Some("video-1")),
            Some((1280, 720, 10, 20))
        );
        assert!(!bind_if_applies(&mut stored, "UCtest", Some("video-1")));
    }

    #[test]
    fn source_end_or_new_broadcast_drops_this_episode() {
        let mut stored = Some(crop(Some("UCtest"), Some("video-1")));
        assert!(on_source_over(&mut stored, "UCtest", Some("video-1")));
        assert!(stored.is_none());

        let mut stored = Some(crop(Some("UCtest"), None));
        assert!(on_source_over(&mut stored, "UCtest", Some("video-1")));
        assert!(stored.is_none());
    }

    #[test]
    fn a_different_channel_push_does_not_steal_the_stored_crop() {
        let mut stored = Some(crop(Some("channel-a"), Some("ep-a")));
        assert_eq!(ffmpeg_rect_for(&stored, "channel-b", Some("ep-b")), None);
        assert!(!on_source_over(&mut stored, "channel-b", Some("ep-b")));
        assert!(stored.is_some());
    }

    #[test]
    fn switching_channel_drops_crop_unless_it_was_saved_for_the_new_one() {
        let mut stored = Some(crop(Some("channel-a"), None));
        assert!(on_target_change(
            &mut stored,
            "channel-a",
            None,
            "channel-b",
            None
        ));
        assert!(stored.is_none());

        let mut stored = Some(crop(Some("channel-b"), None));
        assert!(!on_target_change(
            &mut stored,
            "channel-a",
            None,
            "channel-b",
            None
        ));
        assert_eq!(
            stored.as_ref().unwrap().channel_id.as_deref(),
            Some("channel-b")
        );
    }

    #[test]
    fn a_new_live_id_drops_crop_bound_to_the_old_episode() {
        let mut stored = Some(crop(Some("vspo"), Some("316566340211")));
        assert!(on_target_change(
            &mut stored,
            "vspo",
            Some("316566340211"),
            "vspo",
            Some("316566340212")
        ));
        assert!(stored.is_none());
    }

    #[test]
    fn crop_switch_keeps_a_channel_bind_until_the_first_push() {
        let mut stored = Some(crop(Some("vspo"), None));
        assert!(!on_target_change(
            &mut stored,
            "vspo",
            Some("316566340211"),
            "vspo",
            Some("316566340212")
        ));
        assert!(stored.is_some());
    }

    #[test]
    fn same_twitch_stream_id_survives_another_push() {
        let mut stored = Some(crop(Some("login"), Some("316566340211")));
        assert!(!prepare_for_push(
            &mut stored,
            "login",
            Some("316566340211")
        ));
        assert_eq!(
            ffmpeg_rect_for(&stored, "login", Some("316566340211")),
            Some((1280, 720, 10, 20))
        );
    }

    #[test]
    fn first_push_binds_the_episode_without_changing_the_rect() {
        let mut stored = Some(crop(Some("UCtest"), None));
        assert!(prepare_for_push(&mut stored, "UCtest", Some("video-1")));
        assert_eq!(
            stored.as_ref().unwrap().episode_id.as_deref(),
            Some("video-1")
        );
        assert_eq!(
            ffmpeg_rect_for(&stored, "UCtest", Some("video-1")),
            Some((1280, 720, 10, 20))
        );
        assert_eq!(ffmpeg_rect_for(&stored, "UCtest", Some("video-2")), None);
        assert!(prepare_for_push(&mut stored, "UCtest", Some("video-2")));
        assert!(stored.is_none());
    }

    #[test]
    fn legacy_crop_without_binds_applies_until_the_channel_changes() {
        let mut stored = Some(crop(None, None));
        assert_eq!(
            ffmpeg_rect_for(&stored, "UCtest", Some("video-1")),
            Some((1280, 720, 10, 20))
        );
        assert!(on_target_change(
            &mut stored,
            "UCtest",
            None,
            "UCother",
            None
        ));
        assert!(stored.is_none());
    }
}
