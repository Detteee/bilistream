use super::*;

pub(super) fn box_message(
    yt_channel: &str,
    yt_monitor_enabled: bool,
    scheduled_time: Option<DateTime<Local>>,
    title: Option<&str>,
    tw_channel: &str,
    tw_monitor_enabled: bool,
) -> String {
    // Calculate YouTube line
    let yt_line = if !yt_monitor_enabled {
        "YT: 监听已关闭".to_string()
    } else if let Some(scheduled_time) = scheduled_time {
        format!(
            "YT: {} 未直播，计划于 {} 开始，",
            yt_channel,
            scheduled_time.format(MESSAGE_TIME_FORMAT)
        )
    } else {
        format!(
            "YT: {} 未直播                                   ",
            yt_channel
        )
    };

    // Calculate Twitch line
    let tw_line = if !tw_monitor_enabled {
        "TW: 监听已关闭".to_string()
    } else {
        format!("TW: {} 未直播", tw_channel)
    };

    // Calculate width based on the longer line
    let yt_width = yt_line.width() + 2;
    let tw_width = tw_line.width() + 2;
    let width = std::cmp::max(yt_width, tw_width);

    let mut message = format!(
        "\r\x1b[K\x1b[1m┌{:─<width$}┐\n\
         │ {} │\n",
        "",
        yt_line,
        width = width
    );

    // Add padding for YouTube line if needed
    let yt_padding = width - 2 - yt_line.width();
    if yt_padding > 0 {
        // Remove the line we just added and re-add with proper padding
        message = format!(
            "\r\x1b[K\x1b[1m┌{:─<width$}┐\n\
             │ {}{} │\n",
            "",
            yt_line,
            " ".repeat(yt_padding),
            width = width
        );
    }

    if let Some(title_text) = title {
        let wrapped_title = textwrap::fill(title_text, width.saturating_sub(6).max(10));
        for line in wrapped_title.lines() {
            let padding = width.saturating_sub(6).saturating_sub(line.width());
            message.push_str(&format!("│     {}{} │\n", line, " ".repeat(padding)));
        }
    }

    message.push_str(&format!("├{:─<width$}┤\n", "", width = width));

    let tw_padding = width.saturating_sub(2).saturating_sub(tw_line.width());
    message.push_str(&format!(
        "│ {}{} │\n\
         └{:─<width$}┘\x1b[0m\n",
        tw_line,
        " ".repeat(tw_padding),
        "",
        width = width
    ));

    message
}
pub(super) fn message_time_regex() -> Option<&'static Regex> {
    static MESSAGE_TIME_RE: OnceLock<Result<Regex, regex::Error>> = OnceLock::new();

    MESSAGE_TIME_RE
        .get_or_init(|| Regex::new(MESSAGE_TIME_PATTERN))
        .as_ref()
        .ok()
}

pub(super) fn extract_time(message: &str) -> Option<NaiveDateTime> {
    let re = message_time_regex()?;
    re.find(message)
        .and_then(|m| NaiveDateTime::parse_from_str(m.as_str(), MESSAGE_TIME_FORMAT).ok())
}

pub(super) fn message_without_time(message: &str) -> Cow<'_, str> {
    match message_time_regex() {
        Some(re) => re.replace_all(message, MESSAGE_TIME_PLACEHOLDER),
        None => Cow::Borrowed(message),
    }
}

pub(super) fn should_update_status_message(last_message: &str, current_message: &str) -> bool {
    if last_message == current_message {
        return false;
    }

    let time_diff = if let Some(last_time) = extract_time(last_message) {
        if let Some(current_time) = extract_time(current_message) {
            (current_time - last_time).num_minutes().abs()
        } else {
            i64::MAX
        }
    } else {
        i64::MAX
    };

    time_diff > MESSAGE_UPDATE_TIME_THRESHOLD_MINUTES
        || message_without_time(last_message) != message_without_time(current_message)
}

pub(super) fn update_last_status_message(current_message: String) {
    let message_to_print = {
        let mut last = recover_mutex_lock(&LAST_MESSAGE, "last message");
        let should_update = last
            .as_deref()
            .map(|last_msg| should_update_status_message(last_msg, &current_message))
            .unwrap_or(true);

        if should_update {
            *last = Some(current_message.clone().into_boxed_str());
            Some(current_message)
        } else {
            None
        }
    };

    if let Some(message) = message_to_print {
        print!("{}", message);
    }
}
