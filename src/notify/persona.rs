//! Saved assistant identity. Reads never seed content or select a replacement.

#[cfg(test)]
mod tests;

use crate::storage::{Document, Store, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io;

use super::config::{
    LLM_ALIAS_MAX_CHARS, LLM_CARD_CONTENT_MAX, LLM_CARD_NAME_MAX, LLM_MAX_ALIASES, LLM_MAX_CARDS,
};

pub const PERSONA_RECORD: &str = "notify-llm-persona";
pub const BUILTIN_CARD_ID: &str = "builtin";
pub(crate) const SCHEMA: u8 = 2;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PersonaDepiction {
    pub character_id: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PersonaCard {
    pub id: String,
    pub name: String,
    pub content: String,
    pub aliases: Vec<String>,
    pub depiction: Option<PersonaDepiction>,
    pub updated_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Personas {
    pub default_id: Option<String>,
    pub cards: Vec<PersonaCard>,
}

/// The document revision is replicated; the containing Store revision is the
/// local compare-and-swap token. Selection must name a stored card.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersonaDoc {
    pub(super) schema: u8,
    pub(super) revision: u64,
    pub(super) updated_by: String,
    pub(super) updated_at: u64,
    pub(super) default_id: String,
    pub(super) cards: Vec<PersonaCard>,
}

impl PersonaDoc {
    pub(crate) fn into_value(self) -> io::Result<serde_json::Value> {
        validate_persona_copy(&self)?;
        serde_json::to_value(self).map_err(|_| invalid("群助人人格卡无法保存"))
    }

    fn into_personas(self) -> Personas {
        Personas {
            default_id: Some(self.default_id),
            cards: self.cards,
        }
    }
}

impl Personas {
    pub fn card(&self, id: &str) -> Option<&PersonaCard> {
        self.cards.iter().find(|card| card.id == id)
    }

    pub fn selected(&self) -> io::Result<&PersonaCard> {
        self.default_id
            .as_deref()
            .and_then(|id| self.card(id))
            .ok_or_else(|| invalid("请明确选择一张现有的人格卡"))
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

pub(crate) fn validate_card(card: &PersonaCard) -> io::Result<()> {
    if card.name.trim().is_empty() || card.name.chars().count() > LLM_CARD_NAME_MAX {
        return Err(invalid("人格卡名字不能为空或超过长度限制"));
    }
    if card.content.chars().count() > LLM_CARD_CONTENT_MAX {
        return Err(invalid("人格说明超过长度限制"));
    }
    if card.aliases.len() > LLM_MAX_ALIASES
        || card.aliases.iter().any(|alias| {
            alias.trim().is_empty()
                || alias.chars().count() > LLM_ALIAS_MAX_CHARS
                || alias.chars().any(char::is_control)
        })
    {
        return Err(invalid("人格称呼为空或超过长度限制"));
    }
    if card.depiction.as_ref().is_some_and(|depiction| {
        !super::llm::characters::profiles::valid_id(&depiction.character_id)
    }) {
        return Err(invalid("人格形象引用无效"));
    }
    Ok(())
}

pub(crate) fn validate_persona_copy(doc: &PersonaDoc) -> io::Result<()> {
    if doc.schema != SCHEMA
        || doc.cards.len() > LLM_MAX_CARDS + 1
        || doc
            .cards
            .iter()
            .filter(|card| card.id != BUILTIN_CARD_ID)
            .count()
            > LLM_MAX_CARDS
    {
        return Err(invalid("人格同步内容无效"));
    }
    let mut ids = HashSet::new();
    for card in &doc.cards {
        if !valid_id(&card.id) || !ids.insert(card.id.as_str()) {
            return Err(invalid("人格卡标识无效或重复"));
        }
        validate_card(card)?;
    }
    if !ids.contains(doc.default_id.as_str()) {
        return Err(invalid("请选择一张现有的人格卡"));
    }
    Ok(())
}

pub(crate) fn persona_copy(document: Option<Document>) -> io::Result<PersonaDoc> {
    let document = document.ok_or_else(|| invalid("人格尚未初始化"))?;
    let doc: PersonaDoc =
        serde_json::from_value(document.value).map_err(|_| invalid("群助人人格卡无法读取"))?;
    validate_persona_copy(&doc)?;
    Ok(doc)
}

pub fn load_personas(store: &Store) -> io::Result<(Personas, Option<u64>)> {
    let document = store.read(PERSONA_RECORD)?;
    let revision = document.as_ref().map(|doc| doc.revision);
    Ok((persona_copy(document)?.into_personas(), revision))
}

pub fn default_card(store: &Store) -> io::Result<String> {
    let (personas, _) = load_personas(store)?;
    Ok(personas.selected()?.content.clone())
}

pub(crate) fn initialize_tx(tx: &mut Transaction<'_>, at: u64) -> io::Result<u64> {
    if let Some(document) = tx.read(PERSONA_RECORD)? {
        let revision = document.revision;
        persona_copy(Some(document))?;
        return Ok(revision);
    }
    let document = PersonaDoc {
        schema: SCHEMA,
        revision: 1,
        updated_by: "initialize".into(),
        updated_at: at,
        default_id: BUILTIN_CARD_ID.into(),
        cards: vec![PersonaCard {
            id: BUILTIN_CARD_ID.into(),
            name: "大肥鱼".into(),
            content: super::llm::prompt::DEFAULT_PERSONA.into(),
            aliases: super::config::DEFAULT_ALIASES
                .iter()
                .map(|alias| (*alias).into())
                .collect(),
            depiction: None,
            updated_at: at,
        }],
    };
    validate_persona_copy(&document)?;
    tx.write(PERSONA_RECORD, document.into_value()?)
}

pub fn save_personas(
    store: &Store,
    personas: &Personas,
    expected: Option<u64>,
    writer: &str,
    at: u64,
) -> io::Result<u64> {
    save_personas_checked(
        store,
        personas,
        expected,
        writer,
        at,
        std::sync::Arc::new(|| true),
    )
}

pub(crate) fn save_personas_checked(
    store: &Store,
    personas: &Personas,
    expected: Option<u64>,
    writer: &str,
    at: u64,
    current: super::bot_profile::MutationCheck,
) -> io::Result<u64> {
    let mut cards = personas.cards.clone();
    let selected = personas
        .default_id
        .clone()
        .ok_or_else(|| invalid("请选择默认人格卡"))?;
    let writer = writer.to_string();
    super::bot_profile::mutate_checked(store, current, move |tx| {
        let previous = tx.read(PERSONA_RECORD)?;
        let current = previous.as_ref().map(|doc| doc.revision).unwrap_or(0);
        if expected != Some(current) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                super::store::RevisionConflict {
                    record: "persona",
                    current,
                },
            ));
        }
        let before = persona_copy(previous)?;
        let mut taken = HashSet::new();
        for card in &cards {
            if card.id.is_empty() {
                continue;
            }
            if !before.cards.iter().any(|old| old.id == card.id) || !taken.insert(card.id.clone()) {
                return Err(invalid("人格卡已删除或标识重复，请重新读取"));
            }
        }
        for card in &mut cards {
            if card.id.is_empty() {
                card.id = new_id()?;
                if before.cards.iter().any(|old| old.id == card.id)
                    || !taken.insert(card.id.clone())
                {
                    return Err(io::Error::other("人格卡标识生成冲突，请重试"));
                }
            }
            card.updated_at = match before.cards.iter().find(|old| old.id == card.id) {
                Some(old)
                    if old.name == card.name
                        && old.content == card.content
                        && old.aliases == card.aliases
                        && old.depiction == card.depiction =>
                {
                    old.updated_at
                }
                _ => at,
            };
        }
        let doc = PersonaDoc {
            schema: SCHEMA,
            revision: before
                .revision
                .checked_add(1)
                .ok_or_else(|| invalid("人格版本已耗尽"))?,
            updated_by: writer,
            updated_at: at,
            default_id: selected,
            cards,
        };
        tx.write(PERSONA_RECORD, doc.into_value()?)
    })
}

fn new_id() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("人格卡标识无法生成"))?;
    let mut id = String::with_capacity(34);
    id.push_str("p_");
    use std::fmt::Write;
    for byte in bytes {
        write!(&mut id, "{byte:02x}").expect("formatting into String cannot fail");
    }
    Ok(id)
}
