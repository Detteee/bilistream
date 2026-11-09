//! One per-turn policy snapshot shared by reply, glossary, tools and captions.
use std::collections::{BTreeMap, HashSet};

use rusqlite::{params, Connection};
use serde_json::json;

use super::{DocKind, DocMeta, Error, Selection, Store};
use super::lineage::{self, Hit, UseTracker};
use crate::ai_usage::{Omission, OmissionKind};
use crate::notify::config::{KnowledgeReply, KnowledgeSource, LlmConfig};

#[derive(Debug, Clone)]
pub(crate) struct SourcePlan {
    pub enabled: bool,
    pub sources: Option<BTreeMap<String, KnowledgeSource>>,
    reply_packs: Vec<String>,
    reply_docs: Vec<String>,
    caption_packs: Vec<String>,
    caption_docs: Vec<String>,
    glossary_enabled: bool,
    community: Option<super::super::learning::Domain>,
    tracker: UseTracker,
    /// Explicit public-document grants; absent retains the legacy QQ audience.
    bili_grants: Option<HashSet<String>>,
}

impl Default for SourcePlan {
    fn default() -> Self {
        Self::of(&LlmConfig::default())
    }
}

impl SourcePlan {
    pub(crate) fn with_community(&self, domain: Option<&super::super::learning::Domain>) -> Self {
        let mut plan = self.clone();
        plan.community = domain.cloned();
        plan.tracker = UseTracker::default();
        plan
    }

    pub(crate) fn tracker(&self) -> UseTracker {
        self.tracker.clone()
    }

    pub(crate) fn fingerprint(&self) -> String {
        let mut grants = self
            .bili_grants
            .as_ref()
            .map(|grants| grants.iter().map(String::as_str).collect::<Vec<_>>());
        if let Some(grants) = &mut grants {
            grants.sort_unstable();
        }
        let sources = self.sources.as_ref().map(|sources| {
            sources
                .iter()
                .map(|(id, usage)| (id, usage.reply))
                .collect::<Vec<_>>()
        });
        super::super::learning::hash_json(&(
            self.enabled,
            sources,
            &self.reply_packs,
            &self.reply_docs,
            self.glossary_enabled,
            grants,
        ))
    }

    pub(crate) fn comparison(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
    ) -> Result<super::Comparison, Error> {
        super::comparison::select(store, self, query, local_id)
    }

