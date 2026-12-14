//! Reviewed facts, terms and expression examples with direct source evidence.
//! This repository owns no persona, member profile, character, plugin or rule.
mod commands;
mod references;
pub(crate) mod source_record;
mod storage;
#[cfg(test)]
mod tests;

use super::knowledge;
use crate::notify::assistant_error::Error;
use crate::notify::assistant_operations as operations;
use crate::notify::scope::{Audience, Domain, Origin};
use crate::storage::Store;
use serde::{Deserialize, Serialize};

pub(crate) use commands::{
    command, correct, create, item_for_receipt, proposal_current_for_publication, propose_in,
    validate_proposal, Command, Correction, Create, Proposal, ProposalWrite,
};
#[cfg(test)]
pub(crate) use references::references_current;
pub(crate) use references::{candidate_rows, comparison_rows, ComparisonUse, ItemUse};
pub(crate) use references::{comparison_references_current_in, references_current_in};
pub(crate) use storage::{
    initialize, inventory_in, item_in, restore_in, restore_sources_in, retain_staged_in,
    review_queue_in, source_cost, validate_inventory_in, ReviewQueue,
};

#[cfg(test)]
pub(crate) fn write_historical_fixture_in(
    tx: &rusqlite::Transaction<'_>,
    item: &Item,
) -> Result<(), Error> {
    storage::write_historical_fixture_in(tx, item)
}

pub(crate) const MAX_ITEMS: usize = 4096;
pub(crate) const MAX_PENDING: usize = 128;
pub(crate) const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_ITEM_BYTES: usize = 8192;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    Fact,
    Term,
    Expression,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "content",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Content {
    Fact {
        subject: String,
        statement: String,
        qualifiers: Vec<String>,
        retrieval_phrases: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_record: Option<source_record::SourceReference>,
    },
    Term {
        term: String,
        aliases: Vec<String>,
        meaning: String,
        context: String,
    },
    Expression {
        cue: String,
        reply: String,
        scene: String,
    },
}

