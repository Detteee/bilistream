use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemUse {
    pub id: String,
    pub revision: u64,
    pub evidence_refs: Vec<Evidence>,
}
#[derive(Clone, Debug)]
pub(crate) struct CandidateRow {
    pub window_id: Option<String>,
    pub id: String,
    pub revision: u64,
    pub text: String,
    pub score: (usize, usize),
    pub attribution: String,
    pub evidence_refs: Vec<Evidence>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ComparisonUse {
    pub id: String,
    pub revision: u64,
    pub state: State,
    pub evidence_refs: Vec<Evidence>,
}

#[derive(Clone, Debug)]
pub(crate) struct ComparisonRow {
    pub window_id: Option<String>,
    pub reference: ComparisonUse,
    pub text: String,
    pub kind: Kind,
    pub score: (usize, usize),
    pub attribution: String,
}

enum SelectionPurpose {
    Reference,
    Comparison,
}

struct RankedItem {
    item: Item,
    score: (usize, usize),
    text: String,
}

pub(crate) fn candidate_rows(
    store: &Store,
    audience: &Audience,
    query: &str,
    terms: &[String],
    kinds: &[Kind],
    limit: usize,
) -> Result<Vec<CandidateRow>, Error> {
    Ok(selected_items(
        store,
        audience,
        query,
        terms,
        kinds,
        SelectionPurpose::Reference,
        limit,
    )?
    .into_iter()
    .map(|RankedItem { item, score, text }| CandidateRow {
        window_id: source_record::reference(&item.content)
            .map(|reference| reference.window_id.clone()),
        text,
        attribution: attribution(&item),
        id: item.id,
        revision: item.revision,
        score,
        evidence_refs: item.evidence,
    })
    .collect())
}

pub(crate) fn comparison_rows(
    store: &Store,
    audience: &Audience,
    query: &str,
    terms: &[String],
    limit: usize,
) -> Result<Vec<ComparisonRow>, Error> {
    Ok(selected_items(
        store,
        audience,
        query,
        terms,
        &[Kind::Fact, Kind::Term],
        SelectionPurpose::Comparison,
        limit,
    )?
    .into_iter()
    .map(|RankedItem { item, score, text }| ComparisonRow {
        window_id: source_record::reference(&item.content)
            .map(|reference| reference.window_id.clone()),
        kind: item.content.kind(),
        attribution: if source_record::reference(&item.content).is_some() {
            knowledge::presentation::COMPARISON_ATTRIBUTION.into()
        } else if item.state == State::Pending {
            "待审提案，尚未采用".into()
        } else {
            attribution(&item)
        },
        reference: ComparisonUse {
            id: item.id,
            revision: item.revision,
            state: item.state,
            evidence_refs: item.evidence,
        },
        text,
        score,
    })
    .collect())
}

fn attribution(item: &Item) -> String {
    if source_record::reference(&item.content).is_some() {
        return knowledge::presentation::SOURCE_ATTRIBUTION.into();
    }
    if item.is_chat_fact() {
        let messages = item.evidence.iter().filter_map(|evidence| {
            matches!(evidence.source, Source::Message { .. }).then_some(evidence.observed_at)
        });
        let (first, last) = messages.fold((u64::MAX, 0), |(first, last), at| {
            (first.min(at), last.max(at))
        });
        let day = |at: u64| {
            let timestamp = crate::notify::live_events::rfc3339(at);
            timestamp.split('T').next().unwrap_or(&timestamp).to_owned()
        };
        let first = day(first);
        let last = day(last);
        if first == last {
            format!("聊天室说法 · 记录于 {last}")
        } else {
            format!("聊天室说法 · 记录于 {first} 至 {last}")
        }
    } else if item
        .evidence
        .iter()
        .all(|evidence| matches!(evidence.source, Source::Operator { .. }))
    {
        "管理员编写".into()
    } else {
        "已确认可用的来源记录".into()
    }
}

fn selected_items(
    store: &Store,
    audience: &Audience,
    query: &str,
    terms: &[String],
    kinds: &[Kind],
    purpose: SelectionPurpose,
    limit: usize,
) -> Result<Vec<RankedItem>, Error> {
    if limit == 0 || limit > 32 || terms.len() > 16 {
        return Err(Error::Invalid("learned_selection"));
    }
    let comparison = matches!(purpose, SelectionPurpose::Comparison);
    let states: &[State] = if comparison {
        &[State::Enabled, State::Pending]
    } else {
        &[State::Enabled]
    };
    let database = knowledge::read(store)?;
    let conn = database.unchecked_transaction()?;
    let mut allowed = vec![Audience::Global, audience.clone()];
    if let Audience::Member { domain, .. } = audience {
        allowed.push(Audience::Community {
            domain: domain.clone(),
        });
    }
    let allowed = allowed.iter().map(encode).collect::<Result<Vec<_>, _>>()?;
    let query = knowledge::retrieval::normalize(query);
    let terms = terms
        .iter()
        .map(|term| knowledge::retrieval::normalize(term))
        .filter(|term| !term.is_empty())
        .collect::<Vec<_>>();
    let kind_keys = kinds.iter().map(encode).collect::<Result<Vec<_>, _>>()?;
    let allowed = encode(&allowed)?;
    let kind_keys = encode(&kind_keys)?;
    let encoded_terms = encode(&terms)?;
    let state_keys = states.iter().map(encode).collect::<Result<Vec<_>, _>>()?;
    let state_keys = encode(&state_keys)?;
    let mut stmt=conn.prepare("SELECT id FROM learned_items WHERE state IN(SELECT value FROM json_each(?6))
        AND audience IN(SELECT value FROM json_each(?1)) AND kind IN(SELECT value FROM json_each(?2))
        AND (?7 OR ?3='[]' OR EXISTS(SELECT 1 FROM json_each(?3) WHERE instr(search_text,value)>0))
        AND id>?5 ORDER BY id LIMIT ?4")?;
    let now = crate::storage::now();
    let mut rows = Vec::new();
    let mut cursor = String::new();
    let mut scanned = 0;
    let mut sources = source_record::SelectionCache::default();
    // False substrings, expired or revoked matches do not consume the usable
    // candidate budget.
    // Page IDs before loading individual bodies, with a hard corpus-size cap
    // even if concurrent writes keep adding matches beyond the cursor.
    while scanned < MAX_ITEMS {
        let page_limit = 32.min(MAX_ITEMS - scanned);
        let ids = stmt
            .query_map(
                rusqlite::params![
                    allowed,
                    kind_keys,
                    encoded_terms,
                    page_limit,
                    cursor,
                    state_keys,
                    comparison
                ],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        if ids.is_empty() {
            break;
        }
        scanned += ids.len();
        cursor = ids.last().expect("nonempty candidate page").clone();
        for id in &ids {
            let Some(item) = storage::item_in(
                &conn,
                id.strip_prefix("learned_")
                    .ok_or(Error::Invalid("learned_identity"))?,
            )?
            else {
                continue;
            };
            if !kinds.contains(&item.content.kind())
                || !states.contains(&item.state)
                || !item.audience.permits(audience)
                || item.expires_at.is_some_and(|at| at <= now)
            {
                continue;
            }
            let (names, phrases): (Vec<String>, Vec<String>) = match &item.content {
                Content::Fact {
                    subject,
                    retrieval_phrases,
                    ..
                } => (vec![subject.clone()], retrieval_phrases.clone()),
                Content::Term { term, aliases, .. } => (
                    std::iter::once(term.clone())
                        .chain(aliases.iter().cloned())
                        .collect(),
                    vec![],
                ),
                Content::Expression { .. } => (vec![], vec![]),
            };
            let Some(text) = sources.render(&conn, &item)? else {
                continue;
            };
            let normalized = knowledge::retrieval::normalize(&format!(
                "{} {} {}",
                text,
                names.join(" "),
                phrases.join(" ")
            ));
            let score = knowledge::retrieval::match_score(&query, &terms, &normalized, &names);
            if score == (0, 0) && (comparison || !terms.is_empty()) {
                continue;
            }
            let index = rows.partition_point(|held: &RankedItem| {
                held.score > score || (held.score == score && held.item.id < item.id)
            });
            if index >= limit {
                continue;
            }
            if !sources.current(store, &conn, &item) {
                continue;
            }
            rows.insert(index, RankedItem { item, score, text });
            rows.truncate(limit);
        }
        if ids.len() < page_limit {
            break;
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) fn references_current(
    store: &Store,
    uses: &[ItemUse],
    audience: &Audience,
    now: u64,
) -> bool {
    if uses.is_empty() {
        return true;
    }
    let Ok(conn) = knowledge::read(store) else {
        return false;
    };
    let Ok(tx) = conn.unchecked_transaction() else {
        return false;
    };
    references_current_in(store, &tx, uses, audience, now)
}

pub(crate) fn references_current_in(
    store: &Store,
    conn: &rusqlite::Connection,
    uses: &[ItemUse],
    audience: &Audience,
    now: u64,
) -> bool {
    if uses.len() > 32 {
        return false;
    }
    uses.iter().all(|held| {
        storage::item_in(conn, &held.id).is_ok_and(|item| {
            item.is_some_and(|item| {
                item.revision == held.revision
                    && item.state == State::Enabled
                    && item.audience.permits(audience)
                    && item.expires_at.is_none_or(|at| at > now)
                    && item.evidence == held.evidence_refs
                    && sources_current_in(store, conn, &item, false)
                    && (!item.is_chat_fact() || source_record::reference(&item.content).is_some())
            })
        })
    })
}

#[cfg(test)]
pub(crate) fn comparison_references_current(
    store: &Store,
    uses: &[ComparisonUse],
    audience: &Audience,
    now: u64,
) -> bool {
    if uses.is_empty() {
        return true;
    }
    let Ok(conn) = knowledge::read(store) else {
        return false;
    };
    let Ok(tx) = conn.unchecked_transaction() else {
        return false;
    };
    comparison_references_current_in(store, &tx, uses, audience, now)
}

pub(crate) fn comparison_references_current_in(
    store: &Store,
    conn: &rusqlite::Connection,
    uses: &[ComparisonUse],
    audience: &Audience,
    now: u64,
) -> bool {
    if uses.len() > 32 {
        return false;
    }
    uses.iter().all(|held| {
        matches!(held.state, State::Pending | State::Enabled)
            && storage::item_in(conn, &held.id).is_ok_and(|item| {
                item.is_some_and(|item| {
                    item.revision == held.revision
                        && item.state == held.state
                        && item.audience.permits(audience)
                        && item.expires_at.is_none_or(|at| at > now)
                        && item.evidence == held.evidence_refs
                        && sources_current_in(store, conn, &item, false)
                        && (!item.is_chat_fact()
                            || source_record::reference(&item.content).is_some())
                })
            })
    })
}
