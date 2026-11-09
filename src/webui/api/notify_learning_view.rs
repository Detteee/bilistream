use std::collections::{BTreeSet, HashMap};

use serde_json::{json, Value};

use crate::notify::llm::{
    learning::{self, Audience, Author, Change, ChangeContext, Evidence, Origin, Source},
    memory,
};
use crate::storage::Store;

pub(in crate::webui::api) struct Presentation<'store> {
    store: &'store Store,
    members: HashMap<Audience, Option<String>>,
}

impl<'store> Presentation<'store> {
    pub(in crate::webui::api) fn new(store: &'store Store) -> Self {
        Self {
            store,
            members: HashMap::new(),
        }
    }

    pub(in crate::webui::api) fn member(&mut self, audience: &Audience) -> Option<String> {
        self.members
            .entry(audience.clone())
            .or_insert_with(|| memory::names::display_for_audience(self.store, audience))
            .clone()
    }

    pub(in crate::webui::api) fn change(
        &mut self,
        change: &Change,
        context: &ChangeContext,
    ) -> Value {
        let (group_kind, group_key) = group(change, context);
        let labels = context
            .evidence
            .iter()
            .map(|source| label(&source.source))
            .collect::<BTreeSet<_>>();
        let stage = if change.author != Author::Learning {
            "operator"
        } else if context
            .usage_batch_id
            .as_ref()
            .is_some_and(|root| root != &change.batch_id)
        {
            "public_review"
        } else if context.usage_batch_id.as_ref() == Some(&change.batch_id) {
            "local"
        } else {
            "unknown"
        };
        let current_target = match (&context.current, &context.qualification) {
            (Some(current), Some(qualification)) => json!({
                "exists":true,"revision":current.revision,"status":current.value.status,
                "usable":qualification.usable,"reason":qualification.reason,
            }),
            (None, _) => {
                json!({"exists":false,"revision":null,"status":null,"usable":false,"reason":"missing"})
            }
            _ => Value::Null,
        };
        json!({
            "member_display":self.member(&change.after.value.audience),
            "group_key":group_key,"group_kind":group_kind,
            "current_target":current_target,"source_labels":labels,"stage":stage,
        })
    }
}

fn group(change: &Change, context: &ChangeContext) -> (&'static str, String) {
    let projection = (change.after.value.evidence_ids.len() == 1)
        .then(|| {
            context
                .evidence
                .iter()
                .find(|source| source.id == change.after.value.evidence_ids[0])
        })
        .flatten();
    if let (
        Some(root),
        Some(Evidence {
            source: Source::Projection { claim, sources, .. },
            ..
        }),
    ) = (context.usage_batch_id.as_ref(), projection)
    {
        if !claim.is_empty()
            && !sources.is_empty()
            && sources.iter().all(|id| {
                context.evidence.iter().any(|source| {
                    &source.id == id
                        && !matches!(
                            source.source,
                            Source::Knowledge { .. } | Source::Projection { .. }
                        )
                })
            })
        {
            let sources = sources.iter().collect::<BTreeSet<_>>();
            return (
                "projection",
                format!(
                    "projection_{}",
                    learning::hash_json(&(root, claim, sources))
                ),
            );
        }
    }
    (
        "target",
        format!("target_{}", learning::hash_json(&change.target_id)),
    )
}

pub(in crate::webui::api) fn extend(target: &mut Value, sidecar: Value) {
    if let (Some(target), Some(sidecar)) = (target.as_object_mut(), sidecar.as_object()) {
        target.extend(
            sidecar
                .iter()
                .map(|(key, value)| (key.clone(), value.clone())),
        );
    }
}

fn source_scope(origin: &Origin) -> Value {
    match origin {
        Origin::QqGroup { local_id, .. } => json!({"kind":"qq_group","local_id":local_id}),
        Origin::BiliRoom { room_id, .. } => json!({"kind":"bili_room","room_id":room_id}),
        Origin::Direct { .. } => json!({"kind":"direct"}),
    }
}

fn audience_scope(audience: &Audience) -> Value {
    use learning::Domain;
    let domain_scope = |domain: &Domain| match domain {
        Domain::QqGroup { local_id, .. } => json!({"kind":"qq_group","local_id":local_id}),
        Domain::BiliRoom { room_id } => json!({"kind":"bili_room","room_id":room_id}),
    };
    match audience {
        Audience::Global => json!({"kind":"global"}),
        Audience::Community { domain } => json!({"kind":"community","domain":domain_scope(domain)}),
        Audience::Member { domain, origin, .. } => {
            json!({"kind":"member","domain":domain_scope(domain),"origin":source_scope(origin)})
        }
        Audience::Conversation { origin } => {
            json!({"kind":"conversation","origin":source_scope(origin)})
        }
    }
}

