//! Whether an unaddressed line is talking to the assistant.
//!
//! The reply model is slow and priced per generated token, so a group that
//! says eighty lines a minute would cost a fortune just to be looked at. The
//! operator can put a small decision model in front of it instead: one POST,
//! a typed answer, no prose (TypeSafe Jev is the shape this speaks).
//!
//! Two rules keep it honest. It only ever *adds* a reason to stay quiet — the
//! cheap gates (`@`, the bot's names, a quote of its own line) run first and
//! never call it. And everything about a failure is silence: a judge that
//! times out, rate limits or answers with prose must not make the bot chatty.

use std::time::Duration;

use serde_json::{json, Value};
use zeroize::Zeroizing;

use super::complete;
use crate::notify::config::{LlmDecide, MAX_DECIDE_PER_HOUR};

/// Judging is on the critical path of "somebody said something"; four seconds
/// is generous for a classifier and short enough to still feel like a chat.
pub(crate) const JUDGE_TIMEOUT: Duration = Duration::from_secs(4);

/// How many turns of the room the judge gets. Enough to see who is talking to
/// whom, short enough to stay cheap.
pub(crate) const RECENT_TURNS: usize = 6;

/// The vendor's own address when the operator left the field empty.
pub(crate) const DEFAULT_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";

/// A judge that is configured but cannot be reached. Never fatal: the caller
/// treats all three as "stay quiet".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    /// 429: the key's per-minute quota is spent.
    Busy,
    /// The endpoint answered, but not with the shape we asked for.
    Rejected,
    /// DNS, timeout, TLS, connection reset.
    Unreachable,
}

impl Error {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Error::Busy => "judge_busy",
            Error::Rejected => "judge_rejected",
            Error::Unreachable => "judge_unreachable",
        }
    }
}

/// What the judge was shown. Owned so the caller can hand it to a task.
#[derive(Debug, Clone, Default)]
pub(crate) struct Situation {
    /// The room's last turns, oldest first: `(who, what)`.
    pub recent: Vec<(String, String)>,
    /// The assistant's last line in this group, if it has one.
    pub ours: Option<String>,
    /// The line being judged.
    pub line: String,
}

/// The judge's answer, already reduced to what the worker needs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Verdict {
    pub speak: bool,
    /// Probability that the line is for the bot, in thousandths.
    pub probability: u16,
    /// Which of the four readings the judge picked.
    pub intent: String,
}

/// One configured decision model. Built per use from the config and the sealed
/// key, which is also how the panel can change it without a restart.
pub(crate) struct Judge {
    http: reqwest::Client,
    endpoint: String,
    key: Zeroizing<String>,
    model: String,
    confidence: u16,
}

impl Judge {
    /// `None` when the switch is off or the key was never saved: a judge with
    /// no credential cannot answer, and asking anyway would only log noise.
    pub(crate) fn new(cfg: &LlmDecide, key: &str) -> Option<Self> {
        if !cfg.enabled || key.trim().is_empty() {
            return None;
        }
        let endpoint = cfg.endpoint.trim();
        let endpoint = if endpoint.is_empty() {
            DEFAULT_ENDPOINT.to_string()
        } else {
            endpoint.to_string()
        };
        let model = cfg.model.trim();
        Some(Self {
            http: complete::client(),
            endpoint,
            key: Zeroizing::new(key.trim().to_string()),
            model: if model.is_empty() {
                "jev-latest".to_string()
            } else {
                model.to_string()
            },
            confidence: cfg.confidence_permille.min(1_000),
        })
    }

    /// The ceiling per group per hour, for the caller's budget.
    pub(crate) fn hourly(cfg: &LlmDecide) -> u32 {
        cfg.hourly().min(MAX_DECIDE_PER_HOUR)
    }

    /// Ask. Every error means silence, and the caller is expected to log the
    /// code rather than the body: the body is a probability about somebody's
    /// sentence.
    pub(crate) async fn ask(&self, situation: &Situation) -> Result<Verdict, Error> {
        let reply = self
            .http
            .post(&self.endpoint)
            .bearer_auth(self.key.as_str())
            .timeout(JUDGE_TIMEOUT)
            .json(&request(&self.model, situation))
            .send()
            .await
            .map_err(|_| Error::Unreachable)?;
        if reply.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(Error::Busy);
        }
        if !reply.status().is_success() {
            return Err(Error::Rejected);
        }
        let body: Value = reply.json().await.map_err(|_| Error::Rejected)?;
        read(&body, self.confidence).ok_or(Error::Rejected)
    }
}

