use super::*;
use base64::Engine;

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
    names_in(conn, true)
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
    let digest = receipts::hash_json(&(&query.query, filter, limit));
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
    let conn = knowledge::read(store)?;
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
    let operation_epoch = crate::notify::assistant_operations::epoch_in(&tx)?;
    Ok(
        json!({"initialized":names.initialized,"items":page,"total":total,"next_cursor":next_cursor,"stamp":names.stamp,"operation_epoch":operation_epoch}),
    )
}
