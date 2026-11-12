use std::sync::Arc;

use axum::{http::StatusCode, response::Response};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::notify::reply;
use super::notify_learning::view;
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use super::notify_shared::Mutation;
use crate::notify::llm::{
    learning::{self, Audience, Domain, Error},
    memory, memory_binding,
};

pub(super) fn error(problem: Error) -> Response {
    if let Error::Knowledge(problem) = problem {
        return super::notify_knowledge::error_reply(problem);
    }
    let status = match problem {
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::HistoryPruned | Error::ReceiptExpired => StatusCode::GONE,
        Error::Conflict(_)
        | Error::Revoked
        | Error::OperationEpochChanged
        | Error::OperationReused
        | Error::CatalogueChanged
        | Error::ImpactChanged => StatusCode::CONFLICT,
        Error::Capacity(_) | Error::LifecycleInactive => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    let outcome = if matches!(problem, Error::ReceiptExpired) {
        "unknown"
    } else {
        "not_sent"
    };
    reply(
        status,
        Some(json!({"code":problem.code(),"outcome":outcome})),
        problem.to_string(),
    )
}

fn namespace(auth: &Mutation) -> Result<String, Error> {
    super::notify_shared::learning_namespace(&auth.store()).map_err(|_| Error::Revoked)
}

fn replay(
    auth: &Mutation,
    operation: &learning::OperationKey,
    kind: &str,
    payload: &impl Serialize,
) -> Result<Option<learning::OperationReceipt>, Error> {
    if !auth.current() {
        return Err(Error::Revoked);
    }
    match learning::operation_receipt(&auth.store(), operation) {
        Ok(receipt)
            if receipt.operation_kind == kind
                && receipt.request_digest == learning::hash_json(&(kind, payload)) =>
        {
            Ok(Some(receipt))
        }
        Ok(_) => Err(Error::OperationReused),
        Err(Error::NotFound) => Ok(None),
        Err(problem) => Err(problem),
    }
}

fn replay_reply(result: Result<Option<learning::OperationReceipt>, Error>) -> Option<Response> {
    match result {
        Ok(Some(receipt)) => Some(reply(
            StatusCode::OK,
            Some(json!({"receipt":receipt})),
            "原操作已完成",
        )),
        Ok(None) => None,
        Err(problem) => Some(error(problem)),
    }
}

pub(crate) async fn lifecycle(permit: ResourceReadPermit, auth: Mutation) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            match crate::notify::bot_profile::lifecycle_upgrade_status(&auth.store()) {
                Ok(data) if auth.current() => reply(StatusCode::OK, Some(json!(data)), ""),
                Ok(_) => error(Error::Revoked),
                Err(problem) => super::notify::store_error_reply(problem),
            }
        })
        .await
}

