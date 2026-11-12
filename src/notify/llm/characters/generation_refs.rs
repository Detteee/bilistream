use serde::Serialize;

#[derive(Clone, Serialize)]
pub(crate) struct CharacterOption {
    pub id: String,
    pub name: String,
    pub revision: u64,
    pub is_self: bool,
}

#[derive(Clone)]
pub(crate) enum Source {
    Shared { handle: super::assets::Handle },
    Public { url: String, sha256: String },
}

impl Source {
    pub(crate) fn hash(&self) -> &str {
        match self {
            Self::Public { sha256, .. } => sha256,
            Self::Shared { handle } => &handle.sha256,
        }
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct ReferenceOption {
    pub id: String,
    pub character_id: String,
    pub name: String,
    pub variant: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub design: Option<crate::notify::stickers::generated::DesignSource>,
    #[serde(skip)]
    pub source: Source,
}

#[derive(Default, Serialize)]
pub(crate) struct Inventory {
    pub characters: Vec<CharacterOption>,
    pub references: Vec<ReferenceOption>,
}

impl Inventory {
    pub(super) fn push(&mut self, character: &str, name: &str, variant: &str, source: Source) {
        if self.references.len() >= 8
            || self.references.iter().any(|reference| {
                reference.character_id == character
                    && reference.variant == variant
                    && reference.source.hash() == source.hash()
            })
        {
            return;
        }
        self.references.push(ReferenceOption {
            id: format!("role_{}", self.references.len() + 1),
            character_id: character.into(),
            name: name.into(),
            variant: variant.into(),
            purpose: None,
            design: None,
            source,
        });
    }
}
