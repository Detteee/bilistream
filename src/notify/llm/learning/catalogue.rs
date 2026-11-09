use base64::Engine;
use rusqlite::types::Value as SqlValue;
use std::collections::BTreeMap;

use super::*;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct CatalogueQuery {
    pub audience: Option<Audience>,
    pub domain: Option<Domain>,
    #[serde(default)]
    pub kinds: Vec<Kind>,
    #[serde(default)]
    pub statuses: Vec<Status>,
    #[serde(default)]
    pub q: String,
    pub usable: Option<bool>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Qualification {
    pub usable: bool,
    pub reason: &'static str,
    pub consumers: Vec<&'static str>,
    pub age_decay: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CatalogueItem {
    #[serde(flatten)]
    pub entry: Entry,
    pub qualification: Qualification,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CataloguePage {
    pub items: Vec<CatalogueItem>,
    pub total: u64,
    pub next_cursor: Option<String>,
    pub evaluated_at: u64,
    pub catalogue_stamp: String,
    pub operation_epoch: u64,
    pub limit: usize,
    pub scopes: Vec<CatalogueScope>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CatalogueScope {
    pub domain: Domain,
    pub label: String,
    pub active: bool,
}

fn scopes(store: &Store, conn: &Connection) -> Result<Vec<CatalogueScope>, Error> {
    let mut domains = BTreeMap::new();
    let mut statement =
        conn.prepare("SELECT DISTINCT audience FROM learning_records WHERE kind='entry' LIMIT ?1")?;
    for raw in statement.query_map([MAX_ENTRIES + 1], |row| row.get::<_, String>(0))? {
        let audience: Audience =
            serde_json::from_str(&raw?).map_err(|_| Error::Invalid("catalogue_audience"))?;
        if let Some(domain) = audience.domain() {
            domains.insert(hash_json(domain), domain.clone());
        }
    }
    let roster = crate::notify::groups::load(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let mut active = BTreeSet::new();
    let mut configured = roster
        .groups
        .iter()
        .map(|group| super::super::super::memory::Scope::Group(group.local_id))
        .collect::<Vec<_>>();
    if let Some(room) = store
        .read("config.json")
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?
        .and_then(|document| {
            document
                .value
                .pointer("/bililive/room")
                .and_then(serde_json::Value::as_u64)
        })
    {
        configured.push(super::super::super::memory::Scope::Bilibili(room));
    }
    for scope in configured {
        if let Ok(binding) = super::super::super::memory_binding::snapshot_for_publication(
            store,
            scope,
            (0, 0, 0, 0),
        ) {
            let key = hash_json(&binding.domain);
            active.insert(key.clone());
            domains.insert(key, binding.domain);
        }
    }
    if domains.len() > MAX_FENCES {
        return Err(Error::Capacity("catalogue_scopes"));
    }
    Ok(domains
        .into_iter()
        .map(|(key, domain)| {
            let label = match &domain {
                Domain::QqGroup { local_id, .. } => roster
                    .groups
                    .iter()
                    .find(|group| group.local_id == *local_id)
                    .map_or_else(|| format!("QQ群 {local_id}"), |group| group.label()),
                Domain::BiliRoom { room_id } => format!("直播间 {room_id}"),
            };
            CatalogueScope {
                domain,
                label,
                active: active.contains(&key),
            }
        })
        .collect())
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct EntryDetail {
    pub entry: Entry,
    pub evidence: Vec<Evidence>,
    pub qualification: Qualification,
    pub evaluated_at: u64,
    pub operation_epoch: u64,
    pub change_available: bool,
    pub retired: Option<RetiredEntry>,
    pub merge_candidates: Vec<MergeCandidate>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct MergeCandidate {
    pub entry: Entry,
    pub reasons: Vec<&'static str>,
    pub shared_sources: usize,
    pub shared_occurred_at: Vec<u64>,
}

fn occurred_times(evidence: &[Evidence]) -> BTreeSet<u64> {
    evidence
        .iter()
        .filter(|source| {
            !matches!(
                source.source,
                Source::Projection { .. } | Source::Knowledge { .. }
            )
        })
        .filter_map(|source| source.occurred_at)
        .collect()
}

fn merge_candidates(
    entry: &Entry,
    evidence: &[Evidence],
    eligibility: &mut Eligibility<'_>,
    at: u64,
) -> Result<Vec<MergeCandidate>, Error> {
    if entry.value.kind != Kind::Episode {
        return Ok(Vec::new());
    }
    let support = retirement::support(eligibility.conn, entry)?;
    if !support.complete {
        return Ok(Vec::new());
    }
    let times = occurred_times(evidence);
    let conn = eligibility.conn;
    let mut statement = conn.prepare(
        "SELECT body FROM learning_records WHERE kind='entry' AND topic=?1 AND audience=?2 AND id<>?3
         AND json_extract(body,'$.value.data.value.kind')='episode'
         ORDER BY updated_at DESC,id DESC LIMIT ?4",
    )?;
    let rows = statement.query_map(
        params![
            entry.value.topic,
            json(&entry.value.audience)?,
            format!("learning_{}", entry.id),
            MAX_TOPIC_ENTRIES + 1
        ],
        |row| row.get::<_, String>(0),
    )?;
    let mut candidates = Vec::new();
    for row in rows {
        let Record::Entry(candidate) = decode(&row?)? else {
            return Err(Error::Invalid("entry"));
        };
        if !eligibility.qualification(&candidate, at)?.usable {
            continue;
        }
        let candidate_support = retirement::support(eligibility.conn, &candidate)?;
        if !candidate_support.complete {
            continue;
        }
        let shared_sources = candidate_support
            .leaves
            .iter()
            .filter(|source| support.leaves.binary_search(source).is_ok())
            .count();
        let candidate_evidence = lifecycle::entry_evidence_in(eligibility.conn, &candidate)?;
        let candidate_times = occurred_times(&candidate_evidence);
        let shared_occurred_at = times
            .intersection(&candidate_times)
            .copied()
            .collect::<Vec<_>>();
        let time_known = !times.is_empty() && !candidate_times.is_empty();
        if time_known && shared_occurred_at.is_empty()
            || shared_sources == 0 && shared_occurred_at.is_empty()
        {
            continue;
        }
        let mut reasons = vec!["same_subject"];
        if shared_sources > 0 {
            reasons.push("shared_source");
        }
        if !shared_occurred_at.is_empty() {
            reasons.push("shared_occurrence");
        }
        if !time_known {
            reasons.push("occurrence_unknown");
        }
        candidates.push(MergeCandidate {
            entry: candidate,
            reasons,
            shared_sources,
            shared_occurred_at,
        });
        if candidates.len() == 8 {
            break;
        }
    }
    Ok(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;

    fn sample(predicate: &str, url: &str, occurred_at: Option<u64>) -> (Value, Evidence) {
        let audience = Audience::Community {
            domain: Domain::BiliRoom { room_id: 77 },
        };
        (
            Value {
                kind: Kind::Episode,
                topic: "紫宮るな".into(),
                predicate: predicate.into(),
                text: format!("本次活动：{predicate}"),
                context: "有来源的活动观察，内容是否相同由操作者核对".into(),
                audience,
                status: Status::Observed,
                evidence_ids: vec!["source".into()],
                valid_from: None,
                expires_at: None,
            },
            Evidence {
                id: "source".into(),
                source: Source::Web {
                    url: url.into(),
                    query: predicate.into(),
                    provider: "test_provider".into(),
                    page: true,
                },
                audience: Audience::Global,
                public_topic: true,
                observed_at: now(),
                occurred_at,
                excerpt: "活动来源片段".into(),
            },
        )
    }

    fn save(store: &Store, sample: (Value, Evidence)) -> Entry {
        let (value, evidence) = sample;
        update(
            store,
            &value.identity(),
            0,
            value,
            vec![evidence],
            Author::Operator,
            "merge_candidate_fixture",
        )
        .unwrap()
    }

    #[test]
    fn merge_candidates_preserve_exact_scope_subject_current_revision_and_validity() {
        let fixture = TestStore::new("learning-merge-candidates-scope");
        let store = &fixture.1;
        let occurred = now().saturating_sub(100);
        let base = save(
            store,
            sample("活动记录", "https://example.com/event", Some(occurred)),
        );
        let same = save(
            store,
            sample(
                "活动细节",
                "https://EXAMPLE.com:443/event#detail",
                Some(occurred),
            ),
        );
        let mut opposite = sample(
            "未出席活动",
            "https://example.com/other-report",
            Some(occurred),
        );
        opposite.0.text = "没有参加本次活动，不能把直播标题当成出席证明".into();
        let opposite = save(store, opposite);
        save(
            store,
            sample(
                "另一天活动",
                "https://example.com/event",
                Some(occurred.saturating_sub(86400)),
            ),
        );
        let mut foreign = sample("其他直播间", "https://example.com/event", Some(occurred));
        foreign.0.audience = Audience::Community {
            domain: Domain::BiliRoom { room_id: 88 },
        };
        save(store, foreign);
        let mut other_subject = sample("另一位主体", "https://example.com/event", Some(occurred));
        other_subject.0.topic = "紡木こかげ".into();
        save(store, other_subject);
        let mut knowledge = sample("知识事实", "https://example.com/event", Some(occurred));
        knowledge.0.kind = Kind::Knowledge;
        save(store, knowledge);
        for (predicate, status) in [
            ("尚未核对", Status::Candidate),
            ("已停用", Status::Disabled),
            ("已撤回", Status::Retracted),
        ] {
            let mut inactive = sample(predicate, "https://example.com/event", Some(occurred));
            inactive.0.status = status;
            let inactive = save(store, inactive);
            assert!(entry_detail(store, &inactive.id)
                .unwrap()
                .merge_candidates
                .is_empty());
        }
        let mut expired = sample("已到期", "https://example.com/event", Some(occurred));
        expired.0.expires_at = Some(now().saturating_sub(1));
        save(store, expired);
        let mut future = sample("未来才生效", "https://example.com/event", Some(occurred));
        future.0.valid_from = Some(now() + 86400);
        save(store, future);
        knowledge::replication::edit_with(store, activate_in).unwrap();
        let before = knowledge::replication::receipt(store).unwrap();
        let detail = entry_detail(store, &base.id).unwrap();
        assert_eq!(detail.merge_candidates.len(), 2);
        let matched = detail
            .merge_candidates
            .iter()
            .find(|candidate| candidate.entry.id == same.id)
            .unwrap();
        assert_eq!(matched.entry, same);
        assert_eq!(matched.shared_sources, 1);
        assert_eq!(matched.shared_occurred_at, vec![occurred]);
        assert_eq!(
            matched.reasons,
            ["same_subject", "shared_source", "shared_occurrence"]
        );
        let compared = detail
            .merge_candidates
            .iter()
            .find(|candidate| candidate.entry.id == opposite.id)
            .unwrap();
        assert_eq!(compared.entry, opposite);
        assert_eq!(compared.shared_sources, 0);
        assert_eq!(compared.reasons, ["same_subject", "shared_occurrence"]);
        assert_eq!(entry(store, &base.id).unwrap(), base);
        assert_eq!(knowledge::replication::receipt(store).unwrap(), before);
    }

    #[test]
    fn merge_candidates_are_bounded_and_unknown_times_require_shared_actual_sources() {
        let fixture = TestStore::new("learning-merge-candidates-bounded");
        let store = &fixture.1;
        let base = save(
            store,
            sample("未知发生时间", "https://example.com/event", None),
        );
        let mut expected = Vec::new();
        for index in 0..10 {
            expected.push(save(
                store,
                sample(
                    &format!("事件细节{index}"),
                    "https://example.com/event",
                    None,
                ),
            ));
        }
        save(
            store,
            sample("仅收录时间接近", "https://example.com/another-event", None),
        );
        expected
            .sort_by(|left, right| (right.updated_at, &right.id).cmp(&(left.updated_at, &left.id)));
        expected.truncate(8);
        let detail = entry_detail(store, &base.id).unwrap();
        assert_eq!(detail.merge_candidates.len(), 8);
        assert_eq!(
            detail
                .merge_candidates
                .iter()
                .map(|candidate| &candidate.entry)
                .collect::<Vec<_>>(),
            expected.iter().collect::<Vec<_>>()
        );
        assert!(detail
            .merge_candidates
            .iter()
            .all(|candidate| candidate.shared_sources == 1
                && candidate.shared_occurred_at.is_empty()
                && candidate.reasons == ["same_subject", "shared_source", "occurrence_unknown"]));
    }

    #[test]
    fn merge_candidates_use_original_leaf_times_and_reject_changed_or_denied_sources() {
        let fixture = TestStore::new("learning-merge-candidates-leaves");
        let store = &fixture.1;
        let occurred = now().saturating_sub(100);
        let base = save(
            store,
            sample("目标活动", "https://example.com/event", Some(occurred)),
        );
        let mut ancestor = sample(
            "先前活动",
            "https://example.com/prior-event",
            Some(occurred.saturating_sub(86400)),
        );
        ancestor.0.topic = "原始记录".into();
        let ancestor = save(store, ancestor);
        let mut derived = sample(
            "有包装的活动",
            "https://example.com/ignored",
            Some(occurred),
        );
        derived.1.source = Source::Knowledge {
            entry_id: ancestor.id.clone(),
            revision: ancestor.revision,
        };
        derived.1.audience = ancestor.value.audience.clone();
        derived.1.public_topic = false;
        let derived = save(store, derived);
        let removable = save(
            store,
            sample(
                "可撤回来源",
                "https://example.com/separate-source",
                Some(occurred),
            ),
        );
        assert!(entry_detail(store, &base.id)
            .unwrap()
            .merge_candidates
            .iter()
            .all(|candidate| candidate.entry.id != derived.id));
        assert!(entry_detail(store, &base.id)
            .unwrap()
            .merge_candidates
            .iter()
            .any(|candidate| candidate.entry.id == removable.id));
        reject_source(store, &removable.value.evidence_ids[0]).unwrap();
        assert!(entry_detail(store, &base.id)
            .unwrap()
            .merge_candidates
            .is_empty());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    version: u8,
    query_digest: String,
    catalogue_stamp: String,
    writer_namespace: String,
    as_of: u64,
    valid_until: u64,
    after: (u64, String),
}

fn consumers(entry: &Entry) -> Vec<&'static str> {
    match entry.value.kind {
        Kind::Episode => vec!["event_recall"],
        Kind::MemberNote => vec!["member_context"],
        Kind::Knowledge | Kind::Glossary => match entry.value.audience {
            Audience::Global | Audience::Community { .. } => {
                vec!["reply_knowledge", "knowledge_tool", "learning_comparison"]
            }
            Audience::Conversation { .. }
                if entry.value.status == Status::UserConfirmed
                    && matches!(
                        entry.value.predicate.as_str(),
                        "confirmed_statement" | "confirmed_alias"
                    ) =>
            {
                vec!["reply_correction"]
            }
            _ => vec!["learning_comparison"],
        },
        Kind::Style if entry.value.predicate == "expression_sample" => {
            vec!["approved_expression_sample"]
        }
        Kind::Style => vec!["expression_style"],
        Kind::AdminRule => vec!["administrator_rule"],
        Kind::CharacterAssociation => vec!["character_association"],
        Kind::CharacterProfile => vec!["character_profile"],
    }
}

fn binding_stamp(store: &Store) -> Result<String, Error> {
    let names = [
        crate::notify::store::CONFIG_RECORD,
        crate::notify::groups::GROUPS_RECORD,
        crate::danmaku_bot::policy::RECORD,
        crate::notify::credentials::CREDENTIALS_RECORD,
        crate::notify::store::OPENID_RECORD,
        "config.json",
    ];
    let snapshot = store
        .read_many(&names)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    Ok(hash_json(&names.map(|name| {
        (name, snapshot.get(name).map(|document| document.revision))
    })))
}

fn stamp(conn: &Connection, binding: &str) -> Result<String, Error> {
    let mut statement = conn.prepare("SELECT id,digest FROM learning_records WHERE kind IN ('entry','evidence','retired','fence','denial','deletion','clear_head') ORDER BY id")?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(hash_json(&(rows, binding)))
}

pub(super) struct Eligibility<'request> {
    conn: &'request Connection,
    pending: Vec<Deletion>,
    heads: ReadHeads<'request>,
    sources: BTreeMap<String, bool>,
}

impl<'request> Eligibility<'request> {
    pub(super) fn new(store: &'request Store, conn: &'request Connection) -> Result<Self, Error> {
        Ok(Self {
            conn,
            pending: super::super::super::memory::cleanup::pending(store)
                .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?,
            heads: ReadHeads::new(store, conn),
            sources: BTreeMap::new(),
        })
    }

    pub(super) fn qualification(&mut self, entry: &Entry, at: u64) -> Result<Qualification, Error> {
        let available = if !entry.value.status.usable() || entry.value.valid_from.is_some_and(|start| start > at) || entry.value.expires_at.is_some_and(|end| end <= at)
            || !lifecycle::retired_allows(self.conn, entry)?
            || entry.value.audience.domain().is_some_and(|domain| !self.heads.current(domain))
            || self.pending.iter().any(|deletion| match &deletion.selection {
                DeleteSelection::Domain => entry.value.audience.domain() == Some(&deletion.domain),
                DeleteSelection::Entries { targets, .. } => targets.contains(&entry.id),
                DeleteSelection::Origin { origin } => matches!(&entry.value.audience, Audience::Member { domain, origin: held, .. } if domain == &deletion.domain && held == origin),
            }) { false } else {
            let mut available = true;
            for id in &entry.value.evidence_ids {
                let current = if let Some(current) = self.sources.get(id) { *current } else {
                    let current = match load(self.conn, id)? {
                        Some(Record::Evidence(source)) => check_source(self.conn, &source, at).is_ok()
                            && !source_pending(self.conn, &source, &self.pending, &mut BTreeSet::new(), &mut self.heads),
                        _ => false,
                    };
                    self.sources.insert(id.clone(), current);
                    current
                };
                available &= current;
            }
            available
        };
        let reason = if entry.value.status == Status::Candidate {
            "candidate"
        } else if entry.value.status == Status::Disabled {
            "disabled"
        } else if entry.value.status == Status::Retracted {
            "retracted"
        } else if entry.value.valid_from.is_some_and(|start| start > at) {
            "not_yet_valid"
        } else if entry.value.expires_at.is_some_and(|end| end <= at) {
            "expired"
        } else if available {
            "eligible"
        } else {
            "source_unavailable"
        };
        Ok(Qualification {
            usable: available,
            reason,
            consumers: consumers(entry),
            age_decay: entry.value.kind == Kind::Episode,
        })
    }

    pub(super) fn unchanged(&self, store: &Store) -> bool {
        self.heads.unchanged()
            && super::super::super::memory::cleanup::pending(store)
                .is_ok_and(|pending| pending == self.pending)
    }
}

fn query_digest(query: &CatalogueQuery) -> String {
    hash_json(&(
        &query.audience,
        &query.domain,
        &query.kinds,
        &query.statuses,
        &query.q,
        query.usable,
        query.limit,
    ))
}

fn validate(query: &CatalogueQuery) -> Result<usize, Error> {
    let limit = query.limit.unwrap_or(25);
    if limit == 0
        || limit > 50
        || query.q.chars().count() > 128
        || query.q.split_whitespace().count() > 8
        || query.kinds.len() > 7
        || query.statuses.len() > 6
        || query
            .cursor
            .as_ref()
            .is_some_and(|value| value.len() > 2048)
        || query.domain.as_ref().is_some_and(|domain| {
            !valid_domain(domain)
                || query
                    .audience
                    .as_ref()
                    .is_some_and(|audience| audience.domain() != Some(domain))
        })
    {
        return Err(Error::Invalid("catalogue_query"));
    }
    Ok(limit)
}

fn filter(query: &CatalogueQuery) -> Result<(String, Vec<SqlValue>), Error> {
    let mut sql = "kind='entry'".to_string();
    let mut values = Vec::new();
    if let Some(audience) = &query.audience {
        sql.push_str(" AND audience=?");
        values.push(SqlValue::Text(json(audience)?));
    }
    if let Some(domain) = &query.domain {
        sql.push_str(" AND json_extract(audience,'$.domain')=json(?)");
        values.push(SqlValue::Text(json(domain)?));
    }
    if !query.kinds.is_empty() {
        sql.push_str(
            " AND json_extract(body,'$.value.data.value.kind') IN (SELECT value FROM json_each(?))",
        );
        values.push(SqlValue::Text(json(&query.kinds)?));
    }
    if query.statuses.is_empty() {
        sql.push_str(
            " AND json_extract(body,'$.value.data.value.status') NOT IN ('disabled','retracted')",
        );
    } else {
        sql.push_str(" AND json_extract(body,'$.value.data.value.status') IN (SELECT value FROM json_each(?))");
        values.push(SqlValue::Text(json(&query.statuses)?));
    }
    for term in query.q.split_whitespace() {
        sql.push_str(" AND instr(lower(topic||' '||json_extract(body,'$.value.data.value.predicate')||' '||json_extract(body,'$.value.data.value.text')||' '||json_extract(body,'$.value.data.value.context')),lower(?))>0");
        values.push(SqlValue::Text(term.into()));
    }
    Ok((sql, values))
}

pub(crate) fn catalogue(
    store: &Store,
    namespace: &str,
    query: &CatalogueQuery,
) -> Result<CataloguePage, Error> {
    let limit = validate(query)?;
    let mut conn = knowledge::open(store)?;
    let tx = conn.transaction()?;
    let state = lifecycle_state_in(&tx)?.ok_or(Error::LifecycleInactive)?;
    let binding = binding_stamp(store)?;
    let current_stamp = stamp(&tx, &binding)?;
    let mut eligibility = Eligibility::new(store, &tx)?;
    let cursor = query
        .cursor
        .as_ref()
        .map(|raw| {
            let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(raw)
                .map_err(|_| Error::Invalid("catalogue_cursor"))?;
            serde_json::from_slice::<Cursor>(&bytes).map_err(|_| Error::Invalid("catalogue_cursor"))
        })
        .transpose()?;
    let at = now();
    if cursor.as_ref().is_some_and(|cursor| {
        cursor.version != 1
            || cursor.catalogue_stamp != current_stamp
            || cursor.query_digest != query_digest(query)
            || cursor.writer_namespace != namespace
            || cursor.valid_until <= at
            || cursor.as_of > at
            || !valid_id(&cursor.after.1)
    }) {
        return Err(Error::CatalogueChanged);
    }
    let as_of = cursor.as_ref().map_or(at, |cursor| cursor.as_of);
    let (filter, values) = filter(query)?;
    let count_sql = format!("SELECT COUNT(*) FROM learning_records WHERE {filter}");
    let structural_total: u64 = tx.query_row(
        &count_sql,
        rusqlite::params_from_iter(values.iter()),
        |row| row.get(0),
    )?;
    let mut sql = format!("SELECT body FROM learning_records WHERE {filter}");
    let mut page_values = values.clone();
    if query.usable.is_none() {
        if let Some(cursor) = &cursor {
            sql.push_str(" AND (updated_at<? OR (updated_at=? AND id<?))");
            page_values.extend([
                SqlValue::Integer(cursor.after.0 as i64),
                SqlValue::Integer(cursor.after.0 as i64),
                SqlValue::Text(format!("learning_{}", cursor.after.1)),
            ]);
        }
    }
    sql.push_str(" ORDER BY updated_at DESC,id DESC LIMIT ?");
    page_values.push(SqlValue::Integer(if query.usable.is_some() {
        (MAX_ENTRIES + 1) as i64
    } else {
        (limit + 1) as i64
    }));
    let mut statement = tx.prepare(&sql)?;
    let rows = statement.query_map(rusqlite::params_from_iter(page_values.iter()), |row| {
        row.get::<_, String>(0)
    })?;
    let mut items = Vec::new();
    let mut qualified_total = 0u64;
    for row in rows {
        let Record::Entry(entry) = decode(&row?)? else {
            return Err(Error::Invalid("entry"));
        };
        let qualification = eligibility.qualification(&entry, as_of)?;
        if query
            .usable
            .is_some_and(|selected| qualification.usable != selected)
        {
            continue;
        }
        qualified_total += 1;
        if query.usable.is_some()
            && cursor.as_ref().is_some_and(|cursor| {
                (entry.updated_at, &entry.id) >= (cursor.after.0, &cursor.after.1)
            })
        {
            continue;
        }
        if items.len() <= limit {
            items.push(CatalogueItem {
                entry,
                qualification,
            });
        }
    }
    let more = items.len() > limit;
    items.truncate(limit);
    let next_boundary: Option<u64> = tx.query_row(
        "SELECT MIN(boundary) FROM (SELECT json_extract(body,'$.value.data.value.valid_from') AS boundary FROM learning_records WHERE kind='entry' UNION ALL SELECT json_extract(body,'$.value.data.value.expires_at') FROM learning_records WHERE kind='entry' UNION ALL SELECT json_extract(body,'$.value.data.until') FROM learning_records WHERE kind='denial') WHERE boundary>?1", [as_of], |row| row.get(0),
    )?;
    let valid_until = cursor.as_ref().map_or(
        as_of
            .saturating_add(300)
            .min(next_boundary.unwrap_or(u64::MAX)),
        |cursor| cursor.valid_until,
    );
    let next_cursor = if more {
        let last = items.last().ok_or(Error::Invalid("catalogue_page"))?;
        Some(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(&Cursor {
                    version: 1,
                    query_digest: query_digest(query),
                    catalogue_stamp: current_stamp.clone(),
                    writer_namespace: namespace.into(),
                    as_of,
                    valid_until,
                    after: (last.entry.updated_at, last.entry.id.clone()),
                })
                .map_err(|_| Error::Invalid("catalogue_cursor"))?,
            ),
        )
    } else {
        None
    };
    let scopes = scopes(store, &tx)?;
    if !eligibility.unchanged(store)
        || binding_stamp(store)? != binding
        || stamp(&knowledge::open(store)?, &binding)? != current_stamp
    {
        return Err(Error::CatalogueChanged);
    }
    Ok(CataloguePage {
        items,
        total: if query.usable.is_some() {
            qualified_total
        } else {
            structural_total
        },
        next_cursor,
        evaluated_at: as_of,
        catalogue_stamp: current_stamp,
        operation_epoch: state.operation_epoch,
        limit,
        scopes,
    })
}

pub(crate) fn entry_detail(store: &Store, id: &str) -> Result<EntryDetail, Error> {
    let mut conn = knowledge::open(store)?;
    let tx = conn.transaction()?;
    let entry = read_entry(&tx, id)?.ok_or(Error::NotFound)?;
    let state = lifecycle_state_in(&tx)?;
    let evaluated_at = now();
    let binding = binding_stamp(store)?;
    let content_stamp = stamp(&tx, &binding)?;
    let mut eligibility = Eligibility::new(store, &tx)?;
    let qualification = eligibility.qualification(&entry, evaluated_at)?;
    let evidence = lifecycle::entry_evidence_in(&tx, &entry)?;
    let merge_candidates = if qualification.usable {
        merge_candidates(&entry, &evidence, &mut eligibility, evaluated_at)?
    } else {
        Vec::new()
    };
    let change_available = matches!(load(&tx, &entry.change_id)?, Some(Record::Change(_)));
    let retired = lifecycle::retired_in(&tx, id)?;
    if !eligibility.unchanged(store)
        || binding_stamp(store)? != binding
        || stamp(&knowledge::open(store)?, &binding)? != content_stamp
    {
        return Err(Error::CatalogueChanged);
    }
    Ok(EntryDetail {
        entry,
        evidence,
        qualification,
        evaluated_at,
        operation_epoch: state.map_or(0, |state| state.operation_epoch),
        change_available,
        retired,
        merge_candidates,
    })
}