pub(crate) async fn activate(permit: ResourcePermit, auth: Mutation) -> Response {
    permit
        .reply(move || {
            match crate::notify::bot_profile::activate_lifecycle(&auth.store(), &|| auth.current())
            {
                Ok(data) => reply(StatusCode::OK, Some(json!(data)), "学习管理已激活"),
                Err(problem) => error(problem),
            }
        })
        .await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryRead {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Targets {
    pub targets: Vec<learning::Target>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ScopeBinding {
    Global,
    Conversation {
        audience: Audience,
    },
    Active {
        source: learning::Origin,
        domain: Domain,
        link_generation: u64,
    },
    Archived {
        audience: Audience,
    },
}

fn domain_attached(store: &crate::storage::Store, domain: &Domain) -> Result<bool, Error> {
    let names = [
        crate::notify::store::CONFIG_RECORD,
        crate::notify::groups::GROUPS_RECORD,
        crate::danmaku_bot::policy::RECORD,
        "config.json",
    ];
    let records = store.read_many(&names).map_err(|_| Error::Revoked)?;
    match domain {
        Domain::QqGroup { local_id, binding } => {
            let config = crate::notify::store::parse_config(
                records.get(crate::notify::store::CONFIG_RECORD).cloned(),
            )
            .map_err(|_| Error::Revoked)?
            .0;
            let roster = crate::notify::groups::parse_roster(
                records.get(crate::notify::groups::GROUPS_RECORD).cloned(),
            )
            .map_err(|_| Error::Revoked)?;
            Ok(roster.groups.iter().any(|group| {
                group.local_id == *local_id
                    && memory_binding::group_binding(&config, group).as_ref() == Some(binding)
            }))
        }
        Domain::BiliRoom { room_id } => {
            let room = records
                .get("config.json")
                .and_then(|document| document.value.pointer("/bililive/room"))
                .and_then(serde_json::Value::as_u64);
            let policy = crate::danmaku_bot::policy::parse(
                records.get(crate::danmaku_bot::policy::RECORD).cloned(),
            )
            .map_err(|_| Error::Revoked)?
            .0;
            Ok(room == Some(*room_id) && policy.policy.memory_link.is_none())
        }
    }
}

fn management_binding(store: &crate::storage::Store, audience: &Audience) -> Option<ScopeBinding> {
    let domain = match audience {
        Audience::Global => return Some(ScopeBinding::Global),
        Audience::Conversation { .. } => {
            return Some(ScopeBinding::Conversation {
                audience: audience.clone(),
            });
        }
        Audience::Community { domain } | Audience::Member { domain, .. } => domain,
    };
    let scope = match domain {
        Domain::QqGroup { local_id, .. } => memory::Scope::Group(*local_id),
        Domain::BiliRoom { room_id } => memory::Scope::Bilibili(*room_id),
    };
    if let (Ok(binding), Ok(source)) = (
        memory_binding::snapshot_for_publication(store, scope, (0, 0, 0, 0)),
        memory_binding::origin_for_scope(store, scope),
    ) {
        if &binding.domain == domain {
            return Some(ScopeBinding::Active {
                source,
                domain: domain.clone(),
                link_generation: binding.link_generation,
            });
        }
    }
    matches!(domain_attached(store, domain), Ok(false)).then(|| ScopeBinding::Archived {
        audience: audience.clone(),
    })
}

fn entry_view(store: &crate::storage::Store, detail: learning::EntryDetail) -> serde_json::Value {
    let binding = management_binding(store, &detail.entry.value.audience);
    let identities =
        crate::notify::llm::identities::configured_for_topic(store, &detail.entry.value.topic);
    let mut data = json!(&detail);
    data["member_display"] = json!(view::Presentation::new(store).member(&detail.entry.value.audience));
    data["debug_batch_id"] = json!(learning::batch(store, &detail.entry.batch_id)
        .ok()
        .and_then(|batch| batch.draft.usage_batch_id));
    data["configured_identities"] = identities.unwrap_or(serde_json::Value::Null);
    data["management_binding"] = json!(binding);
    if binding.is_none() {
        data["management_unavailable"] = json!("scope_authority_unavailable");
    }
    data["evidence"] = json!(detail.evidence.iter().map(view::evidence).collect::<Vec<_>>());
    data
}

fn catalogue_view(store: &crate::storage::Store, page: &learning::CataloguePage) -> serde_json::Value {
    let mut presentation = view::Presentation::new(store);
    let mut data = json!(page);
    if let Some(items) = data["items"].as_array_mut() {
        for (item, source) in items.iter_mut().zip(&page.items) {
            item["member_display"] = json!(presentation.member(&source.entry.value.audience));
        }
    }
    data
}

fn history_view(store: &crate::storage::Store, page: &learning::HistoryPage) -> Result<serde_json::Value, Error> {
    let changes = page.items.iter().map(|item| item.change.clone()).collect::<Vec<_>>();
    let contexts = learning::change_contexts(store, &changes)?;
    let mut presentation = view::Presentation::new(store);
    let mut data = json!(page);
    if let Some(items) = data["items"].as_array_mut() {
        for ((item, change), context) in items.iter_mut().zip(&changes).zip(&contexts) {
            view::extend(item, presentation.change(change, context));
        }
    }
    Ok(data)
}

#[cfg(test)]
mod presentation_tests {
    use super::*;
    use crate::notify::llm::learning::{Author, Evidence, Kind, Source, Status};

    #[test]
    fn current_history_and_detail_use_saved_bili_name_without_rewriting_claims() {
        let fixture = crate::notify::test_support::TestStore::new("learning-member-presentation");
        let store = &fixture.1;
        memory::bilibili::observe_member(
            store, 42, "synthetic-private-uid",
            memory::ObservedName::new("合成观众名", memory::names::NameSource::Bilibili, 10).unwrap(),
            "holder", Arc::new(|| true),
        ).unwrap();
        let members = memory::bilibili::view(store, 42).unwrap();
        let origin = memory_binding::origin_for_scope(store, memory::Scope::Bilibili(42)).unwrap();
        let audience = Audience::Member {
            domain:Domain::BiliRoom { room_id:42 }, origin:origin.clone(), key:members["members"][0]["key"].as_str().unwrap().into(),
        };
        let value = learning::Value {
            kind:Kind::MemberNote, topic:"成员#1".into(), predicate:"interaction_preference".into(),
            text:"希望回复先给结论".into(), context:"本人明确提出".into(), audience:audience.clone(), status:Status::Observed,
            evidence_ids:vec!["member_source".into()], valid_from:None, expires_at:None,
        };
        let source = Evidence {
            id:"member_source".into(), source:Source::Message { origin, generation:1, message_id:"synthetic-private-message".into(), speaker_key:Some("synthetic-private-speaker".into()) },
            audience, public_topic:false, observed_at:crate::storage::now(), occurred_at:None, excerpt:"请先给结论".into(),
        };
        let saved = learning::update(store, &value.identity(), 0, value, vec![source.clone()], Author::Operator, "member_seed").unwrap();
        crate::notify::llm::knowledge::replication::edit_with(store, learning::activate_in).unwrap();
        let detail = entry_view(store, learning::entry_detail(store, &saved.id).unwrap());
        assert_eq!(detail["member_display"], "合成观众名");
        assert_eq!(detail["entry"]["value"]["topic"], "成员#1");
        assert_eq!(detail["evidence"][0]["label"], "B站弹幕");
        assert!(!detail["evidence"].to_string().contains("synthetic-private"));
        let page = learning::catalogue(store, "test-namespace", &learning::CatalogueQuery::default()).unwrap();
        assert_eq!(catalogue_view(store, &page)["items"][0]["member_display"], "合成观众名");
        let before = learning::history_page(store, &learning::HistoryQuery::default()).unwrap();
        let digest = before.items[0].digest.clone();
        let history = history_view(store, &before).unwrap();
        assert_eq!(history["items"][0]["member_display"], "合成观众名");
        assert_eq!(history["items"][0]["digest"], digest);
        assert_eq!(history["items"][0]["current_target"]["status"], "observed");
        let preview = learning::delete_preview(store, &[learning::Target {
            id:saved.id.clone(), expected_revision:saved.revision,
        }]).unwrap();
        learning::delete_entries(store, &learning::DeleteRequest {
            operation:learning::OperationKey { epoch:preview.operation_epoch, id:"member_retract".into() },
            targets:preview.targets, impact_digest:preview.impact_digest,
        }, &|| true).unwrap();
        let page = learning::history_page(store, &learning::HistoryQuery::default()).unwrap();
        let history = history_view(store, &page).unwrap();
        let items = history["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["group_key"], items[1]["group_key"]);
        for item in items {
            assert_eq!(item["current_target"]["status"], "retracted");
            assert_eq!(item["current_target"]["usable"], false);
            assert_eq!(item["member_display"], "合成观众名");
        }
        let original = items.iter().find(|item| item["change"]["id"] == saved.change_id).unwrap();
        assert_eq!(original["digest"], digest);
        assert_eq!(original["change"]["after"]["value"]["topic"], "成员#1");
        assert_eq!(original["change"]["after"]["value"]["status"], "observed");
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryDelete {
    pub binding: ScopeBinding,
    pub request: learning::DeleteRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryMerge {
    pub binding: ScopeBinding,
    pub request: learning::MergeRequest,
}

pub(crate) async fn merge(permit: ResourcePermit, auth: Mutation, body: EntryMerge) -> Response {
    permit
        .reply(move || {
            if let Some(response) = replay_reply(replay(
                &auth,
                &body.request.operation,
                "entry_merge",
                &body.request,
            )) {
                return response;
            }
            let store = auth.store();
            let result = std::iter::once(&body.request.target)
                .chain(body.request.donors.iter())
                .map(|target| learning::entry(&store, &target.id).map(|entry| entry.value.audience))
                .collect::<Result<Vec<_>, _>>()
                .and_then(|audiences| scope_guard(&auth, &body.binding, &audiences))
                .and_then(|current| {
                    learning::merge_entries(&store, &body.request, current.as_ref())
                });
            match result {
                Ok(receipt) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":receipt})),
                    "内容已合并，原条目已退役",
                ),
                Err(problem) => error(problem),
            }
        })
        .await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChangeRevert {
    pub binding: ScopeBinding,
    pub request: learning::RevertRequest,
}

pub(crate) async fn revert(permit: ResourcePermit, auth: Mutation, body: ChangeRevert) -> Response {
    permit
        .reply(move || {
            if let Some(response) = replay_reply(replay(
                &auth,
                &body.request.operation,
                "change_revert",
                &body.request,
            )) {
                return response;
            }
            let store = auth.store();
            let result =
                learning::revert_preview(&store, &body.request.change_id).and_then(|preview| {
                    let current =
                        scope_guard(&auth, &body.binding, &[preview.change.after.value.audience])?;
                    learning::revert_managed(&store, &body.request, current.as_ref())
                });
            match result {
                Ok(receipt) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":receipt})),
                    "撤销已保存为新修订",
                ),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn review(
    permit: ResourcePermit,
    auth: Mutation,
    body: learning::ReviewRequest,
) -> Response {
    permit
        .reply(
            move || match learning::review_managed(&auth.store(), &body, &|| auth.current()) {
                Ok(receipt) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":receipt})),
                    "已标为看过",
                ),
                Err(problem) => error(problem),
            },
        )
        .await
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryEdit {
    pub id: String,
    pub binding: ScopeBinding,
    pub operation: learning::OperationKey,
    pub expected_revision: u64,
    pub text: String,
    pub context: String,
    pub status: learning::Status,
    pub valid_from: Option<u64>,
    pub expires_at: Option<u64>,
}

fn scope_guard(
    auth: &Mutation,
    binding: &ScopeBinding,
    audiences: &[Audience],
) -> Result<super::notify_shared::Current, Error> {
    let store = auth.store();
    let auth_guard = auth.guard();
    match binding {
        ScopeBinding::Global
            if audiences
                .iter()
                .all(|audience| *audience == Audience::Global) =>
        {
            Ok(auth_guard)
        }
        ScopeBinding::Conversation { audience }
            if matches!(audience, Audience::Conversation { .. })
                && audiences.iter().all(|held| held == audience) =>
        {
            Ok(auth_guard)
        }
        ScopeBinding::Archived { audience } if audiences.iter().all(|held| held == audience) => {
            let domain = audience
                .domain()
                .cloned()
                .ok_or(Error::Invalid("archived_audience"))?;
            if domain_attached(&store, &domain)? {
                return Err(Error::Revoked);
            }
            Ok(Arc::new(move || {
                auth_guard() && matches!(domain_attached(&store, &domain), Ok(false))
            }))
        }
        ScopeBinding::Active {
            source,
            domain,
            link_generation,
        } if audiences
            .iter()
            .all(|audience| audience.domain() == Some(domain)) =>
        {
            let scope = match source {
                learning::Origin::QqGroup { local_id, .. } => memory::Scope::Group(*local_id),
                learning::Origin::BiliRoom { room_id, .. } => memory::Scope::Bilibili(*room_id),
                _ => return Err(Error::Invalid("memory_scope")),
            };
            let captured = memory_binding::snapshot_for_publication(&store, scope, (0, 0, 0, 0))
                .map_err(|_| Error::Revoked)?;
            if captured.domain != *domain
                || captured.link_generation != *link_generation
                || memory_binding::origin_for_scope(&store, scope)
                    .ok()
                    .as_ref()
                    != Some(source)
            {
                return Err(Error::Revoked);
            }
            let source = source.clone();
            let holder = if matches!(scope, memory::Scope::Bilibili(_)) {
                Some(crate::notify::bilibili::holder_publication_guard().ok_or(Error::Revoked)?)
            } else {
                None
            };
            Ok(Arc::new(move || {
                auth_guard()
                    && holder.as_ref().is_none_or(|holder| holder())
                    && memory_binding::snapshot_for_publication(&store, scope, (0, 0, 0, 0))
                        .is_ok_and(|current| current == captured)
                    && memory_binding::origin_for_scope(&store, scope)
                        .ok()
                        .as_ref()
                        == Some(&source)
            }))
        }
        _ => Err(Error::Invalid("management_scope")),
    }
}

pub(crate) async fn catalogue(
    permit: ResourceReadPermit,
    auth: Mutation,
    query: learning::CatalogueQuery,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            let result = namespace(&auth)
                .and_then(|namespace| learning::catalogue(&auth.store(), &namespace, &query));
            match result {
                Ok(data) if auth.current() => {
                    let store = auth.store();
                    reply(StatusCode::OK, Some(catalogue_view(&store, &data)), "")
                },
                Ok(_) => error(Error::Revoked),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn entry(permit: ResourceReadPermit, auth: Mutation, body: EntryRead) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            match learning::entry_detail(&auth.store(), &body.id) {
                Ok(data) if auth.current() => {
                    reply(StatusCode::OK, Some(entry_view(&auth.store(), data)), "")
                }
                Ok(_) => error(Error::Revoked),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn history(
    permit: ResourceReadPermit,
    auth: Mutation,
    query: learning::HistoryQuery,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            match learning::history_page(&auth.store(), &query) {
                Ok(data) if auth.current() => {
                    let store = auth.store();
                    match history_view(&store, &data) {
                        Ok(projected) => reply(StatusCode::OK, Some(projected), ""),
                        Err(problem) => error(problem),
                    }
                },
                Ok(_) => error(Error::Revoked),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn operation(
    permit: ResourceReadPermit,
    auth: Mutation,
    key: learning::OperationKey,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            match learning::operation_receipt(&auth.store(), &key) {
                Ok(data) if auth.current() => reply(StatusCode::OK, Some(json!(data)), ""),
                Ok(_) => error(Error::Revoked),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn clear_preview(permit: ResourceReadPermit, auth: Mutation) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            match namespace(&auth)
                .and_then(|namespace| learning::clear_preview(&auth.store(), &namespace))
            {
                Ok(data) if auth.current() => reply(StatusCode::OK, Some(json!(data)), ""),
                Ok(_) => error(Error::Revoked),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn clear(
    permit: ResourcePermit,
    auth: Mutation,
    request: learning::ClearRequest,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            match namespace(&auth).and_then(|namespace| {
                learning::clear_history(&auth.store(), &namespace, &request, &|| auth.current())
            }) {
                Ok(data) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":data})),
                    "变更记录已清理，当前内容保留",
                ),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn delete_preview(
    permit: ResourceReadPermit,
    auth: Mutation,
    request: Targets,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            match learning::delete_preview(&auth.store(), &request.targets) {
                Ok(data) if auth.current() => reply(StatusCode::OK, Some(json!(data)), ""),
                Ok(_) => error(Error::Revoked),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn delete(
    permit: ResourcePermit,
    auth: Mutation,
    request: EntryDelete,
) -> Response {
    permit
        .reply(move || {
            if let Some(response) = replay_reply(replay(
                &auth,
                &request.request.operation,
                "entry_delete",
                &request.request,
            )) {
                return response;
            }
            let store = auth.store();
            let result = request
                .request
                .targets
                .iter()
                .map(|target| learning::entry(&store, &target.id).map(|entry| entry.value.audience))
                .collect::<Result<Vec<_>, _>>()
                .and_then(|audiences| scope_guard(&auth, &request.binding, &audiences))
                .and_then(|current| {
                    learning::delete_entries(&store, &request.request, current.as_ref())
                });
            match result {
                Ok(data) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":data})),
                    "所选内容已删除",
                ),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn edit(permit: ResourcePermit, auth: Mutation, body: EntryEdit) -> Response {
    permit
        .reply(move || {
            let store = auth.store();
            let request = learning::EditRequest {
                id: body.id,
                operation: body.operation,
                expected_revision: body.expected_revision,
                text: body.text,
                context: body.context,
                status: body.status,
                valid_from: body.valid_from,
                expires_at: body.expires_at,
            };
            if let Some(response) =
                replay_reply(replay(&auth, &request.operation, "entry_edit", &request))
            {
                return response;
            }
            let result = learning::entry(&store, &request.id).and_then(|entry| {
                let current = scope_guard(&auth, &body.binding, &[entry.value.audience])?;
                learning::edit_entry(&store, &request, current.as_ref())
            });
            match result {
                Ok(data) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":data})),
                    "当前内容已保存",
                ),
                Err(problem) => error(problem),
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::llm::knowledge::publication;
    use crate::notify::test_support::TestStore;

    #[test]
    fn detail_identity_projection_keeps_related_public_fields_and_marks_unavailable() {
        let temp = TestStore::new("management-identity-projection");
        let entry = publication::tests::source(&temp.1, "management_identity");
        publication::tests::activate(&temp.1);
        temp.1
            .write(
                "channels.json",
                json!({"channels":[
                    {"name":"紡木こかげ","aliases":["小猪"],"platforms":{"twitch":"kokage_test"},"riot_puuid":"must-not-leak"},
                    {"name":"其他主播","aliases":["其他称呼"],"platforms":{"twitch":"another_test"}}
                ]}),
            )
            .unwrap();
        let detail = learning::entry_detail(&temp.1, &entry.id).unwrap();
        let view = entry_view(&temp.1, detail.clone());
        assert_eq!(
            view["configured_identities"],
            json!([{
                "id":"config0",
                "canonical":"紡木こかげ",
                "platforms":{"twitch":"kokage_test"},
                "terms":["紡木こかげ"],
                "ambiguous":false
            }])
        );
        assert_eq!(view["entry"]["id"], entry.id);
        assert!(!view.to_string().contains("must-not-leak"));
        assert!(!view.to_string().contains("其他主播"));
        temp.1
            .write("channels.json", json!({"channels":null}))
            .unwrap();
        let unavailable = entry_view(&temp.1, detail);
        assert!(unavailable["configured_identities"].is_null());
        assert_eq!(unavailable["entry"]["id"], entry.id);
    }
}