    pub(super) fn comparison_documents(
        &self,
        conn: &Connection,
        local_id: Option<u32>,
    ) -> Result<(Vec<DocMeta>, bool), Error> {
        let encode =
            |value: &serde_json::Value| serde_json::to_string(value).map_err(|_| Error::BadScope);
        let grants = self
            .bili_grants
            .as_ref()
            .map(|grants| encode(&json!(grants)))
            .transpose()?;
        let sources = self
            .sources
            .as_ref()
            .map(|sources| encode(&json!(sources)))
            .transpose()?;
        let local_id = if self.bili_grants.is_some() {
            None
        } else {
            local_id
        };
        let mut statement = conn.prepare(
            "WITH eligible AS (
               SELECT docs.id,knowledge_digests.meta_json,
                 CASE WHEN ?3 IS NOT NULL THEN COALESCE(
                   (SELECT json_extract(value,'$.reply') FROM json_each(?3) WHERE key=docs.id),
                   (SELECT json_extract(value,'$.reply') FROM json_each(?3) WHERE key='pack:'||docs.source_pack),
                   'search')
                 WHEN docs.kind='glossary' THEN CASE WHEN ?6 THEN 'search' ELSE 'off' END
                 WHEN json_array_length(?4)=0 AND json_array_length(?5)=0 THEN 'search'
                 WHEN docs.id IN (SELECT value FROM json_each(?4))
                   OR docs.source_pack IN (SELECT value FROM json_each(?5)) THEN 'always'
                 ELSE 'off' END AS reply_usage
               FROM docs JOIN knowledge_digests ON knowledge_digests.doc_id=docs.id
               WHERE docs.kind IN ('document','glossary')
                 AND (json_extract(docs.scope_json,'$.all_assistant_groups')=1
                   OR (?1 IS NOT NULL AND ?1 IN
                     (SELECT value FROM json_each(docs.scope_json,'$.local_ids'))))
                 AND (?2 IS NULL OR docs.id IN (SELECT value FROM json_each(?2)))
             ) SELECT meta_json FROM eligible WHERE reply_usage!='off'
               ORDER BY reply_usage='always' DESC,id LIMIT 257"
        ).map_err(Error::Db)?;
        let mut rows = statement
            .query(params![
                local_id,
                grants,
                sources,
                encode(&json!(self.reply_docs))?,
                encode(&json!(self.reply_packs))?,
                self.glossary_enabled,
            ])
            .map_err(Error::Db)?;
        let mut docs = Vec::new();
        while let Some(row) = rows.next().map_err(Error::Db)? {
            if docs.len() == 256 {
                return Ok((docs, true));
            }
            let raw: String = row.get(0).map_err(Error::Db)?;
            let doc: DocMeta = serde_json::from_str(&raw).map_err(|_| Error::BadScope)?;
            if self.visible_to(&doc.id, &doc.scope, local_id)
                && self.usage(&doc.id, &doc.source_pack, doc.kind).reply != KnowledgeReply::Off
            {
                docs.push(doc);
            }
        }
        Ok((docs, false))
    }

    pub fn of(cfg: &LlmConfig) -> Self {
        Self {
            enabled: cfg.knowledge,
            sources: cfg.sources(),
            reply_packs: cfg.prefer_packs(),
            reply_docs: cfg.prefer_docs(),
            caption_packs: cfg.caption_prefer_packs(),
            caption_docs: cfg.caption_prefer_docs(),
            glossary_enabled: cfg.tools.meme_glossary_enabled,
            community: None,
            tracker: UseTracker::default(),
            bili_grants: None,
        }
    }

    /// Bili shares the corpus, never the implicit QQ all-groups audience.
    pub(crate) fn for_bilibili(
        cfg: &LlmConfig,
        grants: BTreeMap<String, KnowledgeSource>,
    ) -> Self {
        let mut plan = Self::of(cfg);
        plan.bili_grants = Some(grants.keys().cloned().collect());
        plan.sources = Some(grants);
        plan
    }

    pub(crate) fn visible_to(
        &self,
        id: &str,
        scope: &super::Scope,
        local_id: Option<u32>,
    ) -> bool {
        match &self.bili_grants {
            Some(grants) => grants.contains(id) && scope.visible_to(None),
            None => scope.visible_to(local_id),
        }
    }

    pub fn usage(&self, id: &str, pack: &str, kind: DocKind) -> KnowledgeSource {
        if self.bili_grants.as_ref().is_some_and(|grants| !grants.contains(id)) {
            return KnowledgeSource { reply: KnowledgeReply::Off, caption: false };
        }
        if let Some(sources) = &self.sources {
            return sources
                .get(id)
                .or_else(|| sources.get(&format!("pack:{pack}")))
                .copied()
                .unwrap_or_default();
        }
        let selected = self.reply_docs.iter().any(|doc| doc == id)
            || (!pack.is_empty() && self.reply_packs.iter().any(|held| held == pack));
        let reply = if kind == DocKind::Glossary {
            if self.glossary_enabled {
                KnowledgeReply::Search
            } else {
                KnowledgeReply::Off
            }
        } else if self.reply_docs.is_empty() && self.reply_packs.is_empty() {
            KnowledgeReply::Search
        } else if selected {
            KnowledgeReply::Always
        } else {
            KnowledgeReply::Off
        };
        let caption = self.caption_docs.iter().any(|doc| doc == id)
            || (!pack.is_empty() && self.caption_packs.iter().any(|held| held == pack));
        KnowledgeSource { reply, caption }
    }

    pub fn glossary_allowed(&self, id: &str, pack: &str) -> bool {
        self.enabled && self.usage(id, pack, DocKind::Glossary).reply != KnowledgeReply::Off
    }

    pub(crate) fn glossary_documents(
        &self,
        store: &Store,
        local_id: Option<u32>,
    ) -> Result<Vec<String>, Error> {
        if !self.enabled {
            return Ok(Vec::new());
        }
        Ok(super::list(store)?
            .into_iter()
            .filter(|doc| {
                doc.kind == DocKind::Glossary
                    && self.visible_to(&doc.id, &doc.scope, local_id)
                    && self.glossary_allowed(&doc.id, &doc.source_pack)
            })
            .map(|doc| doc.id)
            .collect())
    }

    pub fn rows(&self, store: &Store) -> serde_json::Value {
        match super::list(store) {
            Ok(docs) => json!(docs
                .iter()
                .map(|doc| {
                    let mut meta = super::meta_json(doc);
                    let visible = self.bili_grants.is_none() || self.visible_to(&doc.id, &doc.scope, None);
                    meta["usage"] = json!(if visible {self.usage(&doc.id, &doc.source_pack, doc.kind)} else {KnowledgeSource {reply:KnowledgeReply::Off,caption:false}});
                    if self.bili_grants.is_some() {meta["eligible"] = json!(visible);}
                    meta
                })
                .collect::<Vec<_>>()),
            Err(_) => json!([]),
        }
    }

    fn eligible(
        &self,
        store: &Store,
        local_id: Option<u32>,
        caption: bool,
        glossary: bool,
    ) -> Result<Vec<DocMeta>, Error> {
        Ok(super::list(store)?
            .into_iter()
            .filter(|doc| {
                if !self.visible_to(&doc.id, &doc.scope, local_id) || (!glossary && doc.kind == DocKind::Glossary) {
                    return false;
                }
                let usage = self.usage(&doc.id, &doc.source_pack, doc.kind);
                if caption {
                    usage.caption
                } else {
                    usage.reply != KnowledgeReply::Off
                }
            })
            .collect())
    }

    pub fn reply(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
        static_hits: Vec<String>,
    ) -> Vec<String> {
        self.reply_measured(store, query, local_id, static_hits)
            .lines
    }

    pub(crate) fn reply_measured(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
        static_hits: Vec<String>,
    ) -> Selection {
        if !self.enabled {
            return Selection::default();
        }
        let structured =
            super::comparison::structured_reply(store, self, query, local_id).unwrap_or_default();
        let mut out = structured
            .fragments
            .into_iter()
            .map(|fragment| Hit {
                text: fragment.text,
                uses: fragment.document_uses,
            })
            .collect::<Vec<_>>();
        if out.is_empty() {
            out = self.reply_documents(store, query, local_id);
        }
        let learned = learned(store, query, self.community.as_ref())
            .into_iter()
            .map(Hit::authored)
            .collect();
        let mut selected = fit_mixed_hits(
            out,
            learned,
            super::FTS_LIMIT,
            super::FTS_CHARS,
        );
        self.tracker.adopt(&selected.document_uses);
        let mut used = selected
            .lines
            .iter()
            .map(|line| line.chars().count())
            .sum::<usize>();
        let mut skipped = static_hits.iter().filter(|line| !line.is_empty()).count();
        let mut skipped_chars = static_hits
            .iter()
            .map(|line| line.chars().count())
            .sum::<usize>();
        let mut static_used = 0;
        for line in static_hits.into_iter().take(super::STATIC_LIMIT) {
            let cost = line.chars().count();
            if static_used + cost > super::STATIC_CHARS
                || used + cost > super::FTS_CHARS + super::STATIC_CHARS
            {
                break;
            }
            if !line.is_empty() {
                skipped -= 1;
                skipped_chars -= cost;
            }
            selected.lines.push(line);
            static_used += cost;
            used += cost;
        }
        if skipped > 0 {
            selected.omissions.push(Omission {
                kind: OmissionKind::KnowledgeSkipped,
                items: Some(skipped.min(u32::MAX as usize) as u32),
                chars: Some(skipped_chars as u64),
            });
        }
        selected
    }

    fn reply_documents(&self, store: &Store, query: &str, local_id: Option<u32>) -> Vec<Hit> {
        let docs = self
            .eligible(store, local_id, false, false)
            .unwrap_or_default();
        let hits = search(store, query, &docs).unwrap_or_default();
        if !hits.is_empty() {
            return hits;
        }
        let always = docs
            .into_iter()
            .filter(|doc| {
                self.usage(&doc.id, &doc.source_pack, doc.kind).reply == KnowledgeReply::Always
            })
            .collect::<Vec<_>>();
        pin(
            store,
            &pin_ids(&always, query, self),
            local_id,
            super::PIN_LIMIT,
            super::FTS_CHARS,
        )
    }

    #[cfg(test)]
    pub(super) fn comparison_baseline(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
    ) -> Vec<String> {
        bounded(
            self.reply_documents(store, query, local_id)
                .into_iter()
                .map(|hit| hit.text)
                .collect(),
            super::FTS_LIMIT,
            super::FTS_CHARS,
        )
    }

    #[cfg(test)]
    pub fn caption(&self, store: &Store, query: &str) -> Vec<String> {
        self.caption_measured(store, query).lines
    }

    pub(crate) fn caption_measured(&self, store: &Store, query: &str) -> Selection {
        if self.sources.is_none() && self.caption_docs.is_empty() && self.caption_packs.is_empty() {
            return Selection::default();
        }
        let docs = self.eligible(store, None, true, true).unwrap_or_default();
        let mut hits = search(store, query, &docs).unwrap_or_default();
        if hits.is_empty() {
            hits = pin(
                store,
                &pin_ids(&docs, query, self),
                None,
                super::CAPTION_PIN_LIMIT,
                super::CAPTION_FTS_CHARS,
            );
        }
        // Caption 800-char chunks vs 480 budget: excerpt/skip, never take_while-stop (D).
        let selected = fit_document_hits(
            hits,
            Some(query),
            super::CAPTION_FTS_LIMIT,
            super::CAPTION_FTS_CHARS,
        );
        self.tracker.adopt(&selected.document_uses);
        selected
    }

    pub fn tool_search(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
    ) -> Result<Vec<String>, Error> {
        let hits = search(store, query, &self.eligible(store, local_id, false, true)?)?;
        let learned = if self.enabled {
            learned(store, query, self.community.as_ref())
                .into_iter()
                .map(Hit::authored)
                .collect()
        } else {
            Vec::new()
        };
        let selected = fit_mixed_hits(hits, learned, super::FTS_LIMIT, super::FTS_CHARS);
        self.tracker.adopt(&selected.document_uses);
        Ok(selected.lines)
    }
}

