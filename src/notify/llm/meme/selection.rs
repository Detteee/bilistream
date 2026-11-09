use std::collections::HashSet;

use super::*;

const CANDIDATE_LIMIT: usize = 1000;

fn collect<Parameters: rusqlite::Params>(
    connection: &Connection,
    sql: &str,
    parameters: Parameters,
) -> Result<Vec<MemeEntry>, Error> {
    let mut statement = connection.prepare(sql).map_err(Error::Db)?;
    let rows = statement
        .query_map(parameters, entry_from_row)
        .map_err(Error::Db)?;
    rows.collect::<Result<_, _>>().map_err(Error::Db)
}

pub(super) fn prefer_scoped(entries: Vec<MemeEntry>) -> Vec<MemeEntry> {
    let scoped_terms = entries
        .iter()
        .filter(|entry| matches!(entry.scope, Scope::Local { .. }))
        .map(|entry| normalize_term(&entry.term))
        .collect::<HashSet<_>>();
    let mut seen = HashSet::new();
    entries
        .into_iter()
        .filter(|entry| {
            let term = normalize_term(&entry.term);
            (!scoped_terms.contains(&term) || matches!(entry.scope, Scope::Local { .. }))
                && seen.insert((
                    term,
                    entry.meaning.trim().to_string(),
                    entry.how_to_reply.trim().to_string(),
                ))
        })
        .collect()
}

pub(super) fn lookup(
    store: &Store,
    query: &str,
    local_id: Option<u32>,
    sources: &knowledge::SourcePlan,
) -> Result<Vec<MemeEntry>, Error> {
    let normalized = normalize_term(query);
    if normalized.is_empty() {
        return Ok(Vec::new());
    }
    let documents = sources
        .glossary_documents(store, local_id)
        .map_err(Error::Knowledge)?;
    if documents.is_empty() {
        return Ok(Vec::new());
    }
    let documents = serde_json::to_string(&documents).map_err(|_| Error::BadScope)?;
    let connection = open(store)?;
    let mut entries = collect(
        &connection,
        &format!(
            "{ENTRY_SELECT} WHERE e.enabled=1 AND e.doc_id IN (SELECT value FROM json_each(?1))
             AND e.term_norm=?2
             ORDER BY json_array_length(d.scope_json,'$.local_ids')>0 DESC,
               d.updated_at DESC,e.source_line,e.id LIMIT ?3"
        ),
        params![documents, normalized, CANDIDATE_LIMIT],
    )?;
    let exact_rows = entries.len();
    entries.retain(|entry| {
        sources.visible_to(&entry.doc_id, &entry.scope, local_id)
            && sources.glossary_allowed(&entry.doc_id, &entry.source_pack)
    });
    entries = prefer_scoped(entries);
    if entries.len() >= LOOKUP_MAX_HITS
        || normalized.chars().count() < 2
        || exact_rows == CANDIDATE_LIMIT
    {
        return Ok(entries);
    }
    let mut partial = collect(
        &connection,
        &format!(
            "{ENTRY_SELECT} WHERE e.enabled=1 AND e.doc_id IN (SELECT value FROM json_each(?1))
             AND e.term_norm<>?2 AND length(e.term_norm)>=2
             AND (instr(?2,e.term_norm)>0 OR instr(e.term_norm,?2)>0)
             ORDER BY length(e.term_norm) DESC,
               json_array_length(d.scope_json,'$.local_ids')>0 DESC,
               d.updated_at DESC,e.source_line,e.id LIMIT ?3"
        ),
        params![documents, normalized, CANDIDATE_LIMIT - exact_rows],
    )?;
    partial.retain(|entry| {
        sources.visible_to(&entry.doc_id, &entry.scope, local_id)
            && sources.glossary_allowed(&entry.doc_id, &entry.source_pack)
            && (contains_term(query, &entry.term) || contains_term(&entry.term, query))
    });
    entries.extend(partial);
    Ok(prefer_scoped(entries))
}

pub(super) fn window(
    store: &Store,
    line: &str,
    quote: Option<&str>,
    window: &[&str],
    local_id: Option<u32>,
    sources: &knowledge::SourcePlan,
    include_always: bool,
) -> Result<Vec<MemeEntry>, Error> {
    let documents = sources
        .glossary_documents(store, local_id)
        .map_err(Error::Knowledge)?;
    if documents.is_empty() {
        return Ok(Vec::new());
    }
    let documents = serde_json::to_string(&documents).map_err(|_| Error::BadScope)?;
    let queries = std::iter::once((line, 3))
        .chain(quote.into_iter().map(|text| (text, 2)))
        .chain(window.iter().map(|text| (*text, 1)))
        .filter(|(text, _)| !text.trim().is_empty())
        .map(|(text, weight)| json!({"text":normalize_term(text),"weight":weight}))
        .collect::<Vec<_>>();
    let queries = serde_json::to_string(&queries).map_err(|_| Error::BadScope)?;
    let connection = open(store)?;
    let mut entries = collect(
        &connection,
        &format!(
            "{ENTRY_SELECT} WHERE e.enabled=1 AND e.doc_id IN (SELECT value FROM json_each(?1))
             AND length(e.term_norm)>=2 AND EXISTS (
               SELECT 1 FROM json_each(?2) WHERE instr(json_extract(value,'$.text'),e.term_norm)>0)
             ORDER BY (SELECT SUM(json_extract(value,'$.weight')) FROM json_each(?2)
               WHERE instr(json_extract(value,'$.text'),e.term_norm)>0) DESC,
               length(e.term_norm) DESC,json_array_length(d.scope_json,'$.local_ids')>0 DESC,
               d.updated_at DESC,e.source_line,e.id LIMIT ?3"
        ),
        params![documents, queries, CANDIDATE_LIMIT],
    )?;
    if include_always && entries.len() < CANDIDATE_LIMIT {
        let policy = serde_json::to_string(&sources.sources).map_err(|_| Error::BadScope)?;
        let always = collect(
            &connection,
            &format!(
                "{ENTRY_SELECT} WHERE e.enabled=1 AND e.doc_id IN (SELECT value FROM json_each(?1))
                 AND COALESCE(
                   (SELECT json_extract(value,'$.reply') FROM json_each(?2) WHERE key=e.doc_id),
                   (SELECT json_extract(value,'$.reply') FROM json_each(?2) WHERE key='pack:'||d.source_pack),
                   'search')='always'
                 ORDER BY json_array_length(d.scope_json,'$.local_ids')>0 DESC,
                   d.updated_at DESC,e.source_line,e.id LIMIT ?3"
            ),
            params![
                documents,
                policy,
                INJECT_MAX_HITS.min(CANDIDATE_LIMIT - entries.len())
            ],
        )?;
        let mut selected = entries
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<HashSet<_>>();
        entries.extend(
            always
                .into_iter()
                .filter(|entry| selected.insert(entry.id.clone())),
        );
    }
    entries.retain(|entry| {
        sources.visible_to(&entry.doc_id, &entry.scope, local_id)
            && sources.glossary_allowed(&entry.doc_id, &entry.source_pack)
    });
    Ok(entries)
}
