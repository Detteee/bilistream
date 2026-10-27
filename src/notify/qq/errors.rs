//! QQ OpenAPI error classification (design §7, research §2–§3).
//!
//! One table answers three questions — what a wire code means, which class of
//! handling it needs, and what to say about it — so a code can never be
//! classified one way and described another. Rows are sorted by code; the
//! tests hold both the order and the labels.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorClass {
    /// Drop the token, fetch once, retry once.
    NeedsReauth,
    /// Retry with backoff.
    Transient,
    /// Wait at least 60 s and spend the shared budget for now.
    RateLimited,
    /// This delivery mode is closed; try the next one.
    ModeUnavailable,
    /// Warn once, count as undelivered, never reroute.
    Undeliverable,
    /// Re-render once as minimal text.
    ContentRejected,
    /// Downgrade markdown to plain text and remember it.
    Markdown,
}

/// One wire code: what it means, how to react, and what to tell the operator.
pub struct Row {
    pub code: i64,
    pub class: ErrorClass,
    pub label: &'static str,
}

const fn row(code: i64, class: ErrorClass, label: &'static str) -> Row {
    Row { code, class, label }
}

/// Sorted by code: `describe_label` binary-searches it.
pub const ROWS: &[Row] = &[
    row(10004, ErrorClass::Undeliverable, "机器人不存在"),
    row(11241, ErrorClass::NeedsReauth, "令牌无效"),
    // costs nothing, so reauth first (it retries once anyway).
    row(11242, ErrorClass::NeedsReauth, "令牌无效"),
    row(11243, ErrorClass::NeedsReauth, "令牌无效"),
    row(11251, ErrorClass::NeedsReauth, "令牌无效"),
    row(11252, ErrorClass::Transient, "获取令牌失败"),
    row(11253, ErrorClass::Undeliverable, "接口无权限"),
    row(11254, ErrorClass::Undeliverable, "接口无权限"),
    row(11263, ErrorClass::Transient, "网关暂时异常"),
    row(11265, ErrorClass::Undeliverable, "机器人已封禁"),
    row(22006, ErrorClass::ContentRejected, "富媒体内容被拒绝"),
    row(50056, ErrorClass::Markdown, "无 Markdown 权限"),
    // Not a delivery problem: the token endpoint is being asked too often.
    row(100001, ErrorClass::RateLimited, "获取令牌过于频繁"),
    row(
        100007,
        ErrorClass::Undeliverable,
        "AppID 无效或机器人已封禁",
    ),
    row(100016, ErrorClass::Undeliverable, "AppID 或 AppSecret 无效"),
    row(304003, ErrorClass::ContentRejected, "消息含未报备链接"),
    row(304103, ErrorClass::ModeUnavailable, "被动回复窗口已过期"),
    row(40034005, ErrorClass::ModeUnavailable, "被动回复窗口已过期"),
    row(40034006, ErrorClass::ContentRejected, "消息内容违规"),
    row(40034100, ErrorClass::RateLimited, "主动消息频率超限"),
    row(40034101, ErrorClass::Undeliverable, "机器人不是群成员"),
    // The day's quota is gone: another mode will not help today.
    // Active-only refusal: the passive window is a different door, so the
    // caller still gets its fallback. Astra treats this as terminal; here it
    // is not, because our fallback is the reply that was already available.
    row(40034105, ErrorClass::ModeUnavailable, "主动消息无权限"),
    row(40034122, ErrorClass::ModeUnavailable, "唤醒推送额度已用完"),
    row(40034123, ErrorClass::ModeUnavailable, "唤醒推送额度已用完"),
    row(40034127, ErrorClass::Markdown, "无 Markdown 权限"),
    row(40034128, ErrorClass::ModeUnavailable, "被动回复窗口已过期"),
    row(40054003, ErrorClass::Undeliverable, "机器人不是群成员"),
    row(40054004, ErrorClass::Undeliverable, "管理员尚未添加机器人"),
    row(40054007, ErrorClass::ContentRejected, "消息内容违规"),
    row(
        40054013,
        ErrorClass::Undeliverable,
        "管理员已关闭「允许主动发送」",
    ),
    row(40054016, ErrorClass::Undeliverable, "机器人离线"),
    row(40054018, ErrorClass::ContentRejected, "消息内容违规"),
    row(50055001, ErrorClass::Transient, "服务暂时不可用"),
    row(50055002, ErrorClass::Transient, "服务暂时不可用"),
];

