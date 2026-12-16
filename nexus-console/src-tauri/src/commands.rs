//! Tauri commands invoked by the WASM frontend.

use nexus_a2a::framing::{bytes_request, control_request, ShellControl};
use nexus_a2a::{A2aClient, ConnectConfig, DualAuthGate};
use serde::Serialize;
use tauri::{AppHandle, State};
use tracing::{info, warn};
use tauri::Emitter;

use crate::session::open_session;
use crate::state::{Connection, ConnectionSummary, ConsoleState, SessionHandle, TunnelConfig, TunnelService};

/// Result of `connect_c2`.
#[derive(Debug, Clone, Serialize)]
pub struct ConnectResponse {
    /// Same fields as `ConnectionSummary`.
    #[serde(flatten)]
    pub summary: ConnectionSummary,
    /// Whether dual-auth (gRPC + mesh) was achieved.
    pub dual_authenticated: bool,
    /// Mesh peer ID if mesh connected.
    pub mesh_peer_id: Option<String>,
}

/// Startup configuration read from environment variables.
#[derive(Debug, Serialize)]
pub struct StartupConfig {
    /// Value of `NEXUS_SERVER_ADDR` if set.
    pub server_addr: Option<String>,
}

/// Return environment-supplied startup config to the frontend.
#[tauri::command]
pub fn get_startup_config() -> StartupConfig {
    let server_addr = std::env::var("NEXUS_SERVER_ADDR").ok();
    if let Some(ref addr) = server_addr {
        if addr.contains("-a2a.") || addr.contains("-api.") {
            warn!(
                addr,
                "NEXUS_SERVER_ADDR looks like a Cloudflare tunnel URL \u{2014} the C2 gRPC \
                 endpoint should be a direct address (e.g. https://c2.example.com:50052)"
            );
        }
    }
    StartupConfig { server_addr }
}

/// Pre-flight check: validate address format before attempting a connection.
fn preflight_check(addr: &str) -> Result<(), String> {
    let uri: http::Uri = addr.parse().map_err(|e| {
        format!(
            "invalid address \"{addr}\": {e}. \
             Expected format: https://host:port (e.g. https://c2.example.com:50052) \
             or http://127.0.0.1:50052 for local dev"
        )
    })?;

    uri.scheme_str().ok_or_else(|| {
        format!(
            "address \"{addr}\" missing scheme. Use https:// for remote \
             servers or http:// for local dev"
        )
    })?;

    uri.host().ok_or_else(|| {
        format!("address \"{addr}\" missing hostname")
    })?;

    Ok(())
}

/// Returns true if the address appears to be a Cloudflare tunnel URL
/// (e.g. `https://c3s-a2a.onoiroi.us`), which uses standard TLS
/// via the public CA rather than custom mTLS.
fn is_tunnel_url(addr: &str) -> bool {
    addr.parse::<http::Uri>()
        .ok()
        .and_then(|u| u.host().map(|h| h.to_string()))
        .map(|h| h.contains("-a2a.") || h.contains("-api."))
        .unwrap_or(false)
}

/// Connect to the C2's A2A service. Runs pre-flight validation, then
/// gRPC connect + mesh + dual-auth under a single timeout.
#[tauri::command]
pub async fn connect_c2(
    state: State<'_, ConsoleState>,
    addr: String,
    insecure_network: bool,
) -> Result<ConnectResponse, String> {
    info!(c2 = %addr, insecure_network, "console: connecting");

    preflight_check(&addr)?;

    let addr_for_err = addr.clone();
    let port_str = addr
        .parse::<http::Uri>()
        .ok()
        .and_then(|u| u.port_u16())
        .map(|p| p.to_string())
        .unwrap_or_else(|| "?".to_string());

    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        connect_c2_inner(&state, addr, insecure_network),
    )
    .await
    .map_err(|_| {
        format!(
            "connection timed out after 20s \u{2014} could not reach {addr_for_err}. \
             Check that the nexus-server A2A service is running and reachable, \
             and that firewall rules allow port {port_str}."
        )
    })?
}

