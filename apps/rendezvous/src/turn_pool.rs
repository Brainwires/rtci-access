//! Multi-node TURN pool with region preference, weighted least-loaded
//! selection, round-robin tie-breaking, and heartbeat/eviction health tracking.
//!
//! Open-source deployments can configure multiple TURN edge nodes (UDP/TCP and
//! optional TLS `turns:`) statically via `RMD_TURN_NODES` (JSON or CSV) or
//! dynamically via [`TurnPool::upsert_heartbeat`]. When attached to
//! [`crate::AppState`] via [`crate::AppState::with_turn_pool`], `GET /api/ice`
//! selects healthy node(s) from the pool and seamlessly falls back to the single
//! [`crate::config::TurnConfig`] whenever the pool is empty or all nodes are
//! unhealthy/evicted.

use crate::db::now_unix;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// Default STUN/TURN UDP & TCP listener port (RFC 8656).
pub const DEFAULT_UDP_PORT: u16 = 3478;
/// Default relative routing weight for a TURN node.
pub const DEFAULT_WEIGHT: u32 = 1;
/// Default concurrent allocation capacity for a TURN node.
pub const DEFAULT_CAPACITY: u32 = 2048;
/// Default heartbeat staleness TTL before dynamic nodes are evicted and
/// heartbeating static nodes are marked unhealthy.
pub const DEFAULT_STALE_TTL: Duration = Duration::from_secs(45);
/// Hard upper bound on dynamic nodes in the registry so an unauthenticated or
/// buggy reporter cannot exhaust memory.
const MAX_POOL_NODES: usize = 256;

const fn default_udp_port() -> u16 {
    DEFAULT_UDP_PORT
}

const fn default_weight() -> u32 {
    DEFAULT_WEIGHT
}

const fn default_capacity() -> u32 {
    DEFAULT_CAPACITY
}

/// Configuration for a single TURN edge node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnNodeConfig {
    /// Unique identifier for this node (e.g. `us-east-1`, `turn-ny.example.com`).
    pub id: String,
    /// Public hostname or IP clients dial for STUN/TURN (IPv6 bracketed, e.g. `[::1]`).
    pub host: String,
    /// Optional geographic region tag (e.g. `us-east`, `eu-central`).
    #[serde(default)]
    pub region: Option<String>,
    /// STUN/TURN UDP + TCP listener port (default `3478`).
    #[serde(default = "default_udp_port")]
    pub udp_port: u16,
    /// Optional TURN-over-TLS (`turns:`) port (e.g. `5349` or `443`).
    #[serde(default)]
    pub tls_port: Option<u16>,
    /// Relative selection weight (`>= 1`; higher weight absorbs proportionally more load).
    #[serde(default = "default_weight")]
    pub weight: u32,
    /// Maximum concurrent allocations before the node is treated as saturated.
    #[serde(default = "default_capacity")]
    pub capacity: u32,
}

impl TurnNodeConfig {
    /// Create a node config with default port (`3478`), weight (`1`), and capacity (`2048`).
    pub fn new(id: impl Into<String>, host: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            host: host.into(),
            region: None,
            udp_port: DEFAULT_UDP_PORT,
            tls_port: None,
            weight: DEFAULT_WEIGHT,
            capacity: DEFAULT_CAPACITY,
        }
    }

    pub fn with_region(mut self, region: impl Into<String>) -> Self {
        let r = region.into();
        let trimmed = r.trim();
        self.region = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
        self
    }

    pub fn with_udp_port(mut self, port: u16) -> Self {
        self.udp_port = port;
        self
    }

    pub fn with_tls_port(mut self, port: u16) -> Self {
        self.tls_port = Some(port);
        self
    }

    pub fn with_weight(mut self, weight: u32) -> Self {
        self.weight = weight.max(1);
        self
    }

    pub fn with_capacity(mut self, capacity: u32) -> Self {
        self.capacity = capacity.max(1);
        self
    }

    /// Validate required fields and numeric bounds.
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.id.trim().is_empty() {
            anyhow::bail!("TURN node id must not be empty");
        }
        if self.host.trim().is_empty() {
            anyhow::bail!("TURN node '{}' has an empty host", self.id);
        }
        if self.udp_port == 0 {
            anyhow::bail!("TURN node '{}' has invalid udp_port 0", self.id);
        }
        if self.tls_port == Some(0) {
            anyhow::bail!("TURN node '{}' has invalid tls_port 0", self.id);
        }
        if self.weight == 0 {
            anyhow::bail!("TURN node '{}' weight must be >= 1", self.id);
        }
        if self.capacity == 0 {
            anyhow::bail!("TURN node '{}' capacity must be >= 1", self.id);
        }
        Ok(())
    }
}

