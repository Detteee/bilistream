//! Human-editable glossary lines; parsing never calls a model or mutates data.
use serde::Serialize;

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
}

fn split_at(raw: &str, delimiters: &[char]) -> Option<(String, String)> {
    let mut escaped = false;
    for (pos, ch) in raw.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if delimiters.contains(&ch) {
            return Some((
                raw[..pos].to_string(),
                raw[pos + ch.len_utf8()..].to_string(),
            ));
        }
    }
    None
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
            Some(ch @ ('\\' | '|' | '=' | '：' | '＝')) => out.push(ch),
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
}

pub(crate) fn entry_line(term: &str, meaning: &str, how: &str, enabled: bool) -> String {
    let prefix = if enabled { "- " } else { "# 停用：" };
    let base = format!("{prefix}{} = {}", encode(term), encode(meaning));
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

pub(crate) fn parse_document(body: &str) -> Result<Vec<ParsedEntry>, Vec<LineIssue>> {
    let mut entries = Vec::new();
    let mut issues = Vec::new();
    let mut in_comment = false;
    for (index, line) in body.lines().enumerate() {
        let mut raw = line.trim();
        if in_comment {
            if raw.contains("-->") {
                in_comment = false;
            }
            continue;
        }
        if raw.starts_with("<!--") {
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
        let parts = if raw.starts_with('|') {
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
            {
                continue;
            }
            if cells.len() < 2 {
                None
            } else {
                Some((
                    cells[0].clone(),
                    cells[1].clone(),
                    cells.get(2).cloned().unwrap_or_default(),
                ))
            }
        } else {
            split_at(raw, &['=', '＝', '：', ':']).map(|(term, tail)| {
                let (meaning, how) = split_at(&tail, &['|', '｜']).unwrap_or((tail, String::new()));
                (term, meaning, how)
            })
        };
        let Some((term, meaning, how)) = parts else {
            issues.push(LineIssue {
                line: index + 1,
                message: "用 词=意思|怎么接，或 Markdown 表格记录梗词；说明行以 # 开头".into(),
            });
            continue;
        };
        let term = decode(&term);
        let meaning = decode(&meaning);
        if super::normalize_term(&term).is_empty() || meaning.trim().is_empty() {
            issues.push(LineIssue {
                line: index + 1,
                message: "梗词和意思都要填写".into(),
            });
            continue;
        }
        entries.push(ParsedEntry {
            line: index + 1,
            term,
            meaning,
            how_to_reply: decode(&how),
            enabled,
        });
        if entries.len() > 1000 {
            issues.push(LineIssue {
                line: index + 1,
                message: "一份梗词文档最多 1000 条".into(),
            });
            break;
        }
    }
    if issues.is_empty() {
        Ok(entries)
    } else {
        Err(issues)
    }
}

pub(crate) fn upsert(
    body: &mut String,
    term: &str,
    meaning: &str,
    how: &str,
    enabled: bool,
) -> Result<bool, crate::notify::llm::knowledge::Error> {
    let parsed = parse_document(body).map_err(crate::notify::llm::knowledge::Error::Glossary)?;
    let norm = super::normalize_term(term);
    let line = entry_line(term, meaning, how, enabled);
    if let Some(found) = parsed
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
    }
    #[test]
    fn format_errors_keep_original_line_numbers() {
        let errors = parse_document("# 标题\n\nOTBN=缩写\n缺少分隔符\n空义=\n").unwrap_err();
        assert_eq!(
            errors.iter().map(|error| error.line).collect::<Vec<_>>(),
            vec![4, 5]
        );
    }
}
