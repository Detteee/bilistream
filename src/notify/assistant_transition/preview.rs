use std::collections::BTreeSet;

use super::predecessor;
use super::*;
use crate::notify::llm::characters;
use crate::notify::{config, scope::Audience};

const STORE_INPUTS: &[&str] = &[
    store::CONFIG_RECORD,
    persona::PERSONA_RECORD,
    store::SECRETS_RECORD,
    store::OPENID_RECORD,
    crate::notify::credentials::CREDENTIALS_RECORD,
    crate::notify::watch_sync::WATCH_RECORD,
    crate::notify::watch_sync::GROUP_WATCH_RECORD,
    crate::notify::groups::GROUPS_RECORD,
    crate::notify::llm::memory::MEMORY_RECORD,
    crate::notify::llm::memory::bilibili::RECORD,
    crate::danmaku_bot::policy::RECORD,
    crate::danmaku_bot::account::RECORD,
    "cookies.json",
    "config.json",
    crate::cluster::membership::LOCAL_RECORD,
    crate::cluster::membership::MANIFEST_RECORD,
];

fn strings(value: Option<&serde_json::Value>) -> io::Result<Vec<String>> {
    value
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(domain)
        .map(Option::unwrap_or_default)
}

fn bindings(
    conn: &rusqlite::Connection,
    previous: Option<&Document>,
) -> io::Result<(Vec<persona::transition::LegacyBinding>, bool)> {
    let mut statement=conn.prepare("SELECT json_extract(body,'$.value.data') FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='character_association' AND json_extract(body,'$.value.data.value.predicate')='persona_identity' ORDER BY id LIMIT 4097").map_err(domain)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(domain)?;
    let mut result = Vec::new();
    for row in rows {
        if result.len() == 4096 {
            return Err(invalid("assistant_transition_associations"));
        }
        let entry: predecessor::Entry =
            serde_json::from_str(&row.map_err(domain)?).map_err(domain)?;
        let association: characters::Association =
            serde_json::from_str(&entry.value.text).map_err(domain)?;
        let characters::Association::Persona {
            persona_id,
            character_id,
        } = association
        else {
            return Err(invalid("assistant_transition_persona_binding"));
        };
        if entry.value.audience != Audience::Global
            || entry.value.topic != persona_id
            || entry.id != entry.value.identity()
        {
            return Err(invalid("assistant_transition_persona_binding"));
        }
        let depiction = match entry.value.status {
            predecessor::Status::UserConfirmed => Some(persona::PersonaDepiction {
                character_id,
                enabled: true,
            }),
            predecessor::Status::Disabled => Some(persona::PersonaDepiction {
                character_id,
                enabled: false,
            }),
            predecessor::Status::Retracted => None,
            _ => return Err(invalid("assistant_transition_persona_binding")),
        };
        result.push(persona::transition::LegacyBinding {
            persona_id,
            depiction,
        });
    }
    let ids = previous
        .and_then(|doc| doc.value.get("cards"))
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|card| card.get("id").and_then(serde_json::Value::as_str))
        .chain(std::iter::once(persona::BUILTIN_CARD_ID))
        .collect::<BTreeSet<_>>();
    for id in ids {
        if result.iter().any(|binding| binding.persona_id == id) {
            continue;
        }
        let legacy = format!(
            "le_{}",
            operations::hash_json(&(
                predecessor::Kind::CharacterAssociation,
                id,
                "persona_identity",
                Audience::Global
            ))
        );
        let retired: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind='retired' AND target=?1)",
                [legacy],
                |row| row.get(0),
            )
            .map_err(domain)?;
        if retired {
            result.push(persona::transition::LegacyBinding {
                persona_id: id.into(),
                depiction: None,
            });
        }
    }
    let initialized:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind='lifecycle' AND json_extract(body,'$.value.data.characters_initialized')=1)",[],|row|row.get(0)).map_err(domain)?;
    let implicit = !initialized
        && !result
            .iter()
            .any(|binding| binding.persona_id == persona::BUILTIN_CARD_ID);
    Ok((result, implicit))
}

