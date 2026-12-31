//! File transfer tab (Phase 3c).
//!
//! Scaffold for file upload/download with drag-and-drop, progress tracking,
//! BLAKE3 hash verification, and Ed25519 signature status display.

use leptos::prelude::*;
use serde::{Deserialize, Serialize};

/// One file transfer entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferEntry {
    /// Filename.
    pub filename: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// Upload or download.
    pub direction: TransferDirection,
    /// 0.0–1.0 progress.
    pub progress: f64,
    /// BLAKE3 hash of the file, once computed.
    pub blake3_hash: Option<String>,
    /// Ed25519 signature verification result.
    pub signature_valid: Option<bool>,
    /// Current status.
    pub status: TransferStatus,
}

/// Transfer direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferDirection {
    /// Client → server.
    Upload,
    /// Server → client.
    Download,
}

/// Transfer lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransferStatus {
    /// Queued.
    Pending,
    /// Actively transferring.
    InProgress,
    /// Successfully finished.
    Completed,
    /// Error occurred.
    Failed,
}

/// File transfer tab component.
#[component]
pub fn FileTransferTab() -> impl IntoView {
    let (transfers, set_transfers) = signal::<Vec<TransferEntry>>(Vec::new());
    let (drag_hover, set_drag_hover) = signal(false);

    let on_dragover = move |ev: web_sys::DragEvent| {
        ev.prevent_default();
        set_drag_hover.set(true);
    };
    let on_dragleave = move |_: web_sys::DragEvent| {
        set_drag_hover.set(false);
    };
    let on_drop = move |ev: web_sys::DragEvent| {
        ev.prevent_default();
        set_drag_hover.set(false);
        // Extract file names from the DataTransfer for preview.
        // Full transfer logic (Tauri command → gRPC upload) is a follow-up.
        if let Some(dt) = ev.data_transfer() {
            if let Some(files) = dt.files() {
                for i in 0..files.length() {
                    if let Some(file) = files.get(i) {
                        set_transfers.update(|list| {
                            list.push(TransferEntry {
                                filename: file.name(),
                                size_bytes: file.size() as u64,
                                direction: TransferDirection::Upload,
                                progress: 0.0,
                                blake3_hash: None,
                                signature_valid: None,
                                status: TransferStatus::Pending,
                            });
                        });
                    }
                }
            }
        }
    };

    view! {
        <section class="file-transfer-tab">
            <h2>"File Transfer"</h2>
            <div
                class="drop-zone"
                class:hover=move || drag_hover.get()
                on:dragover=on_dragover
                on:dragleave=on_dragleave
                on:drop=on_drop
            >
                <p class="drop-label">"Drop files here to upload"</p>
                <p class="drop-hint">"Files are hashed with BLAKE3 and signatures verified with Ed25519"</p>
            </div>
            <div class="transfer-list">
                <Show
                    when=move || !transfers.with(Vec::is_empty)
                    fallback=move || view! {
                        <p class="empty-transfers">"No active transfers"</p>
                    }
                >
                    <table class="transfer-table">
                        <thead>
                            <tr>
                                <th>"File"</th>
                                <th>"Size"</th>
                                <th>"Direction"</th>
                                <th>"Progress"</th>
                                <th>"BLAKE3"</th>
                                <th>"Signature"</th>
                                <th>"Status"</th>
                            </tr>
                        </thead>
                        <tbody>
                            <For
                                each=move || transfers.get()
                                key=|t| t.filename.clone()
                                children=move |entry| {
                                    let hash_display = entry.blake3_hash.clone()
                                        .map(|h| shorten_hash(&h))
                                        .unwrap_or_else(|| "\u{2014}".to_string());
                                    let sig_class = match entry.signature_valid {
                                        Some(true) => "sig-valid",
                                        Some(false) => "sig-invalid",
                                        None => "sig-pending",
                                    };
                                    let sig_label = match entry.signature_valid {
                                        Some(true) => "Valid",
                                        Some(false) => "INVALID",
                                        None => "Pending",
                                    };
                                    let dir_label = match entry.direction {
                                        TransferDirection::Upload => "Upload",
                                        TransferDirection::Download => "Download",
                                    };
                                    let status_label = match entry.status {
                                        TransferStatus::Pending => "Pending",
                                        TransferStatus::InProgress => "In Progress",
                                        TransferStatus::Completed => "Completed",
                                        TransferStatus::Failed => "Failed",
                                    };
                                    let pct = format!("width: {}%", (entry.progress * 100.0) as u32);
                                    view! {
                                        <tr>
                                            <td class="filename">{entry.filename.clone()}</td>
                                            <td>{format_size(entry.size_bytes)}</td>
                                            <td>{dir_label}</td>
                                            <td>
                                                <div class="progress-bar">
                                                    <div class="progress-fill" style=pct />
                                                </div>
                                            </td>
                                            <td class="hash">{hash_display}</td>
                                            <td class=sig_class>{sig_label}</td>
                                            <td>{status_label}</td>
                                        </tr>
                                    }
                                }
                            />
                        </tbody>
                    </table>
                </Show>
            </div>
        </section>
    }
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

fn shorten_hash(hex: &str) -> String {
    if hex.len() > 12 {
        format!("{}…{}", &hex[..6], &hex[hex.len() - 6..])
    } else {
        hex.to_string()
    }
}
