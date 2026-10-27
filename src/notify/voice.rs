//! What the model reads when the message is not text.
//!
//! A voice message arrives with an empty `content` and a `voice` attachment.
//! QQ ships its own transcription (`asr_refer_text`) with the event, so using it
//! costs nothing — and skipping it means the bot answers a question nobody
//! asked, or answers an empty turn. When there is no transcript the model is
//! told so; pretending nothing arrived is how invented answers happen.

use super::qq::gateway::Attachment;

/// Longest transcript kept. QQ's own ASR is a sentence or two; anything longer
/// is a paste, and the tail is where the prompt budget would go.
pub(crate) const SPEECH_MAX_CHARS: usize = 400;

/// Read when a voice message could not be transcribed.
pub(crate) const UNHEARD: &str =
    "（对方发来一条语音，你听不到内容。不要猜说了什么，可以请对方打字。）";

/// The text the job should carry. Text wins over a transcript: a message that
/// has both is already readable, and mixing the two would read as two people.
pub(crate) fn heard(content: &str, attachment: Option<&Attachment>) -> String {
    let text = content.trim();
    if !text.is_empty() {
        return text.to_string();
    }
    let Some(voice) = attachment.filter(|attachment| attachment.is_voice()) else {
        return String::new();
    };
    match voice.asr.as_deref() {
        Some(transcript) => format!("（语音）{}", clip(transcript.trim())),
        None => UNHEARD.to_string(),
    }
}

fn clip(text: &str) -> &str {
    match text.char_indices().nth(SPEECH_MAX_CHARS) {
        Some((cut, _)) => &text[..cut],
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::super::qq::gateway::Attachment;
    use super::*;

    fn voice(content_type: &str, asr: Option<&str>) -> Attachment {
        Attachment {
            content_type: content_type.into(),
            url: "https://multimedia.nt.qq.com.cn/a?rkey=x".into(),
            asr: asr.map(str::to_string),
        }
    }

    #[test]
    fn a_transcript_becomes_the_text_the_model_reads() {
        let spoken = voice("voice", Some(" 今晚播什么 "));
        assert_eq!(heard("", Some(&spoken)), "（语音）今晚播什么");
    }

    #[test]
    fn a_voice_message_without_a_transcript_says_so_instead_of_nothing() {
        assert_eq!(heard("", Some(&voice("voice", None))), UNHEARD);
        assert_eq!(heard("   ", Some(&voice("audio/silk", None))), UNHEARD);
    }

    #[test]
    fn typed_text_wins_over_a_transcript() {
        let spoken = voice("voice", Some("顺便问下"));
        assert_eq!(heard("  看图了吗  ", Some(&spoken)), "看图了吗");
    }

    #[test]
    fn an_image_or_no_attachment_leaves_the_text_alone() {
        let image = Attachment {
            content_type: "image/png".into(),
            url: "https://multimedia.nt.qq.com.cn/a.png?rkey=x".into(),
            asr: Some("这不是语音".into()),
        };
        assert_eq!(heard("", Some(&image)), "");
        assert_eq!(heard("说点啥", Some(&image)), "说点啥");
        assert_eq!(heard("", None), "");
    }

    #[test]
    fn a_long_transcript_is_cut_on_a_character_boundary() {
        let long = "字".repeat(SPEECH_MAX_CHARS + 50);
        let spoken = heard("", Some(&voice("voice", Some(&long))));
        assert_eq!(
            spoken.chars().count(),
            "（语音）".chars().count() + SPEECH_MAX_CHARS
        );
    }

    #[test]
    fn the_attachment_debug_never_shows_the_transcript() {
        let spoken = voice("voice", Some("我的手机号是 13800000000"));
        let text = format!("{spoken:?}");
        assert!(!text.contains("13800000000"), "{text}");
        assert!(!text.contains("rkey"), "{text}");
    }
}