impl Content {
    pub(crate) fn kind(&self) -> Kind {
        match self {
            Self::Fact { .. } => Kind::Fact,
            Self::Term { .. } => Kind::Term,
            Self::Expression { .. } => Kind::Expression,
        }
    }
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Fact {
                subject,
                statement,
                qualifiers,
                ..
            } => {
                let mut text = format!("{subject}：{statement}");
                if !qualifiers.is_empty() {
                    text.push_str(&format!("（{}）", qualifiers.join("；")));
                }
                text
            }
            Self::Term {
                term,
                meaning,
                context,
                ..
            } => {
                if context.is_empty() {
                    format!("{term}：{meaning}")
                } else {
                    format!("{term}：{meaning}（{context}）")
                }
            }
            Self::Expression { cue, reply, scene } => {
                format!("情境：{scene}\n对方：{cue}\n回复示例：{reply}")
            }
        }
    }
    fn validate(&self) -> Result<(), Error> {
        let text = |value: &str, maximum: usize, empty: bool| {
            (empty || !value.trim().is_empty())
                && value.chars().count() <= maximum
                && !value
                    .chars()
                    .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
        };
        let list = |values: &[String], count, maximum| {
            values.len() <= count
                && values.iter().all(|value| text(value, maximum, false))
                && values
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    == values.len()
        };
        let valid = match self {
            Self::Fact {
                subject,
                statement,
                qualifiers,
                retrieval_phrases,
                source_record,
            } => {
                text(subject, 120, false)
                    && text(statement, 1600, false)
                    && list(qualifiers, 8, 240)
                    && list(retrieval_phrases, 8, 120)
                    && source_record.as_ref().is_none_or(|reference| {
                        reference.version == 1
                            && reference.window_id.starts_with("sw_")
                            && reference.window_id.len() == 67
                            && reference.window_id[3..]
                                .bytes()
                                .all(|byte| byte.is_ascii_hexdigit())
                            && !reference.cited_message_ids.is_empty()
                            && reference.cited_message_ids.len() <= 4
                            && reference
                                .cited_message_ids
                                .iter()
                                .all(|id| valid_message_id(id))
                    })
            }
            Self::Term {
                term,
                aliases,
                meaning,
                context,
            } => {
                text(term, 64, false)
                    && list(aliases, 16, 64)
                    && text(meaning, 1600, false)
                    && text(context, 400, true)
            }
            Self::Expression { cue, reply, scene } => {
                text(cue, 320, false) && text(reply, 320, false) && text(scene, 240, false)
            }
        };
        if valid {
            Ok(())
        } else {
            Err(Error::Invalid("learned_content"))
        }
    }
    pub(crate) fn from_payload(kind: Kind, content: serde_json::Value) -> Result<Self, Error> {
        if content
            .as_object()
            .is_some_and(|fields| fields.contains_key("source_record"))
        {
            return Err(Error::Invalid("learned_source_host_only"));
        }
        serde_json::from_value(serde_json::json!({"kind":kind,"content":content}))
            .map_err(|_| Error::Invalid("learned_content"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Pending,
    Enabled,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Source {
    Message {
        domain: Domain,
        origin: Origin,
        generation: u64,
        link_generation: u64,
        message_id: String,
        reply_to: Option<String>,
    },
    Web {
        url: String,
        provider: String,
    },
    Operator {
        principal: String,
        operation_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Evidence {
    pub source: Source,
    pub audience: Audience,
    pub observed_at: u64,
    pub excerpt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<crate::notify::relay_context::RelayContext>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub id: String,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PriorRevision {
    pub revision: u64,
    pub content: Content,
    pub evidence: Vec<Evidence>,
    pub updated_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Item {
    pub id: String,
    pub revision: u64,
    #[serde(flatten)]
    pub content: Content,
    pub audience: Audience,
    pub state: State,
    pub seen_at: Option<u64>,
    pub created_at: u64,
    pub updated_at: u64,
    pub expires_at: Option<u64>,
    pub evidence: Vec<Evidence>,
    pub replaces: Option<Target>,
    pub prior: Vec<PriorRevision>,
}

impl Item {
    pub(crate) fn is_chat_fact(&self) -> bool {
        self.content.kind() == Kind::Fact
            && self
                .evidence
                .iter()
                .any(|evidence| matches!(evidence.source, Source::Message { .. }))
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"_-".contains(&ch))
}
fn valid_message_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
}
fn advance(value: u64) -> Result<u64, Error> {
    value
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or(Error::Capacity("learned_revision"))
}
fn encode(value: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(value).map_err(|_| Error::Invalid("learned_encoding"))
}

fn validate(item: &Item) -> Result<(), Error> {
    item.content.validate()?;
    if !item.id.starts_with("li_")
        || !valid_id(&item.id)
        || item.revision == 0
        || item.revision > i64::MAX as u64
        || !matches!(item.audience, Audience::Global | Audience::Community { .. })
        || !item.audience.valid()
        || item.created_at == 0
        || item.updated_at < item.created_at
        || item.updated_at > i64::MAX as u64
        || item.evidence.is_empty()
        || item.evidence.len() > 4
        || item.prior.len() > 4
        || encode(item)?.len() > MAX_ITEM_BYTES
        || item
            .expires_at
            .is_some_and(|at| at <= item.created_at || at > i64::MAX as u64)
        || item.replaces.as_ref().is_some_and(|target| {
            !valid_id(&target.id)
                || target.id == item.id
                || target.revision == 0
                || target.revision > i64::MAX as u64
        })
    {
        return Err(Error::Invalid("learned_item"));
    }
    for evidence in item
        .evidence
        .iter()
        .chain(item.prior.iter().flat_map(|prior| &prior.evidence))
    {
        if evidence.context.as_ref().is_some_and(|context| {
            !matches!(
                &evidence.source,
                Source::Message {
                    origin: Origin::BiliRoom { room_id, .. },
                    ..
                } if context.valid_for(*room_id, evidence.observed_at)
            )
        }) {
            return Err(Error::Invalid("learned_evidence_context"));
        }
    }
    for evidence in &item.evidence {
        if !evidence.audience.valid()
            || !evidence.audience.permits(&item.audience)
            || evidence.observed_at == 0
            || evidence.observed_at > i64::MAX as u64
            || evidence.excerpt.trim().is_empty()
            || evidence.excerpt.chars().count() > 320
        {
            return Err(Error::Invalid("learned_evidence"));
        }
        match &evidence.source {
            Source::Message {
                domain,
                origin,
                generation,
                link_generation,
                message_id,
                reply_to,
            } => {
                if !domain.valid()
                    || !origin.valid()
                    || *generation > i64::MAX as u64
                    || *link_generation > i64::MAX as u64
                    || matches!(origin, Origin::Direct { .. })
                    || !valid_message_id(message_id)
                    || reply_to
                        .as_ref()
                        .is_some_and(|id| !valid_message_id(id) || id == message_id)
                    || evidence.audience
                        != (Audience::Community {
                            domain: domain.clone(),
                        })
                {
                    return Err(Error::Invalid("learned_message_source"));
                }
            }
            Source::Web { url, provider } => {
                if evidence.audience != Audience::Global
                    || url.len() > 2048
                    || provider.trim().is_empty()
                    || provider.len() > 64
                    || !reqwest::Url::parse(url).is_ok_and(|url| {
                        url.scheme() == "https"
                            && url.host_str().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
                {
                    return Err(Error::Invalid("learned_web_source"));
                }
            }
            Source::Operator {
                principal,
                operation_id,
            } => {
                if !valid_id(principal) || !valid_id(operation_id) {
                    return Err(Error::Invalid("learned_operator_source"));
                }
            }
        }
    }
    if let Content::Expression { cue, reply, .. } = &item.content {
        let authored = item
            .evidence
            .iter()
            .all(|evidence| matches!(evidence.source, Source::Operator { .. }));
        let paired = item.evidence.iter().any(|first| {
            item.evidence
                .iter()
                .any(|second| match (&first.source, &second.source) {
                    (
                        Source::Message {
                            domain: left_domain,
                            origin: left,
                            generation: left_generation,
                            link_generation: left_link,
                            message_id,
                            ..
                        },
                        Source::Message {
                            domain: right_domain,
                            origin: right,
                            generation: right_generation,
                            link_generation: right_link,
                            reply_to: Some(parent),
                            ..
                        },
                    ) => {
                        left == right
                            && left_domain == right_domain
                            && left_generation == right_generation
                            && left_link == right_link
                            && parent == message_id
                            && first.excerpt == *cue
                            && second.excerpt == *reply
                    }
                    _ => false,
                })
        });
        if !authored && !paired {
            return Err(Error::Invalid("expression_reply_evidence"));
        }
    }
    Ok(())
}

pub(crate) fn sources_current(store: &Store, item: &Item) -> bool {
    sources_current_with(store, item, false)
}

pub(crate) fn sources_current_for_publication(store: &Store, item: &Item) -> bool {
    sources_current_with(store, item, true)
}

fn sources_current_with(store: &Store, item: &Item, publication: bool) -> bool {
    if source_record::reference(&item.content).is_some() {
        let Ok(conn) = knowledge::read(store) else {
            return false;
        };
        let Ok(tx) = conn.unchecked_transaction() else {
            return false;
        };
        return sources_current_in(store, &tx, item, publication);
    }
    evidence_current(store, &item.audience, &item.evidence, publication)
}

pub(crate) fn sources_current_in(
    store: &Store,
    conn: &rusqlite::Connection,
    item: &Item,
    publication: bool,
) -> bool {
    if source_record::reference(&item.content).is_some()
        && !source_record::window_in(conn, item).is_ok_and(|window| {
            window.is_some_and(|window| window.current_in(store, conn, publication))
        })
    {
        return false;
    }
    evidence_current(store, &item.audience, &item.evidence, publication)
}

fn evidence_current(
    store: &Store,
    audience: &Audience,
    evidence: &[Evidence],
    publication: bool,
) -> bool {
    crate::notify::scope::audience_current(store, audience)
        && evidence.iter().all(|evidence| {
            crate::notify::scope::audience_current(store, &evidence.audience)
                && match &evidence.source {
                    Source::Message {
                        domain,
                        origin,
                        generation,
                        link_generation,
                        ..
                    } => {
                        let bound = if publication {
                            crate::notify::scope::source_binding_current_for_publication(
                                store,
                                origin,
                                domain,
                                *link_generation,
                            )
                        } else {
                            crate::notify::scope::source_binding_current(
                                store,
                                origin,
                                domain,
                                *link_generation,
                            )
                        };
                        bound
                            && super::memory::community::generation(store, domain)
                                .is_ok_and(|held| held == *generation)
                    }
                    _ => true,
                }
        })
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Query {
    pub kind: Option<Kind>,
    pub state: Option<State>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub historical: Option<bool>,
    pub q: String,
    pub audience: Option<Audience>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Serialize)]
pub(crate) struct Page {
    pub available: bool,
    pub operation_epoch: u64,
    pub items: Vec<Item>,
    pub next_cursor: Option<String>,
    pub total: usize,
    pub scopes: Vec<ScopeChoice>,
}
#[derive(Serialize)]
pub(crate) struct ScopeChoice {
    pub label: String,
    pub audience: Audience,
}

pub(crate) fn scopes(store: &Store) -> Result<Vec<ScopeChoice>, Error> {
    let mut result = vec![ScopeChoice {
        label: "全部助手会话".into(),
        audience: Audience::Global,
    }];
    let config = crate::notify::store::load_config(store)
        .map_err(|_| Error::Revoked)?
        .0;
    let roster = crate::notify::groups::load(store).map_err(|_| Error::Revoked)?;
    for group in roster
        .groups
        .iter()
        .filter(|group| group.present && group.enabled && group.assistant)
    {
        if let Some(binding) = super::memory_binding::group_binding(&config, group) {
            result.push(ScopeChoice {
                label: format!("群 {}", group.local_id),
                audience: Audience::Community {
                    domain: Domain::QqGroup {
                        local_id: group.local_id,
                        binding,
                    },
                },
            });
        }
    }
    if let Some(room) = store
        .read("config.json")
        .map_err(|_| Error::Revoked)?
        .and_then(|doc| {
            doc.value
                .pointer("/bililive/room")
                .and_then(serde_json::Value::as_u64)
        })
        .filter(|room| *room > 0)
    {
        result.push(ScopeChoice {
            label: format!("B站直播间 {room}"),
            audience: Audience::Community {
                domain: Domain::BiliRoom { room_id: room },
            },
        });
    }
    Ok(result)
}

pub(crate) fn catalogue(store: &Store, query: &Query) -> Result<Page, Error> {
    if query.q.chars().count() > 128
        || query.historical.is_some()
            && (query.kind != Some(Kind::Fact) || query.state != Some(State::Pending))
        || query.cursor.as_ref().is_some_and(|id| !valid_id(id))
        || query.limit.is_some_and(|limit| limit == 0 || limit > 50)
    {
        return Err(Error::Invalid("learned_query"));
    }
    let choices = scopes(store)?;
    if query
        .audience
        .as_ref()
        .is_some_and(|audience| !choices.iter().any(|choice| &choice.audience == audience))
    {
        return Err(Error::Revoked);
    }
    let connection = knowledge::read(store)?;
    let conn = connection.unchecked_transaction()?;
    let limit = query.limit.unwrap_or(25);
    let (mut items, total) = storage::query_in(&conn, query, limit + 1)?;
    let more = items.len() > limit;
    items.truncate(limit);
    Ok(Page {
        available: true,
        operation_epoch: operations::epoch_in(&conn)?,
        next_cursor: more.then(|| items.last().unwrap().id.clone()),
        items,
        total,
        scopes: choices,
    })
}

#[cfg(test)]
pub(crate) use commands::Decision;