fn label(source: &Source) -> &'static str {
    match source {
        Source::Message {
            origin: Origin::QqGroup { .. },
            ..
        } => "QQ群消息",
        Source::Message {
            origin: Origin::BiliRoom { .. },
            ..
        } => "B站弹幕",
        Source::Message {
            origin: Origin::Direct { .. },
            ..
        } => "私聊消息",
        Source::Runtime { .. } => "bilistream 运行事实",
        Source::Stream { .. } => "直播资料",
        Source::Web { .. } => "公开检索",
        Source::Administrator { .. } => "管理员纠正",
        Source::Projection { reviewed: true, .. } => "公开内容整理（已复核）",
        Source::Projection {
            reviewed: false, ..
        } => "公开内容整理（待复核）",
        Source::Knowledge { .. } => "已有知识",
    }
}

pub(in crate::webui::api) fn evidence(source: &Evidence) -> Value {
    let mut projected = json!(source);
    projected["audience"] = audience_scope(&source.audience);
    projected["label"] = json!(label(&source.source));
    let kind = match &source.source {
        Source::Message { origin, .. } => {
            projected["source_scope"] = source_scope(origin);
            "message"
        }
        Source::Runtime { .. } => "runtime",
        Source::Stream { .. } => "stream",
        Source::Web {
            url,
            query,
            provider,
            page,
        } => {
            projected["url"] = json!(url);
            projected["query"] = json!(query);
            projected["provider"] = json!(provider);
            projected["page"] = json!(page);
            "web"
        }
        Source::Administrator { .. } => "administrator",
        Source::Projection { reviewed, .. } => {
            projected["reviewed"] = json!(reviewed);
            "projection"
        }
        Source::Knowledge { .. } => "knowledge",
    };
    projected["source_kind"] = json!(kind);
    if let Some(object) = projected.as_object_mut() {
        object.remove("source");
    }
    projected
}

#[cfg(test)]
mod tests {
    use super::*;
    use learning::{Domain, Entry, Kind, Status};

    fn raw(id: &str) -> Evidence {
        Evidence {
            id: id.into(),
            source: Source::Message {
                origin: Origin::BiliRoom {
                    room_id: 42,
                    binding: "private-origin-binding".into(),
                },
                generation: 1,
                message_id: "private-platform-message".into(),
                speaker_key: Some("private-speaker-key".into()),
            },
            audience: Audience::Community {
                domain: Domain::BiliRoom { room_id: 42 },
            },
            public_topic: false,
            observed_at: 10,
            occurred_at: None,
            excerpt: "匿名化合成来源".into(),
        }
    }

    fn change(target: &str, batch: &str, status: Status) -> Change {
        let after = Entry {
            id: target.into(),
            revision: 1,
            change_id: format!("change_{target}_{batch}"),
            batch_id: batch.into(),
            created_at: 10,
            updated_at: 10,
            value: learning::Value {
                kind: Kind::Glossary,
                topic: "同一简称".into(),
                predicate: "含义".into(),
                text: "合成说明".into(),
                context: "仅测试".into(),
                audience: Audience::Community {
                    domain: Domain::BiliRoom { room_id: 42 },
                },
                status,
                evidence_ids: vec!["projection".into()],
                valid_from: None,
                expires_at: None,
            },
        };
        Change {
            id: after.change_id.clone(),
            target_id: target.into(),
            batch_id: batch.into(),
            at: 10,
            author: Author::Learning,
            before: None,
            after,
            reverts: None,
            reviewed_at: None,
            revert_fields: Vec::new(),
            sequence: 1,
        }
    }

    fn context(change: &Change, reviewed: bool) -> ChangeContext {
        let projection = Evidence {
            id: "projection".into(),
            source: Source::Projection {
                reviewed,
                sources: vec!["raw_b".into(), "raw_a".into()],
                subject: "同一简称".into(),
                category: "term".into(),
                claim: "a".repeat(64),
            },
            audience: change.after.value.audience.clone(),
            public_topic: reviewed,
            observed_at: 10,
            occurred_at: None,
            excerpt: "合成说明".into(),
        };
        ChangeContext {
            current: Some(change.after.clone()),
            qualification: None,
            usage_batch_id: Some("lb_original".into()),
            evidence: vec![projection, raw("raw_a"), raw("raw_b")],
        }
    }

