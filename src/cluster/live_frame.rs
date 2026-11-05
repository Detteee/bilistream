//! A single signed, bounded cache-frame read. Persistent bot sync carries no pixels.
use crate::plugins::ffmpeg::frame::{Capture, CapturedFrame, FrameCursor, FrameOrigin};
use crate::storage::Store;
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use std::{io, sync::Arc, time::Duration};

pub(crate) const REQUEST_BYTES: usize = 1024;
pub(crate) const RESPONSE_BYTES: usize = 512 * 1024;
const METADATA_BYTES: usize = 4096;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub room_id: u64,
    pub known: Option<FrameCursor>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Reply {
    Warming {
        cursor: FrameCursor,
    },
    Unchanged {
        cursor: FrameCursor,
    },
    Ready {
        cursor: FrameCursor,
        origin: FrameOrigin,
        jpeg_base64: String,
        sampled_at_ms: u64,
        width: u32,
        height: u32,
    },
    Busy,
    Unavailable,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "直播画面响应无效")
}

impl Request {
    pub(crate) fn validate(&self) -> io::Result<()> {
        if self.room_id == 0
            || serde_json::to_vec(self).map_err(|_| invalid())?.len() > REQUEST_BYTES
            || self
                .known
                .as_ref()
                .is_some_and(|c| !valid_cursor(c, self.room_id))
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn valid_cursor(cursor: &FrameCursor, room: u64) -> bool {
    cursor.room_id == room
        && !cursor.boot_id.is_empty()
        && cursor.boot_id.len() <= 128
        && cursor.session.id() > 0
        && cursor.crop.is_none_or(|(w, h, x, y)| {
            w > 0 && h > 0 && x.checked_add(w).is_some() && y.checked_add(h).is_some()
        })
}

impl Reply {
    pub(crate) fn from_result(result: io::Result<Capture>) -> Self {
        match result {
            Ok(Capture::Warming(cursor)) => Self::Warming { cursor },
            Ok(Capture::Unchanged(cursor)) => Self::Unchanged { cursor },
            Ok(Capture::Ready(frame)) => Self::Ready {
                cursor: frame.cursor,
                origin: frame.origin,
                jpeg_base64: STANDARD.encode(frame.jpeg),
                sampled_at_ms: frame.sampled_at_ms,
                width: frame.width,
                height: frame.height,
            },
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Self::Busy,
            Err(_) => Self::Unavailable,
        }
    }

    pub(crate) fn into_capture(self, room: u64, producer: &str) -> io::Result<Capture> {
        let cursor = match &self {
            Self::Warming { cursor } | Self::Unchanged { cursor } | Self::Ready { cursor, .. } => {
                cursor
            }
            Self::Busy => return Err(io::Error::from(io::ErrorKind::WouldBlock)),
            Self::Unavailable => return Err(io::Error::from(io::ErrorKind::NotFound)),
        };
        if !valid_cursor(cursor, room) {
            return Err(invalid());
        }
        match self {
            Self::Warming { cursor } => Ok(Capture::Warming(cursor)),
            Self::Unchanged { cursor } => Ok(Capture::Unchanged(cursor)),
            Self::Ready {
                cursor,
                origin,
                jpeg_base64,
                sampled_at_ms,
                width,
                height,
            } => {
                let limit = crate::plugins::ffmpeg::frame::MAX_JPEG_BYTES;
                let side = crate::plugins::ffmpeg::frame::MAX_SIDE;
                if origin.node_id != producer
                    || jpeg_base64.len() > limit.div_ceil(3) * 4
                    || width == 0
                    || height == 0
                    || width > side
                    || height > side
                    || serde_json::to_vec(&(&cursor, &origin))
                        .map_err(|_| invalid())?
                        .len()
                        > METADATA_BYTES
                {
                    return Err(invalid());
                }
                let jpeg = STANDARD.decode(jpeg_base64).map_err(|_| invalid())?;
                if jpeg.is_empty() || jpeg.len() > limit {
                    return Err(invalid());
                }
                let dimensions = image::ImageReader::with_format(
                    std::io::Cursor::new(&jpeg),
                    image::ImageFormat::Jpeg,
                )
                .into_dimensions()
                .map_err(|_| invalid())?;
                if dimensions != (width, height) {
                    return Err(invalid());
                }
                Ok(Capture::Ready(CapturedFrame {
                    cursor,
                    origin,
                    jpeg,
                    sampled_at_ms,
                    width,
                    height,
                }))
            }
            Self::Busy | Self::Unavailable => unreachable!(),
        }
    }
}

pub(crate) async fn fetch(
    store: Arc<Store>,
    producer: &str,
    request: Request,
    timeout: Duration,
) -> io::Result<Capture> {
    request.validate()?;
    let room = request.room_id;
    let membership = super::membership::Membership::new(store);
    let client = super::peer_call::peer_client()?;
    let response = super::peer_call::send_ordinary_with(
        &membership,
        &client,
        producer,
        super::peer_call::routes::LIVE_FRAME,
        serde_json::to_vec(&request).map_err(|_| invalid())?,
        timeout,
    )
    .await?;
    if response.status != 200 || response.body.len() > RESPONSE_BYTES {
        return Err(invalid());
    }
    let reply: Reply = serde_json::from_slice(&response.body).map_err(|_| invalid())?;
    reply.into_capture(room, producer)
}

#[cfg(test)]
mod tests;