fn find(code: i64) -> Option<&'static Row> {
    ROWS.binary_search_by_key(&code, |row| row.code)
        .ok()
        .map(|index| &ROWS[index])
}

/// Classify by business code first (QQ often answers HTTP 200/4xx with a code
/// in the body), then by HTTP status.
pub fn classify(http_status: u16, code: Option<i64>) -> ErrorClass {
    if let Some(code) = code {
        if let Some(class) = classify_code(code) {
            return class;
        }
    }
    match http_status {
        401 => ErrorClass::NeedsReauth,
        429 => ErrorClass::RateLimited,
        500..=599 | 201 | 202 => ErrorClass::Transient,
        400 | 403 | 404 => ErrorClass::Undeliverable,
        _ => ErrorClass::Transient,
    }
}

pub fn classify_code(code: i64) -> Option<ErrorClass> {
    find(code).map(|row| row.class)
}

/// Operator wording without a wire-code suffix. System-log records use this
/// plus a full-width aside; panel/status copy still goes through `describe`.
pub fn describe_label(code: Option<i64>, http_status: u16) -> &'static str {
    if let Some(row) = code.and_then(find) {
        return row.label;
    }
    match http_status {
        0 => "网络错误",
        401 => "鉴权失败",
        429 => "请求过多",
        _ => "发送失败",
    }
}

/// Short Chinese reason for logs, status and the "未送达" summary.
pub fn describe(code: Option<i64>, http_status: u16) -> String {
    let text = describe_label(code, http_status);
    match code {
        Some(code) => format!("{text} ({code})"),
        None if http_status > 0 => format!("{text} (HTTP {http_status})"),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_sorted_and_codes_are_unique() {
        for pair in ROWS.windows(2) {
            assert!(
                pair[0].code < pair[1].code,
                "码表没按升序排：{} 在 {} 前面",
                pair[0].code,
                pair[1].code
            );
        }
    }

    #[test]
    fn every_row_answers_all_three_questions() {
        for row in ROWS {
            assert!(!row.label.trim().is_empty(), "码 {} 没有说明", row.code);
            assert_eq!(
                classify(200, Some(row.code)),
                row.class,
                "码 {} 的分类与表不一致",
                row.code
            );
            assert_eq!(
                describe_label(Some(row.code), 200),
                row.label,
                "码 {} 的说明与表不一致",
                row.code
            );
            assert!(describe(Some(row.code), 200).starts_with(row.label));
        }
    }

    #[test]
    fn the_codes_the_plan_called_out_are_fixed() {
        // Active-only refusals keep their fallback: the passive window is a
        // different door, so these must not be terminal.
        for code in [40034105, 40034122, 40034123] {
            assert_eq!(
                classify(200, Some(code)),
                ErrorClass::ModeUnavailable,
                "码 {code} 应当还能换一种发法"
            );
        }
        // The token endpoint is a throttle, not a transient blip.
        assert_eq!(classify(200, Some(100001)), ErrorClass::RateLimited);
    }

    #[test]
    fn http_status_is_the_fallback() {
        assert_eq!(classify(401, None), ErrorClass::NeedsReauth);
        assert_eq!(classify(429, None), ErrorClass::RateLimited);
        assert_eq!(classify(500, None), ErrorClass::Transient);
        assert_eq!(classify(504, None), ErrorClass::Transient);
        assert_eq!(classify(202, None), ErrorClass::Transient);
        assert_eq!(classify(0, None), ErrorClass::Transient);
        // An unknown body code falls back to the status.
        assert_eq!(classify(429, Some(1)), ErrorClass::RateLimited);
        assert_eq!(describe(None, 0), "网络错误");
        assert_eq!(
            describe(Some(100016), 200),
            "AppID 或 AppSecret 无效 (100016)"
        );
        assert_eq!(describe_label(Some(40034100), 429), "主动消息频率超限");
        assert_eq!(describe_label(Some(40034101), 400), "机器人不是群成员");
        assert_eq!(describe_label(Some(1), 500), "发送失败");
    }
}
