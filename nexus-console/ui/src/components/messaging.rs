//! Multi-channel messaging tab (Phase 3e).
//!
//! Four preset channels. The "Agent Harness" channel is intended to wire
//! to the `StreamHarnessTask` bidi RPC once available.

use leptos::prelude::*;
use serde::{Deserialize, Serialize};

/// Channel identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// Organisation-scoped LLM assistant.
    OrgLlm,
    /// Operations manager feed.
    OpsManager,
    /// Agent harness task stream (wires to bidi RPC).
    AgentHarness,
    /// Peer-to-peer operator chat.
    Coworkers,
}

impl Channel {
    /// Display label.
    pub fn label(self) -> &'static str {
        match self {
            Self::OrgLlm => "Org LLM",
            Self::OpsManager => "Ops Manager",
            Self::AgentHarness => "Agent Harness",
            Self::Coworkers => "Coworkers",
        }
    }
}

const ALL_CHANNELS: [Channel; 4] = [
    Channel::OrgLlm,
    Channel::OpsManager,
    Channel::AgentHarness,
    Channel::Coworkers,
];

/// One chat message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    /// Sender name.
    pub sender: String,
    /// Unix timestamp.
    pub timestamp_unix: u64,
    /// Message body.
    pub body: String,
}

/// Messaging tab component.
#[component]
pub fn MessagingTab() -> impl IntoView {
    let (active_channel, set_active_channel) = signal(Channel::OrgLlm);
    let (messages, set_messages) = signal::<Vec<ChatMessage>>(Vec::new());
    let (input_text, set_input_text) = signal(String::new());

    let do_send = move || {
        let text = input_text.get();
        if text.trim().is_empty() {
            return;
        }
        set_messages.update(|msgs| {
            msgs.push(ChatMessage {
                sender: "operator".to_string(),
                timestamp_unix: (js_sys::Date::now() / 1000.0) as u64,
                body: text.clone(),
            });
        });
        set_input_text.set(String::new());

        if active_channel.get() == Channel::AgentHarness {
            // TODO(v3.8): send via StreamHarnessTask bidi RPC
            web_sys::console::log_1(&wasm_bindgen::JsValue::from_str(
                "messaging: Agent Harness send (stub — awaiting StreamHarnessTask RPC)",
            ));
        }
    };

    view! {
        <section class="messaging-tab">
            <aside class="channel-sidebar">
                <h3>"Channels"</h3>
                <ul>
                    {ALL_CHANNELS.into_iter().map(|ch| {
                        let is_active = move || active_channel.get() == ch;
                        view! {
                            <li
                                class:active=is_active
                                on:click=move |_| {
                                    set_active_channel.set(ch);
                                    set_messages.set(Vec::new());
                                }
                            >
                                {ch.label()}
                            </li>
                        }
                    }).collect_view()}
                </ul>
            </aside>
            <div class="message-area">
                <div class="message-header">
                    <h2>{move || active_channel.get().label()}</h2>
                </div>
                <div class="message-list">
                    <For
                        each=move || messages.get()
                        key=|m| format!("{}-{}", m.timestamp_unix, m.sender)
                        children=move |msg| {
                            view! {
                                <div class="chat-message">
                                    <span class="msg-sender">{msg.sender.clone()}</span>
                                    <span class="msg-time">{format_timestamp(msg.timestamp_unix)}</span>
                                    <p class="msg-body">{msg.body.clone()}</p>
                                </div>
                            }
                        }
                    />
                    <Show when=move || messages.with(Vec::is_empty)>
                        <p class="empty-messages">"No messages in this channel"</p>
                    </Show>
                </div>
                <div class="message-input">
                    <input
                        type="text"
                        placeholder="Type a message\u{2026}"
                        prop:value=move || input_text.get()
                        on:input=move |ev| set_input_text.set(event_target_value(&ev))
                        on:keydown=move |ev: web_sys::KeyboardEvent| {
                            if ev.key() == "Enter" && !ev.shift_key() {
                                ev.prevent_default();
                                do_send();
                            }
                        }
                    />
                    <button on:click=move |_| do_send()>"Send"</button>
                </div>
            </div>
        </section>
    }
}

fn format_timestamp(unix: u64) -> String {
    let date = js_sys::Date::new_0();
    date.set_time((unix as f64) * 1000.0);
    let h = date.get_hours();
    let m = date.get_minutes();
    format!("{h:02}:{m:02}")
}