fn learned(
    store: &Store,
    query: &str,
    community: Option<&super::super::learning::Domain>,
) -> Vec<String> {
    use super::super::learning::{self, Audience, Kind};
    let audience = community.map_or(Audience::Global, |domain| Audience::Community {
        domain: domain.clone(),
    });
    learning::recall_kinds(
        store,
        query,
        &audience,
        super::now_secs(),
        &[Kind::Knowledge, Kind::Glossary],
        super::FTS_LIMIT,
    )
        .unwrap_or_default()
        .into_iter()
        .map(|entry| {
            format!(
                "[学习·{}·{:?}] {}{}",
                entry.value.topic,
                entry.value.status,
                entry.value.text,
                if entry.value.context.is_empty() {
                    String::new()
                } else {
                    format!("（{}）", entry.value.context)
                }
            )
        })
        .collect()
}

/// Reply-path budget. Oversize hits are **skipped** (not `take_while`-stopped) so
/// a later short hit can still land. Caption uses [`super::fit_hits`] instead,
/// which also excerpts around the query.
#[cfg(test)]
fn bounded(lines: Vec<String>, slots: usize, chars: usize) -> Vec<String> {
    bounded_measured(lines, slots, chars).lines
}

#[cfg(test)]
fn bounded_measured(lines: Vec<String>, slots: usize, chars: usize) -> Selection {
    let mut skipped = lines.iter().filter(|line| !line.is_empty()).count();
    let mut skipped_chars = lines.iter().map(|line| line.chars().count()).sum::<usize>();
    let mut out = Vec::new();
    let mut used = 0usize;
    for line in lines {
        if out.len() >= slots {
            break;
        }
        let cost = line.chars().count();
        if used + cost > chars {
            continue; // skip oversize — do not block later short hits
        }
        used += cost;
        if !line.is_empty() {
            skipped -= 1;
            skipped_chars -= cost;
        }
        out.push(line);
    }
    let omissions = if skipped > 0 {
        vec![Omission {
            kind: OmissionKind::KnowledgeSkipped,
            items: Some(skipped.min(u32::MAX as usize) as u32),
            chars: Some(skipped_chars as u64),
        }]
    } else {
        Vec::new()
    };
    Selection {
        lines: out,
        omissions,
        document_uses: Vec::new(),
    }
}

