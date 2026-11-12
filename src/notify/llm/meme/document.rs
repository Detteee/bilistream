//! Human-editable glossary lines; parsing never calls a model or mutates data.
use serde::Serialize;

pub(crate) const ALIAS_MARKER: &str = "<!-- bilistream:glossary-aliases:v1 -->";

#[derive(Debug, Clone, Serialize)]
pub struct LineIssue {
    pub line: usize,
    pub message: String,
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedEntry {
    pub line: usize,
    pub term: String,
    pub meaning: String,
    pub how_to_reply: String,
    pub enabled: bool,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedDocument {
    pub aliases_format: bool,
    pub entries: Vec<ParsedEntry>,
}

fn escaped_chars(raw: &str) -> Vec<(usize, char, bool)> {
    let mut out = Vec::new();
    let mut escaped = false;
    for (pos, ch) in raw.char_indices() {
        if escaped {
            out.push((pos, ch, true));
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        out.push((pos, ch, false));
    }
    if escaped {
        out.push((raw.len(), '\\', false));
    }
    out
}

fn split_at(raw: &str, delimiters: &[char]) -> Option<(String, String)> {
    for (pos, ch, escaped) in escaped_chars(raw) {
        if !escaped && delimiters.contains(&ch) {
            return Some((
                raw[..pos].to_string(),
                raw[pos + ch.len_utf8()..].to_string(),
            ));
        }
    }
    None
}

fn split_unescaped(raw: &str, delimiters: &[char]) -> Vec<String> {
    let mut parts = Vec::new();
    let mut start = 0;
    for (pos, ch, escaped) in escaped_chars(raw) {
        if !escaped && delimiters.contains(&ch) {
            parts.push(raw[start..pos].to_string());
            start = pos + ch.len_utf8();
        }
    }
    parts.push(raw[start..].to_string());
    parts
}

/// Identify a trailing `（别名 …）` or `(alias …)` on the raw escaped term field.
fn trailing_alias_group(raw: &str) -> Option<(&str, &str)> {
    let trimmed = raw.trim();
    let chars = escaped_chars(trimmed);
    let (close_pos, close, close_escaped) = chars.last().copied()?;
    if close_escaped || (close != '）' && close != ')') {
        return None;
    }
    let open = if close == '）' { '（' } else { '(' };
    let keyword = if close == '）' { "别名" } else { "alias" };
    let mut open_at = None;
    for (pos, ch, escaped) in &chars {
        if !escaped && *ch == open {
            open_at = Some(*pos);
        }
    }
    let open_pos = open_at?;
    if open_pos >= close_pos {
        return None;
    }
    let inner = &trimmed[open_pos + open.len_utf8()..close_pos];
    let inner = inner.trim();
    if !inner.starts_with(keyword) {
        return None;
    }
    let rest = inner[keyword.len()..].trim();
    let term = trimmed[..open_pos].trim_end();
    Some((term, rest))
}

fn decode_names(raw: &str) -> Vec<String> {
    split_unescaped(raw, &['、', ','])
        .into_iter()
        .map(|part| decode(&part))
        .filter(|name| !super::normalize_term(name).is_empty())
        .collect()
}

fn aliases_from_raw_term(raw_term: &str, marked: bool) -> (String, Vec<String>) {
    if marked {
        if let Some((term, group)) = trailing_alias_group(raw_term) {
            let term = decode(term);
            let term_norm = super::normalize_term(&term);
            let aliases = decode_names(group)
                .into_iter()
                .filter(|alias| super::normalize_term(alias) != term_norm)
                .collect();
            return (term, aliases);
        }
    }
    (decode(raw_term), Vec::new())
}

fn aliases_from_raw_cell(raw: &str, marked: bool) -> Vec<String> {
    if !marked {
        return Vec::new();
    }
    decode_names(raw)
}

fn is_alias_header(cell: &str) -> bool {
    matches!(cell.trim(), "别名" | "又称" | "alias" | "aliases")
}

pub(crate) fn aliases_format(body: &str) -> bool {
    body.lines().any(|line| line.trim() == ALIAS_MARKER)
}

fn decode(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.trim().chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(ch @ ('\\' | '|' | '=' | '：' | '＝' | '（' | '）' | '(' | ')' | '、' | ',')) => {
                out.push(ch)
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn encode(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
        .replace('|', "\\|")
        .replace('=', "\\=")
        .replace('（', "\\（")
        .replace('）', "\\）")
        .replace('(', "\\(")
        .replace(')', "\\)")
        .replace('、', "\\、")
        .replace(',', "\\,")
}

pub(crate) fn entry_line(term: &str, meaning: &str, how: &str, enabled: bool) -> String {
    entry_line_with_aliases(term, meaning, how, enabled, &[])
}

pub(crate) fn entry_line_with_aliases(
    term: &str,
    meaning: &str,
    how: &str,
    enabled: bool,
    aliases: &[String],
) -> String {
    let prefix = if enabled { "- " } else { "# 停用：" };
    let mut encoded_term = encode(term);
    let unique: Vec<String> = {
        let term_norm = super::normalize_term(term);
        let mut seen = std::collections::HashSet::new();
        aliases
            .iter()
            .filter(|alias| {
                let norm = super::normalize_term(alias);
                !norm.is_empty() && norm != term_norm && seen.insert(norm)
            })
            .cloned()
            .collect()
    };
    if !unique.is_empty() {
        let list = unique
            .iter()
            .map(|alias| encode(alias))
            .collect::<Vec<_>>()
            .join("、");
        encoded_term = format!("{encoded_term}（别名 {list}）");
    }
    let base = format!("{prefix}{encoded_term} = {}", encode(meaning));
    if how.is_empty() {
        base
    } else {
        format!("{base} | {}", encode(how))
    }
}

pub(crate) fn entry_id(doc: &str, term_norm: &str) -> String {
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        format!("{doc}\0{term_norm}").as_bytes(),
    );
    format!(
        "g{}",
        digest.as_ref()[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    )
}

fn issue(line: usize, message: &str) -> LineIssue {
    LineIssue {
        line,
        message: message.into(),
    }
}

pub(crate) fn parse_document(body: &str) -> Result<Vec<ParsedEntry>, Vec<LineIssue>> {
    parse_glossary(body).map(|parsed| parsed.entries)
}

pub(crate) fn parse_glossary(body: &str) -> Result<ParsedDocument, Vec<LineIssue>> {
    let mut entries = Vec::new();
    let mut issues = Vec::new();
    let mut in_comment = false;
    let mut aliases_format = false;
    for (index, line) in body.lines().enumerate() {
        let mut raw = line.trim();
        if in_comment {
            if raw.contains("-->") {
                in_comment = false;
            }
            continue;
        }
        if raw.starts_with("<!--") {
            if raw == ALIAS_MARKER {
                aliases_format = true;
                continue;
            }
            in_comment = !raw.contains("-->");
            continue;
        }
        let enabled = if let Some(rest) = raw.strip_prefix("# 停用：") {
            raw = rest;
            false
        } else {
            if raw.is_empty() || raw.starts_with('#') || raw.starts_with("//") {
                continue;
            }
            true
        };
        raw = raw
            .strip_prefix("- ")
            .or_else(|| raw.strip_prefix("* "))
            .or_else(|| raw.strip_prefix("+ "))
            .unwrap_or(raw)
            .trim();
        let (parts, fourth) = if raw.starts_with('|') {
            let mut row = raw
                .trim_start_matches('|')
                .trim_end_matches('|')
                .trim()
                .to_string();
            let mut cells = Vec::new();
            while let Some((head, tail)) = split_at(&row, &['|']) {
                cells.push(head);
                row = tail;
            }
            cells.push(row);
            if cells.iter().all(|cell| {
                !cell.trim().is_empty()
                    && cell
                        .trim()
                        .chars()
                        .all(|ch| ch == '-' || ch == ':' || ch.is_whitespace())
            }) {
                continue;
            }
            if cells.len() >= 2
                && ["词", "词条", "梗", "term"].contains(&cells[0].trim())
                && ["意思", "含义", "释义", "meaning"].contains(&cells[1].trim())
                || (aliases_format && cells.get(3).is_some_and(|cell| is_alias_header(cell)))
            {
                continue;
            }
            if cells.len() < 2 {
                (None, String::new())
            } else {
                (
                    Some((
                        cells[0].clone(),
                        cells[1].clone(),
                        cells.get(2).cloned().unwrap_or_default(),
                    )),
                    cells.get(3).cloned().unwrap_or_default(),
                )
            }
        } else {
            (
                split_at(raw, &['=', '＝', '：', ':']).map(|(term, tail)| {
                    let (meaning, how) = split_at(&tail, &['|', '｜']).unwrap_or((tail, String::new()));
                    (term, meaning, how)
                }),
                String::new(),
            )
        };
        let Some((term, meaning, how)) = parts else {
            issues.push(issue(
                index + 1,
                "用 词=意思|怎么接，或 Markdown 表格记录梗词；说明行以 # 开头",
            ));
            continue;
        };
        let (term, mut aliases) = aliases_from_raw_term(&term, aliases_format);
        if aliases_format && !fourth.trim().is_empty() {
            aliases.extend(aliases_from_raw_cell(&fourth, true));
        }
        let meaning = decode(&meaning);
        if super::normalize_term(&term).is_empty() || meaning.trim().is_empty() {
            issues.push(issue(index + 1, "梗词和意思都要填写"));
            continue;
        }
        let term_norm = super::normalize_term(&term);
        let mut seen = std::collections::HashSet::from([term_norm.clone()]);
        aliases.retain(|alias| seen.insert(super::normalize_term(alias)));
        entries.push(ParsedEntry {
            line: index + 1,
            term,
            meaning,
            how_to_reply: decode(&how),
            enabled,
            aliases,
        });
        if entries.len() > 1000 {
            issues.push(issue(index + 1, "一份梗词文档最多 1000 条"));
            break;
        }
    }
    if aliases_format && issues.is_empty() {
        let mut used: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for entry in &entries {
            let mut names = vec![super::normalize_term(&entry.term)];
            names.extend(entry.aliases.iter().map(|alias| super::normalize_term(alias)));
            for name in names {
                if let Some(first) = used.insert(name, entry.line) {
                    issues.push(issue(
                        entry.line,
                        &format!("别名或词条与第 {first} 行重复"),
                    ));
                }
            }
        }
    }
    if issues.is_empty() {
        Ok(ParsedDocument {
            aliases_format,
            entries,
        })
    } else {
        Err(issues)
    }
}

fn historical_fourth_comment(cell: &str) -> String {
    if cell.contains("-->") || cell.contains("<!--") {
        format!("# {}", cell.replace('\n', " "))
    } else {
        format!("<!-- {cell} -->")
    }
}

/// Rewrite unmarked historical literals, then insert the v1 marker.
pub(crate) fn prepare_alias_marker(body: &str) -> Result<String, Vec<LineIssue>> {
    if aliases_format(body) {
        return Ok(body.to_string());
    }
    let expected = parse_glossary(body)?;
    let mut lines: Vec<String> = body.lines().map(str::to_string).collect();
    let trailing = body.ends_with('\n');
    let mut entry_at = expected
        .entries
        .iter()
        .map(|entry| (entry.line, entry))
        .collect::<std::collections::HashMap<_, _>>();
    for (index, line) in lines.iter_mut().enumerate() {
        let Some(entry) = entry_at.remove(&(index + 1)) else {
            continue;
        };
        let trimmed = line.trim();
        let needs_term_escape = trailing_alias_group(
            parse_raw_term_field(trimmed)
                .as_deref()
                .unwrap_or(trimmed),
        )
        .is_some();
        let fourth = table_fourth_cell(trimmed);
        if !needs_term_escape && fourth.trim().is_empty() {
            continue;
        }
        let mut rewritten = entry_line(
            &entry.term,
            &entry.meaning,
            &entry.how_to_reply,
            entry.enabled,
        );
        if !fourth.trim().is_empty() {
            rewritten = format!("{rewritten}\n{}", historical_fourth_comment(&decode(&fourth)));
        }
        *line = rewritten;
    }
    if !entry_at.is_empty() {
        return Err(vec![issue(1, "无法在加入别名标记前原样保留现有词条")]);
    }
    let mut rewritten = lines.join("\n");
    if trailing || body.ends_with('\n') {
        rewritten.push('\n');
    }
    if let Some(offset) = rewritten.find('\n') {
        rewritten.insert_str(offset + 1, &format!("{ALIAS_MARKER}\n"));
    } else if rewritten.is_empty() {
        rewritten = format!("{ALIAS_MARKER}\n");
    } else {
        rewritten = format!("{rewritten}\n{ALIAS_MARKER}\n");
    }
    let marked = parse_glossary(&rewritten)?;
    if marked.entries.len() != expected.entries.len()
        || marked
            .entries
            .iter()
            .zip(&expected.entries)
            .any(|(got, want)| {
                got.term != want.term
                    || got.meaning != want.meaning
                    || got.how_to_reply != want.how_to_reply
                    || got.enabled != want.enabled
                    || !got.aliases.is_empty()
            })
    {
        return Err(vec![issue(
            1,
            "加入别名标记会改变现有词条或把历史写法当成别名",
        )]);
    }
    Ok(rewritten)
}

fn table_fourth_cell(trimmed: &str) -> String {
    let raw = trimmed
        .strip_prefix("# 停用：")
        .unwrap_or(trimmed)
        .trim();
    let raw = raw
        .strip_prefix("- ")
        .or_else(|| raw.strip_prefix("* "))
        .or_else(|| raw.strip_prefix("+ "))
        .unwrap_or(raw)
        .trim();
    if !raw.starts_with('|') {
        return String::new();
    }
    let mut row = raw
        .trim_start_matches('|')
        .trim_end_matches('|')
        .trim()
        .to_string();
    let mut cells = Vec::new();
    while let Some((head, tail)) = split_at(&row, &['|']) {
        cells.push(head);
        row = tail;
    }
    cells.push(row);
    cells.get(3).cloned().unwrap_or_default()
}

fn parse_raw_term_field(trimmed: &str) -> Option<String> {
    let mut raw = trimmed
        .strip_prefix("# 停用：")
        .unwrap_or(trimmed)
        .trim();
    raw = raw
        .strip_prefix("- ")
        .or_else(|| raw.strip_prefix("* "))
        .or_else(|| raw.strip_prefix("+ "))
        .unwrap_or(raw)
        .trim();
    if raw.starts_with('|') {
        let row = raw
            .trim_start_matches('|')
            .trim_end_matches('|')
            .trim()
            .to_string();
        if let Some((head, _)) = split_at(&row, &['|']) {
            return Some(head);
        }
        return Some(row);
    }
    split_at(raw, &['=', '＝', '：', ':']).map(|(term, _)| term)
}

pub(crate) fn upsert(
    body: &mut String,
    term: &str,
    meaning: &str,
    how: &str,
    enabled: bool,
) -> Result<bool, crate::notify::llm::knowledge::Error> {
    upsert_entry(body, term, meaning, how, enabled, None)
}

pub(crate) fn upsert_with_aliases(
    body: &mut String,
    term: &str,
    meaning: &str,
    how: &str,
    enabled: bool,
    aliases: &[String],
) -> Result<bool, crate::notify::llm::knowledge::Error> {
    upsert_entry(body, term, meaning, how, enabled, Some(aliases))
}

fn upsert_entry(
    body: &mut String,
    term: &str,
    meaning: &str,
    how: &str,
    enabled: bool,
    aliases: Option<&[String]>,
) -> Result<bool, crate::notify::llm::knowledge::Error> {
    let mut parsed =
        parse_glossary(body).map_err(crate::notify::llm::knowledge::Error::Glossary)?;
    if aliases.is_some_and(|names| !names.is_empty()) && !parsed.aliases_format {
        *body = prepare_alias_marker(body)
            .map_err(crate::notify::llm::knowledge::Error::Glossary)?;
        parsed = parse_glossary(body)
            .map_err(crate::notify::llm::knowledge::Error::Glossary)?;
    }
    let marked = parsed.aliases_format;
    let norm = super::normalize_term(term);
    let kept = parsed
        .entries
        .iter()
        .find(|entry| super::normalize_term(&entry.term) == norm)
        .map(|entry| entry.aliases.clone())
        .unwrap_or_default();
    let aliases = aliases.unwrap_or(&kept);
    let line = if marked {
        entry_line_with_aliases(term, meaning, how, enabled, aliases)
    } else {
        entry_line(term, meaning, how, enabled)
    };
    if let Some(found) = parsed
        .entries
        .iter()
        .find(|entry| super::normalize_term(&entry.term) == norm)
    {
        let mut lines: Vec<_> = body.lines().map(str::to_string).collect();
        lines[found.line - 1] = line;
        *body = lines.join("\n") + "\n";
        Ok(true)
    } else {
        if !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str(&line);
        body.push('\n');
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plain_markdown_disabled_and_escaped_fields_roundtrip() {
        let line = entry_line("A=B", "意思|含义\n第二行", "怎么接\\原文", false);
        let body=format!("# 梗词\nOTBN=缩写|顺着话题接\n| 词条 | 含义 | 怎么接 |\n| --- | --- | --- |\n| oreapo | 群聊用语 | 随意接 |\n{line}\n");
        let rows = parse_document(&body).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].line, 2);
        assert_eq!(rows[2].term, "A=B");
        assert_eq!(rows[2].meaning, "意思|含义\n第二行");
        assert_eq!(rows[2].how_to_reply, "怎么接\\原文");
        assert!(!rows[2].enabled);
        assert!(rows.iter().all(|entry| entry.aliases.is_empty()));
        assert!(!parse_glossary(&body).unwrap().aliases_format);
    }
    #[test]
    fn format_errors_keep_original_line_numbers() {
        let errors = parse_document("# 标题\n\nOTBN=缩写\n缺少分隔符\n空义=\n").unwrap_err();
        assert_eq!(
            errors.iter().map(|error| error.line).collect::<Vec<_>>(),
            vec![4, 5]
        );
    }

    #[test]
    fn unmarked_literal_suffix_and_fourth_cell_stay_canonical() {
        let body = "# 梗词\nFOO（别名 BAR） = 字面词\n| 词 | 含义 | 怎么接 | 备注 |\n| --- | --- | --- | --- |\n| 月桥 | 夜间计划 | 简短接 | 历史备注 |\n";
        let parsed = parse_glossary(body).unwrap();
        assert!(!parsed.aliases_format);
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.entries[0].term, "FOO（别名 BAR）");
        assert!(parsed.entries[0].aliases.is_empty());
        assert_eq!(parsed.entries[1].term, "月桥");
        assert!(parsed.entries[1].aliases.is_empty());
        assert_eq!(parsed.entries[1].how_to_reply, "简短接");
    }

    #[test]
    fn marked_plain_and_table_aliases_decode_once_and_roundtrip() {
        let mut body = format!(
            "# 梗词\n{ALIAS_MARKER}\n{} = 永远的神 | 附和\n| 词条 | 含义 | 怎么接 | 别名 |\n| --- | --- | --- | --- |\n| {} | 夜间计划 | 简短接 | 夜桥、bridge |\n",
            {
                let term = encode("YYDS");
                format!("{term}（别名 赢、Y.Y.D.S）")
            },
            encode("月桥")
        );
        // Escaped literal suffix pieces in a marked alias list.
        body.push_str("- ");
        body.push_str(&encode("括弧"));
        body.push_str("（别名 ");
        body.push_str("\\（别名字面\\）");
        body.push('、');
        body.push_str("a\\,b");
        body.push_str("） = 字面别名\n");
        let parsed = parse_glossary(&body).unwrap();
        assert!(parsed.aliases_format);
        let yyds = parsed
            .entries
            .iter()
            .find(|entry| entry.term == "YYDS")
            .unwrap();
        assert_eq!(yyds.aliases, ["赢", "Y.Y.D.S"]);
        assert_eq!(yyds.meaning, "永远的神");
        let moon = parsed
            .entries
            .iter()
            .find(|entry| entry.term == "月桥")
            .unwrap();
        assert_eq!(moon.aliases, ["夜桥", "bridge"]);
        let literal = parsed
            .entries
            .iter()
            .find(|entry| entry.term == "括弧")
            .unwrap();
        assert_eq!(literal.aliases, ["（别名字面）", "a,b"]);
        let rewritten = entry_line_with_aliases(
            &literal.term,
            &literal.meaning,
            &literal.how_to_reply,
            true,
            &literal.aliases,
        );
        let again = parse_glossary(&format!("{ALIAS_MARKER}\n{rewritten}\n")).unwrap();
        assert_eq!(again.entries[0].term, "括弧");
        assert_eq!(again.entries[0].aliases, ["（别名字面）", "a,b"]);
    }

    #[test]
    fn same_document_alias_collision_is_an_issue() {
        let body = format!(
            "{ALIAS_MARKER}\nYYDS（别名 月桥） = 永远的神\n月桥 = 夜间计划\n"
        );
        let err = parse_glossary(&body).unwrap_err();
        assert!(err.iter().any(|issue| issue.line == 3));
    }

    #[test]
    fn prepare_marker_preserves_historical_literals() {
        let body = "# 梗词\nFOO（别名 BAR） = 字面词\n| 词 | 含义 | 怎么接 | 备注 |\n| --- | --- | --- | --- |\n| 月桥 | 夜间计划 | 简短接 | 历史备注 |\n";
        let prepared = prepare_alias_marker(body).unwrap();
        assert!(aliases_format(&prepared));
        let parsed = parse_glossary(&prepared).unwrap();
        assert_eq!(parsed.entries[0].term, "FOO（别名 BAR）");
        assert!(parsed.entries[0].aliases.is_empty());
        assert_eq!(parsed.entries[1].term, "月桥");
        assert!(parsed.entries[1].aliases.is_empty());
        assert_eq!(parsed.entries[1].how_to_reply, "简短接");
        assert!(prepared.contains("历史备注"));
    }

    #[test]
    fn ordinary_upsert_does_not_mark_or_reinterpret() {
        let mut body = "# 梗词\nFOO（别名 BAR） = 字面词\n".to_string();
        assert!(upsert(&mut body, "FOO（别名 BAR）", "新意思", "", true).unwrap());
        let parsed = parse_glossary(&body).unwrap();
        assert!(!parsed.aliases_format);
        assert_eq!(parsed.entries[0].term, "FOO（别名 BAR）");
        assert!(parsed.entries[0].aliases.is_empty());
        assert_eq!(parsed.entries[0].meaning, "新意思");
    }
}
