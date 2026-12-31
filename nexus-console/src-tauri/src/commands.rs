//! Tauri commands invoked by the WASM frontend.

use nexus_a2a::framing::{bytes_request, control_request, ShellControl};
use nexus_a2a::A2aClient;
use serde::Serialize;
use tauri::{AppHandle, State};
use tracing::{info, warn};

use crate::session::open_session;
use crate::state::{Connection, ConnectionSummary, ConsoleState, SessionHandle};

/// Result of `connect_c2`.
#[derive(Debug, Clone, Serialize)]
pub struct ConnectResponse {
    /// Same fields as `ConnectionSummary`.
    #[serde(flatten)]
    pub summary: ConnectionSummary,
}

/// Connect to the C2's A2A service.
#[tauri::command]
pub async fn connect_c2(
    state: State<'_, ConsoleState>,
    addr: String,
    insecure_network: bool,
) -> Result<ConnectResponse, String> {
    info!(c2 = %addr, insecure_network, "console: connecting");
    let mut client = A2aClient::connect(&addr, insecure_network)
        .await
        .map_err(|e| format!("connect: {e:#}"))?;
    let card = client
        .get_agent_card()
        .await
        .map_err(|e| format!("get_agent_card: {e}"))?;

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
    })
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
//
// Wraps the v1.4.3 `StreamAuditRecords` A2A RPC so the Leptos UI can
// tail records, apply filters, and run integrity verification against
// a snapshot. The chain-integrity check is pure Rust (no extra RPC
// roundtrip), since `BLAKE3(prev_hash || canonical_bytes)` is the same
// formula whether the records came from disk or from the wire.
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
///
/// Implementation: subscribe to the broadcast stream, accumulate up
/// to `count` records or until the deadline fires, then return.
/// Operators wire a longer-running streaming command for live tail
/// (v1.5 work — the v1.4 surface is a snapshot grab).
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
        .clone_client()
        .await
        .ok_or_else(|| "not connected".to_string())?;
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

/// Pure-Rust chain-integrity check. Walks the supplied records,
/// recomputes each record's hash and confirms it matches the
/// declared `record_hash`. Returns the index of the first broken
/// record on failure, or `None` on success.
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

// Suppress dead-code warning on `hex_lower` if no upstream caller
// references it in this build (it's used by existing shell-session
// commands).
#[allow(dead_code)]
fn _hex_lower_used_for_shell_sessions(b: &[u8]) -> String {
    hex_lower(b)
}

// ---------------------------------------------------------------------
// v3.8 — Tab switching (Phase 3a).
// ---------------------------------------------------------------------

/// Switch the active console tab by 1-based index (1–4).
///
/// Returns the validated index on success. The frontend uses this as
/// a coordination point; the backend may also emit a `switch-tab`
/// event for programmatic navigation.
#[tauri::command]
pub fn switch_tab(index: u32) -> Result<u32, String> {
    if !(1..=4).contains(&index) {
        return Err(format!("invalid tab index {index}: must be 1\u{2013}4"));
    }
    Ok(index)
}