fn fit_mixed_hits(
    mut documents: Vec<Hit>,
    mut learned: Vec<Hit>,
    slots: usize,
    chars: usize,
) -> Selection {
    let pair = if slots >= 2 {
        documents.iter().enumerate().find_map(|(doc_index, doc)| {
            let cost = doc.text.chars().count();
            if cost == 0 || cost > chars {
                return None;
            }
            learned
                .iter()
                .position(|hit| !hit.text.is_empty() && hit.text.chars().count() <= chars - cost)
                .map(|learned_index| (doc_index, learned_index))
        })
    } else {
        None
    };
    let mut hits = Vec::with_capacity(documents.len() + learned.len());
    if let Some((doc_index, learned_index)) = pair {
        hits.push(documents.remove(doc_index));
        hits.push(learned.remove(learned_index));
    }
    hits.extend(documents);
    hits.extend(learned);
    fit_document_hits(hits, None, slots, chars)
}

fn fit_document_hits(hits: Vec<Hit>, query: Option<&str>, slots: usize, chars: usize) -> Selection {
    let mut selected = Selection::default();
    let mut skipped = hits.iter().filter(|hit| !hit.text.is_empty()).count();
    let mut skipped_chars = hits
        .iter()
        .map(|hit| hit.text.chars().count())
        .sum::<usize>();
    let mut used = 0usize;
    let mut excerpts = 0usize;
    let mut excerpt_chars = 0usize;
    for hit in hits {
        if selected.lines.len() >= slots {
            break;
        }
        let cost = hit.text.chars().count();
        let remaining = chars.saturating_sub(used);
        let text = if cost <= remaining {
            hit.text
        } else if hit.uses.iter().all(|selected| selected.block_id.is_none()) {
            let Some(text) =
                query.and_then(|query| super::excerpt_for_query(&hit.text, query, remaining))
            else {
                continue;
            };
            text
        } else {
            continue;
        };
        let chosen = text.chars().count();
        if chosen == 0 || chosen > remaining {
            continue;
        }
        used += chosen;
        skipped = skipped.saturating_sub(1);
        skipped_chars = skipped_chars.saturating_sub(cost);
        if chosen < cost {
            excerpts += 1;
            excerpt_chars += cost - chosen;
        }
        selected.lines.push(text);
        selected.document_uses.extend(hit.uses);
    }
    if skipped > 0 {
        selected.omissions.push(Omission {
            kind: OmissionKind::KnowledgeSkipped,
            items: Some(skipped.min(u32::MAX as usize) as u32),
            chars: Some(skipped_chars as u64),
        });
    }
    if excerpts > 0 {
        selected.omissions.push(Omission {
            kind: OmissionKind::KnowledgeExcerpt,
            items: Some(excerpts.min(u32::MAX as usize) as u32),
            chars: Some(excerpt_chars as u64),
        });
    }
    selected
}