/// Live status snapshot of a TURN edge node.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TurnNodeStatus {
    pub id: String,
    pub host: String,
    pub region: Option<String>,
    pub udp_port: u16,
    pub tls_port: Option<u16>,
    pub weight: u32,
    pub capacity: u32,
    pub active_allocations: u32,
    /// Unix timestamp (seconds) of the last received heartbeat, or `None` for
    /// purely static nodes that do not emit heartbeats.
    pub last_heartbeat: Option<i64>,
    pub healthy: bool,
}

impl TurnNodeStatus {
    /// Standard STUN URL for this node (`stun:<host>:<udp_port>`).
    pub fn stun_url(&self) -> String {
        format!("stun:{}:{}", self.host, self.udp_port)
    }

    /// Standard TURN URLs for this node (UDP, TCP, and `turns:` when `tls_port` is set).
    pub fn turn_urls(&self) -> Vec<String> {
        let mut urls = vec![
            format!("turn:{}:{}?transport=udp", self.host, self.udp_port),
            format!("turn:{}:{}?transport=tcp", self.host, self.udp_port),
        ];
        if let Some(tls_port) = self.tls_port {
            urls.push(format!("turns:{}:{}?transport=tcp", self.host, tls_port));
        }
        urls
    }

    /// Emit standard WebRTC `RTCIceServer` JSON objects for this node.
    ///
    /// Always emits the `stun:` entry. When `credentials` is `Some((username, credential))`,
    /// also emits the authenticated `turn:` (UDP/TCP) + optional `turns:` (TLS) entry.
    pub fn ice_servers(&self, credentials: Option<(&str, &str)>) -> Vec<Value> {
        let mut out = vec![json!({ "urls": [self.stun_url()] })];
        if let Some((username, credential)) = credentials {
            out.push(json!({
                "urls": self.turn_urls(),
                "username": username,
                "credential": credential,
            }));
        }
        out
    }
}

#[derive(Clone, Debug)]
struct NodeEntry {
    config: TurnNodeConfig,
    active_allocations: u32,
    last_heartbeat_unix: Option<i64>,
    last_heartbeat_instant: Option<Instant>,
    healthy: bool,
    is_static: bool,
}

impl NodeEntry {
    /// Weighted utilization in parts-per-million (`active / (capacity * weight)`).
    fn weighted_load_ppm(&self) -> u128 {
        let denom = u128::from(self.config.capacity.max(1)) * u128::from(self.config.weight.max(1));
        u128::from(self.active_allocations) * 1_000_000 / denom
    }

    fn at_capacity(&self) -> bool {
        self.active_allocations >= self.config.capacity.max(1)
    }

    fn to_status(&self) -> TurnNodeStatus {
        TurnNodeStatus {
            id: self.config.id.clone(),
            host: self.config.host.clone(),
            region: self.config.region.clone(),
            udp_port: self.config.udp_port,
            tls_port: self.config.tls_port,
            weight: self.config.weight,
            capacity: self.config.capacity,
            active_allocations: self.active_allocations,
            last_heartbeat: self.last_heartbeat_unix,
            healthy: self.healthy,
        }
    }
}

/// Thread-safe (`RwLock`) registry of TURN edge nodes with weighted least-loaded
/// selection, round-robin tie-breaking, optional region preference, and stale
/// heartbeat eviction.
#[derive(Debug)]
pub struct TurnPool {
    nodes: RwLock<HashMap<String, NodeEntry>>,
    rr_cursor: AtomicUsize,
    servers_per_client: usize,
    stale_ttl: Duration,
}

impl Default for TurnPool {
    fn default() -> Self {
        Self::new()
    }
}

impl TurnPool {
    /// Create an empty `TurnPool`.
    pub fn new() -> Self {
        Self {
            nodes: RwLock::new(HashMap::new()),
            rr_cursor: AtomicUsize::new(0),
            servers_per_client: 1,
            stale_ttl: DEFAULT_STALE_TTL,
        }
    }