/// The request body: one POST, two questions, one shared state.
///
/// The instructions are English on purpose — the vendor says the model reads
/// instructions literally and is much weaker in Chinese — while the state stays
/// in whatever language the group actually wrote.
pub(crate) fn request(model: &str, situation: &Situation) -> Value {
    let recent: Vec<Value> = situation
        .recent
        .iter()
        .rev()
        .take(RECENT_TURNS)
        .rev()
        .map(|(who, what)| json!({ "who": who, "said": what }))
        .collect();
    let state = json!({
        "room": { "recent": recent, "assistant_last": situation.ours },
        "candidate": situation.line,
    });
    json!({
        "model": model,
        "state": state,
        "questions": {
            "should_reply": {
                "type": "noul",
                "instructions": "Is the candidate message addressed to the assistant bot, \
                                 or does it invite the bot to answer? People talking among \
                                 themselves about something unrelated must be false.",
            },
            "intent": {
                "type": "choice",
                "instructions": "What is the candidate message about?",
                "criteria": {
                    "asking_the_bot": "a question or remark aimed at the assistant",
                    "about_streams": "who is live, schedules, channels, streamers",
                    "smalltalk": "members chatting among themselves",
                    "other": "anything else",
                },
            },
        },
    })
}

/// Read the answer. `None` when the shape is not the one we asked for.
pub(crate) fn read(body: &Value, confidence: u16) -> Option<Verdict> {
    let answers = body.get("answers")?;
    let noul = answers.get("should_reply")?.get("noul")?.as_f64()?;
    let probability = (noul.clamp(0.0, 1.0) * 1_000.0).round() as i64;
    let intent = answers
        .get("intent")
        .and_then(|intent| intent.get("choice"))
        .and_then(Value::as_str)
        .unwrap_or("other")
        .to_string();
    // A line the judge reads as plain chatter has to clear a higher bar than a
    // line it reads as aimed at the bot: the same 0.7 means different things.
    let bar = match intent.as_str() {
        "asking_the_bot" => i64::from(confidence).saturating_sub(100),
        "other" => i64::from(confidence).saturating_add(100),
        _ => i64::from(confidence),
    };
    Some(Verdict {
        speak: probability >= bar,
        probability: probability.clamp(0, 1_000) as u16,
        intent,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn situation() -> Situation {
        Situation {
            recent: vec![
                ("群友".to_string(), "还有谁在播".to_string()),
                ("助理".to_string(), "看这个".to_string()),
            ],
            ours: Some("看这个".to_string()),
            line: "再发".to_string(),
        }
    }

    #[test]
    fn the_request_carries_the_room_the_last_line_and_two_questions() {
        let body = request("jev-latest", &situation());
        assert_eq!(body["model"], "jev-latest");
        assert_eq!(body["state"]["candidate"], "再发");
        assert_eq!(body["state"]["room"]["recent"][0]["said"], "还有谁在播");
        assert_eq!(body["state"]["room"]["assistant_last"], "看这个");
        assert_eq!(body["questions"]["should_reply"]["type"], "noul");
        assert_eq!(body["questions"]["intent"]["type"], "choice");
    }

    #[test]
    fn a_short_history_keeps_only_the_recent_turns() {
        let mut s = situation();
        s.recent = (0..20)
            .map(|index| ("群友".to_string(), format!("第{index}句")))
            .collect();
        let body = request("jev-latest", &s);
        let recent = body["state"]["room"]["recent"].as_array().unwrap();
        assert_eq!(recent.len(), RECENT_TURNS);
        assert_eq!(recent[RECENT_TURNS - 1]["said"], "第19句");
    }

    #[test]
    fn the_threshold_is_a_settings_value_not_a_constant() {
        let body = json!({
            "answers": {
                "should_reply": { "type": "noul", "noul": 0.65 },
                "intent": { "type": "choice", "choice": "smalltalk" },
            }
        });
        assert!(!read(&body, 700).unwrap().speak, "六成五还不够七成");
        assert!(read(&body, 600).unwrap().speak, "阈值调低就该接");
    }

    #[test]
    fn a_line_aimed_at_the_bot_clears_a_lower_bar_than_plain_chatter() {
        let aimed = json!({
            "answers": {
                "should_reply": { "noul": 0.62 },
                "intent": { "choice": "asking_the_bot" },
            }
        });
        let chatter = json!({
            "answers": {
                "should_reply": { "noul": 0.62 },
                "intent": { "choice": "smalltalk" },
            }
        });
        assert!(read(&aimed, 700).unwrap().speak);
        assert!(!read(&chatter, 700).unwrap().speak);
    }

    #[test]
    fn an_answer_in_another_shape_is_a_failure_not_a_guess() {
        assert!(read(&json!({ "answers": {} }), 700).is_none());
        assert!(read(&json!({ "text": "接" }), 700).is_none());
        assert!(read(&json!({}), 700).is_none());
    }

    #[test]
    fn a_judge_without_a_key_or_a_switch_is_never_built() {
        crate::install_crypto_provider();
        let cfg = LlmDecide::default();
        assert!(Judge::new(&cfg, "k").is_none(), "开关默认关");
        let on = LlmDecide {
            enabled: true,
            ..LlmDecide::default()
        };
        assert!(Judge::new(&on, "  ").is_none(), "没 key 判不了");
        let judge = Judge::new(&on, " k ").expect("有开关有 key");
        assert_eq!(judge.endpoint, DEFAULT_ENDPOINT);
        assert_eq!(judge.model, "jev-latest");
        assert_eq!(judge.confidence, 700);
    }
}