/// Inner connection logic (all 3 phases), called under a single timeout.
async fn connect_c2_inner(
    state: &State<'_, ConsoleState>,
    addr: String,
    insecure_network: bool,
) -> Result<ConnectResponse, String> {
    // ── Phase 1: TLS + gRPC connection ────────────────────────────
    // Tunnel URLs use system root CAs (Cloudflare terminates TLS).
    // Direct connections use custom mTLS certs from env or well-known paths.
    let tunnel = is_tunnel_url(&addr);
    let tls = if tunnel {
        info!("tunnel URL detected — using system root CAs (no custom mTLS)");
        None
    } else {
        match nexus_a2a::tls::load_client_config_from_env() {
            Ok(config) => {
                info!("mTLS configured from environment");
                Some(config)
            }
            Err(_) => match nexus_a2a::tls::load_client_config_from_well_known_paths() {
                Some((config, path)) => {
                    info!(path = %path, "mTLS configured from well-known path");
                    Some(config)
                }
                None => None,
            },
        }
    };
    let config = ConnectConfig::default();
    let addr2 = addr.clone();

    let mut client = A2aClient::connect_with_config(&addr2, insecure_network, tls, config)
        .await
        .map_err(|e| {
            let msg = format!("{e:#}");
            let lower = msg.to_lowercase();
            if lower.contains("dns") || lower.contains("resolve") || lower.contains("no such host")
            {
                format!(
                    "DNS resolution failed for {addr2}: cannot resolve hostname. \
                     Verify the address and check DNS settings."
                )
            } else if lower.contains("connection refused") {
                format!(
                    "Connection refused at {addr2}: the server may not be running \
                     or a firewall is blocking the port."
                )
            } else if lower.contains("certificate")
                || lower.contains("tls")
                || lower.contains("ssl")
                || lower.contains("handshake")
            {
                format!(
                    "TLS handshake failed with {addr2}: {msg}. \
                     Verify that NEXUS_CA_CERT matches the server's CA and that \
                     client certs are valid."
                )
            } else {
                format!("connect to {addr2}: {msg}")
            }
        })?;

    let card = client
        .get_agent_card()
        .await
        .map_err(|e| format!("connected but get_agent_card failed: {e}"))?;

    let grpc_authenticated = true;
    let operator_id = Some("console-operator".to_string());

    // ── Phase 2: Mesh connection (WS1 Phase 1d) ────────────────
    let (mesh_authenticated, mesh_peer_id) =
        match try_mesh_connect(state, insecure_network).await {
            Ok(peer_id) => {
                info!(mesh_peer = %peer_id, "console: mesh connected");
                (true, Some(peer_id))
            }
            Err(e) => {
                warn!(error = %e, "console: mesh connection failed \u{2014} continuing with gRPC only");
                (false, None)
            }
        };

    // ── Phase 3: Dual-auth validation ────────────────────────────
    let require_dual = !insecure_network;
    let gate = DualAuthGate::new(require_dual);
    let auth_result = DualAuthGate::build_result(
        grpc_authenticated,
        operator_id,
        mesh_authenticated,
        mesh_peer_id.clone(),
    );

    if let Err(e) = gate.validate(&auth_result) {
        state.clear_connection().await;
        return Err(format!("dual-auth validation failed: {e}"));
    }

    let dual_authenticated = auth_result.is_fully_authenticated();

    let conn = Connection {
        addr: addr.clone(),
        insecure_network,
        client,
        server_card: card.clone(),
    };
    state.set_connection(conn).await;

    Ok(ConnectResponse {
        summary: ConnectionSummary {
            addr,
            insecure_network,
            server_name: card.name,
            server_version: card.version,
        },
        dual_authenticated,
        mesh_peer_id,
    })
}

/// Attempt to spawn a mesh node and connect to the server's mesh
/// address. Returns the local mesh peer ID on success.
async fn try_mesh_connect(
    state: &State<'_, ConsoleState>,
    insecure_network: bool,
) -> Result<String, String> {
    use nexus_common::NodeIdentity;
    use nexus_mesh::MeshNode;

    let identity = NodeIdentity::generate();

    let listen_addr: libp2p::Multiaddr = "/ip4/0.0.0.0/tcp/0"
        .parse()
        .map_err(|e| format!("parse listen addr: {e}"))?;

    let handle = MeshNode::spawn(&identity, listen_addr)
        .map_err(|e| format!("mesh spawn: {e}"))?;

    // Subscribe to heartbeat topic for liveness detection.
    let heartbeat_topic = nexus_mesh::topics::heartbeat();
    handle
        .subscribe(&heartbeat_topic)
        .await
        .map_err(|e| format!("mesh subscribe heartbeat: {e}"))?;

    // Optionally dial the server's mesh address if provided via env.
    if let Ok(mesh_addr) = std::env::var("NEXUS_MESH_ADDR") {
        if let Ok(addr) = mesh_addr.parse::<libp2p::Multiaddr>() {
            handle
                .dial(addr)
                .await
                .map_err(|e| format!("mesh dial: {e}"))?;
        }
    }

    let peer_id = handle.local_peer_id().to_string();
    state.set_mesh(handle).await;
    Ok(peer_id)
}