    /// Create a `TurnPool` seeded with static node configurations.
    pub fn with_nodes(nodes: impl IntoIterator<Item = TurnNodeConfig>) -> Self {
        let pool = Self::new();
        for node in nodes {
            pool.add_node(node);
        }
        pool
    }

    /// Configure how many TURN nodes `/api/ice` returns per client (default `1`).
    pub fn with_servers_per_client(mut self, count: usize) -> Self {
        self.servers_per_client = count.max(1);
        self
    }

    /// Configure the default heartbeat staleness TTL (default `45s`).
    pub fn with_stale_ttl(mut self, ttl: Duration) -> Self {
        self.stale_ttl = ttl;
        self
    }

    pub fn servers_per_client(&self) -> usize {
        self.servers_per_client
    }

    pub fn stale_ttl(&self) -> Duration {
        self.stale_ttl
    }

    /// Seed a `TurnPool` from environment variables:
    ///
    /// - `RMD_TURN_NODES`: JSON array of [`TurnNodeConfig`] objects or compact
    ///   CSV (`[id=]host[:udp_port][+tls_port][@region][*weight][/capacity]`).
    ///   Returns `Ok(None)` when unset or blank.
    /// - `RMD_TURN_SERVERS_PER_CLIENT`: optional count of nodes per `/api/ice`
    ///   response (default `1`).
    /// - `RMD_TURN_NODE_STALE_SECS`: optional heartbeat staleness TTL in seconds
    ///   (default `45`).
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        let Ok(raw) = std::env::var("RMD_TURN_NODES") else {
            return Ok(None);
        };
        if raw.trim().is_empty() {
            return Ok(None);
        }
        let nodes = parse_turn_nodes(&raw)?;
        if nodes.is_empty() {
            return Ok(None);
        }
        let servers_per_client = std::env::var("RMD_TURN_SERVERS_PER_CLIENT")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(1)
            .max(1);
        let stale_secs = std::env::var("RMD_TURN_NODE_STALE_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_STALE_TTL.as_secs())
            .max(1);

        Ok(Some(
            Self::with_nodes(nodes)
                .with_servers_per_client(servers_per_client)
                .with_stale_ttl(Duration::from_secs(stale_secs)),
        ))
    }

    /// Register or update a static node. Static nodes remain healthy until
    /// explicitly marked unhealthy via [`Self::set_healthy`] or until they begin
    /// sending heartbeats and subsequently go stale.
    pub fn add_node(&self, mut config: TurnNodeConfig) {
        config.weight = config.weight.max(1);
        config.capacity = config.capacity.max(1);
        if config.udp_port == 0 {
            config.udp_port = DEFAULT_UDP_PORT;
        }
        let mut guard = self.nodes.write().unwrap_or_else(|e| e.into_inner());
        let id = config.id.clone();
        guard.insert(
            id,
            NodeEntry {
                config,
                active_allocations: 0,
                last_heartbeat_unix: None,
                last_heartbeat_instant: None,
                healthy: true,
                is_static: true,
            },
        );
    }

    /// Remove a node by ID. Returns `true` if a node was removed.
    pub fn remove_node(&self, id: &str) -> bool {
        let mut guard = self.nodes.write().unwrap_or_else(|e| e.into_inner());
        guard.remove(id).is_some()
    }

    /// Upsert a node from a live heartbeat report, marking it healthy and
    /// updating its current `active_allocations` and heartbeat timestamp.
    pub fn upsert_heartbeat(&self, config: TurnNodeConfig, active_allocations: u32) {
        self.upsert_heartbeat_at(config, active_allocations, now_unix(), Instant::now());
    }

