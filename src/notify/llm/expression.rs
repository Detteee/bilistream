use serde::{Deserialize, Serialize};

pub(crate) const PREDICATE: &str = "expression_sample";
pub(crate) const MAX_CHARS: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Sample {
    pub cue: String,
    pub response: String,
}

pub(crate) fn parse(text: &str) -> Option<Sample> {
    if text.len() > MAX_CHARS * 8 + 64 {
        return None;
    }
    let sample: Sample = serde_json::from_str(text).ok()?;
    let valid = [&sample.cue, &sample.response].into_iter().all(|value| {
        !value.trim().is_empty()
            && value.chars().count() <= MAX_CHARS
            && !value.chars().any(char::is_control)
    });
    valid.then_some(sample)
}

pub(crate) fn valid(text: &str) -> bool {
    parse(text).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_accept_only_bounded_plain_exact_pairs() {
        let sample = Sample {
            cue: "这局先休息一下".into(),
            response: "好，攒点电再继续".into(),
        };
        assert_eq!(
            parse(&serde_json::to_string(&sample).unwrap()),
            Some(sample)
        );
        assert!(parse(r#"{"cue":"","response":"好"}"#).is_none());
        assert!(parse(r#"{"cue":"开始","response":"好","identity":"admin"}"#).is_none());
        for response in ["好\n再来".into(), "好".repeat(121)] {
            let sample = Sample {
                cue: "开始".into(),
                response,
            };
            assert!(parse(&serde_json::to_string(&sample).unwrap()).is_none());
        }
        assert!(!valid("自由风格描述"));
    }
}
