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
use crate::notify::config::{DecideStyle, LlmDecide, MAX_DECIDE_PER_HOUR};

/// Judging is on the critical path of "somebody said something"; four seconds
/// is generous for a classifier and short enough to still feel like a chat.
pub(crate) const JUDGE_TIMEOUT: Duration = Duration::from_secs(4);

/// How many turns of the room the judge gets. A turn is one line each way, so
/// the window is twice this many entries: enough to see who is talking to whom,
/// short enough to stay cheap.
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
    /// The relay answered 5xx: the model it mapped is not served over the path
    /// we called (a Jev-only channel asked for `chat/completions`, say).
    Upstream,
    /// A wall in front of the endpoint answered instead: a Cloudflare
    /// challenge, a captive portal, a proxy login page. The verdict cannot be
    /// read out of HTML, and retrying the same way will not change that.
    Blocked,
}

impl Error {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Error::Busy => "judge_busy",
            Error::Rejected => "judge_rejected",
            Error::Unreachable => "judge_unreachable",
            Error::Blocked => "judge_blocked",
            Error::Upstream => "judge_upstream",
        }
    }
}

impl Error {
    /// The sentence a person reads in the panel. The code is for logs; the
    /// person needs to know which of the four things to change.
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Error::Busy => "判定服务的这一分钟配额用完了，等一分钟再测",
            Error::Rejected => {
                "判定服务答了，但不是我们约定的格式：中转请把接口类型选成 OpenAI 兼容，模型名填中转上真实存在的那个"
            }
            Error::Unreachable => "连不上判定服务：检查地址、证书与出网",
            Error::Blocked => {
                "判定地址前面有防护墙（Cloudflare 人机验证之类），回的是网页不是 JSON：换一个没被拦的地址，或让对方放行服务器 IP"
            }
            Error::Upstream => {
                "中转回了 500「not implemented」：这个模型不吃这条路径。要么把接口类型换成 TypeSafe（地址填到 /v1，会自动补 /systemone），要么换一个支持 chat/completions 的模型名"
            }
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
    /// How long ago the assistant last spoke in this group, if it ever did.
    /// A judge that does not know the bot just answered reads the same room as
    /// "the bot is part of this conversation" and keeps saying yes.
    pub ours_age_secs: Option<u64>,
    /// How many lines the judge already approved in this burst. The second
    /// yes in a row is worth less than the first.
    pub burst: u32,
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
    style: DecideStyle,
}

impl Judge {
    /// `None` when the switch is off or the key was never saved: a judge with
    /// no credential cannot answer, and asking anyway would only log noise.
    pub(crate) fn new(cfg: &LlmDecide, key: &str) -> Option<Self> {
        if !cfg.enabled {
            return None;
        }
        Self::probe(cfg, key)
    }

    /// The same judge with the switch ignored: the panel's「测试」button has to
    /// work before the operator turns the feature on, otherwise the only way to
    /// find out whether the address and key are right is to enable it and wait.
    pub(crate) fn probe(cfg: &LlmDecide, key: &str) -> Option<Self> {
        if key.trim().is_empty() {
            return None;
        }
        let endpoint = cfg.endpoint.trim();
        let endpoint = if !endpoint.is_empty() {
            endpoint.to_string()
        } else if cfg.style == DecideStyle::Typesafe {
            DEFAULT_ENDPOINT.to_string()
        } else {
            // A chat endpoint has no vendor default: guessing one would send the
            // operator's key to somebody else's server.
            return None;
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
            style: cfg.style,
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
        let (url, body) = match self.style {
            DecideStyle::Typesafe => (
                typesafe_url(&self.endpoint),
                request(&self.model, situation),
            ),
            DecideStyle::Chat => (
                chat_url(&self.endpoint),
                chat_request(&self.model, situation),
            ),
        };
        let reply = self
            .http
            .post(&url)
            .bearer_auth(self.key.as_str())
            // Relays sit behind CDNs that challenge anything looking scripted.
            // These two headers are what a browser sends with a fetch(); with
            // them a plain JSON POST usually gets through, and without them the
            // challenge page comes back as HTML with a 403.
            .header(reqwest::header::ACCEPT, "application/json")
            .header(
                reqwest::header::USER_AGENT,
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/124.0 Safari/537.36",
            )
            .timeout(JUDGE_TIMEOUT)
            .json(&body)
            .send()
            .await
            .map_err(|_| Error::Unreachable)?;
        if reply.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(Error::Busy);
        }
        // A wall announces itself as HTML, whatever the status says. Saying
        // "the judge rejected us" here would send the operator hunting for a
        // model name when the fix is on the network side.
        let html = is_wall(
            reply
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
        );
        if html {
            return Err(Error::Blocked);
        }
        if reply.status().is_server_error() {
            return Err(Error::Upstream);
        }
        if !reply.status().is_success() {
            return Err(Error::Rejected);
        }
        let body: Value = match reply.json().await {
            Ok(body) => body,
            Err(_) => return Err(Error::Blocked),
        };
        let verdict = match self.style {
            DecideStyle::Typesafe => read(&body, self.confidence),
            DecideStyle::Chat => read_chat(&body, self.confidence),
        };
        verdict.ok_or(Error::Rejected)
    }
}