    fn upsert_heartbeat_at(
        &self,
        mut config: TurnNodeConfig,
        active_allocations: u32,
        now_secs: i64,
        now_inst: Instant,
    ) {
        if config.id.trim().is_empty() || config.host.trim().is_empty() {
            return;
        }
        config.weight = config.weight.max(1);
        config.capacity = config.capacity.max(1);
        if config.udp_port == 0 {
            config.udp_port = DEFAULT_UDP_PORT;
        }

        let mut guard = self.nodes.write().unwrap_or_else(|e| e.into_inner());
        let is_new = !guard.contains_key(&config.id);
        if is_new && guard.len() >= MAX_POOL_NODES {
            tracing::warn!(
                node = %config.id,
                cap = MAX_POOL_NODES,
                "TURN pool node cap reached; ignoring new dynamic heartbeat"
            );
            return;
        }
        let is_static = guard.get(&config.id).is_some_and(|n| n.is_static);
        let id = config.id.clone();
        guard.insert(
            id,
            NodeEntry {
                config,
                active_allocations,
                last_heartbeat_unix: Some(now_secs),
                last_heartbeat_instant: Some(now_inst),
                healthy: true,
                is_static,
            },
        );
    }

    /// Explicitly mark a node healthy or unhealthy (e.g. for draining or health probes).
    /// Returns `true` if the node exists.
    pub fn set_healthy(&self, id: &str, healthy: bool) -> bool {
        let mut guard = self.nodes.write().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(id) {
            entry.healthy = healthy;
            true
        } else {
            false
        }
    }

    /// Update a node's active allocation count without altering its heartbeat status.
    /// Returns `true` if the node exists.
    pub fn set_active_allocations(&self, id: &str, active_allocations: u32) -> bool {
        let mut guard = self.nodes.write().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(id) {
            entry.active_allocations = active_allocations;
            true
        } else {
            false
        }
    }

    /// Evict dynamic nodes whose last heartbeat is older than `ttl`, and mark
    /// heartbeating static nodes unhealthy when their heartbeat exceeds `ttl`.
    /// Purely static nodes that have never heartbeated are unaffected.
    ///
    /// Returns the sorted list of node IDs evicted or newly marked unhealthy.
    pub fn evict_stale(&self, ttl: Duration) -> Vec<String> {
        self.evict_stale_at(ttl, Instant::now())
    }

    fn evict_stale_at(&self, ttl: Duration, now: Instant) -> Vec<String> {
        let mut guard = self.nodes.write().unwrap_or_else(|e| e.into_inner());
        let mut evicted = Vec::new();
        let mut remove_ids = Vec::new();

        for (id, entry) in guard.iter_mut() {
            let Some(last_seen) = entry.last_heartbeat_instant else {
                continue;
            };
            let age = now.saturating_duration_since(last_seen);
            let expired = if ttl.is_zero() { true } else { age > ttl };
            if expired {
                if entry.is_static {
                    if entry.healthy {
                        entry.healthy = false;
                        entry.active_allocations = 0;
                        evicted.push(id.clone());
                    }
                } else {
                    evicted.push(id.clone());
                    remove_ids.push(id.clone());
                }
            }
        }

        for id in remove_ids {
            guard.remove(&id);
        }
        evicted.sort();
        evicted
    }

    /// Select the best single healthy node using weighted least-loaded scoring,
    /// round-robin tie-breaking, and an optional preferred `region` hint.
    ///
    /// Returns `None` when the pool is empty or all nodes are unhealthy.
    pub fn select_node(&self, preferred_region: Option<&str>) -> Option<TurnNodeStatus> {
        self.select_nodes(1, preferred_region).into_iter().next()
    }

