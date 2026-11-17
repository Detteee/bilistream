use axum::{
    extract::Path, http::StatusCode, response::IntoResponse, response::Response, Extension, Json,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{Binding, Mutation};
use crate::notify::llm::characters::profiles;
use crate::notify::llm::{knowledge::publication, learned, packs};
use crate::webui::api::notify::llm_api as llm;
use crate::webui::api::notify_character_profiles as character_api;
use crate::webui::api::notify_learned;
use crate::webui::api::notify_resources::{ResourcePermit, ResourceReadPermit};
use crate::webui::api::{notify, notify_assistant, notify_knowledge, notify_publication};

#[derive(Serialize)]
pub(crate) struct Request {
    pub(crate) binding: Option<Binding>,
    #[serde(flatten)]
    pub(crate) operation: Operation,
}

impl<'de> Deserialize<'de> for Request {
    fn deserialize<Deserializer>(deserializer: Deserializer) -> Result<Self, Deserializer::Error>
    where
        Deserializer: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Envelope {
            #[serde(default)]
            binding: Option<Binding>,
            operation: String,
            payload: Value,
        }
        let raw = Envelope::deserialize(deserializer)?;
        let required = match raw.operation.as_str() {
            "providers" | "search" | "decide" => {
                &["expected_revision", "expected_secret_revision"][..]
            }
            "personas" => &["expected_revision"][..],
            _ => &[],
        };
        if required.iter().any(|key| !raw.payload[*key].is_u64()) {
            return Err(serde::de::Error::custom("保存共用设置需要原读取版本"));
        }
        let operation =
            serde_json::from_value(json!({"operation":raw.operation,"payload":raw.payload}))
                .map_err(|_| serde::de::Error::custom("共用设置操作格式无效"))?;
        Ok(Self {
            binding: raw.binding,
            operation,
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "operation",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(crate) enum Operation {
    Settings(Empty),
    KnowledgeList(Empty),
    KnowledgeDocument(Identifier),
    KnowledgePreview(notify_knowledge::PreviewBody),
    MemeList(Empty),
    Packs(Empty),
    Rules(Empty),
    #[serde(rename = "rule_operation")]
    RuleReceipt(crate::notify::assistant_operations::OperationKey),
    RuleSave(crate::notify::assistant_rules::SaveRequest),
    RuleDelete(crate::notify::assistant_rules::DeleteRequest),
    LearnedCatalogue(learned::Query),
    LearnedItem(notify_learned::Identifier),
    #[serde(rename = "learned_operation")]
    LearnedReceipt(crate::notify::assistant_operations::OperationKey),
    LearnedCreate(learned::Create),
    LearnedCommand(learned::Command),
    LearningRuns(crate::notify::llm::learner::storage::Query),
    PublicationPrepare(publication::PrepareRequest),
    #[serde(rename = "publication_operation")]
    PublicationReceipt(crate::notify::assistant_operations::OperationKey),
    PublicationPreview(publication::PreviewRequest),
    Administrators(Empty),
    Characters(Empty),
    #[serde(rename = "character_operation")]
    CharacterReceipt(crate::notify::assistant_operations::OperationKey),
    CharacterCatalogue(profiles::CatalogueQuery),
    CharacterDetail(character_api::Identifier),
    CharacterProfileDeletePreview(profiles::Target),
    PersonaPresets(Empty),
    PersonaPreview(llm::PresetPreviewBody),
    CharacterAsset(Asset),
    CharacterReferenceUploadStatus(character_api::ReferenceUploadStatus),
    CharacterReferenceRead(crate::notify::llm::characters::assets::Handle),
    PluginRead(Box<crate::webui::api::notify_plugins::Read>),
    PluginWrite(crate::webui::api::notify_plugins::Write),
    Config(Config),
    Providers(Box<llm::ProvidersUpdate>),
    Search(Box<llm::SearchUpdate>),
    Decide(Box<llm::DecideUpdate>),
    Personas(Box<llm::PersonasUpdate>),
    PersonaInstall(llm::PresetInstallBody),
    MemberName(llm::MemberNameUpdate),
    MemberDelete(llm::MemberQuery),
    MemoryDelete(llm::MemoryQuery),
    KnowledgeUpload(Upload),
    KnowledgeCreate(notify_knowledge::DocumentBody),
    KnowledgeSave(DocumentSave),
    KnowledgeDelete(Identifier),
    MemeCreate(llm::MemeBody),
    MemeBulk(llm::MemeBulkBody),
    MemeSave(MemeSave),
    MemeDelete(Identifier),
    PackImport(llm::ImportPackBody),
    PublicationCommit(publication::CommitRequest),
    PublicationExport(packs::export::Request),
    AdministratorSave(notify_assistant::AdministratorBody),
    AdministratorDelete(notify_assistant::RemoveAdministratorBody),
    CharacterSave(Box<notify_assistant::CharacterBody>),
    CharacterProfileSave(Box<profiles::SaveRequest>),
    CharacterProfileDelete(profiles::DeleteRequest),
    CharacterReferenceUpload(character_api::ReferenceUpload),
}

impl Operation {
    pub(crate) fn is_read(&self) -> bool {
        matches!(
            self,
            Self::Settings(_)
                | Self::KnowledgeList(_)
                | Self::KnowledgeDocument(_)
                | Self::KnowledgePreview(_)
                | Self::MemeList(_)
                | Self::Packs(_)
                | Self::Rules(_)
                | Self::RuleReceipt(_)
                | Self::LearnedCatalogue(_)
                | Self::LearnedItem(_)
                | Self::LearnedReceipt(_)
                | Self::LearningRuns(_)
                | Self::PublicationPrepare(_)
                | Self::PublicationReceipt(_)
                | Self::PublicationPreview(_)
                | Self::Administrators(_)
                | Self::Characters(_)
                | Self::CharacterReceipt(_)
                | Self::CharacterCatalogue(_)
                | Self::CharacterDetail(_)
                | Self::CharacterProfileDeletePreview(_)
                | Self::PersonaPresets(_)
                | Self::PersonaPreview(_)
                | Self::CharacterAsset(_)
                | Self::CharacterReferenceUploadStatus(_)
                | Self::CharacterReferenceRead(_)
                | Self::PluginRead(_)
        )
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Empty {}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identifier {
    id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Asset {
    file: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Config {
    config: LlmConfig,
    expected_revision: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LlmConfig {
    llm: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Upload {
    query: llm::KnowledgeQuery,
    base64: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentSave {
    id: String,
    body: notify_knowledge::DocumentBody,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemeSave {
    id: String,
    body: llm::MemeBody,
}

pub(super) enum Permit {
    Read(ResourceReadPermit),
    Write(ResourcePermit),
}

impl Permit {
    pub(super) fn admit(read: bool) -> Result<Self, Box<Response>> {
        if read {
            ResourceReadPermit::shared().map(Self::Read)
        } else {
            ResourcePermit::shared().map(Self::Write)
        }
        .map_err(|error| Box::new(error.into_response()))
    }
}

pub(super) async fn execute(auth: Mutation, operation: Operation, permit: Permit) -> Response {
    if !auth.current() {
        return super::changed();
    }
    let store = auth.store();
    let read_auth = Extension(auth.auth());
    match (operation, permit) {
        (Operation::Settings(_), Permit::Read(permit)) => permit.reply(move || {
            match notify::shared_settings_view(&store) {
                Ok(view) => notify::reply(StatusCode::OK, Some(view), ""),
                Err(error) => notify::store_error_reply(error),
            }
        }).await,
        (Operation::KnowledgeList(_), Permit::Read(permit)) => llm::list_llm_knowledge(permit, read_auth).await,
        (Operation::KnowledgeDocument(body), Permit::Read(permit)) => notify_knowledge::get_document(permit, read_auth, Path(body.id)).await,
        (Operation::KnowledgePreview(body), Permit::Read(permit)) => notify_knowledge::shared_preview(permit, auth, body).await,
        (Operation::MemeList(_), Permit::Read(permit)) => llm::list_llm_meme(permit, read_auth).await,
        (Operation::Packs(_), Permit::Read(permit)) => llm::list_llm_packs(permit, read_auth).await,
        (Operation::Rules(_), Permit::Read(permit)) => crate::webui::api::notify_rules::list(permit,auth).await,
        (Operation::RuleReceipt(body), Permit::Read(permit)) => crate::webui::api::notify_rules::operation(permit,auth,body).await,
        (Operation::RuleSave(body), Permit::Write(permit)) => crate::webui::api::notify_rules::save(permit,auth,body).await,
        (Operation::RuleDelete(body), Permit::Write(permit)) => crate::webui::api::notify_rules::delete(permit,auth,body).await,
        (Operation::LearnedCatalogue(body), Permit::Read(permit)) => notify_learned::catalogue(permit,auth,body).await,
        (Operation::LearnedItem(body), Permit::Read(permit)) => notify_learned::item(permit,auth,body).await,
        (Operation::LearnedReceipt(body), Permit::Read(permit)) => notify_learned::operation(permit,auth,body).await,
        (Operation::LearnedCreate(body), Permit::Write(permit)) => notify_learned::create(permit,auth,body).await,
        (Operation::LearnedCommand(body), Permit::Write(permit)) => notify_learned::command(permit,auth,body).await,
        (Operation::LearningRuns(body), Permit::Read(permit)) => crate::webui::api::notify_learning_runs::catalogue(permit,auth,body).await,
        (Operation::PublicationPrepare(body), Permit::Read(permit)) => notify_publication::prepare(permit, read_auth, Json(body)).await,
        (Operation::PublicationReceipt(body), Permit::Read(permit)) => notify_publication::operation(permit, auth, body).await,
        (Operation::PublicationPreview(body), Permit::Read(permit)) => notify_publication::preview(permit, read_auth, Json(body)).await,
        (Operation::Administrators(_), Permit::Read(permit)) => notify_assistant::list_administrators(permit, read_auth).await,
        (Operation::CharacterReceipt(body), Permit::Read(permit)) => character_api::operation(permit,auth,body).await,
        (Operation::Characters(_), Permit::Read(permit)) => notify_assistant::characters(permit, read_auth).await,
        (Operation::CharacterCatalogue(body), Permit::Read(permit)) => character_api::catalogue(permit,auth,body).await,
        (Operation::CharacterDetail(body), Permit::Read(permit)) => character_api::detail(permit,auth,body).await,
        (Operation::CharacterProfileDeletePreview(body), Permit::Read(permit)) => character_api::delete_preview(permit,auth,body).await,
        (Operation::CharacterReferenceUploadStatus(body), Permit::Read(permit)) => character_api::reference_upload_status(permit,auth,body).await,
        (Operation::CharacterReferenceRead(body), Permit::Read(permit)) => character_api::reference_read(permit,auth,body).await,
        (Operation::PluginRead(body), Permit::Read(permit)) => crate::webui::api::notify_plugins::read(permit,auth,*body).await,
        (Operation::PluginWrite(body), Permit::Write(permit)) => crate::webui::api::notify_plugins::write(permit,auth,body).await,
        (Operation::CharacterReferenceUpload(body), Permit::Write(permit)) => character_api::reference_upload(permit,auth,body).await,
        (Operation::PersonaPresets(_), Permit::Read(_permit)) => llm::list_persona_presets().await,
        (Operation::PersonaPreview(body), Permit::Read(_permit)) => llm::preview_persona_preset(Json(body)).await,
        (Operation::CharacterAsset(body), Permit::Read(permit)) => permit.reply(move || {
            let limit = (super::RESPONSE_BYTES - 4096) / 4 * 3;
            let library = crate::notify::stickers::library(&store).ok();
            let allowed = library.as_ref().and_then(|library| library.items.iter().find(|item| item.file == body.file));
            let Some(allowed) = allowed else {
                return notify::reply(StatusCode::NOT_FOUND, None, "没有这张表情包");
            };
            if allowed.bytes > limit as u64 {
                return notify::reply(StatusCode::PAYLOAD_TOO_LARGE, None, "此文件过大，无法作为跨节点预览");
            }
            let Some((bytes, content_type)) = crate::notify::stickers::read(&store, &body.file) else {
                return notify::reply(StatusCode::NOT_FOUND, None, "没有这张表情包");
            };
            if bytes.len() > limit {
                return notify::reply(StatusCode::PAYLOAD_TOO_LARGE, None, "此文件过大，无法作为跨节点预览");
            }
            notify::reply(StatusCode::OK, Some(json!({"content_type":content_type,"base64":base64::engine::general_purpose::STANDARD.encode(bytes)})), "")
        }).await,
        (Operation::Config(body), Permit::Write(permit)) => permit.reply(move || notify::save_shared_config(auth, body.config.llm, body.expected_revision)).await,
        (Operation::Providers(body), Permit::Write(_permit)) => llm::providers_authorized(auth, *body).await,
        (Operation::Search(body), Permit::Write(_permit)) => llm::search_authorized(auth, *body).await,
        (Operation::Decide(body), Permit::Write(_permit)) => llm::decide_authorized(auth, *body).await,
        (Operation::Personas(body), Permit::Write(_permit)) => llm::personas_authorized(auth, *body).await,
        (Operation::PersonaInstall(body), Permit::Write(_permit)) => llm::persona_install_authorized(auth, body).await,
        (Operation::MemberName(body), Permit::Write(_permit)) => llm::member_name_authorized(auth, body).await,
        (Operation::MemberDelete(body), Permit::Write(_permit)) => llm::member_delete_authorized(auth, body).await,
        (Operation::MemoryDelete(body), Permit::Write(_permit)) => llm::memory_delete_authorized(auth, body).await,
        (Operation::KnowledgeUpload(body), Permit::Write(permit)) => {
            let limit = crate::notify::llm::knowledge::MAX_DOC_BYTES;
            if body.base64.len() > limit.div_ceil(3) * 4 {
                return notify::reply(StatusCode::PAYLOAD_TOO_LARGE, None, "知识文档过大");
            }
            let bytes = match base64::engine::general_purpose::STANDARD.decode(body.base64) {
                Ok(bytes) if bytes.len() <= limit => bytes,
                _ => return notify::reply(StatusCode::BAD_REQUEST, None, "知识文档编码无效"),
            };
            llm::knowledge_upload_authorized(permit, auth, body.query, bytes.into()).await
        },
        (Operation::KnowledgeCreate(body), Permit::Write(permit)) => notify_knowledge::create_authorized(permit, auth, body).await,
        (Operation::KnowledgeSave(body), Permit::Write(permit)) => notify_knowledge::save_authorized(permit, auth, body.id, body.body).await,
        (Operation::KnowledgeDelete(body), Permit::Write(permit)) => llm::knowledge_delete_authorized(permit, auth, body.id).await,
        (Operation::MemeCreate(body), Permit::Write(permit)) => llm::meme_create_authorized(permit, auth, body).await,
        (Operation::MemeBulk(body), Permit::Write(permit)) => llm::meme_bulk_authorized(permit, auth, body).await,
        (Operation::MemeSave(body), Permit::Write(permit)) => llm::meme_save_authorized(permit, auth, body.id, body.body).await,
        (Operation::MemeDelete(body), Permit::Write(permit)) => llm::meme_delete_authorized(permit, auth, body.id).await,
        (Operation::PackImport(body), Permit::Write(permit)) => llm::pack_import_authorized(permit, auth, body).await,
        (Operation::PublicationCommit(body), Permit::Write(permit)) => notify_publication::commit_authorized(permit, auth, body).await,
        (Operation::PublicationExport(body), Permit::Write(permit)) => notify_publication::export_shared_authorized(permit, auth, body).await,
        (Operation::AdministratorSave(body), Permit::Write(permit)) => notify_assistant::administrators_authorized(permit, auth, body).await,
        (Operation::AdministratorDelete(body), Permit::Write(permit)) => notify_assistant::remove_administrator_authorized(permit, auth, body).await,
        (Operation::CharacterSave(body), Permit::Write(permit)) => notify_assistant::save_character_authorized(permit, auth, *body).await,
        (Operation::CharacterProfileSave(body), Permit::Write(permit)) => character_api::save(permit,auth,*body).await,
        (Operation::CharacterProfileDelete(body), Permit::Write(permit)) => character_api::delete(permit,auth,body).await,
        _ => notify::reply(StatusCode::BAD_REQUEST, None, "共用设置操作类型不匹配"),
    }
}
