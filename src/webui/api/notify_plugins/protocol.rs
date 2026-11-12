use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{learning, plugins};

// These are the actions emitted by the deployed plugin editor. Domain commands
// (including trusted import receipts and package contents) are never wire inputs.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Read {
    Overview {},
    InitializePreview {},
    Market {
        #[serde(default)]
        url: String,
    },
    Detail {
        plugin_id: String,
    },
    Source {
        plugin_id: String,
        #[serde(default)]
        character_id: String,
    },
    Selected {
        #[serde(default)]
        plugin_id: String,
        #[serde(default)]
        character_id: String,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        limit: Option<usize>,
    },
    Artwork {
        id: String,
    },
    Designs {
        character_id: String,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        limit: Option<usize>,
    },
    Design {
        id: String,
    },
    Impact {
        plugin_id: String,
    },
    Catalogue(Catalogue),
    Refresh(Catalogue),
    Work {
        plugin_id: String,
        source_id: String,
        work_id: String,
        catalogue_stamp: String,
    },
    Operation {
        operation: learning::OperationKey,
    },
    GalleryTargets {},
    DesignPreview {
        design: Box<plugins::CharacterDesign>,
        #[serde(default)]
        request: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Catalogue {
    pub plugin_id: String,
    #[serde(default)]
    pub source_id: String,
    #[serde(default)]
    pub character_id: String,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub sort: plugins::source::Sort,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Write {
    pub operation: learning::OperationKey,
    pub expected_revision: u64,
    #[serde(flatten)]
    pub action: Action,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Activate {
        expected_config_revision: u64,
    },
    Install(Install),
    Toggle {
        plugin_id: String,
        enabled: bool,
        #[serde(default)]
        impact_hash: Option<String>,
    },
    ImageSettings {
        #[serde(default)]
        plugin_id: ImagePluginId,
        settings: plugins::ImageSettings,
    },
    ResetImageSettings {
        #[serde(default)]
        plugin_id: ImagePluginId,
    },
    Adopt {
        plugin_id: String,
        characters: Vec<plugins::CharacterAdoption>,
    },
    Uninstall {
        plugin_id: String,
        impact_hash: String,
        mode: plugins::Disposition,
        #[serde(default)]
        dispositions: BTreeMap<String, plugins::Disposition>,
    },
    SelectionSave(Selection),
    SelectionDelete {
        id: String,
    },
    DesignSave {
        design: Box<plugins::CharacterDesign>,
    },
    DesignDelete {
        id: String,
    },
    DesignDefault {
        character_id: String,
        #[serde(deserialize_with = "explicit_option")]
        design_id: Option<String>,
    },
    ReferenceBind(ReferenceBind),
    StickerImport(Box<StickerImport>),
    ImportRecover {
        plugin_id: String,
    },
    ImportCancel {
        plugin_id: String,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) enum ImagePluginId {
    #[default]
    #[serde(rename = "image-generation")]
    ImageGeneration,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Install {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub zip_base64: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub url: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub expected_sha256: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub plugin_id: String,
    pub source_id: String,
    pub work_id: String,
    pub catalogue_stamp: String,
    pub work_digest: String,
    #[serde(default)]
    pub roles: Vec<plugins::ArtworkRole>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReferenceBind {
    pub plugin_id: String,
    pub artwork_id: String,
    pub character_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StickerImport {
    pub plugin_id: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub artwork_id: Option<String>,
    pub source_id: String,
    pub work_id: String,
    pub catalogue_stamp: String,
    pub work_digest: String,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub roles: Option<Vec<plugins::ArtworkRole>>,
    pub pack_id: String,
    pub category: String,
    pub name: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub expected_gallery_revision: u64,
}

impl StickerImport {
    pub(super) fn selection(&self) -> Selection {
        Selection {
            plugin_id: self.plugin_id.clone(),
            source_id: self.source_id.clone(),
            work_id: self.work_id.clone(),
            catalogue_stamp: self.catalogue_stamp.clone(),
            work_digest: self.work_digest.clone(),
            roles: self.roles.clone().unwrap_or_default(),
        }
    }
}

fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

fn explicit_option<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

#[cfg(test)]
mod tests;