    /// Select up to `count` healthy nodes ordered by preference tier, weighted
    /// least-loaded score, and fair round-robin tie-breaking within each equal-key
    /// group.
    pub fn select_nodes(
        &self,
        count: usize,
        preferred_region: Option<&str>,
    ) -> Vec<TurnNodeStatus> {
        let count = count.max(1);
        let guard = self.nodes.read().unwrap_or_else(|e| e.into_inner());
        let mut candidates: Vec<NodeEntry> =
            guard.values().filter(|n| n.healthy).cloned().collect();
        drop(guard);

        if candidates.is_empty() {
            return Vec::new();
        }

        let pref = preferred_region.map(str::trim).filter(|s| !s.is_empty());

        let sort_key = |n: &NodeEntry| -> (u8, u128) {
            let at_cap = n.at_capacity();
            let tier: u8 = match pref {
                Some(region) => {
                    let region_match = n
                        .config
                        .region
                        .as_deref()
                        .is_some_and(|r| r.eq_ignore_ascii_case(region));
                    match (at_cap, region_match) {
                        (false, true) => 0,  // preferred region with spare capacity
                        (false, false) => 1, // spillover to another region with spare capacity
                        (true, true) => 2,   // preferred region at capacity
                        (true, false) => 3,  // other region at capacity
                    }
                }
                None => u8::from(at_cap),
            };
            (tier, n.weighted_load_ppm())
        };

        // Deterministically sort by (tier, weighted_load_ppm, id), then rotate
        // each tied (tier, weighted_load_ppm) slice by the atomic RR cursor so
        // equal-load nodes share traffic evenly without skew from other tiers.
        candidates.sort_by(|a, b| {
            sort_key(a)
                .cmp(&sort_key(b))
                .then_with(|| a.config.id.cmp(&b.config.id))
        });
        let tick = self.rr_cursor.fetch_add(1, Ordering::Relaxed);
        for group in candidates.chunk_by_mut(|a, b| sort_key(a) == sort_key(b)) {
            if group.len() > 1 {
                let shift = tick % group.len();
                group.rotate_left(shift);
            }
        }

        candidates
            .into_iter()
            .take(count)
            .map(|n| n.to_status())
            .collect()
    }

    /// Emit standard ICE server entries for up to [`Self::servers_per_client`]
    /// selected nodes. Returns an empty `Vec` when no healthy nodes are available
    /// (allowing the caller to fall back to single-TURN config).
    pub fn ice_servers_for(
        &self,
        preferred_region: Option<&str>,
        credentials: Option<(&str, &str)>,
    ) -> Vec<Value> {
        let selected = self.select_nodes(self.servers_per_client, preferred_region);
        let mut servers = Vec::with_capacity(selected.len() * 2);
        for node in selected {
            servers.extend(node.ice_servers(credentials));
        }
        servers
    }

    /// Total number of nodes currently registered (healthy and unhealthy).
    pub fn len(&self) -> usize {
        self.nodes.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// True if no nodes are registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Number of currently healthy nodes.
    pub fn healthy_count(&self) -> usize {
        self.nodes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|n| n.healthy)
            .count()
    }

    /// Look up a single node's status snapshot by ID.
    pub fn get_node(&self, id: &str) -> Option<TurnNodeStatus> {
        self.nodes
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(NodeEntry::to_status)
    }

    /// Snapshot of all registered nodes, sorted by ID.
    pub fn list_nodes(&self) -> Vec<TurnNodeStatus> {
        let guard = self.nodes.read().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<TurnNodeStatus> = guard.values().map(NodeEntry::to_status).collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Spawn a background Tokio task that periodically calls [`Self::evict_stale`].
    pub fn spawn_eviction_task(
        self: &Arc<Self>,
        interval: Duration,
        ttl: Duration,
    ) -> tokio::task::JoinHandle<()> {
        let pool = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval.max(Duration::from_secs(1)));
            ticker.tick().await; // skip immediate tick
            loop {
                ticker.tick().await;
                let evicted = pool.evict_stale(ttl);
                for node_id in evicted {
                    tracing::warn!(
                        node = %node_id,
                        ttl_secs = ttl.as_secs(),
                        "TURN node missed heartbeats — removed from active rotation"
                    );
                }
            }
        })
    }
}

/// Parse `RMD_TURN_NODES` in either JSON array format or compact CSV format.
///
/// - **JSON**: `[{"id":"ny","host":"turn-ny.example.com","region":"us-east","udp_port":3478,"tls_port":5349,"weight":2,"capacity":1000}]`
/// - **CSV**: `[id=]host[:udp_port][+tls_port][@region][*weight][/capacity],...`
pub fn parse_turn_nodes(raw: &str) -> anyhow::Result<Vec<TurnNodeConfig>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        let nodes: Vec<TurnNodeConfig> = serde_json::from_str(trimmed)
            .map_err(|e| anyhow::anyhow!("invalid JSON in RMD_TURN_NODES: {e}"))?;
        for node in &nodes {
            node.validate()?;
        }
        return Ok(nodes);
    }

    let mut out = Vec::new();
    for part in trimmed.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        out.push(parse_csv_node(part)?);
    }
    Ok(out)
}

