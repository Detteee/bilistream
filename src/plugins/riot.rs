use serde::Deserialize;
use std::error::Error;
use std::sync::OnceLock;

/// Spectator-V5 is only ever queried on the JP1 platform.
const SPECTATOR_V5_ACTIVE_GAME_URL: &str =
    "https://jp1.api.riotgames.com/lol/spectator/v5/active-games/by-summoner";
const MAX_GAME_BYTES: usize = 256 * 1024;

/// The Spectator-V5 payload, narrowed to the fields the LOL monitor reads.
#[derive(Deserialize)]
struct CurrentGameInfo {
    #[serde(default)]
    participants: Vec<CurrentGameParticipant>,
}

#[derive(Deserialize)]
struct CurrentGameParticipant {
    #[serde(default, rename = "riotId")]
    riot_id: Option<String>,
}

/// Shared across the monitor's polling loop, which runs once a second by default.
fn spectator_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("Riot HTTP client")
    })
}

/// Riot IDs of every participant in `puuid`'s current game, or `None` when that
/// player is not in one.
pub async fn current_game_riot_ids(
    api_key: &str,
    puuid: &str,
) -> Result<Option<Vec<String>>, Box<dyn Error>> {
    let mut token = reqwest::header::HeaderValue::from_str(api_key)?;
    token.set_sensitive(true);
    current_game(
        spectator_client()
            .get(format!("{}/{}", SPECTATOR_V5_ACTIVE_GAME_URL, puuid))
            .header("X-Riot-Token", token),
    )
    .await
}

async fn current_game(
    request: reqwest::RequestBuilder,
) -> Result<Option<Vec<String>>, Box<dyn Error>> {
    let response = request
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;

    // Riot answers 404 for a player who is not currently in a game.
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("Riot API 返回 HTTP {}", response.status()).into());
    }

    let bytes = super::http::response_bytes_limited(response, MAX_GAME_BYTES).await?;
    let game: CurrentGameInfo = serde_json::from_slice(&bytes)?;
    Ok(Some(
        game.participants
            .into_iter()
            .filter_map(|participant| participant.riot_id)
            .collect(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_riot_ids_and_tolerates_missing_ones() {
        let payload = r#"{
            "gameId": 1,
            "participants": [
                { "puuid": "a", "riotId": "Player#JP1" },
                { "puuid": "b" }
            ]
        }"#;

        let game: CurrentGameInfo = serde_json::from_str(payload).unwrap();
        let ids: Vec<String> = game
            .participants
            .into_iter()
            .filter_map(|participant| participant.riot_id)
            .collect();
        assert_eq!(ids, vec!["Player#JP1".to_string()]);
    }

    #[test]
    fn treats_an_absent_participant_list_as_empty() {
        let game: CurrentGameInfo = serde_json::from_str(r#"{"gameId": 1}"#).unwrap();
        assert!(game.participants.is_empty());
    }

    #[tokio::test]
    async fn actual_responses_preserve_not_playing_and_bound_chunked_bodies() {
        crate::install_crypto_provider();
        let app = axum::Router::new()
            .route(
                "/absent",
                axum::routing::get(|| async { axum::http::StatusCode::NOT_FOUND }),
            )
            .route(
                "/playing",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({"participants":[{"riotId":"Synthetic#JP1"}]}))
                }),
            )
            .route(
                "/oversized",
                axum::routing::get(|| async {
                    axum::body::Body::from_stream(futures_util::stream::iter(
                        (0..5).map(|_| Ok::<_, std::io::Error>(vec![b' '; 64 * 1024])),
                    ))
                }),
            )
            .route(
                "/redirect",
                axum::routing::get(|| async { axum::response::Redirect::temporary("/playing") }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        assert!(
            current_game(spectator_client().get(format!("{base}/absent")))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            current_game(spectator_client().get(format!("{base}/playing")))
                .await
                .unwrap()
                .unwrap(),
            ["Synthetic#JP1"]
        );
        assert!(
            current_game(spectator_client().get(format!("{base}/oversized")))
                .await
                .is_err()
        );
        assert!(
            current_game(spectator_client().get(format!("{base}/redirect")))
                .await
                .is_err()
        );
        server.abort();
    }
}