    #[test]
    fn projection_lifecycle_groups_only_exact_claim_sources_and_usage_root() {
        let temporary = crate::notify::test_support::TestStore::new("history-proven-grouping");
        let pending = change("candidate", "lb_original", Status::Candidate);
        let withdrawn = change("candidate", "lb_review", Status::Retracted);
        let public = change("global", "lb_review", Status::Observed);
        let mut unrelated = change("local_alias", "lb_original", Status::Observed);
        unrelated.after.value.evidence_ids = vec!["raw_a".into()];
        let mut cases = vec![
            (pending.clone(), context(&pending, false)),
            (withdrawn.clone(), context(&withdrawn, false)),
            (public.clone(), context(&public, true)),
            (unrelated.clone(), context(&unrelated, false)),
        ];
        for target in ["member", "episode", "style"] {
            let mut ordinary = change(target, "lb_original", Status::Observed);
            ordinary.after.value.evidence_ids = vec!["raw_a".into()];
            cases.push((ordinary.clone(), context(&ordinary, false)));
        }
        let mut presentation = Presentation::new(&temporary.1);
        let before = cases
            .iter()
            .map(|(change, _)| serde_json::to_value(change).unwrap())
            .collect::<Vec<_>>();
        let projected = cases
            .iter()
            .map(|(change, context)| presentation.change(change, context))
            .collect::<Vec<_>>();
        assert_eq!(
            projected
                .iter()
                .map(|row| row["group_key"].as_str().unwrap())
                .collect::<BTreeSet<_>>()
                .len(),
            5
        );
        assert_eq!(projected[0]["group_key"], projected[1]["group_key"]);
        assert_eq!(projected[0]["group_key"], projected[2]["group_key"]);
        assert_ne!(projected[0]["group_key"], projected[3]["group_key"]);
        assert_eq!(projected[0]["stage"], "local");
        assert_eq!(projected[2]["stage"], "public_review");
        assert!(projected[0]["source_labels"]
            .as_array()
            .unwrap()
            .contains(&json!("B站弹幕")));
        assert_eq!(
            before,
            cases
                .iter()
                .map(|(change, _)| serde_json::to_value(change).unwrap())
                .collect::<Vec<_>>()
        );
        let expected = group(&public, &context(&public, true));
        let mut different_root = context(&public, true);
        different_root.usage_batch_id = Some("lb_unrelated".into());
        assert_ne!(group(&public, &different_root), expected);
        let mut different_claim = context(&public, true);
        let Source::Projection { claim, .. } = &mut different_claim.evidence[0].source else {
            panic!("projection");
        };
        *claim = "b".repeat(64);
        assert_ne!(group(&public, &different_claim), expected);
        let mut missing_source = context(&public, true);
        missing_source.evidence.pop();
        assert_eq!(group(&public, &missing_source).0, "target");
        let mut absent_root = context(&public, true);
        absent_root.usage_batch_id = None;
        assert_eq!(group(&public, &absent_root).0, "target");
    }

    #[test]
    fn sanitized_sources_distinguish_platform_and_review_without_identifiers() {
        let mut source = raw("safe-id");
        source.audience = Audience::Member {
            domain: Domain::QqGroup {
                local_id: 7,
                binding: "private-domain-binding".into(),
            },
            origin: Origin::BiliRoom {
                room_id: 42,
                binding: "private-origin-binding".into(),
            },
            key: "private-member-key".into(),
        };
        let projected = evidence(&source);
        assert_eq!(projected["label"], "B站弹幕");
        assert_eq!(
            projected["source_scope"],
            json!({"kind":"bili_room","room_id":42})
        );
        assert_eq!(
            projected["audience"]["domain"],
            json!({"kind":"qq_group","local_id":7})
        );
        assert!(!projected.to_string().contains("private-"));
        for reviewed in [false, true] {
            let change = change("candidate", "lb_original", Status::Candidate);
            let context = context(&change, reviewed);
            let projected = evidence(&context.evidence[0]);
            assert_eq!(projected["source_kind"], "projection");
            assert_eq!(projected["reviewed"], reviewed);
            assert!(!projected.to_string().contains("公开检索"));
            assert!(projected.get("source").is_none());
        }
    }
}
