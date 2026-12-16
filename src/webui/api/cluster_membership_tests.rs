use super::*;
use crate::cluster::membership::{Membership, HOLD_STORE};
use crate::cluster::peer_auth::{
    random_id, set_response_fault, sign_request, verify_response, PeerEndpoint, PeerScope,
    RecognitionAnswer, RecognitionProbe, RecognitionVerdict, ResponseFault, AUTH_SCHEME,
};
use crate::cluster::peer_call::{peer_client, send_to_member};
use crate::storage::Store;
use serde_json::{json, Value};
use std::time::Duration;

struct Node {
    dir: std::path::PathBuf,
    store: Arc<Store>,
    auth: Arc<AuthState>,
    addr: SocketAddr,
    server: Option<tokio::task::JoinHandle<()>>,
}

impl Node {
    async fn new(name: &str, password: Option<&str>) -> Self {
        crate::install_crypto_provider();
        let dir =
            std::env::temp_dir().join(format!("bilistream-cm-{name}-{}", random_id().unwrap()));
        let store = Store::open(dir.join("data"), dir.join("key")).unwrap();
        store.write("config.json", json!({})).unwrap();
        let auth = AuthState::open(store.clone(), password.map(str::to_owned)).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = serve(listener, auth.clone(), None);
        Self {
            dir,
            store,
            auth,
            addr,
            server: Some(server),
        }
    }
    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
    fn membership(&self) -> Membership {
        Membership::new(self.store.clone())
    }
    fn member_id(&self) -> String {
        self.membership()
            .identity()
            .unwrap()
            .public()
            .member_id
            .clone()
    }
    /// A new listener and runtime over the same committed Store: the
    /// in-memory boot nonce, replay cache and driver registry all start over.
    async fn restart(&mut self, password: &str) {
        self.stop_server().await;
        self.auth = AuthState::open(self.store.clone(), Some(password.into())).unwrap();
        let listener = tokio::net::TcpListener::bind(self.addr).await.unwrap();
        self.server = Some(serve(listener, self.auth.clone(), None));
    }

