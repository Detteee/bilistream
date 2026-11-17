use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ItemUse {
    pub id: String,
    pub revision: u64,
    pub evidence_refs: Vec<Evidence>,
}
#[derive(Clone, Debug)]
pub(crate) struct CandidateRow {
    pub id: String,
    pub revision: u64,
    pub text: String,
    pub score: (usize, usize),
    pub attribution: String,
    pub evidence_refs: Vec<Evidence>,
}

pub(crate) fn candidate_rows(
    store: &Store,
    audience: &Audience,
    query: &str,
    terms: &[String],
    kinds: &[Kind],
    limit: usize,
) -> Result<Vec<CandidateRow>, Error> {
    if limit == 0 || limit > 32 || terms.len() > 16 {
        return Err(Error::Invalid("learned_selection"));
    }
    let conn = knowledge::open(store)?;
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
    let mut stmt=conn.prepare("SELECT id FROM learned_items WHERE state='\"enabled\"'
        AND audience IN(SELECT value FROM json_each(?1)) AND kind IN(SELECT value FROM json_each(?2))
        AND (?3='[]' OR EXISTS(SELECT 1 FROM json_each(?3) WHERE instr(search_text,value)>0))
        AND id>?5 ORDER BY id LIMIT ?4")?;
    let now = crate::storage::now();
    let mut rows = Vec::new();
    let mut cursor = String::new();
    let mut scanned = 0;
    // False substrings, expired or revoked matches do not consume the usable
    // candidate budget.
    // Page IDs before loading individual bodies, with a hard corpus-size cap
    // even if concurrent writes keep adding matches beyond the cursor.
    while scanned < MAX_ITEMS {
        let page_limit = 32.min(MAX_ITEMS - scanned);
        let ids = stmt
            .query_map(
                rusqlite::params![allowed, kind_keys, encoded_terms, page_limit, cursor],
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
            let text = item.content.text();
            let normalized = knowledge::retrieval::normalize(&format!(
                "{} {} {}",
                text,
                names.join(" "),
                phrases.join(" ")
            ));
            let score = knowledge::retrieval::match_score(&query, &terms, &normalized, &names);
            if !terms.is_empty() && score == (0, 0) {
                continue;
            }
            if !sources_current(store, &item) {
                continue;
            }
            rows.push(CandidateRow {
                id: item.id,
                revision: item.revision,
                text,
                score,
                attribution: if item
                    .evidence
                    .iter()
                    .all(|e| matches!(e.source, Source::Operator { .. }))
                {
                    "管理员编写".into()
                } else {
                    "已确认可用的来源记录".into()
                },
                evidence_refs: item.evidence,
            });
            if rows.len() == limit {
                return Ok(rows);
            }
        }
        if ids.len() < page_limit {
            break;
        }
    }
    Ok(rows)
}

pub(crate) fn references_current(
    store: &Store,
    uses: &[ItemUse],
    audience: &Audience,
    now: u64,
) -> bool {
    if uses.len() > 32 {
        return false;
    }
    let Ok(conn) = knowledge::open(store) else {
        return false;
    };
    uses.iter().all(|held| {
        storage::item_in(&conn, &held.id).is_ok_and(|item| {
            item.is_some_and(|item| {
                item.revision == held.revision
                    && item.state == State::Enabled
                    && item.audience.permits(audience)
                    && item.expires_at.is_none_or(|at| at > now)
                    && item.evidence == held.evidence_refs
                    && sources_current(store, &item)
            })
        })
    })
}
