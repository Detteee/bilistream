//! One per-turn policy snapshot shared by reply, glossary, tools and captions.
use std::collections::{BTreeMap, HashSet};

use serde::Serialize;
use serde_json::json;

use super::lineage::UseTracker;
use super::{DocKind, DocMeta, Error, Selection, Store};
use crate::notify::config::{KnowledgeReply, KnowledgeSource, LlmConfig};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ComparisonItem {
    pub id: String,
    pub revision: u64,
    pub state: super::super::learned::State,
    pub kind: super::super::learned::Kind,
}

#[derive(Debug)]
pub(crate) struct ComparisonUnit {
    pub text: String,
    pub items: Vec<ComparisonItem>,
    selection: Selection,
    pending_uses: Vec<(
        crate::notify::scope::Audience,
        super::super::learned::ComparisonUse,
    )>,
}

#[derive(Debug, Clone)]
pub(crate) struct SourcePlan {
    pub enabled: bool,
    pub sources: Option<BTreeMap<String, KnowledgeSource>>,
    glossary_enabled: bool,
    community: Option<crate::notify::scope::Domain>,
    tracker: UseTracker,
    /// Explicit public-document grants; QQ uses each document's group scope.
    bili_grants: Option<HashSet<String>>,
}

impl Default for SourcePlan {
    fn default() -> Self {
        Self::of(&LlmConfig::default())
    }
}

impl SourcePlan {
    pub(super) fn community(&self) -> Option<&crate::notify::scope::Domain> {
        self.community.as_ref()
    }

    pub(crate) fn reference_preview(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
        caption: bool,
    ) -> Result<super::retrieval::ReferencePreview, Error> {
        super::retrieval::preview(store, self, query, local_id, caption)
    }
    pub(crate) fn with_community(&self, domain: Option<&crate::notify::scope::Domain>) -> Self {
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
        crate::notify::assistant_operations::hash_json(&(
            self.enabled,
            sources,
            self.glossary_enabled,
            grants,
        ))
    }

    #[cfg(test)]
    pub(crate) fn comparison(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
    ) -> Result<super::Comparison, Error> {
        super::comparison::select(store, self, query, local_id)
    }

    pub fn of(cfg: &LlmConfig) -> Self {
        Self {
            enabled: cfg.knowledge,
            sources: cfg.sources(),
            glossary_enabled: cfg.tools.meme_glossary_enabled,
            community: None,
            tracker: UseTracker::default(),
            bili_grants: None,
        }
    }

    /// Bili shares the corpus, never the implicit QQ all-groups audience.
    pub(crate) fn for_bilibili(cfg: &LlmConfig, grants: BTreeMap<String, KnowledgeSource>) -> Self {
        let mut plan = Self::of(cfg);
        plan.bili_grants = Some(grants.keys().cloned().collect());
        plan.sources = Some(grants);
        plan
    }

    pub(crate) fn visible_to(&self, id: &str, scope: &super::Scope, local_id: Option<u32>) -> bool {
        match &self.bili_grants {
            Some(grants) => grants.contains(id) && scope.visible_to(None),
            None => scope.visible_to(local_id),
        }
    }

    pub fn usage(&self, id: &str, pack: &str, kind: DocKind) -> KnowledgeSource {
        if self
            .bili_grants
            .as_ref()
            .is_some_and(|grants| !grants.contains(id))
        {
            return KnowledgeSource {
                reply: KnowledgeReply::Off,
                caption: false,
            };
        }
        if let Some(sources) = &self.sources {
            return sources
                .get(id)
                .or_else(|| sources.get(&format!("pack:{pack}")))
                .copied()
                .unwrap_or_default();
        }
        KnowledgeSource {
            reply: if kind == DocKind::Glossary && !self.glossary_enabled {
                KnowledgeReply::Off
            } else {
                KnowledgeReply::OnDemand
            },
            caption: false,
        }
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
        let counts = super::reference_usage::snapshot(store).ok();
        match super::list(store) {
            Ok(docs) => json!(docs
                .iter()
                .map(|doc| {
                    let mut meta = super::meta_json(doc);
                    meta["reference_counts"] = json!(counts.as_ref().map(|counts| counts
                        .get(&("document".into(), doc.id.clone(), doc.revision,))
                        .cloned()
                        .unwrap_or_default()));
                    let visible =
                        self.bili_grants.is_none() || self.visible_to(&doc.id, &doc.scope, None);
                    meta["usage"] = json!(if visible {
                        self.usage(&doc.id, &doc.source_pack, doc.kind)
                    } else {
                        KnowledgeSource {
                            reply: KnowledgeReply::Off,
                            caption: false,
                        }
                    });
                    if self.bili_grants.is_some() {
                        meta["eligible"] = json!(visible);
                    }
                    meta
                })
                .collect::<Vec<_>>()),
            Err(_) => json!([]),
        }
    }

