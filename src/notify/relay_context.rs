use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RelaySource {
    pub(crate) node_id: String,
    pub(crate) platform: String,
    pub(crate) channel_id: String,
    pub(crate) stream_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RelayContext {
    pub(crate) room_id: u64,
    pub(crate) source: RelaySource,
    pub(crate) title: String,
    pub(crate) observed_at: u64,
}

impl RelayContext {
    pub(crate) fn valid_for(&self, room_id: u64, message_at: u64) -> bool {
        self.room_id > 0
            && self.room_id == room_id
            && self.observed_at > 0
            && message_at
                .checked_sub(self.observed_at)
                .is_some_and(|age| age <= 30)
            && valid_text(&self.title, 1024)
            && valid_text(&self.source.node_id, 128)
            && valid_text(&self.source.platform, 16)
            && valid_text(&self.source.channel_id, 512)
            && self
                .source
                .stream_id
                .as_ref()
                .is_none_or(|stream_id| valid_text(stream_id, 512))
    }

    pub(crate) fn bytes(&self) -> usize {
        16 + self.title.len()
            + self.source.node_id.len()
            + self.source.platform.len()
            + self.source.channel_id.len()
            + self.source.stream_id.as_ref().map_or(0, String::len)
    }
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

pub(crate) fn capture(
    cfg: &crate::config::Config,
    room_id: u64,
    message_at: u64,
) -> Option<RelayContext> {
    let (node_id, snapshot) = crate::cluster::relay::observed(cfg, room_id, message_at)?;
    let context = RelayContext {
        room_id: snapshot.room_id,
        source: RelaySource {
            node_id,
            platform: snapshot.stream.platform,
            channel_id: snapshot.stream.channel_id,
            stream_id: snapshot.stream.stream_id,
        },
        title: snapshot.stream.title?,
        observed_at: snapshot.observed_at,
    };
    context.valid_for(room_id, message_at).then_some(context)
}
