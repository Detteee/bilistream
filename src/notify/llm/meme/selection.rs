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
    let mut entries = rows.collect::<Result<Vec<_>, _>>().map_err(Error::Db)?;
    attach_aliases(connection, &mut entries)?;
    Ok(entries)
}

fn entry_norms(entry: &MemeEntry) -> Vec<String> {
    let mut names = vec![normalize_term(&entry.term)];
    names.extend(entry.aliases.iter().map(|alias| normalize_term(alias)));
    names
}

pub(super) fn prefer_scoped(entries: Vec<MemeEntry>) -> Vec<MemeEntry> {
    let scoped_names = entries
        .iter()
        .filter(|entry| matches!(entry.scope, Scope::Local { .. }))
        .flat_map(entry_norms)
        .collect::<HashSet<_>>();
    let mut seen = HashSet::new();
    entries
        .into_iter()
        .filter(|entry| {
            let hidden = entry_norms(entry)
                .iter()
                .any(|name| scoped_names.contains(name));
            (!hidden || matches!(entry.scope, Scope::Local { .. }))
                && seen.insert((
                    normalize_term(&entry.term),
                    entry.meaning.trim().to_string(),
                    entry.how_to_reply.trim().to_string(),
                ))
        })
        .collect()
}

fn suppress_disabled_local(
    connection: &Connection,
    documents: &str,
    local_id: Option<u32>,
    sources: &knowledge::SourcePlan,
    entries: Vec<MemeEntry>,
) -> Result<Vec<MemeEntry>, Error> {
    let mut disabled = collect(
        connection,
        &format!(
            "{ENTRY_SELECT} WHERE e.enabled=0 AND e.doc_id IN (SELECT value FROM json_each(?1))"
        ),
        params![documents],
    )?;
    disabled.retain(|entry| {
        matches!(entry.scope, Scope::Local { .. })
            && sources.visible_to(&entry.doc_id, &entry.scope, local_id)
            && sources.glossary_allowed(&entry.doc_id, &entry.source_pack)
    });
    let suppressed = disabled.iter().flat_map(entry_norms).collect::<HashSet<_>>();
    if suppressed.is_empty() {
        return Ok(entries);
    }
    Ok(entries
        .into_iter()
        .filter(|entry| {
            matches!(entry.scope, Scope::Local { .. })
                || entry_norms(entry)
                    .iter()
                    .all(|name| !suppressed.contains(name))
        })
        .collect())
}

fn visible_entries(
    connection: &Connection,
    documents: &str,
    local_id: Option<u32>,
    sources: &knowledge::SourcePlan,
    entries: Vec<MemeEntry>,
) -> Result<Vec<MemeEntry>, Error> {
    let visible = entries
        .into_iter()
        .filter(|entry| {
            sources.visible_to(&entry.doc_id, &entry.scope, local_id)
                && sources.glossary_allowed(&entry.doc_id, &entry.source_pack)
        })
        .collect();
    suppress_disabled_local(connection, documents, local_id, sources, visible)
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
    const EXACT: &str = "(e.term_norm=?2 OR EXISTS (SELECT 1 FROM glossary_aliases a WHERE a.entry_id=e.id AND a.alias_norm=?2))";
    const PARTIAL: &str = "(
        (length(e.term_norm)>=2 AND e.term_norm<>?2 AND (instr(?2,e.term_norm)>0 OR instr(e.term_norm,?2)>0))
        OR EXISTS (
          SELECT 1 FROM glossary_aliases a
          WHERE a.entry_id=e.id AND length(a.alias_norm)>=2 AND a.alias_norm<>?2
            AND (instr(?2,a.alias_norm)>0 OR instr(a.alias_norm,?2)>0)
        )
    )";
    const MATCHED_LEN: &str = "MAX(
        CASE WHEN length(e.term_norm)>=2 AND e.term_norm<>?2 AND (instr(?2,e.term_norm)>0 OR instr(e.term_norm,?2)>0)
             THEN length(e.term_norm) ELSE 0 END,
        COALESCE((
          SELECT MAX(length(a.alias_norm)) FROM glossary_aliases a
          WHERE a.entry_id=e.id AND length(a.alias_norm)>=2 AND a.alias_norm<>?2
            AND (instr(?2,a.alias_norm)>0 OR instr(a.alias_norm,?2)>0)
        ),0)
    )";
    let mut entries = collect(
        &connection,
        &format!(
            "{ENTRY_SELECT} WHERE e.enabled=1 AND e.doc_id IN (SELECT value FROM json_each(?1))
             AND {EXACT}
             ORDER BY json_array_length(d.scope_json,'$.local_ids')>0 DESC,
               d.updated_at DESC,e.source_line,e.id LIMIT ?3"
        ),
        params![documents, normalized, CANDIDATE_LIMIT],
    )?;
    let exact_rows = entries.len();
    entries = visible_entries(&connection, &documents, local_id, sources, entries)?;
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
             AND NOT {EXACT} AND {PARTIAL}
             ORDER BY {MATCHED_LEN} DESC,
               json_array_length(d.scope_json,'$.local_ids')>0 DESC,
               d.updated_at DESC,e.source_line,e.id LIMIT ?3"
        ),
        params![documents, normalized, CANDIDATE_LIMIT - exact_rows],
    )?;
    partial.retain(|entry| {
        sources.visible_to(&entry.doc_id, &entry.scope, local_id)
            && sources.glossary_allowed(&entry.doc_id, &entry.source_pack)
            && entry_names(entry)
                .iter()
                .any(|name| contains_term(query, name) || contains_term(name, query))
    });
    partial = suppress_disabled_local(&connection, &documents, local_id, sources, partial)?;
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
    const NAME_IN: &str = "(
        (length(e.term_norm)>=2 AND instr(json_extract(value,'$.text'),e.term_norm)>0)
        OR EXISTS (
          SELECT 1 FROM glossary_aliases a
          WHERE a.entry_id=e.id AND length(a.alias_norm)>=2
            AND instr(json_extract(value,'$.text'),a.alias_norm)>0
        )
    )";
    let mut entries = collect(
        &connection,
        &format!(
            "{ENTRY_SELECT} WHERE e.enabled=1 AND e.doc_id IN (SELECT value FROM json_each(?1))
             AND EXISTS (SELECT 1 FROM json_each(?2) WHERE {NAME_IN})
             ORDER BY (SELECT SUM(json_extract(value,'$.weight')) FROM json_each(?2) WHERE {NAME_IN}) DESC,
               MAX(
                 CASE WHEN length(e.term_norm)>=2 AND EXISTS (SELECT 1 FROM json_each(?2) WHERE instr(json_extract(value,'$.text'),e.term_norm)>0)
                      THEN length(e.term_norm) ELSE 0 END,
                 COALESCE((
                   SELECT MAX(length(a.alias_norm)) FROM glossary_aliases a
                   WHERE a.entry_id=e.id AND length(a.alias_norm)>=2
                     AND EXISTS (SELECT 1 FROM json_each(?2) WHERE instr(json_extract(value,'$.text'),a.alias_norm)>0)
                 ),0)
               ) DESC,
               json_array_length(d.scope_json,'$.local_ids')>0 DESC,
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
    visible_entries(&connection, &documents, local_id, sources, entries)
}
