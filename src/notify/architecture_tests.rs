//! Structural guards for `src/notify`.
//!
//! These are not behaviour tests: they read the sources and refuse the shapes
//! that make the module hard to change later — a layer reaching back at its
//! caller, a platform number copied into a second place, a second exit for
//! group messages. Each one names the file it is protecting, so a failure says
//! where the fix goes.

use std::fs;
use std::path::{Path, PathBuf};

/// Every non-test Rust source under `src/notify`, as (path, text).
fn sources() -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
                continue;
            }
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if !name.ends_with(".rs") || name.ends_with("_tests.rs") || name == "tests.rs" {
                continue;
            }
            // Test bodies live in `…/tests/` now; they are allowed to reach
            // into whatever they are testing.
            if path.components().any(|part| part.as_os_str() == "tests") {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                out.push((path, text));
            }
        }
    }
    let mut out = Vec::new();
    walk(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/notify")
            .as_path(),
        &mut out,
    );
    assert!(out.len() > 20, "源码扫描没读到文件，路径规则变了");
    out
}

/// One function body, from its header line to the first closing brace at the
/// left margin.
fn block<'a>(text: &'a str, header: &str) -> &'a str {
    let start = text
        .find(header)
        .unwrap_or_else(|| panic!("找不到 {header}"));
    let rest = &text[start..];
    let open = rest
        .find('{')
        .unwrap_or_else(|| panic!("{header} 没有函数体"));
    let mut depth = 0usize;
    for (offset, ch) in rest[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return &rest[..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    rest
}

/// The text without comment lines. Doc comments name other modules on purpose;
/// what must not cross a boundary is code.
fn code_only(text: &str) -> String {
    text.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_assistant_layer_never_reaches_back_at_the_worker() {
    for (path, text) in sources() {
        let shown = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let body = code_only(&text);
        assert!(
            !body.contains("notify::worker") && !body.contains("super::worker"),
            "{shown} 引用了 worker：助手层只能被装配，不能反过来指挥主循环"
        );
    }
}

#[test]
fn notify_only_reads_the_public_webui_surfaces() {
    for (path, text) in sources() {
        let shown = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        let body = code_only(&text);
        for (index, _) in body.match_indices("crate::webui::") {
            let tail = &body[index + "crate::webui::".len()..];
            assert!(
                tail.starts_with("public::")
                    || tail.starts_with("state::")
                    || tail.starts_with("events::"),
                "{shown} 用了 crate::webui::{tail_head}：面板处理器不进 notify，只读公开快照",
                tail_head = &tail[..tail.len().min(20)]
            );
        }
    }
}

#[test]
fn no_module_level_mutable_state() {
    for (path, text) in sources() {
        let shown = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        assert!(
            !code_only(&text).contains("static mut"),
            "{shown} 有 static mut：状态放进 struct，用工厂构造"
        );
    }
}

#[test]
fn every_platform_number_has_one_home() {
    let homes: &[(&str, &str)] = &[
        ("outbound.rs", "PASSIVE_MAX"),
        ("outbound.rs", "PASSIVE_WINDOW_GROUP"),
        ("outbound.rs", "PASSIVE_WINDOW_C2C"),
        ("outbound.rs", "TARGET_CACHE"),
        ("outbound.rs", "ACTIVE_DAILY_MAX"),
        ("group_send.rs", "GROUP_SEND_GAP_SECS"),
        ("format.rs", "CHUNK_CHARS"),
    ];
    let all = sources();
    for (home, name) in homes {
        let needle = format!("const {name}:");
        let owners: Vec<String> = all
            .iter()
            .filter(|(_, text)| text.contains(&needle))
            .map(|(path, _)| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("")
                    .to_string()
            })
            .collect();
        assert_eq!(
            owners,
            vec![home.to_string()],
            "{name} 的定义应该只在 {home}，现在在 {owners:?}"
        );
    }
}

#[test]
fn group_messages_have_exactly_one_exit() {
    let all = sources();
    let (_, text) = all
        .iter()
        .find(|(path, _)| path.file_name().is_some_and(|name| name == "group_send.rs"))
        .expect("group_send.rs 不见了");
    let body = code_only(text);
    assert_eq!(
        body.matches("api::send_group_text_tracked(").count(),
        1,
        "被动回复只能从 reply_group_text 一个出口发出"
    );
    // The one place allowed to send without a message id is the openid push
    // (`deliver_group`): an 开播通知 answers nothing, so it has no sequence.
    let push = block(&body, "async fn deliver_group(");
    let untracked = body.matches("api::send_group_text(").count();
    assert_eq!(
        push.matches("api::send_group_text(").count(),
        untracked,
        "只有 deliver_group 能用未跟踪的发送：别的路径绕过去就拿不到消息 id"
    );
}

#[test]
fn reply_numbers_come_from_the_gate() {
    // The three files that used to hardcode `msg_seq: 1`.
    let all = sources();
    let find = |name: &str| -> String {
        all.iter()
            .find(|(path, _)| path.file_name().is_some_and(|file| file == name))
            .map(|(_, text)| code_only(text))
            .unwrap_or_else(|| panic!("{name} 不见了"))
    };
    // Every path that answers an inbound message: the sequence has to come
    // from the gate, or two answers to one message collide on msg_seq 1 and
    // QQ keeps only the first.
    let worker = all
        .iter()
        .filter(|(path, _)| path.to_string_lossy().contains("/notify/worker/"))
        .map(|(_, text)| code_only(text))
        .collect::<Vec<_>>()
        .join("\n");
    for entry in [
        "fn answer_group_at(",
        "fn answer_group_query(",
        "fn answer_group_chat(",
        "fn answer_group_message(",
        "fn answer_private_chat(",
    ] {
        assert!(
            !block(&worker, entry).contains("msg_seq: 1"),
            "{entry} 里写死了 msg_seq: 1：序号只由 outbound::Gate 发"
        );
    }
    // `deliver_group` is the openid push: it answers nothing, so it keeps the
    // platform's only legal constant sequence.
    let group = find("group_send.rs");
    let push = block(&group, "async fn deliver_group(");
    assert_eq!(
        push.matches("msg_seq: 1").count(),
        group.matches("msg_seq: 1").count(),
        "只有 deliver_group 可以写死 msg_seq: 1：被动回复的序号从闸门拿"
    );
}

#[test]
fn asking_whether_a_card_can_be_drawn_reads_no_font_file() {
    let (_, text) = sources()
        .into_iter()
        .find(|(path, _)| path.ends_with("qq/card.rs"))
        .expect("找不到 qq/card.rs");
    let text = code_only(&text);
    for header in [
        "pub fn available() -> bool",
        "pub(crate) fn emoji_available() -> bool",
        "pub(crate) fn set_font_pool(",
    ] {
        let body = block(&text, header);
        for forbidden in ["load_font(", "load_emoji_font(", "font()", "fallback_face("] {
            assert!(
                !body.contains(forbidden),
                "{header} 会读字体：面板每次刷新都问一次，读进去就是一个 CJK 字体的常驻内存（CA 的五套字体曾因此占 80 MB）"
            );
        }
    }
}
