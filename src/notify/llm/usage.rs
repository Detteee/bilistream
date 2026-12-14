use super::{complete::Route, memory::Scope, memory_binding::MemoryBinding};
use crate::ai_usage::{
    ContextSnapshot, ModelSnapshot, Omission, Purpose, Scene, SourceCount, Stage, UsageContext,
};

#[derive(Clone)]
struct Capture {
    context: UsageContext,
    sources: Vec<SourceCount>,
    omissions: Vec<Omission>,
}

tokio::task_local! {
    static CONTEXT: Capture;
}

pub(crate) fn context(purpose: Purpose, scope: Scope) -> UsageContext {
    match scope {
        Scope::Group(id) => UsageContext::new(purpose, Scene::QqGroup, Some(&format!("qq:{id}"))),
        Scope::Bilibili(id) => {
            UsageContext::new(purpose, Scene::BiliRoom, Some(&format!("bilibili:{id}")))
        }
        Scope::Direct => UsageContext::new(purpose, Scene::QqDirect, Some("private")),
    }
}

pub(crate) fn scope<Output>(
    context: UsageContext,
    sources: Vec<SourceCount>,
    omissions: Vec<Omission>,
    future: impl std::future::Future<Output = Output>,
) -> impl std::future::Future<Output = Output> {
    CONTEXT.scope(
        Capture {
            context,
            sources,
            omissions,
        },
        future,
    )
}

pub(crate) fn reply_context(previous: Option<&UsageContext>, scope: Scope) -> UsageContext {
    match previous {
        Some(previous) => previous.clone_for_stage(Purpose::Reply, Stage::Initial),
        None => context(Purpose::Reply, scope),
    }
}

pub(crate) fn bind(context: &mut UsageContext, binding: Option<&MemoryBinding>) {
    context.memory_domain_ref =
        binding.map(|binding| crate::notify::assistant_operations::hash_json(&binding.domain));
    context.binding_generation = binding.map(|binding| binding.link_generation);
}

pub(crate) async fn stage<Output>(
    purpose: Purpose,
    stage: Stage,
    future: impl std::future::Future<Output = Output>,
) -> Output {
    let context = CONTEXT
        .try_with(|capture| {
            let prior = &capture.context;
            if prior.purpose == Purpose::Probe || purpose == Purpose::Probe {
                return prior.clone_for_stage(Purpose::Probe, Stage::Probe);
            }
            let stage = match (stage, prior.stage) {
                (Stage::ImageFacts, Stage::LiveView | Stage::VideoView) => prior.stage,
                _ => stage,
            };
            prior.clone_for_stage(purpose, stage)
        })
        .unwrap_or_else(|_| {
            let mut context = UsageContext::new(purpose, Scene::Background, None);
            context.stage = if purpose == Purpose::Probe {
                Stage::Probe
            } else {
                stage
            };
            context
        });
    scope(context, Vec::new(), Vec::new(), future).await
}

pub(crate) async fn fallback<Output>(future: impl std::future::Future<Output = Output>) -> Output {
    match CONTEXT.try_with(Clone::clone) {
        Ok(mut capture) => {
            capture.context.stage = Stage::Fallback;
            CONTEXT.scope(capture, future).await
        }
        Err(_) => future.await,
    }
}

pub(crate) async fn with_omissions<Output>(
    omissions: Vec<Omission>,
    future: impl std::future::Future<Output = Output>,
) -> Output {
    let mut capture = CONTEXT.try_with(Clone::clone).unwrap_or_else(|_| Capture {
        context: UsageContext::new(Purpose::Other, Scene::Background, None),
        sources: Vec::new(),
        omissions: Vec::new(),
    });
    capture.omissions.extend(omissions);
    CONTEXT.scope(capture, future).await
}

pub(crate) fn begin(
    route: &Route,
    body: &serde_json::Value,
    continued: bool,
    images_removed: usize,
) -> crate::ai_usage::Attempt {
    let protocol = match route.protocol {
        crate::notify::config::Protocol::ChatCompletions => {
            crate::ai_usage::Protocol::ChatCompletions
        }
        crate::notify::config::Protocol::Responses => crate::ai_usage::Protocol::Responses,
        crate::notify::config::Protocol::AnthropicMessages => {
            crate::ai_usage::Protocol::AnthropicMessages
        }
    };
    let model = ModelSnapshot::new(
        &route.provider.id,
        &route.model.id,
        protocol,
        u64::from(route.model.context_window),
    );
    let mut snapshot = ContextSnapshot::from_request(protocol, body);
    if images_removed > 0 {
        snapshot.record_omission(Omission {
            kind: crate::ai_usage::OmissionKind::ImagesRemoved,
            items: Some(images_removed.min(u32::MAX as usize) as u32),
            chars: None,
        });
    }
    let mut context = CONTEXT
        .try_with(|capture| {
            if !capture.sources.is_empty() {
                let mut sources = capture.sources.clone();
                sources.extend(
                    snapshot
                        .sources
                        .iter()
                        .filter(|source| {
                            matches!(
                                source.kind,
                                crate::ai_usage::SourceKind::ToolDefinitions
                                    | crate::ai_usage::SourceKind::ToolResults
                            )
                        })
                        .cloned(),
                );
                snapshot.attribute_sources(&sources);
            }
            for omission in &capture.omissions {
                snapshot.record_omission(omission.clone());
            }
            capture.context.clone()
        })
        .unwrap_or_else(|_| UsageContext::new(Purpose::Other, Scene::Background, None));
    if continued && matches!(context.stage, Stage::Initial | Stage::Fallback) {
        context.stage = Stage::ToolContinuation;
    }
    crate::ai_usage::Attempt::begin(context, model, snapshot)
}