    pub(super) fn eligible(
        &self,
        store: &Store,
        local_id: Option<u32>,
        caption: bool,
        glossary: bool,
    ) -> Result<Vec<DocMeta>, Error> {
        Ok(super::list(store)?
            .into_iter()
            .filter(|doc| {
                if !matches!(doc.kind, DocKind::Document | DocKind::Glossary)
                    || !self.visible_to(&doc.id, &doc.scope, local_id)
                    || (!glossary && doc.kind == DocKind::Glossary)
                {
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

    #[cfg(test)]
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
        use super::retrieval::{self, Candidate, Purpose};
        if !self.enabled {
            return Selection::default();
        }
        let mut candidates =
            match retrieval::documents(store, self, query, local_id, Purpose::Reply) {
                Ok(candidates) => candidates,
                Err(_) => return unavailable(),
            };
        let mut omissions = Vec::new();
        let missing_priority = self
            .eligible(store, local_id, false, true)
            .unwrap_or_default()
            .into_iter()
            .filter(|doc| {
                self.usage(&doc.id, &doc.source_pack, doc.kind).reply
                    == KnowledgeReply::PriorityExcerpt
                    && !candidates.iter().any(|unit| {
                        unit.fragment
                            .as_ref()
                            .is_some_and(|fragment| fragment.doc_id == doc.id)
                    })
            })
            .count();
        if missing_priority > 0 {
            omissions.push(crate::ai_usage::Omission {
                kind: crate::ai_usage::OmissionKind::KnowledgeSkipped,
                items: Some(missing_priority as u32),
                chars: None,
            });
        }
        match retrieval::learned(store, query, self.community.as_ref()) {
            Ok(learned) => candidates.extend(learned),
            Err(_) => omissions.extend(unavailable().omissions),
        }
        let mut static_skipped = 0u32;
        let mut static_chars = 0u64;
        for (index, text) in static_hits.into_iter().enumerate() {
            let cost = text.chars().count();
            if index >= super::STATIC_LIMIT || cost > super::STATIC_CHARS {
                static_skipped += 1;
                static_chars += cost as u64;
            } else {
                candidates.push(Candidate {
                    window_id: None,
                    text,
                    attribution: "配置的频道资料".into(),
                    key: format!("static:{index}"),
                    score: (0, 1),
                    priority: false,
                    uses: Vec::new(),
                    learned_uses: Vec::new(),
                    comparison_items: Vec::new(),
                    pending_uses: Vec::new(),
                    fragment: None,
                });
            }
        }
        if static_skipped > 0 {
            omissions.push(crate::ai_usage::Omission {
                kind: crate::ai_usage::OmissionKind::KnowledgeSkipped,
                items: Some(static_skipped),
                chars: Some(static_chars),
            });
        }
        let mut selected =
            retrieval::pack_query(candidates, Purpose::Reply, query).into_selection();
        selected.omissions.extend(omissions);
        self.adopt_selection(&selected);
        selected
    }

    #[cfg(test)]
    pub(super) fn comparison_baseline(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
    ) -> Vec<String> {
        self.reply(store, query, local_id, Vec::new())
    }

    #[cfg(test)]
    pub fn caption(&self, store: &Store, query: &str) -> Vec<String> {
        self.caption_measured(store, query).lines
    }

    pub(crate) fn caption_measured(&self, store: &Store, query: &str) -> Selection {
        let selected =
            super::retrieval::select(store, self, query, None, super::retrieval::Purpose::Caption)
                .map(|selected| selected.into_selection())
                .unwrap_or_else(|_| unavailable());
        self.adopt_selection(&selected);
        selected
    }

    pub fn tool_search(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
    ) -> Result<Vec<String>, Error> {
        use super::retrieval::{self, Purpose};
        let mut candidates = retrieval::documents(store, self, query, local_id, Purpose::Tool)?;
        if self.enabled {
            candidates.extend(retrieval::learned(store, query, self.community.as_ref())?);
        }
        let selected = retrieval::pack_query(candidates, Purpose::Tool, query).into_selection();
        self.adopt_selection(&selected);
        Ok(selected.lines)
    }

    pub(crate) fn expression_measured(&self, store: &Store, query: &str) -> Selection {
        use super::retrieval;
        let candidates = match retrieval::learned_kinds(
            store,
            query,
            self.community.as_ref(),
            &[super::super::learned::Kind::Expression],
        ) {
            Ok(candidates) => candidates,
            Err(_) => return unavailable(),
        };
        let selected = retrieval::pack_budget(candidates, 1, 400, false).into_selection();
        self.adopt_selection(&selected);
        selected
    }

    pub(crate) fn term_lookup(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
    ) -> Result<Vec<String>, Error> {
        use super::retrieval::{self, Purpose};
        let mut candidates = retrieval::documents(store, self, query, local_id, Purpose::Term)?;
        if self.enabled {
            candidates.extend(retrieval::learned_kinds(
                store,
                query,
                self.community.as_ref(),
                &[super::super::learned::Kind::Term],
            )?);
        }
        let selected = retrieval::pack_query(candidates, Purpose::Term, query).into_selection();
        self.adopt_selection(&selected);
        Ok(selected.lines)
    }

    /// Unadopted complete units let the learner fit optional comparison after
    /// its full source window. Only units actually serialized are adopted.
    pub(crate) fn comparison_units(
        &self,
        store: &Store,
        query: &str,
        local_id: Option<u32>,
    ) -> Result<Vec<ComparisonUnit>, Error> {
        use super::retrieval::{self, Purpose};
        if !self.enabled {
            return Ok(Vec::new());
        }
        let mut candidates =
            retrieval::documents(store, self, query, local_id, Purpose::Comparison)?;
        candidates.extend(retrieval::learned_comparison(
            store,
            query,
            self.community.as_ref(),
        )?);
        Ok(
            retrieval::pack_query(candidates, Purpose::Comparison, query)
                .units
                .into_iter()
                .map(|unit| ComparisonUnit {
                    selection: Selection {
                        reference_units: if !unit.learned_uses.is_empty()
                            || unit.pending_uses.is_empty()
                        {
                            vec![unit.reference_unit()]
                        } else {
                            Vec::new()
                        },
                        lines: vec![unit.text.clone()],
                        omissions: Vec::new(),
                        document_uses: unit.uses,
                        learned_uses: unit.learned_uses,
                    },
                    text: unit.text,
                    items: unit.comparison_items,
                    pending_uses: unit.pending_uses,
                })
                .collect(),
        )
    }

    pub(crate) fn adopt_comparison(&self, unit: &ComparisonUnit) {
        self.adopt_selection(&unit.selection);
        for (audience, reference) in &unit.pending_uses {
            self.tracker.adopt_comparison(audience, reference);
        }
    }
    pub(crate) fn adopt_selection(&self, selected: &Selection) {
        self.tracker.adopt(&selected.document_uses);
        self.tracker.adopt_learned(&selected.learned_uses);
        self.tracker
            .adopt_reference_units(&selected.reference_units);
    }
}

fn unavailable() -> Selection {
    Selection {
        omissions: vec![crate::ai_usage::Omission {
            kind: crate::ai_usage::OmissionKind::SourceUnavailable,
            items: Some(1),
            chars: None,
        }],
        ..Default::default()
    }
}