/// Drop the active connection.
#[tauri::command]
pub async fn disconnect_c2(state: State<'_, ConsoleState>) -> Result<(), String> {
    state.clear_connection().await;
    Ok(())
}

/// Connection metadata snapshot.
#[tauri::command]
pub async fn connection_summary(
    state: State<'_, ConsoleState>,
) -> Result<Option<ConnectionSummary>, String> {
    Ok(state.connection_summary().await)
}

/// Tauri view of one registered agent.
#[derive(Debug, Clone, Serialize)]
pub struct AgentInfo {
    /// Hex peer id.
    pub peer_id: String,
    /// OS label.
    pub os: String,
    /// Version.
    pub version: String,
    /// Tag.
    pub tag: String,
    /// Last seen.
    pub last_seen_unix: u64,
}

/// List currently-registered agents.
#[tauri::command]
pub async fn list_agents(state: State<'_, ConsoleState>) -> Result<Vec<AgentInfo>, String> {
    let mut client = state.client().await.map_err(|e| e.to_string())?;
    let pb_agents = client
        .list_registered_agents()
        .await
        .map_err(|e| format!("list_registered_agents: {e}"))?;
    Ok(pb_agents
        .into_iter()
        .map(|a| AgentInfo {
            peer_id: hex_lower(&a.peer_id),
            os: a.os,
            version: a.version,
            tag: a.tag,
            last_seen_unix: a.last_seen_unix,
        })
        .collect())
}

/// Open a shell session.
#[tauri::command]
pub async fn open_shell_session(
    app: AppHandle,
    state: State<'_, ConsoleState>,
    target_peer_id: Option<String>,
    cols: u16,
    rows: u16,
) -> Result<u64, String> {
    let client = state.client().await.map_err(|e| e.to_string())?;
    let session_id = state.allocate_session_id();
    let (tx, task) = open_session(app, client, session_id, target_peer_id.clone(), cols, rows)
        .await
        .map_err(|e| format!("open_session: {e:#}"))?;
    state
        .insert_session(
            session_id,
            SessionHandle {
                tx,
                task,
                target_agent_id: target_peer_id,
            },
        )
        .await;
    Ok(session_id)
}

/// Push raw bytes to a shell session.
#[tauri::command]
pub async fn send_shell_bytes(
    state: State<'_, ConsoleState>,
    session_id: u64,
    bytes: Vec<u8>,
) -> Result<(), String> {
    let Some(tx) = state.session_tx(session_id).await else {
        return Err(format!("session {session_id} not active"));
    };
    let msg = bytes_request(&format!("console-{session_id}"), bytes);
    tx.send(msg)
        .await
        .map_err(|_| format!("session {session_id} closed"))
}

/// Resize a shell session.
#[tauri::command]
pub async fn resize_shell(
    state: State<'_, ConsoleState>,
    session_id: u64,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    let Some(tx) = state.session_tx(session_id).await else {
        return Err(format!("session {session_id} not active"));
    };
    let frame = ShellControl::ShellResize { cols, rows };
    let msg = control_request(&format!("console-{session_id}"), &frame)
        .map_err(|e| format!("encode resize: {e}"))?;
    tx.send(msg)
        .await
        .map_err(|_| format!("session {session_id} closed"))
}

/// Close a shell session.
#[tauri::command]
pub async fn close_shell_session(
    state: State<'_, ConsoleState>,
    session_id: u64,
) -> Result<(), String> {
    if let Some(handle) = state.remove_session(session_id).await {
        let SessionHandle { tx, task, .. } = handle;
        drop(tx);
        if tokio::time::timeout(std::time::Duration::from_millis(200), task)
            .await
            .is_err()
        {
            warn!(session_id, "session driver did not exit within 200ms");
        }
    }
    Ok(())
}