fn parse_csv_node(raw: &str) -> anyhow::Result<TurnNodeConfig> {
    let (explicit_id, mut rest) = match raw.split_once('=') {
        Some((id, r)) => (Some(id.trim()), r.trim()),
        None => (None, raw.trim()),
    };

    // Strip optional `/capacity` suffix.
    let capacity = match rest.rsplit_once('/') {
        Some((head, cap)) => {
            rest = head.trim();
            let parsed: u32 = cap
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid capacity in TURN node spec '{raw}'"))?;
            if parsed == 0 {
                anyhow::bail!("TURN node capacity must be >= 1 in '{raw}'");
            }
            parsed
        }
        None => DEFAULT_CAPACITY,
    };

    // Strip optional `*weight` suffix.
    let weight = match rest.rsplit_once('*') {
        Some((head, w)) => {
            rest = head.trim();
            let parsed: u32 = w
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid weight in TURN node spec '{raw}'"))?;
            if parsed == 0 {
                anyhow::bail!("TURN node weight must be >= 1 in '{raw}'");
            }
            parsed
        }
        None => DEFAULT_WEIGHT,
    };

    // Strip optional `@region` suffix.
    let region = match rest.rsplit_once('@') {
        Some((head, r)) => {
            rest = head.trim();
            let r = r.trim();
            if r.is_empty() {
                None
            } else {
                Some(r.to_string())
            }
        }
        None => None,
    };

    // Strip optional `+tls_port` suffix.
    let tls_port = match rest.rsplit_once('+') {
        Some((head, tp)) => {
            rest = head.trim();
            let parsed: u16 = tp
                .trim()
                .parse()
                .map_err(|_| anyhow::anyhow!("invalid TLS port in TURN node spec '{raw}'"))?;
            if parsed == 0 {
                anyhow::bail!("TURN node TLS port must be >= 1 in '{raw}'");
            }
            Some(parsed)
        }
        None => None,
    };

    // Parse `host[:udp_port]` (supports bracketed IPv6 `[::1]:3478`).
    let (host, udp_port) = if let Some(after_open) = rest.strip_prefix('[') {
        let (addr, tail) = after_open
            .split_once(']')
            .ok_or_else(|| anyhow::anyhow!("unclosed IPv6 bracket in TURN node spec '{raw}'"))?;
        let port = match tail.strip_prefix(':') {
            Some(p) => p
                .parse::<u16>()
                .map_err(|_| anyhow::anyhow!("invalid port in TURN node spec '{raw}'"))?,
            None if tail.is_empty() => DEFAULT_UDP_PORT,
            None => anyhow::bail!("unexpected suffix after IPv6 host in '{raw}'"),
        };
        (format!("[{addr}]"), port)
    } else if let Some((h, p)) = rest.rsplit_once(':') {
        let port: u16 = p
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid port in TURN node spec '{raw}'"))?;
        (h.trim().to_string(), port)
    } else {
        (rest.to_string(), DEFAULT_UDP_PORT)
    };

    let id = match explicit_id {
        Some(id) if !id.is_empty() => id.to_string(),
        _ => host.clone(),
    };

    let cfg = TurnNodeConfig {
        id,
        host,
        region,
        udp_port,
        tls_port,
        weight,
        capacity,
    };
    cfg.validate()?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_csv_and_json_nodes() {
        let csv = "ny=turn-ny.example.com:3478+5349@us-east*2/500, \
                   fra=turn-fra.example.com@eu-central, \
                   [::1]:3479+443@local*3";
        let nodes = parse_turn_nodes(csv).unwrap();
        assert_eq!(nodes.len(), 3);
        assert_eq!(
            nodes[0],
            TurnNodeConfig {
                id: "ny".into(),
                host: "turn-ny.example.com".into(),
                region: Some("us-east".into()),
                udp_port: 3478,
                tls_port: Some(5349),
                weight: 2,
                capacity: 500,
            }
        );
        assert_eq!(nodes[1].id, "fra");
        assert_eq!(nodes[1].udp_port, 3478);
        assert_eq!(nodes[1].tls_port, None);
        assert_eq!(nodes[1].weight, 1);
        assert_eq!(nodes[1].capacity, DEFAULT_CAPACITY);
        assert_eq!(nodes[2].id, "[::1]");
        assert_eq!(nodes[2].host, "[::1]");
        assert_eq!(nodes[2].udp_port, 3479);
        assert_eq!(nodes[2].tls_port, Some(443));
        assert_eq!(nodes[2].weight, 3);

        let json_str = r#"[
            {"id":"ap-1","host":"turn-sg.example.com","region":"ap-south","tls_port":5349,"weight":4,"capacity":1024},
            {"id":"us-1","host":"turn-us.example.com"}
        ]"#;
        let jnodes = parse_turn_nodes(json_str).unwrap();
        assert_eq!(jnodes.len(), 2);
        assert_eq!(jnodes[0].udp_port, 3478);
        assert_eq!(jnodes[0].tls_port, Some(5349));
        assert_eq!(jnodes[0].weight, 4);
        assert_eq!(jnodes[0].capacity, 1024);
        assert_eq!(jnodes[1].region, None);
        assert_eq!(jnodes[1].weight, 1);

        // Invalid inputs rejected cleanly.
        assert!(parse_turn_nodes("bad=host:3478*0").is_err());
        assert!(parse_turn_nodes("bad=host:3478/0").is_err());
        assert!(parse_turn_nodes("bad=host:0").is_err());
        assert!(parse_turn_nodes("bad=[::1").is_err());
        assert!(parse_turn_nodes("[{\"id\":\"\",\"host\":\"a\"}]").is_err());
    }

    #[test]
    fn weighted_least_loaded_and_round_robin_tiebreak() {
        let pool = TurnPool::with_nodes([
            TurnNodeConfig::new("a", "a.turn.test")
                .with_weight(1)
                .with_capacity(100),
            TurnNodeConfig::new("b", "b.turn.test")
                .with_weight(2)
                .with_capacity(100),
        ]);

        // Both idle (0 allocs) -> fair 50/50 round-robin tie-break.
        let picks: Vec<String> = (0..4).map(|_| pool.select_node(None).unwrap().id).collect();
        assert_eq!(picks, vec!["a", "b", "a", "b"]);

        // Load a=10 (weighted 10/100 = 10%), b=15 (weighted 15/200 = 7.5%) -> b wins.
        pool.set_active_allocations("a", 10);
        pool.set_active_allocations("b", 15);
        assert_eq!(pool.select_node(None).unwrap().id, "b");

        // Equal weighted load: a=10 (10/100) vs b=20 (20/200) -> round-robin tie-break!
        pool.set_active_allocations("b", 20);
        let p1 = pool.select_node(None).unwrap().id;
        let p2 = pool.select_node(None).unwrap().id;
        assert_ne!(p1, p2);
    }

    #[test]
    fn preferred_region_selection_and_spillover() {
        let pool = TurnPool::with_nodes([
            TurnNodeConfig::new("eu-1", "eu1.turn.test")
                .with_region("eu-central")
                .with_capacity(100),
            TurnNodeConfig::new("us-1", "us1.turn.test")
                .with_region("us-east")
                .with_capacity(100),
            TurnNodeConfig::new("us-2", "us2.turn.test")
                .with_region("us-east")
                .with_capacity(100),
        ]);

        // Preferred region picks fairly across matching nodes without skew from eu-1.
        let picks: Vec<String> = (0..4)
            .map(|_| pool.select_node(Some("us-east")).unwrap().id)
            .collect();
        assert_eq!(picks, vec!["us-1", "us-2", "us-1", "us-2"]);

        // Case-insensitive region match.
        assert_eq!(pool.select_node(Some("EU-CENTRAL")).unwrap().id, "eu-1");

        // When preferred region is at capacity, spill over to healthy non-saturated region.
        pool.set_active_allocations("eu-1", 100);
        let spilled = pool.select_node(Some("eu-central")).unwrap();
        assert_eq!(spilled.region.as_deref(), Some("us-east"));

        // Unknown region falls back cleanly to least-loaded healthy node.
        pool.set_active_allocations("eu-1", 0);
        pool.set_active_allocations("us-1", 50);
        pool.set_active_allocations("us-2", 50);
        assert_eq!(pool.select_node(Some("ap-south")).unwrap().id, "eu-1");
    }

    #[test]
    fn dynamic_heartbeat_and_stale_eviction() {
        let pool = TurnPool::new();
        let t0 = Instant::now();

        pool.upsert_heartbeat_at(
            TurnNodeConfig::new("edge-1", "edge1.turn.test")
                .with_region("us-west")
                .with_tls_port(5349),
            12,
            1_700_000_000,
            t0,
        );
        pool.upsert_heartbeat_at(
            TurnNodeConfig::new("edge-2", "edge2.turn.test").with_region("us-west"),
            4,
            1_700_000_010,
            t0 + Duration::from_secs(10),
        );

        assert_eq!(pool.len(), 2);
        assert_eq!(pool.select_node(None).unwrap().id, "edge-2");

        // At t0 + 50s with ttl = 45s: edge-1 is stale (50s > 45s), edge-2 is fresh (40s <= 45s).
        let evicted = pool.evict_stale_at(Duration::from_secs(45), t0 + Duration::from_secs(50));
        assert_eq!(evicted, vec!["edge-1"]);
        assert_eq!(pool.len(), 1);
        assert!(pool.get_node("edge-1").is_none());
        assert_eq!(pool.select_node(None).unwrap().id, "edge-2");

        // At t0 + 60s: edge-2 is also evicted -> pool returns None (caller falls back).
        let evicted2 = pool.evict_stale_at(Duration::from_secs(45), t0 + Duration::from_secs(60));
        assert_eq!(evicted2, vec!["edge-2"]);
        assert!(pool.is_empty());
        assert!(pool.select_node(None).is_none());
    }

    #[test]
    fn static_node_without_heartbeat_survives_eviction_while_heartbeating_static_marks_unhealthy() {
        let pool = TurnPool::with_nodes([
            TurnNodeConfig::new("plain-coturn", "coturn.turn.test"),
            TurnNodeConfig::new("edge-static", "edge.turn.test"),
        ]);
        let t0 = Instant::now();
        pool.upsert_heartbeat_at(
            TurnNodeConfig::new("edge-static", "edge.turn.test"),
            5,
            1_700_000_000,
            t0,
        );

        let evicted = pool.evict_stale_at(Duration::from_secs(30), t0 + Duration::from_secs(40));
        assert_eq!(evicted, vec!["edge-static"]);

        // Static node remains registered but unhealthy; plain static node stays healthy.
        assert!(!pool.get_node("edge-static").unwrap().healthy);
        assert!(pool.get_node("plain-coturn").unwrap().healthy);
        assert_eq!(pool.select_node(None).unwrap().id, "plain-coturn");

        // Heartbeat recovery brings edge-static back into rotation.
        pool.upsert_heartbeat_at(
            TurnNodeConfig::new("edge-static", "edge.turn.test"),
            0,
            1_700_000_045,
            t0 + Duration::from_secs(45),
        );
        assert!(pool.get_node("edge-static").unwrap().healthy);
    }

    #[test]
    fn emits_standard_ice_server_entries_with_and_without_tls() {
        let pool = TurnPool::with_nodes([TurnNodeConfig::new("tls-node", "tls.turn.test")
            .with_udp_port(3478)
            .with_tls_port(5349)]);

        let with_creds = pool.ice_servers_for(None, Some(("123:42", "hmac-secret")));
        assert_eq!(with_creds.len(), 2);
        assert_eq!(
            with_creds[0],
            json!({ "urls": ["stun:tls.turn.test:3478"] })
        );
        assert_eq!(
            with_creds[1],
            json!({
                "urls": [
                    "turn:tls.turn.test:3478?transport=udp",
                    "turn:tls.turn.test:3478?transport=tcp",
                    "turns:tls.turn.test:5349?transport=tcp",
                ],
                "username": "123:42",
                "credential": "hmac-secret",
            })
        );

        // Without credentials (e.g. relay denied), emits STUN only.
        let stun_only = pool.ice_servers_for(None, None);
        assert_eq!(
            stun_only,
            vec![json!({ "urls": ["stun:tls.turn.test:3478"] })]
        );

        // Node without tls_port omits turns:.
        let plain_pool = TurnPool::with_nodes([TurnNodeConfig::new("plain", "plain.turn.test")]);
        let plain_ice = plain_pool.ice_servers_for(None, Some(("u", "p")));
        assert_eq!(
            plain_ice[1]["urls"],
            json!([
                "turn:plain.turn.test:3478?transport=udp",
                "turn:plain.turn.test:3478?transport=tcp",
            ])
        );
    }
}