    async fn stop_server(&mut self) {
        if let Some(server) = self.server.take() {
            server.abort();
            let _ = server.await;
        }
        // Aborting axum's accept task closes its listener first; existing
        // connections and already-admitted peer mutations finish separately.
        // Each owns the old AuthState until its signed response is complete.
        // A fixture declared offline must settle all of them before another
        // operation starts or a replacement listener reads the same Store.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while Arc::strong_count(&self.auth) != 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "old peer router still owns admitted work"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if let Some(server) = &self.server {
            server.abort();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn serve(
    listener: tokio::net::TcpListener,
    auth: Arc<AuthState>,
    prefix: Option<&str>,
) -> tokio::task::JoinHandle<()> {
    let app = crate::webui::server::build_app(crate::AppState::new(), auth);
    let app = match prefix {
        Some(prefix) => axum::Router::new().nest(prefix, app),
        None => app,
    };
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    })
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .no_gzip()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn login(node: &Node, password: &str) -> String {
    let response = http()
        .post(format!("{}/api/login", node.url()))
        .json(&json!({ "password": password }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    cookie.split(';').next().unwrap().to_owned()
}

async fn browser(
    node: &Node,
    cookie: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let url = format!("{}{path}", node.url());
    let request = match method {
        "GET" => http().get(url),
        _ => http().post(url).json(&body.unwrap_or(json!({}))),
    };
    let response = request
        .header("cookie", cookie)
        .header("origin", node.url())
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

async fn setup(node: &Node, cookie: &str, create: bool, node_id: &str, priority: i32) {
    setup_at(node, cookie, create, node_id, priority, 0).await;
}

async fn setup_at(
    node: &Node,
    cookie: &str,
    create: bool,
    node_id: &str,
    priority: i32,
    revision: u64,
) {
    let (status, body) = browser(
        node,
        cookie,
        "POST",
        if create {
            "/api/cluster/create"
        } else {
            "/api/cluster/prepare-join"
        },
        Some(json!({
            "operation_id": random_id().unwrap(),
            "expected_local_revision": revision,
            "node_id": node_id,
            "name": node_id.to_uppercase(),
            "api_url": node.url(),
            "priority": priority,
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

async fn wait_completed(node: &Node, cookie: &str, id: &str) -> Value {
    for _ in 0..120 {
        let (status, body) = browser(
            node,
            cookie,
            "GET",
            &format!("/api/cluster/membership/operations/{id}"),
            None,
        )
        .await;
        if status == 200 && body["data"]["phase"] == "completed" {
            return body;
        }
        // Offline-removal cases exercise a real driver with a source-signed
        // policy. Advance only an already-started monotonic fence interval.
        node.auth
            .runtime()
            .advance_fencing_wait_for_test(id, crate::cluster::membership::FENCING_STOP_BOUND_SECS);
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("operation {id} did not complete");
}

async fn add(
    coordinator: &Node,
    cookie: &str,
    target: &Node,
    password: &str,
    revision: u64,
) -> (u16, Value, String) {
    let id = random_id().unwrap();
    let (status, body) = browser(
        coordinator,
        cookie,
        "POST",
        "/api/cluster/membership/operations",
        Some(json!({
            "operation_id": id,
            "expected_revision": revision,
            "kind": "add",
            "target_url": target.url(),
            "target_password": password,
        })),
    )
    .await;
    (status, body, id)
}

/// FINISH delivery is asynchronous; the next operation needs every hold gone.
async fn wait_released(nodes: &[&Node]) {
    for _ in 0..80 {
        if nodes
            .iter()
            .all(|n| n.membership().local().unwrap().hold.is_none())
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("membership hold was not released");
}

fn manifest(node: &Node) -> crate::cluster::membership::Manifest {
    node.membership().manifest().unwrap().unwrap()
}

async fn signed(
    from: &Node,
    to: &crate::cluster::membership::Descriptor,
    route: crate::cluster::peer_auth::RoutePolicy,
    revision: u64,
    scope: PeerScope,
    body: Vec<u8>,
) -> std::io::Result<crate::cluster::peer_auth::PeerResponse> {
    let cluster_id = manifest(from).cluster_id;
    send_to_member(
        &from.membership(),
        &peer_client().unwrap(),
        to,
        &cluster_id,
        revision,
        scope,
        route,
        body,
        Duration::from_secs(5),
    )
    .await
}

#[tokio::test]
async fn bili_sync_uses_authenticated_store_and_only_transfers_changed_domains() {
    let a = Node::new("bili-sync-a", Some("pw-a")).await;
    let cookie = login(&a, "pw-a").await;
    setup(&a, &cookie, true, "a", 10).await;
    a.store
        .write(
            crate::danmaku_bot::policy::RECORD,
            json!({
                "schema":2,"memory_link_generation":0,
                "stamp":{"sequence":1,"writer":"a"},
                "policy":{"enabled":false,"mode":"off","memory_link":null,"talk":37}
            }),
        )
        .unwrap();
    let membership = manifest(&a);
    let member = membership
        .members
        .iter()
        .find(|m| m.node_id == "a")
        .unwrap();
    let response = signed(
        &a,
        member,
        crate::cluster::peer_call::routes::DANMAKU_BOT_HEAD,
        membership.revision,
        PeerScope::Ordinary,
        Vec::new(),
    )
    .await
    .unwrap();
    assert_eq!(response.status, 200);
    let head: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(head["version"], crate::danmaku_bot::PROTOCOL_VERSION);
    assert_eq!(
        head["revisions"][1],
        a.store
            .revision(crate::danmaku_bot::policy::RECORD)
            .unwrap()
            .unwrap()
    );
    let full = signed(
        &a,
        member,
        crate::cluster::peer_call::routes::DANMAKU_BOT_PULL,
        membership.revision,
        PeerScope::Ordinary,
        serde_json::to_vec(&json!({"known":null})).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(full.status, 200);
    let full: Value = serde_json::from_slice(&full.body).unwrap();
    assert_eq!(full["account"]["policy"]["policy"]["talk"], 37);
    let unchanged = signed(
        &a,
        member,
        crate::cluster::peer_call::routes::DANMAKU_BOT_PULL,
        membership.revision,
        PeerScope::Ordinary,
        serde_json::to_vec(&json!({"known":full["head"]})).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(unchanged.status, 200);
    let unchanged: Value = serde_json::from_slice(&unchanged.body).unwrap();
    assert!(unchanged["account"].is_null());
    assert!(unchanged["conversation"].is_null());
    assert!(unchanged["emotes"].is_null());
    let (status, _) = browser(&a, &cookie, "GET", "/api/cluster/v1/danmaku-bot", None).await;
    assert_eq!(
        status, 401,
        "browser sessions cannot read credential copies"
    );
}

#[tokio::test]
async fn three_panels_enroll_and_offline_removal_revokes_every_peer_route() {
    let a = Node::new("a", Some("pw-a")).await;
    let b = Node::new("b", Some("pw-b")).await;
    let mut c = Node::new("c", Some("pw-c")).await;
    let (ca, cb, cc) = (
        login(&a, "pw-a").await,
        login(&b, "pw-b").await,
        login(&c, "pw-c").await,
    );
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    setup(&c, &cc, false, "c", 5).await;

    // Wrong target password: refused without echo, nothing reserved.
    let (status, body, _) = add(&a, &ca, &b, "not-the-password", 1).await;
    assert_eq!(status, 403);
    assert!(!body.to_string().contains("not-the-password"));
    assert_eq!(
        b.membership().local().unwrap().lifecycle,
        Lifecycle::JoinReady
    );

    let (status, body, id) = add(&a, &ca, &b, "pw-b", 1).await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.to_string().contains("pw-b"));
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b]).await;
    // Any enrolled panel may add the next member.
    let (stale, _, _) = add(&b, &cb, &c, "pw-c", 1).await;
    assert_eq!(stale, 409);
    let (status, body, id) = add(&b, &cb, &c, "pw-c", 2).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&b, &cb, &id).await;
    wait_released(&[&a, &b, &c]).await;
    let digest = manifest(&a).digest;
    assert_eq!(manifest(&a).revision, 3);
    for node in [&b, &c] {
        assert_eq!(manifest(node).digest, digest);
        assert_eq!(
            node.membership().local().unwrap().lifecycle,
            Lifecycle::Managed
        );
    }
    let (status, view) = browser(&c, &cc, "GET", "/api/cluster/membership", None).await;
    assert_eq!(status, 200);
    assert_eq!(view["data"]["members"].as_array().unwrap().len(), 3);
    assert!(!view.to_string().contains("private_key"));

    // Changing a recorded operation ID's intent is a conflict.
    let (status, _) = browser(
        &b,
        &cb,
        "POST",
        "/api/cluster/membership/operations",
        Some(json!({
        "operation_id": id, "expected_revision": 2, "kind": "add",
        "target_url": a.url(), "target_password": "x"})),
    )
    .await;
    assert_eq!(status, 409);

    let a_desc = manifest(&a).member(&a.member_id()).unwrap().clone();
    let ok = signed(
        &c,
        &a_desc,
        routes::CAPABILITIES,
        3,
        PeerScope::Ordinary,
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(ok.status, 200);

    // Remove the offline standby with two of three members online.
    seed_fencing_policy(&a, &c);
    c.stop_server().await;
    let c_id = c.member_id();
    let remove = random_id().unwrap();
    let (status, body) = browser(&a, &ca, "POST", "/api/cluster/membership/operations", Some(json!({
        "operation_id": remove, "expected_revision": 3, "kind": "remove", "target_member_id": c_id}))).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &remove).await;
    for node in [&a, &b] {
        let m = manifest(node);
        assert_eq!(m.revision, 4);
        assert!(m.member(&c_id).is_none());
    }

    // The removed node returns believing it is still a member. Every
    // peer-authorized route at every retained node rejects its identity.
    c.restart("pw-c").await;
    let op = a.membership().operation(&remove).unwrap().unwrap();
    for target in [&a, &b] {
        let desc = manifest(target)
            .member(&target.member_id())
            .unwrap()
            .clone();
        for route in [
            routes::HEARTBEAT,
            routes::SELF_CHECK,
            routes::CAPABILITIES,
            routes::EXPORT_CONFIG,
            routes::YT_INDEX,
            routes::APPLY_NODE_MODE,
            routes::HANDOFF,
            routes::SYNC_CONFIG,
            routes::CACHE_MONITOR_STATE,
            routes::APPLY_PUBLIC_STATUS,
            routes::SETTINGS,
            routes::FORWARD,
            routes::DRAIN,
            routes::AUTO_FAILOVER,
            routes::FAILOVER,
            routes::RESTART,
        ] {
            let body = if route.method == "GET" {
                vec![]
            } else {
                b"{}".to_vec()
            };
            for revision in [3, 4] {
                let error = signed(
                    &c,
                    &desc,
                    route,
                    revision,
                    PeerScope::Ordinary,
                    body.clone(),
                )
                .await
                .err()
                .unwrap();
                assert_eq!(
                    error.kind(),
                    std::io::ErrorKind::PermissionDenied,
                    "{}",
                    route.path
                );
            }
        }
        let status = serde_json::to_vec(&StatusRequest {
            intent: op.intent.clone(),
            retry: false,
        })
        .unwrap();
        let error = signed(
            &c,
            &desc,
            routes::STATUS,
            3,
            PeerScope::Operation(remove.clone()),
            status,
        )
        .await
        .err()
        .unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }
    let b_desc = manifest(&b).member(&b.member_id()).unwrap().clone();
    assert_eq!(
        signed(
            &a,
            &b_desc,
            routes::CAPABILITIES,
            4,
            PeerScope::Ordinary,
            vec![]
        )
        .await
        .unwrap()
        .status,
        200
    );

    // Self-removal from the departing panel is coordinated by a retained
    // member; the departing node persists monitors off and enters left.
    wait_released(&[&a, &b]).await;
    let leave = random_id().unwrap();
    let (status, body) = browser(&b, &cb, "POST", "/api/cluster/membership/operations", Some(json!({
        "operation_id": leave, "expected_revision": 4, "kind": "remove", "target_member_id": b.member_id()}))).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["coordinator_node_id"], "a");
    wait_completed(&a, &ca, &leave).await;
    for _ in 0..80 {
        if b.membership().local().unwrap().lifecycle == Lifecycle::Left {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(b.membership().local().unwrap().lifecycle, Lifecycle::Left);
    assert!(crate::cluster::membership::hold_reason(&b.store).is_some());
    let config = b.store.read("config.json").unwrap().unwrap().value;
    assert_eq!(config["cluster"]["enabled"], false);
    assert_eq!(manifest(&a).members.len(), 1);
}

#[tokio::test]
async fn coordinator_restart_resumes_before_and_after_its_decision() {
    let mut a = Node::new("ra", Some("pw-a")).await;
    let b = Node::new("rb", Some("pw-b")).await;
    let (ca, cb) = (login(&a, "pw-a").await, login(&b, "pw-b").await);
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    let (status, body, id) = add(&a, &ca, &b, "pw-b", 1).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b]).await;
    let (me, b_id) = (a.member_id(), b.member_id());
    let update = |priority| Change::UpdateNode {
        target_member_id: b_id.clone(),
        name: "B".into(),
        api_url: b.url(),
        priority,
        execution_role: None,
    };

    // Preparing journaled, nothing sent, then the coordinator restarts.
    let first = random_id().unwrap();
    a.membership()
        .begin(first.clone(), 2, me.clone(), update(3))
        .unwrap();
    a.membership().propose(first.clone(), None).unwrap();
    a.restart("pw-a").await;
    a.auth.runtime().recover().await.unwrap();
    let ca = login(&a, "pw-a").await;
    wait_completed(&a, &ca, &first).await;
    wait_released(&[&a, &b]).await;
    assert_eq!(manifest(&b).member(&b_id).unwrap().priority, 3);

    // Both prepares and COMMIT durable before the restart.
    let second = random_id().unwrap();
    a.membership()
        .begin(second.clone(), 3, me.clone(), update(4))
        .unwrap();
    let proposal = a.membership().propose(second.clone(), None).unwrap();
    let remote = b
        .auth
        .runtime()
        .handle_prepare(&me, proposal.clone())
        .await
        .unwrap();
    let local = a
        .membership()
        .prepare(proposal, || async { Ok(()) })
        .await
        .unwrap();
    a.membership()
        .record_prepare(second.clone(), remote)
        .unwrap();
    a.membership()
        .record_prepare(second.clone(), local)
        .unwrap();
    a.membership()
        .decide(second.clone(), DecisionKind::Commit)
        .unwrap();
    assert!(b.membership().local().unwrap().hold.is_some());
    a.restart("pw-a").await;
    a.auth.runtime().recover().await.unwrap();
    let ca = login(&a, "pw-a").await;
    wait_completed(&a, &ca, &second).await;
    wait_released(&[&a, &b]).await;
    assert_eq!(manifest(&b).digest, manifest(&a).digest);
    assert_eq!(manifest(&b).member(&b_id).unwrap().priority, 4);
    assert!(b.membership().local().unwrap().hold.is_none());

    // FINISH is already durable, then the coordinator restarts before delivery.
    let third = random_id().unwrap();
    a.membership()
        .begin(third.clone(), 4, me.clone(), update(5))
        .unwrap();
    let proposal = a.membership().propose(third.clone(), None).unwrap();
    let remote = b
        .auth
        .runtime()
        .handle_prepare(&me, proposal.clone())
        .await
        .unwrap();
    let local = a
        .membership()
        .prepare(proposal, || async { Ok(()) })
        .await
        .unwrap();
    a.membership()
        .record_prepare(third.clone(), remote)
        .unwrap();
    a.membership().record_prepare(third.clone(), local).unwrap();
    let decision = a
        .membership()
        .decide(third.clone(), DecisionKind::Commit)
        .unwrap();
    let local_installed = a
        .auth
        .runtime()
        .handle_decision(&me, decision.clone(), DecisionKind::Commit)
        .await
        .unwrap()
        .unwrap();
    let remote_installed = b
        .auth
        .runtime()
        .handle_decision(&me, decision, DecisionKind::Commit)
        .await
        .unwrap()
        .unwrap();
    a.membership()
        .record_installed(third.clone(), local_installed)
        .unwrap();
    a.membership()
        .record_installed(third.clone(), remote_installed)
        .unwrap();
    a.membership().decide_finish(third.clone()).unwrap();
    assert!(b.membership().local().unwrap().hold.is_some());
    a.restart("pw-a").await;
    a.auth.runtime().recover().await.unwrap();
    let ca = login(&a, "pw-a").await;
    wait_completed(&a, &ca, &third).await;
    wait_released(&[&a, &b]).await;
    assert_eq!(manifest(&b).member(&b_id).unwrap().priority, 5);
    assert!(b.membership().local().unwrap().hold.is_none());
}

#[tokio::test]
async fn signed_routes_keep_exact_bytes_through_prefix_and_compression() {
    let a = Node::new("sa", Some("pw-a")).await;
    let cookie = login(&a, "pw-a").await;
    setup(&a, &cookie, true, "a", 1).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let prefixed = format!("http://{}/prefix", listener.local_addr().unwrap());
    let _prefix = serve(listener, a.auth.clone(), Some("/prefix"));
    let m = manifest(&a);
    let mut me = m.member(&a.member_id()).unwrap().clone();
    me.api_url = prefixed.clone();
    let reply = signed(
        &a,
        &me,
        routes::CAPABILITIES,
        m.revision,
        PeerScope::Ordinary,
        vec![],
    )
    .await
    .unwrap();
    assert_eq!(reply.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap()["config_sync"],
        2
    );

    // A client asking for gzip still receives the exact signed bytes.
    let identity = a.membership().identity().unwrap();
    let endpoint = PeerEndpoint::parse(&prefixed, true).unwrap();
    let hello = peer_client()
        .unwrap()
        .hello(&endpoint, identity.public())
        .await
        .unwrap();
    let request = sign_request(
        &identity,
        &hello,
        &m.cluster_id,
        m.revision,
        PeerScope::Ordinary,
        routes::CAPABILITIES,
        b"",
    )
    .unwrap();
    let response = http()
        .get(endpoint.route_url(routes::CAPABILITIES.path).unwrap())
        .header("authorization", request.authorization.clone())
        .header("accept-encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert!(response.headers().get("content-encoding").is_none());
    let (status, headers) = (response.status().as_u16(), response.headers().clone());
    let content_type = headers["content-type"].to_str().unwrap().to_owned();
    let body = response.bytes().await.unwrap();
    verify_response(
        &request,
        identity.public(),
        &headers,
        status,
        &content_type,
        &body,
        routes::CAPABILITIES,
    )
    .unwrap();
    // The same layer does compress ordinary responses.
    let browser = http()
        .get(format!("{}/api/auth", a.url()))
        .header("accept-encoding", "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(browser.headers()["content-encoding"], "gzip");

    // A replayed request and a query-string variant are both refused.
    let replay = http()
        .get(endpoint.route_url(routes::CAPABILITIES.path).unwrap())
        .header("authorization", request.authorization.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), 401);
    let fresh = sign_request(
        &identity,
        &hello,
        &m.cluster_id,
        m.revision,
        PeerScope::Ordinary,
        routes::CAPABILITIES,
        b"",
    )
    .unwrap();
    let query = http()
        .get(format!(
            "{}?x=1",
            endpoint.route_url(routes::CAPABILITIES.path).unwrap()
        ))
        .header("authorization", fresh.authorization)
        .send()
        .await
        .unwrap();
    assert_eq!(query.status(), 401);
}

#[tokio::test]
async fn invalid_or_node_authorization_never_reaches_browser_authority() {
    // Passwordless loopback: browser routes are open without credentials.
    let open = Node::new("open", None).await;
    let url = format!("{}/api/cluster/membership", open.url());
    assert_eq!(http().get(&url).send().await.unwrap().status(), 200);
    for value in [
        format!("{AUTH_SCHEME}garbage"),
        "Bearer synthetic-cluster-key-0123456789abcdef".into(),
    ] {
        let response = http()
            .get(&url)
            .header("authorization", value)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
    }
    // Peer-only paths are closed to browsers even without a password.
    for path in [
        "/api/cluster/heartbeat",
        "/api/cluster/v1/operation/prepare",
        "/api/cluster/v1/settings",
        "/api/cluster/v1/membership/recognition",
        "/api/cluster/sync-membership",
    ] {
        let response = http()
            .post(format!("{}{path}", open.url()))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert!(
            matches!(response.status().as_u16(), 401 | 404 | 405),
            "{path} {}",
            response.status()
        );
    }
    let hello = http()
        .post(format!("{}/api/cluster/v1/hello", open.url()))
        .header("authorization", format!("{AUTH_SCHEME}x"))
        .json(&json!({"challenge":"x"}))
        .send()
        .await
        .unwrap();
    assert_eq!(hello.status(), 401);

    // A valid member signature cannot call a browser-only route.
    let a = Node::new("na", Some("pw-a")).await;
    let cookie = login(&a, "pw-a").await;
    setup(&a, &cookie, true, "a", 1).await;
    let m = manifest(&a);
    let identity = a.membership().identity().unwrap();
    let endpoint = PeerEndpoint::parse(&a.url(), true).unwrap();
    let hello = peer_client()
        .unwrap()
        .hello(&endpoint, identity.public())
        .await
        .unwrap();
    for path in ["/api/cluster/membership", "/api/cluster/create"] {
        let route = crate::cluster::peer_auth::RoutePolicy {
            method: "POST",
            path,
            max_request_bytes: 1024,
            max_response_bytes: 4096,
        };
        let request = sign_request(
            &identity,
            &hello,
            &m.cluster_id,
            m.revision,
            PeerScope::Ordinary,
            route,
            b"{}",
        )
        .unwrap();
        let response = http()
            .post(format!("{}{path}", a.url()))
            .header("authorization", request.authorization)
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401, "{path}");
    }
    // Browser cookies never satisfy a peer-only route.
    for route in [routes::HEARTBEAT, routes::HANDOFF] {
        let (status, _) = browser(&a, &cookie, "POST", route.path, Some(json!({}))).await;
        assert_eq!(status, 401, "{}", route.path);
    }
    // Byte caps apply before authentication or parsing.
    let response = http()
        .post(format!("{}/api/cluster/self-check", a.url()))
        .header("authorization", format!("{AUTH_SCHEME}x"))
        .body(vec![b'x'; 4096])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 413);
    // Membership mutations need the panel's own origin.
    let response = http()
        .post(format!("{}/api/cluster/membership/operations", a.url()))
        .header("cookie", &cookie)
        .header("origin", "http://evil.test")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    // Create/join require a configured panel password.
    let (status, body) = browser(
        &open,
        "",
        "POST",
        "/api/cluster/create",
        Some(json!({
        "operation_id": random_id().unwrap(), "expected_local_revision": 0, "node_id": "o",
        "name": "O", "api_url": open.url(), "priority": 0})),
    )
    .await;
    assert_eq!(status, 409, "{body}");
}

#[tokio::test]
async fn durable_join_hold_blocks_monitoring_before_the_cluster_enabled_shortcut() {
    let node = Node::new("hold", Some("pw")).await;
    let cookie = login(&node, "pw").await;
    let mut cfg = crate::test_support::config("hold", 0);
    cfg.cluster.enabled = false;
    let reason = |store: Arc<Store>, cfg: crate::config::Config| {
        HOLD_STORE.scope(store, async move {
            crate::cluster::local_monitoring_allowed(&cfg)
        })
    };
    assert!(reason(node.store.clone(), cfg.clone()).await);
    setup(&node, &cookie, false, "hold", 0).await;
    assert!(!reason(node.store.clone(), cfg.clone()).await);
    // A legacy enabled topology without local state refuses to start, and
    // the monitoring fence stays closed for it regardless.
    let legacy = Node::new("legacy", Some("pw")).await;
    legacy
        .store
        .write("config.json", json!({"cluster": {"enabled": true}}))
        .unwrap();
    let error = legacy.membership().initialize().unwrap_err();
    assert_eq!(
        error.to_string(),
        crate::cluster::membership::LEGACY_TOPOLOGY_ERROR
    );
    assert!(legacy.store.read("cluster-local").unwrap().is_none());
    assert!(!reason(legacy.store.clone(), cfg.clone()).await);
    // A held lifecycle stored by 28a20792 still loads and still blocks.
    legacy
        .store
        .write(
            "cluster-local",
            json!({"version": crate::cluster::membership::PROTOCOL, "lifecycle": "incompatible_held",
                   "descriptor": null, "hold": "incompatible", "reservation": null, "pairing": null,
                   "setup_operation": null, "setup_intent": null, "removed_sources": {}}),
        )
        .unwrap();
    legacy.membership().initialize().unwrap();
    assert_eq!(
        legacy.membership().local().unwrap().lifecycle,
        Lifecycle::IncompatibleHeld
    );
    assert!(!reason(legacy.store.clone(), cfg).await);
}

#[tokio::test]
async fn departing_node_restarts_between_decision_and_finish() {
    let a = Node::new("da", Some("pw-a")).await;
    let mut b = Node::new("db", Some("pw-b")).await;
    let (ca, cb) = (login(&a, "pw-a").await, login(&b, "pw-b").await);
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    let (status, body, id) = add(&a, &ca, &b, "pw-b", 1).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b]).await;

    let (me, b_id) = (a.member_id(), b.member_id());
    let remove = random_id().unwrap();
    let change = Change::Remove {
        target_member_id: b_id,
        replacement_public_member_id: None,
    };
    a.membership()
        .begin(remove.clone(), 2, me.clone(), change)
        .unwrap();
    let proposal = a.membership().propose(remove.clone(), None).unwrap();
    let remote = b
        .auth
        .runtime()
        .handle_prepare(&me, proposal.clone())
        .await
        .unwrap();
    let local = a
        .membership()
        .prepare(proposal, || async { Ok(()) })
        .await
        .unwrap();
    a.membership()
        .record_prepare(remove.clone(), remote)
        .unwrap();
    a.membership()
        .record_prepare(remove.clone(), local)
        .unwrap();
    let decision = a
        .membership()
        .decide(remove.clone(), DecisionKind::Commit)
        .unwrap();
    b.auth
        .runtime()
        .handle_decision(&me, decision, DecisionKind::Commit)
        .await
        .unwrap();
    // Installed without its own membership, still held, awaiting FINISH.
    b.membership().initialize().unwrap();
    assert!(crate::cluster::membership::hold_reason(&b.store).is_some());
    b.restart("pw-b").await;
    a.auth.runtime().recover().await.unwrap();
    wait_completed(&a, &ca, &remove).await;
    for _ in 0..80 {
        if b.membership().local().unwrap().lifecycle == Lifecycle::Left {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(b.membership().local().unwrap().lifecycle, Lifecycle::Left);
    b.membership().initialize().unwrap();
}

#[tokio::test]
async fn lost_reservation_response_replaced_by_proxy_502_recovers_real_pairing() {
    let a = Node::new("proxy-a", Some("pw-a")).await;
    let mut b = Node::new("proxy-b", Some("pw-b")).await;
    let (ca, cb) = (login(&a, "pw-a").await, login(&b, "pw-b").await);
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    b.stop_server().await;
    let listener = tokio::net::TcpListener::bind(b.addr).await.unwrap();
    let app = crate::webui::server::build_app(crate::AppState::new(), b.auth.clone()).layer(
        axum::middleware::from_fn(
            |request: axum::extract::Request, next: axum::middleware::Next| async move {
                let reserve = request.uri().path() == crate::cluster::peer_auth::PAIRING_ROUTE;
                let response = next.run(request).await;
                if reserve && response.status() == StatusCode::OK {
                    (StatusCode::BAD_GATEWAY, "origin reply lost after commit").into_response()
                } else {
                    response
                }
            },
        ),
    );
    b.server = Some(tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    }));
    let id = random_id().unwrap();
    let op = a
        .membership()
        .begin(
            id.clone(),
            1,
            a.member_id(),
            Change::Add {
                target_url: b.url(),
            },
        )
        .unwrap();
    let (_, reservation) = a
        .auth
        .runtime()
        .reserve_remote(&op, "pw-b".into())
        .await
        .unwrap();
    assert!(matches!(reservation, Reservation::Uncertain(_)));
    assert_eq!(
        b.membership().local().unwrap().lifecycle,
        Lifecycle::Pairing
    );
    let journal = a.membership().operation(&id).unwrap().unwrap();
    assert!(!journal.delivered.contains(&b.member_id()));
    assert_eq!(journal.pairing_candidate.unwrap().member_id, b.member_id());
    a.auth.runtime().recover().await.unwrap();
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b]).await;
    assert_eq!(
        b.membership().local().unwrap().lifecycle,
        Lifecycle::Managed
    );
}

#[tokio::test]
async fn retained_completion_keeps_retrying_departed_finish_after_restart() {
    let a = Node::new("cleanup-a", Some("pw-a")).await;
    let mut b = Node::new("cleanup-b", Some("pw-b")).await;
    let (ca, cb) = (login(&a, "pw-a").await, login(&b, "pw-b").await);
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    let (_, _, add_id) = add(&a, &ca, &b, "pw-b", 1).await;
    wait_completed(&a, &ca, &add_id).await;
    wait_released(&[&a, &b]).await;
    let id = random_id().unwrap();
    a.membership()
        .begin(
            id.clone(),
            2,
            a.member_id(),
            Change::Remove {
                target_member_id: b.member_id(),
                replacement_public_member_id: None,
            },
        )
        .unwrap();
    let proposal = a.membership().propose(id.clone(), None).unwrap();
    for node in [&a, &b] {
        let receipt = node
            .auth
            .runtime()
            .handle_prepare(&a.member_id(), proposal.clone())
            .await
            .unwrap();
        a.membership().record_prepare(id.clone(), receipt).unwrap();
    }
    let decision = a
        .membership()
        .decide(id.clone(), DecisionKind::Commit)
        .unwrap();
    for node in [&a, &b] {
        let receipt = node
            .auth
            .runtime()
            .handle_decision(&a.member_id(), decision.clone(), DecisionKind::Commit)
            .await
            .unwrap()
            .unwrap();
        a.membership()
            .record_installed(id.clone(), receipt)
            .unwrap();
    }
    let finish = a.membership().decide_finish(id.clone()).unwrap();
    a.membership().apply_finish(finish).unwrap();
    a.membership().delivered(id.clone(), a.member_id()).unwrap();
    let before = a.membership().operation(&id).unwrap().unwrap();
    assert!(before.terminal() && before.finished_locally && before.cleanup_pending());
    assert!(before.status().pending_node_ids.is_empty());
    assert_eq!(before.status().cleanup_pending_node_ids, vec!["b"]);
    b.restart("pw-b").await;
    // Removed ordinary and STATUS authority is still forbidden. Recovery is
    // the retained coordinator pushing this exact final proof from its queue.
    let target = manifest(&a).member(&a.member_id()).unwrap().clone();
    assert!(signed(
        &b,
        &target,
        routes::STATUS,
        2,
        PeerScope::Operation(id.clone()),
        serde_json::to_vec(&StatusRequest {
            intent: before.intent,
            retry: true
        })
        .unwrap()
    )
    .await
    .is_err());
    a.auth.runtime().recover().await.unwrap();
    for _ in 0..80 {
        if !a
            .membership()
            .operation(&id)
            .unwrap()
            .unwrap()
            .cleanup_pending()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(b.membership().local().unwrap().lifecycle, Lifecycle::Left);
    assert!(!a
        .membership()
        .operation(&id)
        .unwrap()
        .unwrap()
        .cleanup_pending());
}

#[tokio::test]
async fn final_member_remove_through_browser_is_durable_and_idempotent() {
    let mut a = Node::new("dissolve", Some("pw-a")).await;
    let ca = login(&a, "pw-a").await;
    setup(&a, &ca, true, "a", 10).await;
    enable_monitors(&a.store);
    let id = random_id().unwrap();
    let request = json!({"operation_id": id, "expected_revision": 1, "kind": "remove", "target_member_id": a.member_id()});
    let (status, body) = browser(
        &a,
        &ca,
        "POST",
        "/api/cluster/membership/operations",
        Some(request.clone()),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    assert!(monitors_and_peers_cleared(
        &a.store.read("config.json").unwrap().unwrap().value
    ));
    a.restart("pw-a").await;
    let ca = login(&a, "pw-a").await;
    let (status, body) = browser(
        &a,
        &ca,
        "POST",
        "/api/cluster/membership/operations",
        Some(request),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["data"]["phase"], "completed");
    assert_eq!(a.membership().local().unwrap().lifecycle, Lifecycle::Left);
}

#[tokio::test]
async fn offline_removal_requires_policy_and_restarts_full_monotonic_wait() {
    let (a, b, mut c, _, _, _) = enrolled("fence-wait").await;
    let id = random_id().unwrap();
    a.membership()
        .begin(
            id.clone(),
            3,
            a.member_id(),
            Change::Remove {
                target_member_id: c.member_id(),
                replacement_public_member_id: None,
            },
        )
        .unwrap();
    let proposal = a.membership().propose(id.clone(), None).unwrap();
    for node in [&a, &b] {
        let receipt = node
            .auth
            .runtime()
            .handle_prepare(&a.member_id(), proposal.clone())
            .await
            .unwrap();
        a.membership().record_prepare(id.clone(), receipt).unwrap();
    }
    let decision = a
        .membership()
        .decide(id.clone(), DecisionKind::Commit)
        .unwrap();
    // Capability is learned while the source is still in the current manifest.
    let policy = crate::cluster::membership::FencingPolicy::issue(&c.store).unwrap();
    c.stop_server().await;
    for node in [&a, &b] {
        let receipt = node
            .auth
            .runtime()
            .handle_decision(&a.member_id(), decision.clone(), DecisionKind::Commit)
            .await
            .unwrap()
            .unwrap();
        a.membership()
            .record_installed(id.clone(), receipt)
            .unwrap();
    }
    a.auth.runtime().drive_once_for_test(&id).await.unwrap();
    assert!(a
        .membership()
        .operation(&id)
        .unwrap()
        .unwrap()
        .finish
        .is_none());
    assert!(!a.auth.runtime().advance_fencing_wait_for_test(&id, 180));
    // Seed the independently verified policy that an online preflight normally
    // caches; the source has already been removed from current authority.
    let mut journal = a.store.read("cluster-operations").unwrap().unwrap().value;
    journal["fencing_policies"][c.member_id()] = serde_json::to_value(policy).unwrap();
    a.store.write("cluster-operations", journal).unwrap();
    a.auth.runtime().drive_once_for_test(&id).await.unwrap();
    assert!(a.auth.runtime().advance_fencing_wait_for_test(&id, 180));
    let restarted = Runtime::new(
        a.membership(),
        Arc::new(crate::cluster::peer_auth::PeerClient::new(Duration::from_secs(2)).unwrap()),
        Arc::new(|| Box::pin(async { Ok(()) })),
    );
    restarted.drive_once_for_test(&id).await.unwrap();
    assert!(a
        .membership()
        .operation(&id)
        .unwrap()
        .unwrap()
        .finish
        .is_none());
    assert!(restarted.advance_fencing_wait_for_test(&id, 180));
    restarted.drive_once_for_test(&id).await.unwrap();
    let completed = a.membership().operation(&id).unwrap().unwrap();
    assert!(completed.finish.is_some());
    assert!(!completed.finished_locally); // FINISH still must be delivered.
}

#[tokio::test]
async fn each_panel_can_edit_and_a_left_node_reenrolls_under_the_same_node_id() {
    let a = Node::new("ea", Some("pw-a")).await;
    let b = Node::new("eb", Some("pw-b")).await;
    let c = Node::new("ec", Some("pw-c")).await;
    let (ca, cb, cc) = (
        login(&a, "pw-a").await,
        login(&b, "pw-b").await,
        login(&c, "pw-c").await,
    );
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    setup(&c, &cc, false, "c", 5).await;

    let (status, body, first) = add(&a, &ca, &b, "pw-b", 1).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &first).await;
    wait_released(&[&a, &b]).await;
    // The same operation id is a continuation, not a second enrollment.
    let (status, body) = browser(
        &a,
        &ca,
        "POST",
        "/api/cluster/membership/operations",
        Some(json!({
            "operation_id": first,
            "expected_revision": 1,
            "kind": "add",
            "target_url": b.url(),
            "target_password": "pw-b",
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(!body.to_string().contains("pw-b"));
    assert_eq!(manifest(&a).members.len(), 2);

    let (status, body, id) = add(&b, &cb, &c, "pw-c", 2).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&b, &cb, &id).await;
    wait_released(&[&a, &b, &c]).await;

    let public = random_id().unwrap();
    let (status, body) = browser(
        &c,
        &cc,
        "POST",
        "/api/cluster/membership/operations",
        Some(json!({
            "operation_id": public,
            "expected_revision": 3,
            "kind": "set_public_node",
            "public_member_id": c.member_id(),
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&c, &cc, &public).await;
    wait_released(&[&a, &b, &c]).await;
    assert_eq!(
        manifest(&a).public_member_id.as_deref(),
        Some(c.member_id().as_str())
    );
    for node in [&a, &b, &c] {
        let config = node.store.read("config.json").unwrap().unwrap().value;
        assert_eq!(config["cluster"]["public_status"]["node_id"], "c");
        assert_eq!(manifest(node).digest, manifest(&a).digest);
    }

    let old_b = b.member_id();
    let leave = random_id().unwrap();
    let (status, body) = browser(
        &b,
        &cb,
        "POST",
        "/api/cluster/membership/operations",
        Some(json!({
            "operation_id": leave,
            "expected_revision": 4,
            "kind": "remove",
            "target_member_id": old_b,
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &leave).await;
    for _ in 0..80 {
        if b.membership().local().unwrap().lifecycle == Lifecycle::Left {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(b.membership().local().unwrap().lifecycle, Lifecycle::Left);
    assert_eq!(b.member_id(), old_b);
    let a_desc = manifest(&a).member(&a.member_id()).unwrap().clone();
    let rejected = signed(
        &b,
        &a_desc,
        routes::CAPABILITIES,
        manifest(&a).revision,
        PeerScope::Ordinary,
        vec![],
    )
    .await
    .err()
    .unwrap();
    assert_eq!(rejected.kind(), std::io::ErrorKind::PermissionDenied);

    let (status, view) = browser(&b, &cb, "GET", "/api/cluster/membership", None).await;
    assert_eq!(status, 200, "{view}");
    let (status, body) = browser(
        &b,
        &cb,
        "POST",
        "/api/cluster/prepare-join",
        Some(json!({
            "operation_id": random_id().unwrap(),
            "expected_local_revision": view["data"]["local_revision"],
            "node_id": "b",
            "name": "B",
            "api_url": b.url(),
            "priority": 7,
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let rejoined = b.member_id();
    assert_ne!(rejoined, old_b);
    let revision = manifest(&a).revision;
    let (status, body, id) = add(&a, &ca, &b, "pw-b", revision).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b]).await;
    assert!(manifest(&a).member(&old_b).is_none());
    assert_eq!(manifest(&a).member(&rejoined).unwrap().node_id, "b");
    let desc = manifest(&a).member(&a.member_id()).unwrap().clone();
    assert_eq!(
        signed(
            &b,
            &desc,
            routes::CAPABILITIES,
            manifest(&a).revision,
            PeerScope::Ordinary,
            vec![],
        )
        .await
        .unwrap()
        .status,
        200
    );
}

async fn enrolled(tag: &str) -> (Node, Node, Node, String, String, String) {
    let a = Node::new(&format!("{tag}-a"), Some("pw-a")).await;
    let b = Node::new(&format!("{tag}-b"), Some("pw-b")).await;
    let c = Node::new(&format!("{tag}-c"), Some("pw-c")).await;
    let (ca, cb, cc) = (
        login(&a, "pw-a").await,
        login(&b, "pw-b").await,
        login(&c, "pw-c").await,
    );
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    setup(&c, &cc, false, "c", 5).await;
    let (status, body, id) = add(&a, &ca, &b, "pw-b", 1).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b]).await;
    let (status, body, id) = add(&b, &cb, &c, "pw-c", 2).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&b, &cb, &id).await;
    wait_released(&[&a, &b, &c]).await;
    (a, b, c, ca, cb, cc)
}

/// Remove `c` while it is offline, then bring it back still believing it is a member.
async fn remove_offline_standby(a: &Node, b: &Node, c: &mut Node, cookie: &str) -> String {
    let removed = c.member_id();
    seed_fencing_policy(a, c);
    c.stop_server().await;
    let revision = manifest(a).revision;
    let remove = random_id().unwrap();
    let (status, body) = browser(
        a,
        cookie,
        "POST",
        "/api/cluster/membership/operations",
        Some(json!({
            "operation_id": remove,
            "expected_revision": revision,
            "kind": "remove",
            "target_member_id": removed,
        })),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    wait_completed(a, cookie, &remove).await;
    wait_released(&[a, b]).await;
    assert!(manifest(a).member(&removed).is_none());
    assert!(manifest(b).member(&removed).is_none());
    // The operation can report completed while its driver task is still
    // finishing deliveries. Restarting c before the driver stops let a late
    // delivery reach the restarted node (the flaky case Clerk confirmed).
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while a.auth.runtime().driver_running(&remove) {
        assert!(
            std::time::Instant::now() < deadline,
            "the remove driver did not stop"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    c.restart("pw-c").await;
    removed
}

fn seed_fencing_policy(coordinator: &Node, source: &Node) {
    let policy = crate::cluster::membership::FencingPolicy::issue(&source.store).unwrap();
    coordinator
        .membership()
        .remember_fencing_policy(
            source.membership().identity().unwrap().public().clone(),
            policy,
        )
        .unwrap();
}

async fn leave(node: &Node, cookie: &str) -> (u16, Value) {
    browser(
        node,
        cookie,
        "POST",
        "/api/cluster/membership/leave",
        Some(json!({})),
    )
    .await
}

fn durable(node: &Node) -> Value {
    json!({
        "local": node.store.read("cluster-local").unwrap().unwrap().value,
        "manifest": node.store.read("cluster-membership").unwrap().unwrap().value,
        "config": node.store.read("config.json").unwrap().unwrap().value,
        "channels": node.store.read("channels.json").unwrap().map(|doc| doc.value),
        "password": node.store.revision("webui-password").unwrap(),
        "member_id": node.store.read("cluster-identity").unwrap().unwrap().value["member_id"],
    })
}

fn enable_monitors(store: &Store) {
    let mut config = store.read("config.json").unwrap().unwrap().value;
    config["enable_youtube_monitor"] = json!(true);
    config["enable_twitch_monitor"] = json!(true);
    for (section, field) in [
        ("youtube", "enable_monitor"),
        ("twitch", "enable_monitor"),
        ("niconico", "enable_monitor"),
        ("priority_channel", "enabled"),
        ("priority_channel", "auto_restart"),
        ("bililive", "enable_danmaku_command"),
    ] {
        if !config[section].is_object() {
            config[section] = json!({});
        }
        config[section][field] = json!(true);
    }
    store.write("config.json", config).unwrap();
}

fn monitors_and_peers_cleared(config: &Value) -> bool {
    config["enable_youtube_monitor"] == false
        && config["enable_twitch_monitor"] == false
        && config["youtube"]["enable_monitor"] == false
        && config["twitch"]["enable_monitor"] == false
        && config["niconico"]["enable_monitor"] == false
        && config["priority_channel"]["enabled"] == false
        && config["priority_channel"]["auto_restart"] == false
        && config["bililive"]["enable_danmaku_command"] == false
        && config["cluster"]["enabled"] == false
        && config["cluster"]["peers"] == json!([])
}

struct FaultGuard(String);
impl Drop for FaultGuard {
    fn drop(&mut self) {
        set_response_fault(&self.0, None);
    }
}

#[tokio::test]
async fn removed_standby_leaves_only_after_every_retained_node_rejects_its_key() {
    let a = Node::new("leave-a", Some("pw-a")).await;
    let b = Node::new("leave-b", Some("pw-b")).await;
    let mut c = Node::new("leave-c", Some("pw-c")).await;
    let (ca, cb, cc) = (
        login(&a, "pw-a").await,
        login(&b, "pw-b").await,
        login(&c, "pw-c").await,
    );
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    setup(&c, &cc, false, "c", 5).await;
    let (status, body, id) = add(&a, &ca, &b, "pw-b", 1).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b]).await;
    let (status, body, id) = add(&a, &ca, &c, "pw-c", 2).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b, &c]).await;

    let old_c = remove_offline_standby(&a, &b, &mut c, &ca).await;
    let cc = login(&c, "pw-c").await;
    assert_eq!(
        c.membership().local().unwrap().lifecycle,
        Lifecycle::Managed
    );
    assert_eq!(c.member_id(), old_c);
    assert!(manifest(&c).member(&old_c).is_some());
    enable_monitors(&c.store);
    c.store
        .write("channels.json", json!([{"name": "示例频道 001"}]))
        .unwrap();
    let password = c.store.revision("webui-password").unwrap();
    let channels = c.store.read("channels.json").unwrap().unwrap().value;

    // A hold blocks the button before any departure.
    let mut held = c.store.read("cluster-local").unwrap().unwrap().value;
    held["hold"] = json!("maintenance");
    c.store.write("cluster-local", held).unwrap();
    let (status, body) = leave(&c, &cc).await;
    assert_eq!(status, 409, "{body}");
    assert!(body["message"]
        .as_str()
        .unwrap_or_default()
        .contains("维护"));
    assert_eq!(
        c.membership().local().unwrap().lifecycle,
        Lifecycle::Managed
    );
    assert_eq!(
        c.store.read("config.json").unwrap().unwrap().value["enable_youtube_monitor"],
        true
    );

    let mut held = c.store.read("cluster-local").unwrap().unwrap().value;
    held["hold"] = Value::Null;
    c.store.write("cluster-local", held).unwrap();

    let a_desc = manifest(&a).member(&a.member_id()).unwrap().clone();
    let stale = manifest(&c).revision;
    assert!(stale < manifest(&a).revision);
    let identity = c.membership().identity().unwrap();
    let probe = RecognitionProbe {
        cluster_id: manifest(&c).cluster_id.clone(),
        member_id: identity.public().member_id.clone(),
        public_key: identity.public().public_key.clone(),
    };
    let retained_before = a.store.revision("cluster-membership").unwrap();
    // The caller's stored revision is stale. Ordinary routes still reject it;
    // the probe must not.
    let response = signed(
        &c,
        &a_desc,
        routes::RECOGNITION,
        999,
        PeerScope::Ordinary,
        serde_json::to_vec(&probe).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    assert!(!response
        .body
        .windows(11)
        .any(|window| window == b"private_key"));
    let answer: RecognitionAnswer = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(answer.verdict, RecognitionVerdict::Absent);
    assert_eq!(answer.member_id, old_c);
    answer.verify(&a_desc.identity()).unwrap();
    let mut forged = answer.clone();
    forged.verdict = RecognitionVerdict::Present;
    assert!(forged.verify(&a_desc.identity()).is_err());
    assert_eq!(
        a.store.revision("cluster-membership").unwrap(),
        retained_before
    );
    for revision in [stale, manifest(&a).revision] {
        let error = signed(
            &c,
            &a_desc,
            routes::HEARTBEAT,
            revision,
            PeerScope::Ordinary,
            b"{}".to_vec(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
    }

    let (status, body) = leave(&c, &cc).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(c.membership().local().unwrap().lifecycle, Lifecycle::Left);
    assert_eq!(
        c.membership().local().unwrap().hold.as_deref(),
        Some("left")
    );
    assert!(crate::cluster::membership::hold_reason(&c.store).is_some());
    assert!(crate::cluster::membership::trust_snapshot(&c.store).is_err());
    let config = c.store.read("config.json").unwrap().unwrap().value;
    assert!(monitors_and_peers_cleared(&config), "{config}");
    assert_eq!(
        c.store.read("channels.json").unwrap().unwrap().value,
        channels
    );
    assert_eq!(c.store.revision("webui-password").unwrap(), password);
    assert_eq!(c.member_id(), old_c);
    assert_eq!(
        a.store.revision("cluster-membership").unwrap(),
        retained_before
    );
    let (status, view) = browser(&c, &cc, "GET", "/api/cluster/membership", None).await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["data"]["lifecycle"], "left");
    assert!(view["data"]["members"].as_array().unwrap().is_empty());

    let local_revision = c
        .store
        .revision(crate::cluster::membership::LOCAL_RECORD)
        .unwrap()
        .unwrap();
    setup_at(&c, &cc, false, "c", 5, local_revision).await;
    assert_eq!(
        c.membership().local().unwrap().lifecycle,
        Lifecycle::JoinReady
    );
    let rejoined = c.member_id();
    assert_ne!(rejoined, old_c);
    let (status, body, id) = add(&a, &ca, &c, "pw-c", manifest(&a).revision).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b, &c]).await;
    assert!(manifest(&a).member(&old_c).is_none());
    assert_eq!(manifest(&a).member(&rejoined).unwrap().node_id, "c");
    assert_eq!(
        c.store.read("channels.json").unwrap().unwrap().value,
        channels
    );
    assert_eq!(c.store.revision("webui-password").unwrap(), password);
}

#[tokio::test]
async fn removed_standby_does_not_leave_when_a_retained_node_is_down() {
    let mut a = Node::new("down-a", Some("pw-a")).await;
    let b = Node::new("down-b", Some("pw-b")).await;
    let mut c = Node::new("down-c", Some("pw-c")).await;
    let ca = login(&a, "pw-a").await;
    let cb = login(&b, "pw-b").await;
    let cc = login(&c, "pw-c").await;
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    setup(&c, &cc, false, "c", 5).await;
    let (status, body, id) = add(&a, &ca, &b, "pw-b", 1).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b]).await;
    let (status, body, id) = add(&a, &ca, &c, "pw-c", 2).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b, &c]).await;
    remove_offline_standby(&a, &b, &mut c, &ca).await;
    let cc = login(&c, "pw-c").await;
    enable_monitors(&c.store);
    let before = durable(&c);
    a.stop_server().await;
    let (status, body) = leave(&c, &cc).await;
    assert_eq!(status, 409, "{body}");
    let message = body["message"].as_str().unwrap_or_default();
    assert!(
        message.contains('a') && message.contains("没有确认"),
        "{message}"
    );
    assert_eq!(durable(&c), before);
    assert_eq!(
        c.membership().local().unwrap().lifecycle,
        Lifecycle::Managed
    );
}

#[tokio::test]
async fn a_node_still_in_the_other_manifests_cannot_leave() {
    let (a, b, c, _ca, _cb, cc) = enrolled("stay").await;
    enable_monitors(&c.store);
    let before = durable(&c);
    let (status, body) = leave(&c, &cc).await;
    assert_eq!(status, 409, "{body}");
    let message = body["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("仍承认") && message.contains("移除"),
        "{message}"
    );
    assert_eq!(durable(&c), before);
    assert_eq!(
        c.membership().local().unwrap().lifecycle,
        Lifecycle::Managed
    );
    assert_eq!(manifest(&a).members.len(), 3);
    assert_eq!(manifest(&b).members.len(), 3);
}

#[tokio::test]
async fn tampered_or_unsigned_absence_answer_does_not_leave() {
    let a = Node::new("bad-a", Some("pw-a")).await;
    let b = Node::new("bad-b", Some("pw-b")).await;
    let mut c = Node::new("bad-c", Some("pw-c")).await;
    let ca = login(&a, "pw-a").await;
    let cb = login(&b, "pw-b").await;
    let cc = login(&c, "pw-c").await;
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    setup(&c, &cc, false, "c", 5).await;
    let (status, body, id) = add(&a, &ca, &b, "pw-b", 1).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b]).await;
    let (status, body, id) = add(&a, &ca, &c, "pw-c", 2).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b, &c]).await;
    remove_offline_standby(&a, &b, &mut c, &ca).await;
    let cc = login(&c, "pw-c").await;
    enable_monitors(&c.store);
    let before = durable(&c);
    let endpoint = a.url();
    let _guard = FaultGuard(endpoint.clone());
    for fault in [ResponseFault::Unsigned, ResponseFault::TamperBody] {
        set_response_fault(&endpoint, Some(fault));
        let (status, body) = leave(&c, &cc).await;
        assert_eq!(status, 409, "{fault:?} {body}");
        let message = body["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("没有确认") && message.contains('a'),
            "{message}"
        );
        assert!(!message.contains("仍承认"), "{message}");
        assert_eq!(durable(&c), before, "{fault:?}");
        assert_eq!(
            c.membership().local().unwrap().lifecycle,
            Lifecycle::Managed
        );
    }
}

/// ny/ca bug, end to end over real signed transport. `b` (non-holder)
/// forwards the panel's watch-only save (two manual entries) to `a`:
/// `SignedLink::forward` signs it, the real router admits and verifies it on
/// `a`, and `b` verifies the signed answer.
///
/// Root cause pinned first: the old route (`PUT` on the openid path) cannot
/// be signed at all, so `sign_request` refused every forward on the sender
/// before anything was sent, and the panel saw "unreachable".
///
/// Then: (1) the real `build_app` router routes the POST into
/// `peer_credentials_save` (its answer is signed; in this test process the
/// handler's store is the unit global store, not a member, so it answers
/// 403, which must surface as `credentials_holder_refused` 403); (2) the same
/// admission middleware in front of `serve_forward` on `a`'s own store
/// commits the list with both manual entries; (3) every failure kind (stale
/// revision, unknown holder, oversize body, unsigned and tampered answers,
/// stopped holder) keeps its code and writes one value-free warn line.
#[tokio::test]
async fn a_forwarded_watch_save_is_signed_admitted_and_committed_end_to_end() {
    use crate::notify::credentials::{CredentialSave, SaveError};
    use crate::notify::openid_sync::{PeerLink, SignedLink};
    let _state = crate::cluster::tests::ClusterStateGuard::new();
    let mut a = Node::new("nf-a", Some("pw-a")).await;
    let b = Node::new("nf-b", Some("pw-b")).await;
    let (ca, cb) = (login(&a, "pw-a").await, login(&b, "pw-b").await);
    setup(&a, &ca, true, "a", 10).await;
    setup(&b, &cb, false, "b", 7).await;
    let (status, body, id) = add(&a, &ca, &b, "pw-b", 1).await;
    assert_eq!(status, 200, "{body}");
    wait_completed(&a, &ca, &id).await;
    wait_released(&[&a, &b]).await;
    let revision = manifest(&b).revision;
    let mut current_peer =
        crate::cluster::empty_node("a", "a", &a.url(), 0, false, crate::storage::now());
    current_peer.notify_bot_profile_sync_version =
        Some(crate::notify::bot_profile::SUPPORTED_SCHEMA);
    crate::cluster::cluster_state_write()
        .nodes
        .insert("a".into(), current_peer);
    let link = SignedLink::new(b.store.clone(), "b".into());
    let save: CredentialSave = serde_json::from_value(json!({
        "watch": {"base_revision": 0, "enabled": true, "channels": [
            {"kind": "manual", "name": "SyntheticManualOne",
             "platforms": {"youtube": "UCsyntheticManualOne000001"}},
            {"kind": "manual", "name": "SyntheticManualTwo",
             "platforms": {"twitch": "synthetic_manual_two", "niconico": "user-synthetic-2"}}
        ]}
    }))
    .unwrap();
    let body = serde_json::to_vec(&save).unwrap();

    // Root cause: the deployed route could not be signed.
    let old_put = crate::cluster::peer_auth::RoutePolicy {
        method: "PUT",
        path: crate::cluster::peer_auth::NOTIFY_OPENID_PATH,
        max_request_bytes: 64 * 1024,
        max_response_bytes: 64 * 1024,
    };
    let identity = b.membership().identity().unwrap();
    let a_member = manifest(&b)
        .members
        .into_iter()
        .find(|m| m.node_id == "a")
        .unwrap();
    let endpoint = PeerEndpoint::parse(&a.url(), true).unwrap();
    let hello = peer_client()
        .unwrap()
        .hello(&endpoint, &a_member.identity())
        .await
        .unwrap();
    let cluster_id = manifest(&b).cluster_id;
    assert!(sign_request(
        &identity,
        &hello,
        &cluster_id,
        revision,
        PeerScope::Ordinary,
        old_put,
        &body
    )
    .is_err());
    sign_request(
        &identity,
        &hello,
        &cluster_id,
        revision,
        PeerScope::Ordinary,
        routes::NOTIFY_CREDENTIALS_SAVE,
        &body,
    )
    .expect("the forward route signs");

    let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::DEBUG);
    let _guard = tracing::dispatcher::set_default(&dispatch);

    // (1) Real router into the real handler: a signed 403 from peer_context.
    assert_eq!(
        link.forward(revision, "a", &save).await,
        Err(SaveError::HolderRefused { status: 403 })
    );

    // (3) Failure kinds that need no handler change.
    assert_eq!(
        link.forward(revision + 1, "a", &save).await,
        Err(SaveError::MembershipChanging)
    );
    assert_eq!(
        link.forward(revision, "zz", &save).await,
        Err(SaveError::ForwardRefused)
    );
    let mut oversize = CredentialSave::default();
    oversize.appsecret = Some("S".repeat(70 * 1024));
    assert_eq!(
        link.forward(revision, "a", &oversize).await,
        Err(SaveError::ForwardRefused)
    );
    {
        let url = a.url();
        let _fault = FaultGuard(url.clone());
        set_response_fault(&url, Some(ResponseFault::Unsigned));
        assert_eq!(
            link.forward(revision, "a", &save).await,
            Err(SaveError::HolderRefused { status: 403 })
        );
        set_response_fault(&url, Some(ResponseFault::TamperBody));
        assert_eq!(
            link.forward(revision, "a", &save).await,
            Err(SaveError::HolderBadReply)
        );
    }

    // (2) Same admission middleware, `serve_forward` on a's own store.
    a.stop_server().await;
    let holder_store = a.store.clone();
    let handler = move |axum::Extension(peer): axum::Extension<
        crate::cluster::peer_call::AuthenticatedNode,
    >,
                        bytes: axum::body::Bytes| {
        let store = holder_store.clone();
        async move {
            let (_, members) = crate::notify::openid_sync::current_members(&store).unwrap();
            match crate::notify::credentials::serve_forward(
                &store,
                &peer.node_id,
                &members,
                &bytes,
                true,
                "a",
                crate::storage::now(),
            ) {
                Ok(outcome) => {
                    axum::Json(json!({"success": true, "data": outcome})).into_response()
                }
                Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
            }
        }
    };
    let app = axum::Router::new()
        .route(
            routes::NOTIFY_CREDENTIALS_SAVE.path,
            axum::routing::post(handler),
        )
        .layer(axum::middleware::from_fn(
            crate::webui::listen::require_webui_auth,
        ))
        .layer(axum::Extension(a.auth.clone()));
    let listener = tokio::net::TcpListener::bind(a.addr).await.unwrap();
    a.server = Some(tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    }));
    let outcome = link.forward(revision, "a", &save).await.unwrap();
    assert!(outcome.watch_changed && !outcome.changed);
    assert_eq!(outcome.watch_revision, Some(1));
    let stored = crate::notify::store::load_config(&a.store).unwrap().0.watch;
    assert_eq!(stored.channels.len(), 2);
    assert!(stored
        .channels
        .iter()
        .all(|c| matches!(c, crate::notify::config::WatchChannel::Manual { .. })));

    a.stop_server().await;
    // Nothing listens: the connection never opens, so nothing was sent.
    let stopped = link.forward(revision, "a", &save).await.unwrap_err();
    assert_eq!(stopped, SaveError::HolderNotConnected);
    assert_eq!(stopped.code(), "credentials_holder_unreachable");
    assert_eq!(stopped.forward_outcome(), "not_sent");

    // Only the forward lines: membership drivers may log on this thread too.
    let text: String = logs
        .text()
        .lines()
        .filter(|line| line.contains("route=notify_credentials_save"))
        .collect::<Vec<_>>()
        .join("\n");
    for kind in [
        "kind=credentials_holder_refused status=403",
        "kind=membership_changed",
        "kind=peer_protocol_unsupported",
        "kind=request_too_large",
        "kind=unsigned_refusal status=403",
        "kind=bad_reply",
        "kind=not_connected",
    ] {
        assert!(text.contains(kind), "{kind}: {text}");
    }
    for leak in [
        "SyntheticManual",
        "UCsynthetic",
        "127.0.0.1",
        "http",
        "SSSS",
    ] {
        assert!(!text.contains(leak), "{leak}: {text}");
    }
}