/// Switch the active tab in the console UI.
///
/// Validates tab_id is in range [0, 14] for the 11 fixed tabs
/// (Dashboard, Transfer, Mesh, Kali, Chat, Workbench, Portainer,
/// Wiki, VsCode, Reports, Kasm) plus dynamic tabs (Shell sessions,
/// AuditLog, TunnelService). Backend hook point for future session
/// routing.
#[tauri::command]
pub async fn switch_tab(tab_id: u64) -> Result<(), String> {
    if tab_id > 14 {
        return Err(format!("invalid tab_id {tab_id}: expected 0..14"));
    }
    Ok(())
}

/// Query whether the console is dual-authenticated (gRPC + mesh).
#[tauri::command]
pub async fn is_dual_authenticated(state: State<'_, ConsoleState>) -> Result<bool, String> {
    Ok(state.is_dual_connected().await)
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

// ---------------------------------------------------------------------
// v1.4.4 — Tauri audit log viewer (Phase 1.4.4).
// ---------------------------------------------------------------------

/// One audit-log record as it travels to the Leptos UI.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
pub struct AuditRecord {
    pub timestamp_unix: u64,
    pub actor: String,
    pub action: String,
    pub resource: String,
    pub prev_hash: String,
    pub record_hash: String,
}

impl From<nexus_a2a::pb::AuditRecordEvent> for AuditRecord {
    fn from(e: nexus_a2a::pb::AuditRecordEvent) -> Self {
        Self {
            timestamp_unix: e.timestamp_unix,
            actor: e.actor,
            action: e.action,
            resource: e.resource,
            prev_hash: e.prev_hash,
            record_hash: e.record_hash,
        }
    }
}

/// Optional filter applied to the stream.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct AuditFilter {
    #[serde(default)]
    pub actor: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub since_unix: u64,
}

/// Tail the last `count` audit records via `StreamAuditRecords`.
#[tauri::command]
pub async fn audit_log_tail(
    state: State<'_, ConsoleState>,
    count: usize,
) -> Result<Vec<AuditRecord>, String> {
    audit_log_filter(state, AuditFilter::default(), count).await
}

/// Subscribe + filter + return up to `count` records, then close the
/// stream.
#[tauri::command]
pub async fn audit_log_filter(
    state: State<'_, ConsoleState>,
    filter: AuditFilter,
    count: usize,
) -> Result<Vec<AuditRecord>, String> {
    use futures::StreamExt as _;
    use std::time::Duration;

    let mut client = state
        .client()
        .await
        .map_err(|e| e.to_string())?;
    let mut stream = client
        .stream_audit_records(nexus_a2a::pb::StreamAuditRecordsRequest {
            actor_filter: filter.actor,
            action_filter: filter.action,
            since_unix: filter.since_unix,
        })
        .await
        .map_err(|e| format!("stream_audit_records: {e}"))?;

    let mut out = Vec::with_capacity(count);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while out.len() < count {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.next()).await {
            Ok(Some(Ok(event))) => out.push(event.into()),
            Ok(Some(Err(status))) => {
                warn!(error = %status, "audit stream error");
                break;
            }
            Ok(None) | Err(_) => break,
        }
    }
    Ok(out)
}

/// Pure-Rust chain-integrity check.
#[tauri::command]
pub fn audit_log_verify(records: Vec<AuditRecord>) -> Result<Option<usize>, String> {
    use blake3::Hasher;
    let genesis = "0".repeat(64);
    let mut prev = genesis.as_str().to_string();
    for (i, record) in records.iter().enumerate() {
        if record.prev_hash != prev {
            return Ok(Some(i));
        }
        let mut hasher = Hasher::new();
        hasher.update(&record.timestamp_unix.to_be_bytes());
        hasher.update(b"|");
        hasher.update(record.actor.as_bytes());
        hasher.update(b"|");
        hasher.update(record.action.as_bytes());
        hasher.update(b"|");
        hasher.update(record.resource.as_bytes());
        hasher.update(b"|");
        hasher.update(record.prev_hash.as_bytes());
        let expected: String = hasher
            .finalize()
            .as_bytes()
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect();
        if expected != record.record_hash {
            return Ok(Some(i));
        }
        prev = record.record_hash.clone();
    }
    Ok(None)
}

// ─── v4.4: Tunnel badge connector ────────────────────────────────────