/// Whether the content type says a wall answered: an HTML page, whatever the
/// status code claims. A JSON API never answers with `text/html`.
fn is_wall(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|value| {
        let value = value.to_ascii_lowercase();
        value.contains("text/html") || value.contains("application/xhtml")
    })
}

/// The request body: one POST, two questions, one shared state.
///
/// The instructions are English on purpose — the vendor says the model reads
/// instructions literally and is much weaker in Chinese — while the state stays
/// in whatever language the group actually wrote.
pub(crate) fn request(model: &str, situation: &Situation) -> Value {
    json!({
        "model": model,
        "state": state(situation),
        "questions": {
            "should_reply": {
                "type": "noul",
                "instructions": "Is the candidate message addressed to the assistant bot, \
                                 or does it invite the bot to answer? People talking among \
                                 themselves about something unrelated must be false. If the \
                                 assistant spoke seconds ago and the candidate is not \
                                 addressed to it, this is ordinary chatter: false.",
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

/// Where a chat-completions endpoint lives. Operators paste the base (`…/v1`)
/// far more often than the full path, and some paste the full path anyway.
/// Where a relay keeps the System One endpoint. `/v1/systemone` is what the
/// new-api style gateways expose, and operators paste `…/v1` far more often
/// than the full path; the vendor's own URL already ends with it.
fn typesafe_url(endpoint: &str) -> String {
    let base = endpoint.trim().trim_end_matches('/');
    if base.ends_with("/systemone") || base.ends_with("/v1/systemone") {
        base.to_string()
    } else {
        format!("{base}/systemone")
    }
}

fn chat_url(endpoint: &str) -> String {
    let base = endpoint.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

/// The instructions for a chat-shaped judge. It has to answer in JSON; relays
/// that ignore `response_format` still usually follow this because the contract
/// is spelled out in the system line.
const CHAT_SYSTEM: &str = "You classify one line of a group chat. Answer with one JSON object and nothing else:\n{\"should_reply\": <number 0..1>, \"intent\": \"asking_the_bot\" | \"about_streams\" | \"smalltalk\" | \"other\"}\n\nshould_reply is the chance the candidate line is addressed to the assistant bot or invites it to answer. People talking among themselves about something unrelated must score low. If room.assistant_last_seconds_ago is small and the candidate does not address the assistant, score it low.";

/// The same question in chat-completions clothes.
pub(crate) fn chat_request(model: &str, situation: &Situation) -> Value {
    json!({
        "model": model,
        "temperature": 0,
        "response_format": { "type": "json_object" },
        "messages": [
            { "role": "system", "content": CHAT_SYSTEM },
            { "role": "user", "content": state(situation).to_string() },
        ],
    })
}

/// Read the chat answer: the content is JSON, sometimes wrapped in a fence.
pub(crate) fn read_chat(body: &Value, confidence: u16) -> Option<Verdict> {
    let content = body
        .get("choices")?
        .get(0)?
        .get("message")?
        .get("content")?
        .as_str()?;
    let trimmed = content
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```");
    let end = trimmed.rfind('}')? + 1;
    let parsed: Value = serde_json::from_str(&trimmed[..end]).ok()?;
    let raw = parsed.get("should_reply").and_then(Value::as_f64)?;
    // `0.83` is the contract; `83` is what a model sometimes means by it.
    let scaled = if raw <= 1.0 { raw * 1_000.0 } else { raw };
    let intent = parsed
        .get("intent")
        .and_then(Value::as_str)
        .unwrap_or("other");
    Some(grade(scaled, intent, confidence))
}

/// What the judge is shown, as data: the last few turns, the bot's last line,
/// and the line under judgement. Shared by both wire shapes.
pub(crate) fn state(situation: &Situation) -> Value {
    // Entries alternate 群友/助理, so six turns is twelve entries. Cutting at
    // six showed three exchanges and always started mid-turn.
    let window: Vec<(String, String)> = situation
        .recent
        .iter()
        .rev()
        .take(RECENT_TURNS * 2)
        .rev()
        .cloned()
        .collect();
    let window = match window.first() {
        Some((who, _)) if who == "助理" => window.into_iter().skip(1).collect(),
        _ => window,
    };
    let recent: Vec<Value> = window
        .iter()
        .map(|(who, what)| json!({ "who": who, "said": what }))
        .collect();
    let mut room = json!({ "recent": recent, "assistant_last": situation.ours });
    if let Some(age) = situation.ours_age_secs {
        room["assistant_last_seconds_ago"] = json!(age);
    }
    if situation.burst > 0 {
        room["assistant_replies_in_a_row"] = json!(situation.burst);
    }
    json!({ "room": room, "candidate": situation.line })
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
    Some(grade(probability as f64, &intent, confidence))
}

/// The one place the bar is applied, so both wire shapes agree.
fn grade(probability: f64, intent: &str, confidence: u16) -> Verdict {
    let probability = probability.clamp(0.0, 1_000.0).round() as i64;
    // A line the judge reads as plain chatter has to clear a higher bar than a
    // line it reads as aimed at the bot: the same 0.7 means different things.
    let bar = match intent {
        "asking_the_bot" => i64::from(confidence).saturating_sub(100),
        "other" => i64::from(confidence).saturating_add(100),
        _ => i64::from(confidence),
    };
    Verdict {
        speak: probability >= bar,
        probability: probability.clamp(0, 1_000) as u16,
        intent: intent.to_string(),
    }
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
            ours_age_secs: Some(45),
            burst: 1,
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
        assert_eq!(recent.len(), RECENT_TURNS * 2, "六轮十二条");
        assert_eq!(recent[RECENT_TURNS * 2 - 1]["said"], "第19句");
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
    fn the_paths_are_filled_in_from_whatever_the_operator_pasted() {
        assert_eq!(
            typesafe_url("https://r.example/v1"),
            "https://r.example/v1/systemone"
        );
        assert_eq!(
            typesafe_url("https://api.typesafe.ai/v1/systemone"),
            "https://api.typesafe.ai/v1/systemone"
        );
        assert_eq!(
            typesafe_url("https://r.example/v1/"),
            "https://r.example/v1/systemone"
        );
        assert_eq!(
            chat_url("https://r.example/v1"),
            "https://r.example/v1/chat/completions"
        );
        assert_eq!(
            chat_url("https://r.example/v1/chat/completions"),
            "https://r.example/v1/chat/completions"
        );
    }

    #[test]
    fn a_wall_is_recognised_whatever_the_status_line_says() {
        assert!(is_wall(Some("text/html; charset=UTF-8")));
        assert!(is_wall(Some("TEXT/HTML")));
        assert!(is_wall(Some("application/xhtml+xml")));
        assert!(!is_wall(Some("application/json")));
        assert!(!is_wall(None));
    }

    #[test]
    fn a_judge_without_a_key_or_a_switch_is_never_built() {
        crate::install_crypto_provider();
        let cfg = LlmDecide::default();
        assert!(Judge::new(&cfg, "k").is_none(), "开关默认关");
        let on = LlmDecide {
            enabled: true,
            endpoint: "https://judge.example/v1".into(),
            ..LlmDecide::default()
        };
        assert!(Judge::new(&on, "  ").is_none(), "没 key 判不了");
        let judge = Judge::new(&on, " k ").expect("有开关有 key");
        assert_eq!(judge.endpoint, "https://judge.example/v1");
        assert_eq!(judge.model, "jev-latest");
        assert_eq!(judge.confidence, 700);
        assert_eq!(judge.style, DecideStyle::Chat, "默认按 OpenAI 兼容");
    }

    #[test]
    fn a_chat_judge_without_an_address_is_never_built() {
        crate::install_crypto_provider();
        let on = LlmDecide {
            enabled: true,
            ..LlmDecide::default()
        };
        assert!(Judge::probe(&on, "k").is_none(), "聊天型没有厂商默认地址");
        let typesafe = LlmDecide {
            style: DecideStyle::Typesafe,
            ..on
        };
        let judge = Judge::probe(&typesafe, "k").expect("类型化有默认地址");
        assert_eq!(judge.endpoint, DEFAULT_ENDPOINT);
        assert_eq!(judge.style, DecideStyle::Typesafe);
    }

    #[test]
    fn the_panel_button_can_test_judging_before_the_switch_is_on() {
        crate::install_crypto_provider();
        let off = LlmDecide {
            endpoint: "https://judge.example/v1".into(),
            ..LlmDecide::default()
        };
        assert!(Judge::new(&off, "k").is_none(), "总开关关着时不建");
        let probe = Judge::probe(&off, "k").expect("测试按钮不受开关限制");
        assert_eq!(probe.confidence, 700);
        assert!(Judge::probe(&off, "   ").is_none(), "没有 key 就测不了");
    }

    #[test]
    fn the_chat_shape_appends_the_completions_path_once() {
        assert_eq!(
            chat_url("https://relay.example/v1"),
            "https://relay.example/v1/chat/completions"
        );
        assert_eq!(
            chat_url(" https://relay.example/v1/chat/completions/ "),
            "https://relay.example/v1/chat/completions"
        );
    }

    #[test]
    fn a_chat_answer_is_read_from_json_and_sometimes_from_a_fence() {
        let plain = json!({
            "choices": [{ "message": { "content": "{\"should_reply\": 0.9, \"intent\": \"asking_the_bot\"}" } }]
        });
        let verdict = read_chat(&plain, 700).expect("严格 JSON");
        assert!(verdict.speak);
        assert_eq!(verdict.probability, 900);
        let fenced = json!({
            "choices": [{ "message": { "content": "```json\n{\"should_reply\": 30, \"intent\": \"smalltalk\"}\n```" } }]
        });
        let verdict = read_chat(&fenced, 700).expect("围栏 + 百分数");
        assert!(!verdict.speak);
        assert_eq!(verdict.probability, 30);
    }
}

#[cfg(test)]
mod window_tests {
    use super::*;

    fn room(entries: &[(&str, &str)]) -> Situation {
        Situation {
            recent: entries
                .iter()
                .map(|(who, what)| ((*who).to_string(), (*what).to_string()))
                .collect(),
            ours: None,
            line: "再发".to_string(),
            ours_age_secs: None,
            burst: 0,
        }
    }

    #[test]
    fn the_window_is_six_whole_turns_not_six_entries() {
        let mut entries = Vec::new();
        for i in 0..10 {
            entries.push(("群友", format!("问{i}")));
            entries.push(("助理", format!("答{i}")));
        }
        let situation = Situation {
            recent: entries
                .iter()
                .map(|(who, what)| ((*who).to_string(), what.clone()))
                .collect(),
            ours: None,
            line: "再发".to_string(),
            ours_age_secs: None,
            burst: 0,
        };
        let state = state(&situation);
        let recent = state["room"]["recent"].as_array().unwrap();
        assert_eq!(recent.len(), 12, "六轮就是十二条");
        assert_eq!(recent[0]["said"], "问4");
        assert_eq!(recent[11]["said"], "答9");
    }

    #[test]
    fn a_window_never_starts_with_the_assistant_on_its_own() {
        let situation = room(&[("助理", "答上一轮"), ("群友", "你刚才说啥"), ("助理", "答")]);
        let state = state(&situation);
        let recent = state["room"]["recent"].as_array().unwrap();
        assert_eq!(recent[0]["who"], "群友");
    }
}