fn configuration(
    document: Option<&Document>,
    secrets: Option<&Document>,
    conn: &rusqlite::Connection,
) -> io::Result<Option<serde_json::Value>> {
    let Some(document) = document else {
        return Ok(None);
    };
    let mut value = document.value.clone();
    let Some(llm) = value
        .get_mut("llm")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Err(invalid("assistant_transition_configuration"));
    };
    super::model_routes::convert(llm, secrets)?;
    llm.remove("planner_routes");
    llm.remove("image_generation");
    llm.remove("aliases");
    let prefer_docs = strings(llm.get("knowledge_prefer_docs"))?;
    let prefer_packs = strings(llm.get("knowledge_prefer_packs"))?;
    let caption_docs = strings(llm.get("caption_prefer_docs"))?;
    let caption_packs = strings(llm.get("caption_prefer_packs"))?;
    let selected = !prefer_docs.is_empty() || !prefer_packs.is_empty();
    let glossary = llm
        .get("tools")
        .and_then(|tools| tools.get("meme_glossary_enabled"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    if let Some(sources) = llm
        .get_mut("knowledge_sources")
        .filter(|sources| !sources.is_null())
    {
        let sources = sources
            .as_object_mut()
            .ok_or_else(|| invalid("assistant_transition_sources"))?;
        for source in sources.values_mut() {
            if let Some(reply) = source.get_mut("reply") {
                match reply.as_str() {
                    Some("search") => *reply = serde_json::json!("on_demand"),
                    Some("always") => *reply = serde_json::json!("priority_excerpt"),
                    _ => {}
                }
            }
        }
    } else {
        let mut sources = serde_json::Map::new();
        let mut statement = conn
            .prepare("SELECT id,source_pack,kind FROM docs ORDER BY id")
            .map_err(domain)?;
        for row in statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(domain)?
        {
            let (id, pack, kind) = row.map_err(domain)?;
            let reply = if kind == "glossary" {
                if glossary {
                    "on_demand"
                } else {
                    "off"
                }
            } else if selected {
                if prefer_docs.contains(&id) || prefer_packs.contains(&pack) {
                    "priority_excerpt"
                } else {
                    "off"
                }
            } else {
                "on_demand"
            };
            sources.insert(id.clone(),serde_json::json!({"reply":reply,"caption":caption_docs.contains(&id)||caption_packs.contains(&pack)}));
        }
        llm.insert(
            "knowledge_sources".into(),
            serde_json::Value::Object(sources),
        );
    }
    for key in [
        "knowledge_prefer_docs",
        "knowledge_prefer_packs",
        "caption_prefer_docs",
        "caption_prefer_packs",
    ] {
        llm.remove(key);
    }
    if llm
        .get("search")
        .and_then(|search| search.get("backend"))
        .is_some()
    {
        return Err(invalid("assistant_transition_search_format"));
    }
    let checked: config::NotifyConfig = serde_json::from_value(value.clone()).map_err(domain)?;
    config::validate(&checked).map_err(domain)?;
    Ok((value != document.value).then_some(value))
}

/// Captures retained targets and names every missing conversion slice.
/// Blockers prevent a partial destructive cutover.
pub(crate) fn prepare(store: &Store) -> io::Result<Plan> {
    if let Some(held) = checkpoint(store)? {
        validate(&held.plan)?;
        return if held.phase == Phase::Complete {
            Err(invalid("assistant_transition_complete"))
        } else {
            Ok(held.plan)
        };
    }
    prepare_at(store, crate::storage::now(), None)
}

pub(super) fn prepare_at(
    store: &Store,
    at: u64,
    initial_origin_hint: Option<&str>,
) -> io::Result<Plan> {
    let writer = cluster::authority::local_node(store)?;
    prepare_for(store, at, initial_origin_hint, &writer)
}

pub(super) fn prepare_for(
    store: &Store,
    at: u64,
    initial_origin_hint: Option<&str>,
    writer: &str,
) -> io::Result<Plan> {
    let profile = bot_profile::transition_meta(store.read(bot_profile::RECORD)?)?
        .filter(|meta| (3..=7).contains(&meta.schema))
        .ok_or_else(|| invalid("assistant_transition_not_predecessor"))?;
    if profile.text_pending {
        return Err(invalid("assistant_transition_not_predecessor"));
    }
    if !bot_profile::transition_members_ready(store)? {
        return Err(stale());
    }
    let guard = bot_profile::WriteGuard::capture_for_transition_as(store, writer)?;
    let writer = guard.writer().to_string();
    let records = store.read_many(STORE_INPUTS)?;
    let mut conn = knowledge::open(store).map_err(domain)?;
    let tx = conn.transaction().map_err(domain)?;
    let before_receipt: String = tx
        .query_row(
            "SELECT value FROM knowledge_meta WHERE name='replication_receipt_v1'",
            [],
            |row| row.get::<_, String>(0),
        )
        .map_err(domain)?;
    if predecessor::receipt_in(&tx)? != before_receipt {
        return Err(stale());
    }
    let mut statement=tx.prepare("SELECT kind,COUNT(*),COALESCE(SUM(bytes),0) FROM learning_records GROUP BY kind ORDER BY kind").map_err(domain)?;
    let sql_inventory = statement
        .query_map([], |row| {
            Ok(Inventory {
                kind: row.get(0)?,
                count: row.get(1)?,
                bytes: row.get(2)?,
            })
        })
        .map_err(domain)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(domain)?;
    drop(statement);
    let mut blockers = Vec::new();
    let learning = reset::prepare(&tx)?;
    if learning.target_occupied {
        blockers.push("learning_target_already_used".into());
    }
    let previous = records.get(persona::PERSONA_RECORD);
    let persona = if previous.is_some_and(|document| {
        document
            .value
            .get("schema")
            .and_then(serde_json::Value::as_u64)
            == Some(2)
    }) {
        persona::persona_copy(previous.cloned())?;
        None
    } else {
        let aliases = strings(
            records
                .get(store::CONFIG_RECORD)
                .and_then(|record| record.value.pointer("/llm/aliases")),
        )?;
        let (bindings, implicit) = bindings(&tx, previous)?;
        Some(persona::transition::prepare(
            previous.cloned(),
            &aliases,
            &bindings,
            implicit.then(|| persona::PersonaDepiction {
                character_id: "deepseek.whale".into(),
                enabled: true,
            }),
            &writer,
            at,
        )?)
    };
    let mut configuration = configuration(
        records.get(store::CONFIG_RECORD),
        records.get(store::SECRETS_RECORD),
        &tx,
    )?;
    let notification_metadata =
        super::notification::prepare(&records, &mut configuration, &writer, at)?;
    let bilibili_policy = crate::danmaku_bot::policy::transition::prepare(
        records.get(crate::danmaku_bot::policy::RECORD),
        &writer,
    )?;
    let mut plugins = plugins::preview_transition_in(&tx).map_err(domain)?;
    plugins::prepare_image_transition(&tx, &mut plugins, records.get(store::CONFIG_RECORD), at)
        .map_err(domain)?;
    let plugins = (!plugins.records.is_empty() || plugins.image.is_some()).then_some(plugins);
    let mut initial_origin = None;
    let operations = if operations::state_in(&tx).map_err(domain)?.is_none() {
        let plan = operations::preview_transition_in(&tx).map_err(domain)?;
        if plan.state.is_none() {
            initial_origin = Some(match initial_origin_hint {
                Some(origin) => origin.to_owned(),
                None => {
                    let mut bytes = [0u8; 16];
                    getrandom::fill(&mut bytes).map_err(domain)?;
                    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
                }
            });
            None
        } else {
            Some(plan)
        }
    } else {
        None
    };
    let rules = rules::preview_transition_in(&tx).map_err(domain)?;
    let rules = (!rules.rules.is_empty()).then_some(rules);
    let characters = characters::transition::preview_in(&tx, at).map_err(domain)?;
    let publications = knowledge::publication::preview_transition_in(&tx, at).map_err(domain)?;
    let publications = (!publications.publications.is_empty()).then_some(publications);
    let memory = memory::transition::prepare(
        &tx,
        records.get(memory::MEMORY_RECORD),
        records.get(memory::bilibili::RECORD),
    )?;
    let before = STORE_INPUTS
        .iter()
        .map(|name| ((*name).to_string(), captured(records.get(*name))))
        .collect();
    let mut plan = Plan {
        id: String::new(),
        created_at: at,
        writer,
        before_receipt,
        profile,
        before,
        sql_inventory,
        persona,
        configuration,
        bilibili_policy,
        notification_metadata,
        plugins,
        operations,
        initial_origin,
        rules,
        characters,
        publications,
        memory,
        learning,
        blockers,
    };
    plan.id = plan_id(&plan);
    validate(&plan)?;
    drop(tx);
    let expected = plan.clone();
    store.transaction(move |tx| {
        guard.check(tx)?;
        if !before_current(tx, &expected)? {
            return Err(stale());
        }
        Ok(())
    })?;
    if knowledge::replication::receipt(store)? != plan.before_receipt {
        return Err(stale());
    }
    Ok(plan)
}