const SERVICES: &[(&str, &str, Option<&str>, bool)] = &[
    // (suffix, label, tab_mapping, embeddable)
    ("-admin",     "RTPI Admin",       Some("dashboard"),  true),
    ("-kali",      "Kali Desktop",     Some("kali"),       true),
    ("-workbench", "ATT&CK Workbench", Some("workbench"),  true),
    ("-mgmt",      "Portainer",        Some("portainer"),  true),
    ("-wiki",      "Docmost Wiki",     Some("wiki"),       true),
    ("-vscode",    "VS Code Desktop",  Some("vscode"),     true),
    ("-reports",   "SysReptor",        Some("reports"),    true),
    ("-kasm",      "Kasm Portal",      Some("kasm"),       true),
    ("-empire",    "Empire C2",        None,               true),
    ("-registry",  "Registry",         None,               true),
    ("-api",       "RTPI API",         None,               false),
];

/// Build a `TunnelConfig` from a slug and domain, populating all
/// known services with computed URLs.
pub fn build_tunnel_config(slug: &str, domain: &str) -> TunnelConfig {
    let services = SERVICES
        .iter()
        .map(|&(suffix, label, tab_mapping, embeddable)| TunnelService {
            suffix: suffix.to_string(),
            label: label.to_string(),
            url: format!("https://{slug}{suffix}.{domain}"),
            tab_mapping: tab_mapping.map(String::from),
            embeddable,
        })
        .collect();
    TunnelConfig {
        slug: slug.to_string(),
        domain: domain.to_string(),
        services,
    }
}

/// Populate tunnel config from RTPI_SLUG + RTPI_DOMAIN and store it
/// in console state.
#[tauri::command]
pub async fn load_tunnel_config(
    state: State<'_, ConsoleState>,
    slug: String,
    domain: String,
) -> Result<(), String> {
    let config = build_tunnel_config(&slug, &domain);
    info!(slug = %slug, domain = %domain, count = config.services.len(), "tunnel config loaded");
    state.set_tunnel_config(config).await;
    Ok(())
}

/// Return the configured tunnel services (empty vec if not configured).
#[tauri::command]
pub async fn get_tunnel_services(
    state: State<'_, ConsoleState>,
) -> Result<Vec<TunnelService>, String> {
    Ok(state
        .get_tunnel_config()
        .await
        .map(|c| c.services)
        .unwrap_or_default())
}

/// Open a tunnel URL in the system default browser.
#[tauri::command]
pub async fn open_tunnel_url(url: String) -> Result<(), String> {
    open::that(&url).map_err(|e| format!("open URL: {e}"))
}

// ─── WS9 Phase 9e: Topology stream commands ─────────────────────────

use nexus_a2a::pb as pb;

#[derive(Debug, Clone, Serialize)]
pub struct AgentNodeEvent {
    pub agent_id: String,
    pub peer_id: String,
    pub health: i32,
    pub current_tasks: u32,
    pub skills: Vec<String>,
    pub techniques: Vec<String>,
    pub role: String,
    pub last_heartbeat_unix: u64,
}

