//! Clients for owned anonymous page reads and explicit source probes.

use std::sync::OnceLock;

use super::SEARCH_TIMEOUT;

pub(super) fn client(public_pages: bool) -> Result<reqwest::Client, ()> {
    static PAGES: OnceLock<reqwest::Client> = OnceLock::new();
    static SOURCES: OnceLock<reqwest::Client> = OnceLock::new();
    let slot = if public_pages { &PAGES } else { &SOURCES };
    if let Some(client) = slot.get() {
        return Ok(client.clone());
    }
    // Direct connections bind the resolver's validated destinations to the
    // socket. An ambient proxy must never resolve the page on our behalf.
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(SEARCH_TIMEOUT)
        .timeout(SEARCH_TIMEOUT);
    if public_pages {
        builder = builder.dns_resolver(crate::plugins::http::PublicDns);
    }
    let client = builder.build().map_err(|_| ())?;
    let _ = slot.set(client.clone());
    Ok(client)
}