fn pin_ids(docs: &[DocMeta], query: &str, plan: &SourcePlan) -> Vec<String> {
    let words = query.to_lowercase();
    let terms = words
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| word.chars().count() >= 2)
        .take(8)
        .collect::<Vec<_>>();
    let mut ranked = docs.iter().collect::<Vec<_>>();
    ranked.sort_by(|a, b| {
        let score = |doc: &DocMeta| {
            terms
                .iter()
                .filter(|term| {
                    format!("{} {}", doc.title, doc.source_path)
                        .to_lowercase()
                        .contains(**term)
                })
                .count()
        };
        score(b)
            .cmp(&score(a))
            .then_with(|| a.source_path.cmp(&b.source_path))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut seen = HashSet::new();
    ranked
        .into_iter()
        .filter_map(|doc| {
            let explicit_doc = plan
                .sources
                .as_ref()
                .is_some_and(|sources| sources.contains_key(&doc.id))
                || plan.reply_docs.contains(&doc.id)
                || plan.caption_docs.contains(&doc.id);
            let key = if doc.source_pack.is_empty() || explicit_doc {
                doc.id.clone()
            } else {
                format!("pack:{}", doc.source_pack)
            };
            seen.insert(key).then(|| doc.id.clone())
        })
        .collect()
}

fn search(store: &Store, query: &str, docs: &[DocMeta]) -> Result<Vec<Hit>, Error> {
    let query = super::fts_query(query);
    if query.is_empty() || docs.is_empty() {
        return Ok(Vec::new());
    }
    let ids = serde_json::to_string(&docs.iter().map(|doc| &doc.id).collect::<Vec<_>>())
        .map_err(|_| Error::BadScope)?;
    let conn = super::open(store)?;
    let mut stmt=conn.prepare("SELECT chunks.text,chunks.doc_id,chunks.block_id FROM chunks_fts JOIN chunks ON chunks.id=chunks_fts.rowid WHERE chunks_fts MATCH ?1 AND chunks.doc_id IN (SELECT value FROM json_each(?2)) ORDER BY chunks_fts.rank LIMIT 32").map_err(Error::Db)?;
    let rows = stmt
        .query_map(params![query, ids], |row| {
            let text: String = row.get(0)?;
            Ok((
                text,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(Error::Db)?;
    let mut hits = Vec::new();
    for row in rows {
        let (text, id, block_id) = row.map_err(Error::Db)?;
        let Some(doc) = docs.iter().find(|doc| doc.id == id) else {
            continue;
        };
        let Ok(Some(uses)) = lineage::chunk_use(store, &conn, doc, block_id.as_deref()) else {
            continue;
        };
        hits.push(Hit {
            text: if doc.title.is_empty() {
                text
            } else {
                format!("[{}] {text}", doc.title)
            },
            uses,
        });
        if hits.len() == super::FTS_LIMIT {
            break;
        }
    }
    Ok(hits)
}

fn pin(
    store: &Store,
    ids: &[String],
    local_id: Option<u32>,
    slots: usize,
    chars: usize,
) -> Vec<Hit> {
    let Ok(conn) = super::open(store) else {
        return Vec::new();
    };
    let mut hits = Vec::new();
    let mut used = 0usize;
    for id in ids.iter().take(256) {
        if hits.len() >= slots {
            break;
        }
        let Ok(Some(doc)) = super::documents::read(&conn, id) else {
            continue;
        };
        if !doc.meta.scope.visible_to(local_id) {
            continue;
        }
        let Ok(mut statement) = conn
            .prepare("SELECT text,block_id FROM chunks WHERE doc_id=?1 ORDER BY ordinal LIMIT 32")
        else {
            continue;
        };
        let Ok(rows) = statement.query_map([id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        }) else {
            continue;
        };
        for (text, block_id) in rows.flatten() {
            let Ok(Some(uses)) = lineage::chunk_use(store, &conn, &doc.meta, block_id.as_deref())
            else {
                continue;
            };
            let text = if doc.meta.title.is_empty() {
                text
            } else {
                format!("[{}] {text}", doc.meta.title)
            };
            let text = if uses.iter().all(|selected| selected.block_id.is_none()) {
                super::truncate_chars(&text, 320)
            } else {
                text
            };
            let cost = text.chars().count();
            if used + cost > chars {
                continue;
            }
            used += cost;
            hits.push(Hit { text, uses });
            break;
        }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracked_hit(id: &str, chars: usize) -> Hit {
        Hit {
            text: id.repeat(chars),
            uses: vec![lineage::DocumentUse {
                document_id: id.into(),
                document_revision: 1,
                block_id: Some(format!("block_{id}")),
                text_sha256: "a".repeat(64),
            }],
        }
    }

    #[test]
    fn mixed_budget_selects_a_complete_pair_and_tracks_only_retained_documents() {
        let first = tracked_hit("甲", 800);
        let second = tracked_hit("乙", 700);
        let third = tracked_hit("丙", 100);
        let learned = Hit::authored("新".repeat(300));
        let expected_uses = second.uses.clone();
        let selected = fit_mixed_hits(vec![first, second, third], vec![learned], 3, 1024);
        assert_eq!(selected.lines, ["乙".repeat(700), "新".repeat(300)]);
        assert_eq!(selected.document_uses, expected_uses);
        assert_eq!(
            selected.omissions,
            [Omission {
                kind: OmissionKind::KnowledgeSkipped,
                items: Some(2),
                chars: Some(900),
            }]
        );
    }

    #[test]
    fn mixed_budget_preserves_single_source_order_and_does_not_excerpt_blocks() {
        let first = tracked_hit("甲", 800);
        let learned = Hit::authored("新".repeat(300));
        let selected = fit_mixed_hits(vec![first.clone()], vec![learned], 3, 1024);
        assert_eq!(selected.lines, std::slice::from_ref(&first.text));
        assert_eq!(selected.document_uses, first.uses);
        assert_eq!(selected.omissions[0].chars, Some(300));
        assert!(selected
            .omissions
            .iter()
            .all(|omission| omission.kind != OmissionKind::KnowledgeExcerpt));
        for (documents, learned) in [
            (vec![tracked_hit("甲", 800), tracked_hit("乙", 100)], Vec::new()),
            (Vec::new(), vec![Hit::authored("新".repeat(300)), Hit::authored("后".repeat(100))]),
        ] {
            let expected = fit_document_hits(
                documents.iter().chain(&learned).cloned().collect(),
                None,
                3,
                1024,
            );
            let actual = fit_mixed_hits(documents, learned, 3, 1024);
            assert_eq!(actual.lines, expected.lines);
            assert_eq!(actual.document_uses, expected.document_uses);
            assert_eq!(actual.omissions, expected.omissions);
        }
    }

    #[test]
    fn mixed_budget_keeps_both_representatives_before_filling_remaining_slots() {
        let selected = fit_mixed_hits(
            vec![tracked_hit("甲", 100), tracked_hit("乙", 100), tracked_hit("丙", 100)],
            vec![Hit::authored("新".repeat(100)), Hit::authored("后".repeat(100))],
            3,
            1024,
        );
        assert_eq!(selected.lines, ["甲".repeat(100), "新".repeat(100), "乙".repeat(100)]);
        assert_eq!(selected.document_uses.len(), 2);
        assert_eq!(selected.omissions[0].items, Some(2));
        let selected = fit_mixed_hits(
            vec![tracked_hit("甲", 100)],
            vec![Hit::authored("新".repeat(100))],
            1,
            1024,
        );
        assert_eq!(selected.lines, ["甲".repeat(100)]);
    }

    #[test]
    fn glossary_document_selection_preserves_source_scope_and_bilibili_grants() {
        let temporary = crate::notify::test_support::TestStore::new("glossary-document-selection");
        let mut documents = Vec::new();
        for (title, scope, kind) in [
            ("public", super::super::Scope::all(), DocKind::Glossary),
            ("local", super::super::Scope::local_ids(vec![7]), DocKind::Glossary),
            ("other", super::super::Scope::local_ids(vec![8]), DocKind::Glossary),
            ("ordinary", super::super::Scope::all(), DocKind::Document),
        ] {
            documents.push(super::super::create_document(
                &temporary.1,
                super::super::DocDraft {
                    title: title.into(),
                    filename: format!("{title}.md"),
                    body: format!("{title} = 内容"),
                    scope,
                    kind,
                },
            ).unwrap());
        }
        let mut config = LlmConfig::default();
        config.tools.meme_glossary_enabled = true;
        let selected = SourcePlan::of(&config)
            .glossary_documents(&temporary.1, Some(7))
            .unwrap();
        assert_eq!(selected.len(), 2);
        assert!(selected.contains(&documents[0].id));
        assert!(selected.contains(&documents[1].id));
        config.knowledge_sources = Some(BTreeMap::from([(
            documents[1].id.clone(),
            KnowledgeSource { reply: KnowledgeReply::Off, caption: false },
        )]));
        assert_eq!(SourcePlan::of(&config).glossary_documents(&temporary.1, Some(7)).unwrap(), [documents[0].id.clone()]);
        let bili = SourcePlan::for_bilibili(&config, BTreeMap::new());
        assert!(bili.glossary_documents(&temporary.1, Some(7)).unwrap().is_empty());
        let bili = SourcePlan::for_bilibili(&config, BTreeMap::from([
            (documents[0].id.clone(), KnowledgeSource::default()),
            (documents[1].id.clone(), KnowledgeSource::default()),
        ]));
        assert_eq!(bili.glossary_documents(&temporary.1, Some(7)).unwrap(), [documents[0].id.clone()]);
        config.knowledge = false;
        assert!(SourcePlan::of(&config).glossary_documents(&temporary.1, Some(7)).unwrap().is_empty());
    }

    #[test]
    fn reply_omissions_count_only_candidates_lost_to_fitting() {
        let selected =
            bounded_measured(vec!["长".repeat(100), "短卡".into(), "尾卡".into()], 1, 20);
        assert_eq!(selected.lines, ["短卡"]);
        assert_eq!(
            selected.omissions,
            vec![Omission {
                kind: OmissionKind::KnowledgeSkipped,
                items: Some(2),
                chars: Some(102),
            }]
        );
        let selected = bounded_measured(vec!["短卡".into(), "尾卡".into()], 2, 20);
        assert_eq!(selected.lines, ["短卡", "尾卡"]);
        assert!(selected.omissions.is_empty());
    }

    #[test]
    fn static_reply_omissions_keep_stop_behavior_and_exclude_disabled_sources() {
        let temp = crate::notify::test_support::TestStore::new("usage-knowledge-omissions");
        let mut plan = SourcePlan {
            enabled: true,
            ..Default::default()
        };
        let selected =
            plan.reply_measured(&temp.1, "", None, vec!["长".repeat(300), "短卡".into()]);
        assert!(selected.lines.is_empty());
        assert_eq!(
            selected.omissions,
            vec![Omission {
                kind: OmissionKind::KnowledgeSkipped,
                items: Some(2),
                chars: Some(302),
            }]
        );
        plan.enabled = false;
        let selected =
            plan.reply_measured(&temp.1, "", None, vec!["长".repeat(300), "短卡".into()]);
        assert!(selected.lines.is_empty());
        assert!(selected.omissions.is_empty());
    }
    #[test]
    fn legacy_preferences_and_explicit_document_overrides_share_one_rule() {
        let mut cfg = LlmConfig {
            knowledge_prefer_packs: vec!["vspo".into()],
            caption_prefer_docs: vec!["chosen".into()],
            ..Default::default()
        };
        let legacy = SourcePlan::of(&cfg);
        assert_eq!(
            legacy.usage("other", "", DocKind::Document).reply,
            KnowledgeReply::Off
        );
        assert_eq!(
            legacy.usage("pack-doc", "vspo", DocKind::Document).reply,
            KnowledgeReply::Always
        );
        assert!(legacy.usage("chosen", "", DocKind::Document).caption);
        assert!(!legacy.usage("pack-doc", "vspo", DocKind::Document).caption);
        cfg.knowledge_sources = Some(BTreeMap::from([
            (
                "pack:vspo".into(),
                KnowledgeSource {
                    reply: KnowledgeReply::Always,
                    caption: true,
                },
            ),
            (
                "pack-doc".into(),
                KnowledgeSource {
                    reply: KnowledgeReply::Off,
                    caption: false,
                },
            ),
        ]));
        let updated = SourcePlan::of(&cfg);
        assert_eq!(
            updated.usage("pack-doc", "vspo", DocKind::Document).reply,
            KnowledgeReply::Off
        );
        assert_eq!(
            updated.usage("new", "", DocKind::Document).reply,
            KnowledgeReply::Search
        );
        assert!(!updated.glossary_allowed("pack-doc", "vspo"));
    }
}
