//! Router integration tests for [`rmd_rendezvous::TurnPool`] + `GET /api/ice`.

use rmd_entitlement::{BoxFuture, RelayDecision, RelayEntitlement};
use rmd_rendezvous::config::TurnConfig;
use rmd_rendezvous::db::connect_and_migrate;
use rmd_rendezvous::{AppState, Config, TurnNodeConfig, TurnPool, router, router_with};
use serde_json::Value;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn test_config_with_turn(db_url: &str) -> Config {
    Config {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_url: db_url.to_string(),
        allow_open_registration: false,
        admin_token: None,
        bootstrap_token: None,
        trusted_proxy_header: None,
        token_ttl_secs: None,
        turn: Some(TurnConfig {
            secret: "test-shared-secret".to_string(),
            host: "fallback.turn.test".to_string(),
            port: 3478,
            ttl_secs: 600,
        }),
    }
}

async fn setup_state_with_session(
    db_name: &str,
    entitlement: Arc<dyn RelayEntitlement>,
    turn_pool: Option<Arc<TurnPool>>,
) -> (AppState, String) {
    let url = format!("sqlite:file:{db_name}?mode=memory&cache=shared");
    let pool = connect_and_migrate(&url).await.unwrap();
    rmd_rendezvous::db::create_user_if_allowed(&pool, "alice", "hash", false, true)
        .await
        .unwrap();
    let (uid,): (i64,) = sqlx::query_as("SELECT id FROM users WHERE username = ?")
        .bind("alice")
        .fetch_one(&pool)
        .await
        .unwrap();
    let session = rmd_rendezvous::api::mint_user_session(&pool, uid)
        .await
        .unwrap();
    let mut state = AppState::new(pool, test_config_with_turn(&url), entitlement);
    if let Some(tp) = turn_pool {
        state = state.with_turn_pool(tp);
    }
    (state, session)
}

async fn spawn_app(app: axum::Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = rmd_rendezvous::serve_router(app, listener).await;
    });
    addr
}

/// Minimal HTTP/1.1 GET helper over raw TcpStream (avoids extra test-only deps).
async fn http_get_json(
    addr: SocketAddr,
    path: &str,
    extra_headers: &[(&str, &str)],
) -> (u16, Value) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8(raw).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").expect("valid HTTP response");
    let status: u16 = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();

    // Handle chunked transfer encoding if Axum chunks the body.
    let body_trimmed = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        decode_chunked(body)
    } else {
        body.to_string()
    };
    let json: Value = serde_json::from_str(body_trimmed.trim()).unwrap();
    (status, json)
}

fn decode_chunked(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    while let Some((len_hex, tail)) = rest.split_once("\r\n") {
        let len = usize::from_str_radix(len_hex.trim(), 16).unwrap_or(0);
        if len == 0 {
            break;
        }
        out.push_str(&tail[..len]);
        rest = &tail[len + 2..];
    }
    out
}

