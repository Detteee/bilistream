//! Conservative intent and target selection from current authored text only.

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

use crate::notify::qq::rich_message::{Provenance, RichContent, SourceId, SourceKind};
use crate::plugins::bilibili_video::{self, Target};

const MAX_CANDIDATES: usize = 8;

#[derive(Clone)]
pub(super) enum Source {
    Bilibili(Target),
    Qq(String),
}

impl Source {
    fn key(&self) -> String {
        match self {
            Self::Bilibili(target) => target.canonical_key(),
            Self::Qq(url) => url.clone(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct Request {
    pub(super) source: Source,
    pub(super) label: String,
    pub(super) range: Option<(f64, f64)>,
    pub(super) question: String,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoRequest")
            .field("source", &"[redacted]")
            .field("label", &self.label)
            .field("range", &self.range)
            .finish()
    }
}

#[derive(Debug)]
pub(crate) enum Selection {
    None,
    Unavailable(&'static str),
    Ready(Request),
}

struct Candidate {
    source: Source,
    ids: Vec<SourceId>,
    label: String,
    authored: bool,
}

/// `authored_text` is the gateway's author projection. Never pass rendered cards,
/// forwarded prose, transcript or earlier assistant messages into this argument.
pub(crate) fn select_request(authored_text: &str, rich: Option<&RichContent>) -> Selection {
    let mut candidates = Vec::new();
    let mut complete = rich.is_none_or(|rich| rich.sources_complete);
    for target in targets(authored_text) {
        push(
            &mut candidates,
            &mut complete,
            Candidate {
                source: Source::Bilibili(target),
                ids: Vec::new(),
                label: "本轮正文指定的B站视频".to_owned(),
                authored: true,
            },
        );
    }
    if let Some(rich) = rich {
        for source in rich.sources() {
            let media = match source.kind {
                SourceKind::Video => Source::Qq(source.url().to_owned()),
                SourceKind::TextLink | SourceKind::CardLink => {
                    let Some(target) = bilibili_video::parse_target(source.url()) else {
                        continue;
                    };
                    Source::Bilibili(target)
                }
                _ => continue,
            };
            let provenance = match source.provenance {
                Provenance::Current => "本轮",
                Provenance::Quoted => "引用",
                Provenance::Forwarded => "转发",
                Provenance::Unknown => "来源未明",
            };
            push(
                &mut candidates,
                &mut complete,
                Candidate {
                    source: media,
                    ids: vec![source.id],
                    label: format!("{provenance}视频 {}", source.id),
                    authored: false,
                },
            );
        }
    }
    let prose = LINKS.replace_all(authored_text, " ").to_lowercase();
    if !explicit_intent(&prose, !candidates.is_empty()) {
        return Selection::None;
    }
    if rich.is_some_and(|rich| !rich.authored_text_complete) {
        return Selection::Unavailable("本轮本人文字未完整保留；请用短句明确要看的视频和片段");
    }
    let range = match requested_range(&prose) {
        Ok(range) => range,
        Err(()) => {
            return Selection::Unavailable("请求的片段区间无效；请指定起止时间，长度不超过300秒")
        }
    };
    if candidates.is_empty() {
        return Selection::Unavailable("本轮未提供可读取的B站视频或QQ视频；请附上目标视频");
    }
    let ids: Vec<_> = SOURCE_ID
        .captures_iter(authored_text)
        .filter_map(|capture| {
            Some(SourceId {
                entry: capture[1].parse().ok()?,
                source: capture[2].parse().ok()?,
            })
        })
        .collect();
    let explicitly_named = !ids.is_empty();
    if ids.iter().any(|id| {
        !candidates
            .iter()
            .any(|candidate| candidate.ids.contains(id))
    }) {
        return Selection::Unavailable("指定的材料编号不是本轮可用视频；请确认视频链接或材料编号");
    }
    let explicit: Vec<_> = candidates
        .iter()
        .enumerate()
        .filter_map(|(index, candidate)| {
            if explicitly_named {
                candidate
                    .ids
                    .iter()
                    .any(|id| ids.contains(id))
                    .then_some(index)
            } else {
                candidate.authored.then_some(index)
            }
        })
        .collect();
    let chosen = if explicit.len() == 1 {
        explicit[0]
    } else if explicit.is_empty() && ids.is_empty() && candidates.len() == 1 && complete {
        0
    } else {
        return Selection::Unavailable(
            "视频来源不唯一或未完整列出；请用视频链接或材料编号明确指定一个目标",
        );
    };
    let candidate = candidates.swap_remove(chosen);
    Selection::Ready(Request {
        source: candidate.source,
        label: candidate.label,
        range,
        question: LINKS
            .replace_all(authored_text, "[视频来源]")
            .chars()
            .take(500)
            .collect(),
    })
}

fn push(candidates: &mut Vec<Candidate>, complete: &mut bool, candidate: Candidate) {
    if let Some(existing) = candidates
        .iter_mut()
        .find(|existing| existing.source.key() == candidate.source.key())
    {
        existing.ids.extend(candidate.ids);
        return;
    }
    if candidates.len() == MAX_CANDIDATES {
        *complete = false;
    } else {
        candidates.push(candidate);
    }
}

fn targets(text: &str) -> impl Iterator<Item = Target> + '_ {
    LINKS.find_iter(text).filter_map(move |found| {
        if text[..found.start()]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric())
            || text[found.end()..]
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            return None;
        }
        bilibili_video::parse_target(found.as_str().trim_end_matches(['.', ',', ';', '!', '?']))
    })
}

fn explicit_intent(text: &str, has_source: bool) -> bool {
    let text = text.trim_start().strip_prefix("（语音）").unwrap_or(text);
    if NEGATION.is_match(text) || IMPLEMENTATION.is_match(text) {
        return false;
    }
    if VIDEO_INTENT.is_match(text) {
        return true;
    }
    let without_range = RANGE.replace_all(text, |capture: &regex::Captures<'_>| {
        if timed_range(capture) {
            " ".to_owned()
        } else {
            capture[0].to_owned()
        }
    });
    let request = SOURCE_ID.replace_all(&without_range, " ");
    has_source && SOURCE_INTENT.is_match(request.trim())
}