impl From<pb::AgentNodeProto> for AgentNodeEvent {
    fn from(a: pb::AgentNodeProto) -> Self {
        Self {
            agent_id: a.agent_id,
            peer_id: a.peer_id,
            health: a.health,
            current_tasks: a.current_tasks,
            skills: a.skills,
            techniques: a.techniques,
            role: a.role,
            last_heartbeat_unix: a.last_heartbeat_unix,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct MeshEdgeEvent {
    pub source_agent_id: String,
    pub target_agent_id: String,
    pub edge_type: i32,
    pub traffic_rate_bps: f32,
    pub is_active: bool,
}

impl From<pb::MeshEdgeProto> for MeshEdgeEvent {
    fn from(e: pb::MeshEdgeProto) -> Self {
        Self {
            source_agent_id: e.source_agent_id,
            target_agent_id: e.target_agent_id,
            edge_type: e.edge_type,
            traffic_rate_bps: e.traffic_rate_bps,
            is_active: e.is_active,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FlowEventPayload {
    pub source_agent_id: String,
    pub target_agent_id: String,
    pub edge_type: i32,
    pub task_id: String,
    pub payload_bytes: u32,
    pub timestamp_unix: u64,
}

impl From<pb::FlowEventProto> for FlowEventPayload {
    fn from(f: pb::FlowEventProto) -> Self {
        Self {
            source_agent_id: f.source_agent_id,
            target_agent_id: f.target_agent_id,
            edge_type: f.edge_type,
            task_id: f.task_id,
            payload_bytes: f.payload_bytes,
            timestamp_unix: f.timestamp_unix,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BarometerEvent {
    pub global_score: f32,
    pub per_agent: std::collections::HashMap<String, f32>,
    pub controller_state: String,
    pub throttle_floor: f32,
}

impl From<pb::NoiseBarometerProto> for BarometerEvent {
    fn from(b: pb::NoiseBarometerProto) -> Self {
        Self {
            global_score: b.global_score,
            per_agent: b.per_agent,
            controller_state: b.controller_state,
            throttle_floor: b.throttle_floor,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TopologySnapshotEvent {
    pub agents: Vec<AgentNodeEvent>,
    pub edges: Vec<MeshEdgeEvent>,
    pub flows: Vec<FlowEventPayload>,
    pub barometer: Option<BarometerEvent>,
    pub sequence_number: u64,
    pub timestamp_unix: u64,
}

impl From<pb::MeshTopologySnapshot> for TopologySnapshotEvent {
    fn from(s: pb::MeshTopologySnapshot) -> Self {
        Self {
            agents: s.agents.into_iter().map(AgentNodeEvent::from).collect(),
            edges: s.edges.into_iter().map(MeshEdgeEvent::from).collect(),
            flows: s.flows.into_iter().map(FlowEventPayload::from).collect(),
            barometer: s.barometer.map(BarometerEvent::from),
            sequence_number: s.sequence_number,
            timestamp_unix: s.snapshot_timestamp_unix,
        }
    }
}

#[tauri::command]
pub async fn start_topology_stream(
    app: AppHandle,
    state: State<'_, ConsoleState>,
    interval_ms: Option<u32>,
    include_flows: Option<bool>,
    include_barometer: Option<bool>,
) -> Result<(), String> {
    use tokio::sync::watch;

    if state.is_topology_streaming().await {
        return Err("Topology stream already running".into());
    }

    let mut client = state.client().await.map_err(|e| e.to_string())?;

    let request = pb::MeshTopologyRequest {
        include_flows: include_flows.unwrap_or(true),
        include_barometer: include_barometer.unwrap_or(true),
        flow_batch_ms: 500,
        snapshot_interval_ms: interval_ms.unwrap_or(5000),
    };

    let mut stream = client
        .stream_mesh_topology(request)
        .await
        .map_err(|e| format!("topology stream: {e}"))?;

    let (stop_tx, mut stop_rx) = watch::channel(false);
    state.set_topology_stop(stop_tx).await;

    tokio::spawn(async move {
        let mut backoff_ms: u64 = 1000;
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    info!("topology stream: stop signal received");
                    break;
                }
                frame = stream.message() => {
                    match frame {
                        Ok(Some(snapshot)) => {
                            backoff_ms = 1000;
                            let event = TopologySnapshotEvent::from(snapshot);
                            if let Err(e) = app.emit("topology-snapshot", &event) {
                                warn!("topology stream: emit failed: {e}");
                            }
                        }
                        Ok(None) => {
                            info!("topology stream: server closed");
                            break;
                        }
                        Err(e) => {
                            warn!("topology stream error: {e}, reconnecting in {backoff_ms}ms");
                            tokio::time::sleep(std::time::Duration::from_millis(backoff_ms)).await;
                            backoff_ms = (backoff_ms * 2).min(30_000);
                        }
                    }
                }
            }
        }
    });

    Ok(())
}

#[tauri::command]
pub async fn stop_topology_stream(
    state: State<'_, ConsoleState>,
) -> Result<bool, String> {
    Ok(state.stop_topology().await)
}

// ─── Post-connect health monitor ───────────────────────────────────

/// Background health monitor that pings the C2 periodically and emits
/// `c2-health` ("ok") or `c2-disconnected` events.
#[tauri::command]
pub async fn start_health_monitor(
    app: AppHandle,
    state: State<'_, ConsoleState>,
) -> Result<(), String> {
    let mut client = state.client().await.map_err(|e| e.to_string())?;

    tokio::spawn(async move {
        let mut consecutive_failures: u32 = 0;
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            interval.tick().await;
            match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                client.get_agent_card(),
            )
            .await
            {
                Ok(Ok(_)) => {
                    consecutive_failures = 0;
                    let _ = app.emit("c2-health", "ok");
                }
                _ => {
                    consecutive_failures += 1;
                    warn!(
                        consecutive_failures,
                        "health monitor: C2 ping failed"
                    );
                    if consecutive_failures >= 3 {
                        let _ = app.emit(
                            "c2-disconnected",
                            "health check failed 3 consecutive times",
                        );
                        break;
                    }
                }
            }
        }
    });

    Ok(())
}

// ── Stub commands — UI-side components pending backend implementation ──────────
//
// These three commands back operator-console UI components (approval queue,
// steering panel, chat input bar) whose full backend wiring is not yet built.
// They are registered in `main.rs`'s `generate_handler!`, so they MUST exist
// and carry `#[tauri::command]` or the entire console fails to compile. Each
// performs minimal input validation and logs the request, giving the UI a
// working, honest contract until the real backend lands.

/// Response returned by [`steer_agent`]. The frontend reads the `message` field.
#[derive(Debug, Clone, Serialize)]
pub struct SteerResponse {
    /// Human-readable acknowledgement shown in the steering panel.
    pub message: String,
    /// Echo of the requested action (e.g. "pause", "resume", "redirect").
    pub action: String,
}

/// Submit an operator approval decision for a pending agent action.
///
/// Stub: validates the approval id and records the decision. A real approval
/// pipeline (A2A dual-auth gate) will replace the body; the signature is stable.
#[tauri::command]
pub async fn submit_approval(
    approval_id: String,
    approved: bool,
    reason: String,
) -> Result<(), String> {
    if approval_id.trim().is_empty() {
        return Err("approval_id must not be empty".into());
    }
    info!(approval_id = %approval_id, approved, reason = %reason, "operator approval recorded (stub)");
    Ok(())
}

/// Issue a mid-task steering instruction to a live agent.
///
/// Stub: validates inputs and echoes an acknowledgement. The real backend will
/// route the instruction over the A2A control plane.
#[tauri::command]
pub async fn steer_agent(
    agent_id: String,
    task_id: String,
    action: String,
    instruction: String,
) -> Result<SteerResponse, String> {
    if agent_id.trim().is_empty() {
        return Err("agent_id must not be empty".into());
    }
    if action.trim().is_empty() {
        return Err("action must not be empty".into());
    }
    info!(agent_id = %agent_id, task_id = %task_id, action = %action, instruction = %instruction, "agent steering accepted (stub)");
    Ok(SteerResponse {
        message: format!("steering '{action}' accepted for agent {agent_id} (stub)"),
        action,
    })
}

/// Send a chat message from the console to the agent/harness chat channel.
///
/// Stub: validates content and returns an acknowledgement string. The real
/// backend will forward the message to the harness session.
#[tauri::command]
pub async fn send_chat_message(
    mode: String,
    content: String,
    session_id: String,
) -> Result<String, String> {
    if content.trim().is_empty() {
        return Err("content must not be empty".into());
    }
    info!(mode = %mode, session_id = %session_id, len = content.len(), "chat message accepted (stub)");
    Ok(format!("queued {} char(s) in '{mode}' mode (stub)", content.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hex_lower_empty() {
        assert_eq!(hex_lower(&[]), "");
    }

    #[test]
    fn test_hex_lower_known_values() {
        assert_eq!(hex_lower(&[0x00]), "00");
        assert_eq!(hex_lower(&[0xff]), "ff");
        assert_eq!(hex_lower(&[0xde, 0xad, 0xbe, 0xef]), "deadbeef");
    }

    #[test]
    fn test_audit_log_verify_empty_chain() {
        let result = audit_log_verify(vec![]).unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn test_audit_log_verify_valid_chain() {
        use blake3::Hasher;

        let genesis = "0".repeat(64);

        let make_hash = |ts: u64, actor: &str, action: &str, resource: &str, prev: &str| -> String {
            let mut h = Hasher::new();
            h.update(&ts.to_be_bytes());
            h.update(b"|");
            h.update(actor.as_bytes());
            h.update(b"|");
            h.update(action.as_bytes());
            h.update(b"|");
            h.update(resource.as_bytes());
            h.update(b"|");
            h.update(prev.as_bytes());
            h.finalize().as_bytes().iter().map(|b| format!("{:02x}", b)).collect()
        };

        let hash0 = make_hash(1000, "operator", "login", "console", &genesis);
        let hash1 = make_hash(1001, "operator", "shell_open", "agent-001", &hash0);

        let records = vec![
            AuditRecord {
                timestamp_unix: 1000,
                actor: "operator".into(),
                action: "login".into(),
                resource: "console".into(),
                prev_hash: genesis,
                record_hash: hash0.clone(),
            },
            AuditRecord {
                timestamp_unix: 1001,
                actor: "operator".into(),
                action: "shell_open".into(),
                resource: "agent-001".into(),
                prev_hash: hash0,
                record_hash: hash1,
            },
        ];

        let result = audit_log_verify(records).unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn test_audit_log_verify_detects_tampered_record() {
        let genesis = "0".repeat(64);
        let records = vec![AuditRecord {
            timestamp_unix: 1000,
            actor: "operator".into(),
            action: "login".into(),
            resource: "console".into(),
            prev_hash: genesis,
            record_hash: "bad_hash".into(),
        }];

        let result = audit_log_verify(records).unwrap();
        assert_eq!(result, Some(0));
    }

    #[test]
    fn test_audit_filter_default() {
        let filter = AuditFilter::default();
        assert!(filter.actor.is_empty());
        assert!(filter.action.is_empty());
        assert_eq!(filter.since_unix, 0);
    }

    #[test]
    fn test_switch_tab_valid_ids() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        for id in 0..=14 {
            assert!(rt.block_on(switch_tab(id)).is_ok());
        }
    }

    #[test]
    fn test_switch_tab_invalid_id_rejected() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        assert!(rt.block_on(switch_tab(15)).is_err());
        assert!(rt.block_on(switch_tab(99)).is_err());
    }

    // ── Stub command regression tests ─────────────────────────────────────────
    // Guard that the three UI-facing stub commands exist with the signatures
    // main.rs registers (added to generate_handler! in v3.8 WS3) and behave
    // sensibly. Prevents recurrence of the "could not find __cmd__*" build break.

    #[test]
    fn test_submit_approval_accepts_decision() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        assert!(rt
            .block_on(submit_approval("appr-1".into(), true, String::new()))
            .is_ok());
        assert!(rt
            .block_on(submit_approval("appr-2".into(), false, "denied".into()))
            .is_ok());
    }

    #[test]
    fn test_submit_approval_rejects_empty_id() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        assert!(rt
            .block_on(submit_approval("  ".into(), true, String::new()))
            .is_err());
    }

    #[test]
    fn test_steer_agent_echoes_action() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let resp = rt
            .block_on(steer_agent(
                "agent-1".into(),
                String::new(),
                "pause".into(),
                String::new(),
            ))
            .expect("valid steer request");
        assert_eq!(resp.action, "pause");
        assert!(resp.message.contains("pause"));
        assert!(resp.message.contains("agent-1"));
    }

    #[test]
    fn test_steer_agent_rejects_empty_action_or_agent() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        assert!(rt
            .block_on(steer_agent("agent-1".into(), String::new(), "".into(), String::new()))
            .is_err());
        assert!(rt
            .block_on(steer_agent("".into(), String::new(), "pause".into(), String::new()))
            .is_err());
    }

    #[test]
    fn test_send_chat_message_acknowledges() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let ack = rt
            .block_on(send_chat_message(
                "chat".into(),
                "hello world".into(),
                "sess-1".into(),
            ))
            .expect("non-empty content accepted");
        assert!(ack.contains("chat"));
    }

    #[test]
    fn test_send_chat_message_rejects_empty_content() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        assert!(rt
            .block_on(send_chat_message("chat".into(), "   ".into(), "sess-1".into()))
            .is_err());
    }

    #[test]
    fn test_build_tunnel_config() {
        let config = build_tunnel_config("c3s", "onoiroi.us");
        assert_eq!(config.slug, "c3s");
        assert_eq!(config.domain, "onoiroi.us");
        assert_eq!(config.services.len(), 11);
        assert_eq!(config.services[0].url, "https://c3s-admin.onoiroi.us");
        assert_eq!(config.services[0].tab_mapping, Some("dashboard".to_string()));
        // Status-bar-only service has no tab mapping.
        let empire = config.services.iter().find(|s| s.suffix == "-empire").unwrap();
        assert!(empire.tab_mapping.is_none());
        assert!(empire.embeddable);
        // API service is not embeddable.
        let api = config.services.iter().find(|s| s.suffix == "-api").unwrap();
        assert!(!api.embeddable);
    }
}
