use std::sync::Arc;

use axum::{extract::FromRequestParts, http::request::Parts, http::HeaderMap, response::Response};

use crate::storage::Store;
use crate::webui::listen::{AuthGeneration, AuthState};

use super::{binding, Binding};

pub(crate) type Current = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Mutation {
    auth: Arc<AuthState>,
    current: Current,
}

impl Mutation {
    pub(crate) fn browser(
        auth: Arc<AuthState>,
        generation: Option<AuthGeneration>,
        headers: HeaderMap,
    ) -> Self {
        let captured = Arc::clone(&auth);
        Self {
            auth,
            current: Arc::new(move || captured.browser_mutation_allowed(&headers, generation)),
        }
    }

    pub(super) fn shared(auth: Arc<AuthState>, expected: Binding, browser: Option<Self>) -> Self {
        let store = Arc::clone(auth.runtime().membership.store());
        Self {
            auth,
            current: Arc::new(move || {
                browser.as_ref().is_none_or(Self::current)
                    && binding(&store).is_ok_and(|current| current == expected)
            }),
        }
    }

    pub(crate) fn current(&self) -> bool {
        (self.current)()
    }

    pub(crate) fn guard(&self) -> Current {
        Arc::clone(&self.current)
    }

    pub(crate) fn store(&self) -> Arc<Store> {
        Arc::clone(self.auth.runtime().membership.store())
    }

    pub(crate) fn runtime(&self) -> &crate::cluster::membership::Runtime {
        self.auth.runtime()
    }

    pub(super) fn auth(&self) -> Arc<AuthState> {
        Arc::clone(&self.auth)
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Mutation {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let auth = parts
            .extensions
            .get::<Arc<AuthState>>()
            .cloned()
            .ok_or_else(super::super::notify::forbidden_origin)?;
        let generation = parts.extensions.get::<AuthGeneration>().copied();
        let authority = Self::browser(auth, generation, parts.headers.clone());
        if authority.current() {
            Ok(authority)
        } else {
            Err(super::super::notify::forbidden_origin())
        }
    }
}
