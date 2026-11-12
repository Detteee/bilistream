use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::notify::config::{ImageGeneration, LlmConfig, ModelRoute};
use crate::notify::llm::{
    characters::{assets::Handle, profiles::Profile},
    learning,
};

pub(crate) const IMAGE_PLUGIN: &str = "image-generation";
pub(crate) const MAX_PLUGINS: usize = 16;
pub(crate) const MAX_CHARACTERS: usize = 256;
pub(crate) const MAX_RECORD_BYTES: usize = 16 * 1024;
pub(crate) const MAX_REGISTRY_BYTES: usize = 256 * 1024;
pub(crate) const MAX_SOURCE_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_ARTWORK_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_DESIGN_BYTES: usize = 2 * 1024 * 1024;
pub(crate) const MAX_SOURCE_RECORDS: usize = MAX_PLUGINS * (MAX_CHARACTERS + 1);

pub(crate) fn source_key(plugin: &str, character: &str) -> String {
    format!("ps_{}", learning::hash_json(&(plugin, character)))
}
pub(crate) fn artwork_key(id: &str) -> String {
    format!("pa_{}", learning::hash_json(id))
}
pub(crate) fn design_key(id: &str) -> String {
    format!("pd_{}", learning::hash_json(id))
}
pub(crate) fn default_key(id: &str) -> String {
    format!("pf_{}", learning::hash_json(id))
}
pub(crate) fn artwork_id(source_id: &str, work_id: &str) -> String {
    format!("artwork_{}", learning::hash_json(&(source_id, work_id)))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageSettings {
    #[serde(default)]
    pub planner_routes: Vec<ModelRoute>,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub model_id: String,
    #[serde(default = "default_hourly")]
    pub per_group_hourly: u32,
}

fn default_hourly() -> u32 {
    3
}

impl Default for ImageSettings {
    fn default() -> Self {
        Self {
            planner_routes: Vec::new(),
            provider_id: String::new(),
            model_id: String::new(),
            per_group_hourly: default_hourly(),
        }
    }
}

impl ImageSettings {
    pub(crate) fn validate(&self) -> Result<(), learning::Error> {
        crate::notify::config::validate_model_routes(&self.planner_routes)
            .map_err(|_| learning::Error::Invalid("plugin_image_routes"))?;
        ImageGeneration {
            enabled: false,
            provider_id: self.provider_id.clone(),
            model_id: self.model_id.clone(),
            per_group_hourly: self.per_group_hourly,
        }
        .validate()
        .map_err(|_| learning::Error::Invalid("plugin_image_settings"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageConfiguration {
    pub enabled: bool,
    pub generation: u64,
    pub settings: ImageSettings,
}

impl ImageConfiguration {
    pub(crate) fn from_legacy(config: &LlmConfig) -> Self {
        Self {
            enabled: config.image_generation.enabled,
            generation: 0,
            settings: ImageSettings {
                planner_routes: config.planner_routes.clone(),
                provider_id: config.image_generation.provider_id.clone(),
                model_id: config.image_generation.model_id.clone(),
                per_group_hourly: config.image_generation.per_group_hourly,
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CharacterMember {
    pub character_id: String,
    pub enabled: bool,
    pub deleted: bool,
    pub imported_digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstalledPlugin {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub origin: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub homepage: String,
    pub installed: bool,
    pub enabled: bool,
    pub revision: u64,
    pub generation: u64,
    pub digest: String,
    pub settings: Option<ImageSettings>,
    pub characters: BTreeMap<String, CharacterMember>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginRegistry {
    pub revision: u64,
    pub updated_at: u64,
    pub plugins: BTreeMap<String, InstalledPlugin>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginSource {
    pub plugin_id: String,
    pub character_id: String,
    pub revision: u64,
    pub updated_at: u64,
    pub descriptor: super::source::SourceDescriptor,
    pub profile: Option<Profile>,
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArtworkRole {
    pub character_id: String,
    pub variant: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginImportReceipt {
    pub identity: crate::notify::stickers::plugin::ImportIdentity,
    pub artwork_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdoptedArtwork {
    pub id: String,
    pub source_id: String,
    pub work_id: String,
    pub slug: String,
    pub catalogue_stamp: String,
    pub content_digest: String,
    pub revision: u64,
    pub generation: u64,
    pub updated_at: u64,
    pub plugin_id: Option<String>,
    pub enabled: bool,
    pub deleted: bool,
    pub roles: Vec<ArtworkRole>,
    pub name: String,
    pub description: String,
    pub types: Vec<String>,
    pub tags: Vec<String>,
    pub author: String,
    pub submission_credit: String,
    #[serde(default)]
    pub rights: super::source::Rights,
    pub work_url: String,
    pub original_source_url: String,
    pub preview_url: String,
    pub original_url: String,
    pub license: String,
    pub license_note: String,
    pub reference: Option<Handle>,
    #[serde(default)]
    pub reference_owned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReferencePurpose {
    Identity,
    Style,
    Layout,
    Base,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum DesignReferenceSource {
    Association {
        handle: Handle,
    },
    Artwork {
        artwork_id: String,
        expected_revision: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DesignReference {
    pub id: String,
    pub source: DesignReferenceSource,
    pub purpose: ReferencePurpose,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CharacterDesign {
    pub id: String,
    pub character_id: String,
    pub name: String,
    pub description: String,
    pub provenance: String,
    pub revision: u64,
    pub generation: u64,
    pub updated_at: u64,
    pub plugin_id: Option<String>,
    pub enabled: bool,
    pub deleted: bool,
    pub reference_bindings: Vec<DesignReference>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DesignDefault {
    pub character_id: String,
    pub design_id: Option<String>,
    pub revision: u64,
    pub generation: u64,
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum PluginRecord {
    Registry(PluginRegistry),
    Source(PluginSource),
    Artwork(Box<AdoptedArtwork>),
    Design(CharacterDesign),
    Default(DesignDefault),
}

impl PluginRecord {
    pub(crate) fn key(&self) -> String {
        match self {
            Self::Registry(_) => "plugin_registry".into(),
            Self::Source(source) => source_key(&source.plugin_id, &source.character_id),
            Self::Artwork(artwork) => artwork_key(&artwork.id),
            Self::Design(design) => design_key(&design.id),
            Self::Default(default) => default_key(&default.character_id),
        }
    }
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Registry(_) => "plugin_registry",
            Self::Source(_) => "plugin_source",
            Self::Artwork(_) => "plugin_artwork",
            Self::Design(_) => "character_design",
            Self::Default(_) => "design_default",
        }
    }
    pub(crate) fn revision(&self) -> u64 {
        match self {
            Self::Registry(value) => value.revision,
            Self::Source(value) => value.revision,
            Self::Artwork(value) => value.revision,
            Self::Design(value) => value.revision,
            Self::Default(value) => value.revision,
        }
    }
    pub(crate) fn at(&self) -> u64 {
        match self {
            Self::Registry(value) => value.updated_at,
            Self::Source(value) => value.updated_at,
            Self::Artwork(value) => value.updated_at,
            Self::Design(value) => value.updated_at,
            Self::Default(value) => value.updated_at,
        }
    }
}