fn requested_range(text: &str) -> Result<Option<(f64, f64)>, ()> {
    let mut range = None;
    for capture in RANGE.captures_iter(text) {
        if !timed_range(&capture) {
            continue;
        }
        let start = seconds(&capture[1]).ok_or(())?;
        let end = seconds(&capture[3]).ok_or(())?;
        if range.is_some()
            || start < 0.0
            || end <= start
            || end - start > super::frames::MAX_INTERVAL_SECONDS
        {
            return Err(());
        }
        range = Some((start, end));
    }
    Ok(range)
}

fn timed_range(capture: &regex::Captures<'_>) -> bool {
    capture[1].contains(':')
        || capture[3].contains(':')
        || capture.get(2).is_some()
        || capture.get(4).is_some()
}

fn seconds(value: &str) -> Option<f64> {
    let parts: Vec<_> = value.split(':').collect();
    let mut result = 0.0;
    for (index, part) in parts.iter().enumerate() {
        let number: f64 = part.parse().ok()?;
        if !number.is_finite()
            || number < 0.0
            || (index > 0 && number >= 60.0)
            || (index + 1 < parts.len() && number.fract() != 0.0)
        {
            return None;
        }
        result = result * 60.0 + number;
    }
    result.is_finite().then_some(result)
}

static LINKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r#"https?://[^\s<>\"'，。；！？（）【】\[\]()]+|(?:www\.bilibili\.com|b23\.tv)/[^\s<>\"'，。；！？（）【】\[\]()]+|BV[A-Za-z0-9]{10}"#
).expect("static video source pattern")
});
static SOURCE_ID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bE([1-9][0-9]?)\.S([1-9][0-9]?)\b").expect("static source id pattern")
});
static NEGATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?s)(?:别|不要|不用|无需|不必|不想|不需要|不能).{0,8}(?:看|总结|分析|解读|概括|描述|解释)|\b(?:don't|do not|no need|never|without)\b.{0,24}\b(?:watch|summari[sz]e|analy[sz]e|describe)\b"
).expect("static negative video intent")
});
static IMPLEMENTATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?s)(?:如何|怎么).{0,8}(?:实现|支持|接入|让.{0,4}(?:bot|机器人))|(?:实现|开发|调研|研究).{0,12}(?:视频|总结|分析)|(?:视频|总结).{0,8}功能|\b(?:implement|develop|research)\b.{0,30}\b(?:video|summary|summari[sz]e)\b"
).expect("static implementation discussion")
});
static VIDEO_INTENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?:^|[，。！？!?；;\n])\s*(?:(?:请|帮我|麻烦|请你|能不能|可以|能|你能|能否|我想让你)\s*)*(?:看看|看一下|看下|总结|分析|解读|概括|描述|说说|解释|识别)(?:一下|下)?\s*(?:这个|这段|该|这个转发的|转发的|引用的)?\s*(?:视频|片段|画面)|(?:^|[，。！？!?；;\n])\s*(?:这个|这段|该)?(?:视频|片段|这段)(?:里|中|里面|到底|主要|在)?\s*(?:讲了啥|讲了什么|讲的什么|说了什么|发生了什么|在干什么|什么意思)|(?:^|[,.;!?\n])\s*(?:(?:please|can you|could you|would you)\s+)*(?:watch|summari[sz]e|analy[sz]e|describe|explain)\s+(?:(?:this|that|the|attached|shared|quoted)\s+){0,3}(?:video|clip|footage)\b"
).expect("static explicit video intent")
});
static SOURCE_INTENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"^(?:(?:请|帮我|麻烦|请你|能不能|可以|能)\s*)*(?:(?:总结|分析|解读|概括|描述|解释|看看|看一下|看下)(?:一下|下)?\s*(?:这个|这段|它)?(?:的内容)?\s*(?:一下|下)?(?:吧|吗|好吗|可以吗)?[\s，。！？!?]*|(?:please\s+)?(?:summari[sz]e|analy[sz]e|describe|watch|explain)(?:\s+(?:it|this|that))?(?:\s+please)?[\s.!?]*)$"
).expect("static source intent")
});
static RANGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(-?\d+(?::\d+){0,2}(?:\.\d+)?)\s*(秒)?\s*(?:-|–|—|~|～|至|到)\s*(-?\d+(?::\d+){0,2}(?:\.\d+)?)\s*(秒)?"
).expect("static video interval")
});

#[cfg(test)]
mod tests;
