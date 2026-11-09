use super::*;
use base64::Engine;
use learning::{Error, Status};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CatalogueQuery {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    stamp: String,
    query: String,
    namespace: String,
    offset: usize,
}

pub(super) fn retired_names(conn: &Connection) -> Result<Vec<Name>, Error> {
    let mut statement = conn.prepare("SELECT topic,target,digest,json_extract(body,'$.value.data.revision'),
        json_extract(json_extract(body,'$.value.data.value.text'),'$.name'),
        json_extract(json_extract(body,'$.value.data.value.text'),'$.aliases'),
        json_extract(json_extract(body,'$.value.data.value.text'),'$.context_aliases'),
        substr(json_extract(json_extract(body,'$.value.data.value.text'),'$.description'),1,120),
        json_array_length(json_extract(body,'$.value.data.value.text'),'$.sources'),
        json_array_length(json_extract(body,'$.value.data.value.text'),'$.variants')
        FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='character_profile' AND status='\"retracted\"' ORDER BY id LIMIT 4096")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, u64>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, String>(5)?,
            row.get::<_, String>(6)?,
            row.get::<_, String>(7)?,
            row.get::<_, usize>(8)?,
            row.get::<_, usize>(9)?,
        ))
    })?;
    rows.map(|row| {
        let (
            id,
            entry_id,
            digest,
            revision,
            name,
            aliases,
            context_aliases,
            summary,
            source_count,
            variant_count,
        ) = row?;
        Ok(Name {
            id,
            entry_id,
            digest,
            revision,
            name,
            summary,
            source_count,
            variant_count,
            status: Status::Retracted,
            reference_hashes: Vec::new(),
            aliases: serde_json::from_str(&aliases)
                .map_err(|_| Error::Invalid("character_names"))?,
            context_aliases: serde_json::from_str(&context_aliases)
                .map_err(|_| Error::Invalid("character_names"))?,
        })
    })
    .collect()
}

pub(crate) fn catalogue(
    store: &Store,
    query: &CatalogueQuery,
    namespace: &str,
) -> Result<serde_json::Value, Error> {
    let limit = query.limit.unwrap_or(25);
    let filter = query.status.as_deref().unwrap_or("usable");
    if limit == 0
        || limit > 50
        || query.query.chars().count() > 128
        || namespace.is_empty()
        || namespace.len() > 128
        || !matches!(filter, "usable" | "disabled" | "retracted" | "all")
    {
        return Err(Error::Invalid("character_query"));
    }
    let names = names_snapshot(store)?;
    let digest = learning::hash_json(&(&query.query, filter, limit));
    let offset = match &query.cursor {
        None => 0,
        Some(cursor) => {
            if cursor.len() > 2048 {
                return Err(Error::Invalid("character_cursor"));
            }
            let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(cursor)
                .map_err(|_| Error::Invalid("character_cursor"))?;
            let cursor: Cursor =
                serde_json::from_slice(&decoded).map_err(|_| Error::Invalid("character_cursor"))?;
            if cursor.stamp != names.stamp
                || cursor.query != digest
                || cursor.namespace != namespace
            {
                return Err(Error::CatalogueChanged);
            }
            cursor.offset
        }
    };
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    if stamp_in(&tx)? != names.stamp {
        return Err(Error::Revoked);
    }
    let mut items = names.items.clone();
    if names.initialized && matches!(filter, "all" | "retracted") {
        items.extend(retired_names(&tx)?);
    }
    let normalized = identities::normalized(query.query.trim());
    items.retain(|name| {
        (match filter {
            "usable" => name.status.usable(),
            "disabled" => name.status == Status::Disabled,
            "retracted" => name.status == Status::Retracted,
            _ => true,
        }) && std::iter::once(&name.id)
            .chain(std::iter::once(&name.name))
            .chain(&name.aliases)
            .chain(&name.context_aliases)
            .any(|name| identities::normalized(name).contains(&normalized))
    });
    items.sort_by(|left, right| {
        (identities::normalized(&left.name), &left.id)
            .cmp(&(identities::normalized(&right.name), &right.id))
    });
    let total = items.len();
    if offset > total {
        return Err(Error::Invalid("character_cursor"));
    }
    let mut page = Vec::new();
    for name in items.iter().skip(offset).take(limit) {
        let usable =
            name.status.usable() && eligible_in(store, &tx, &name.id, crate::storage::now())?;
        page.push(json!({"id":name.id,"entry_id":name.entry_id,"revision":name.revision,"name":name.name,
            "aliases":name.aliases.iter().take(2).collect::<Vec<_>>(),"alias_count":name.aliases.len(),"summary":name.summary,
            "status":name.status,"usable":usable,"source_count":name.source_count,"variant_count":name.variant_count}));
    }
    let next = offset + page.len();
    let next_cursor = if next < total {
        Some(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(&Cursor {
                    stamp: names.stamp.clone(),
                    query: digest,
                    namespace: namespace.into(),
                    offset: next,
                })
                .map_err(|_| Error::Invalid("character_cursor"))?,
            ),
        )
    } else {
        None
    };
    let operation_epoch =
        learning::lifecycle_state_in(&tx)?.map_or(0, |state| state.operation_epoch);
    Ok(
        json!({"initialized":names.initialized,"items":page,"total":total,"next_cursor":next_cursor,"stamp":names.stamp,"operation_epoch":operation_epoch}),
    )
}