#[tokio::test]
async fn ice_router_selects_turn_pool_nodes_with_region_and_tls() {
    let tp = Arc::new(TurnPool::with_nodes([
        TurnNodeConfig::new("us-1", "us1.turn.test")
            .with_region("us-east")
            .with_udp_port(3478)
            .with_tls_port(5349)
            .with_capacity(100),
        TurnNodeConfig::new("eu-1", "eu1.turn.test")
            .with_region("eu-central")
            .with_udp_port(3479)
            .with_capacity(100),
    ]));
    let (state, session) = setup_state_with_session(
        "tp_router_region",
        rmd_rendezvous::allow_all(),
        Some(tp.clone()),
    )
    .await;
    let addr = spawn_app(router(state)).await;
    let auth = format!("Bearer {session}");

    // 1. Preferred region via query parameter selects us-1 (with turns:5349).
    let (status, body) =
        http_get_json(addr, "/api/ice?region=us-east", &[("Authorization", &auth)]).await;
    assert_eq!(status, 200);
    let servers = body["ice_servers"].as_array().unwrap();
    assert_eq!(servers.len(), 2);
    assert_eq!(
        servers[0]["urls"],
        serde_json::json!(["stun:us1.turn.test:3478"])
    );
    assert_eq!(
        servers[1]["urls"],
        serde_json::json!([
            "turn:us1.turn.test:3478?transport=udp",
            "turn:us1.turn.test:3478?transport=tcp",
            "turns:us1.turn.test:5349?transport=tcp",
        ])
    );
    assert!(
        servers[1]["username"]
            .as_str()
            .is_some_and(|s| s.contains(':'))
    );
    assert!(
        servers[1]["credential"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // 2. Preferred region via X-Turn-Region header selects eu-1 (no turns: port).
    let (status, body) = http_get_json(
        addr,
        "/api/ice",
        &[("Authorization", &auth), ("X-Turn-Region", "eu-central")],
    )
    .await;
    assert_eq!(status, 200);
    let servers = body["ice_servers"].as_array().unwrap();
    assert_eq!(
        servers[0]["urls"],
        serde_json::json!(["stun:eu1.turn.test:3479"])
    );
    assert_eq!(
        servers[1]["urls"],
        serde_json::json!([
            "turn:eu1.turn.test:3479?transport=udp",
            "turn:eu1.turn.test:3479?transport=tcp",
        ])
    );

    // 3. Without region hint, least-loaded node wins.
    tp.set_active_allocations("us-1", 40);
    tp.set_active_allocations("eu-1", 5);
    let (status, body) = http_get_json(addr, "/api/ice", &[("Authorization", &auth)]).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["ice_servers"][0]["urls"],
        serde_json::json!(["stun:eu1.turn.test:3479"])
    );
}

#[tokio::test]
async fn ice_router_falls_back_to_single_turn_when_pool_empty_or_evicted() {
    let tp = Arc::new(TurnPool::new());
    tp.upsert_heartbeat(
        TurnNodeConfig::new("edge-1", "edge1.turn.test")
            .with_udp_port(3478)
            .with_tls_port(5349),
        2,
    );

    let (state, session) = setup_state_with_session(
        "tp_router_fallback",
        rmd_rendezvous::allow_all(),
        Some(tp.clone()),
    )
    .await;
    let addr = spawn_app(router(state)).await;
    let auth = format!("Bearer {session}");

    // Active dynamic node is selected.
    let (status, body) = http_get_json(addr, "/api/ice", &[("Authorization", &auth)]).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["ice_servers"][0]["urls"],
        serde_json::json!(["stun:edge1.turn.test:3478"])
    );

    // Evict all stale nodes -> seamless fallback to single-TURN config.turn!
    let evicted = tp.evict_stale(Duration::ZERO);
    assert_eq!(evicted, vec!["edge-1"]);
    assert!(tp.is_empty());

    let (status, body) = http_get_json(addr, "/api/ice", &[("Authorization", &auth)]).await;
    assert_eq!(status, 200);
    let servers = body["ice_servers"].as_array().unwrap();
    assert_eq!(servers.len(), 2);
    assert_eq!(
        servers[0]["urls"],
        serde_json::json!(["stun:fallback.turn.test:3478"])
    );
    assert_eq!(
        servers[1]["urls"],
        serde_json::json!([
            "turn:fallback.turn.test:3478?transport=udp",
            "turn:fallback.turn.test:3478?transport=tcp",
        ])
    );
    assert!(servers[1]["username"].is_string());
    assert!(servers[1]["credential"].is_string());

    // Node heartbeats back -> automatically resumes using pool node!
    tp.upsert_heartbeat(
        TurnNodeConfig::new("edge-1", "edge1.turn.test").with_tls_port(5349),
        0,
    );
    let (status, body) = http_get_json(addr, "/api/ice", &[("Authorization", &auth)]).await;
    assert_eq!(status, 200);
    assert_eq!(
        body["ice_servers"][0]["urls"],
        serde_json::json!(["stun:edge1.turn.test:3478"])
    );
}

struct DenyRelay;

impl RelayEntitlement for DenyRelay {
    fn allow_relay(&self, _user_id: i64) -> BoxFuture<'_, RelayDecision> {
        Box::pin(async { RelayDecision::DenyNoSubscription })
    }
}

#[tokio::test]
async fn ice_router_respects_entitlement_denial_with_turn_pool() {
    let tp = Arc::new(TurnPool::with_nodes([TurnNodeConfig::new(
        "edge-eu",
        "edge-eu.turn.test",
    )
    .with_tls_port(5349)]));
    let (state, session) =
        setup_state_with_session("tp_router_denied", Arc::new(DenyRelay), Some(tp)).await;
    let addr = spawn_app(router_with(state, axum::Router::new())).await;
    let auth = format!("Bearer {session}");

    let (status, body) = http_get_json(addr, "/api/ice", &[("Authorization", &auth)]).await;
    assert_eq!(status, 200);
    let servers = body["ice_servers"].as_array().unwrap();
    // STUN only — no TURN credentials leaked when entitlement denies relay.
    assert_eq!(servers.len(), 1);
    assert_eq!(
        servers[0]["urls"],
        serde_json::json!(["stun:edge-eu.turn.test:3478"])
    );
    assert_eq!(body["relay"]["allowed"], serde_json::json!(false));
    assert_eq!(
        body["relay"]["reason"],
        serde_json::json!("no_subscription")
    );
}

#[tokio::test]
async fn ice_router_multi_server_per_client_and_round_robin() {
    let tp = Arc::new(
        TurnPool::with_nodes([
            TurnNodeConfig::new("n1", "n1.turn.test").with_tls_port(5349),
            TurnNodeConfig::new("n2", "n2.turn.test"),
            TurnNodeConfig::new("n3", "n3.turn.test"),
        ])
        .with_servers_per_client(2),
    );
    let (state, session) =
        setup_state_with_session("tp_router_multi", rmd_rendezvous::allow_all(), Some(tp)).await;
    let addr = spawn_app(router(state)).await;
    let auth = format!("Bearer {session}");

    let (s1, b1) = http_get_json(addr, "/api/ice", &[("Authorization", &auth)]).await;
    let (s2, b2) = http_get_json(addr, "/api/ice", &[("Authorization", &auth)]).await;
    assert_eq!(s1, 200);
    assert_eq!(s2, 200);

    // Each response carries 2 STUN + 2 TURN entries = 4 ICE entries.
    let arr1 = b1["ice_servers"].as_array().unwrap();
    let arr2 = b2["ice_servers"].as_array().unwrap();
    assert_eq!(arr1.len(), 4);
    assert_eq!(arr2.len(), 4);
    // Round-robin rotated the primary node between requests.
    assert_ne!(arr1[0]["urls"], arr2[0]["urls"]);
}
