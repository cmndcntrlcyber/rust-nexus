//! Tab bar component with Right-Ctrl+Arrow keyboard navigation (Phase 3a).

use std::cell::Cell;
use std::rc::Rc;

use leptos::prelude::*;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;

/// Tab identifiers for the 4-tab console layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum TabId {
    /// Shell terminal (tab 1).
    Terminal = 1,
    /// Audit log viewer (tab 2).
    AuditLog = 2,
    /// File transfer (tab 3).
    FileTransfer = 3,
    /// Multi-channel messaging (tab 4).
    Messaging = 4,
}

impl TabId {
    /// Human-readable label for the tab button.
    pub fn label(self) -> &'static str {
        match self {
            Self::Terminal => "Terminal",
            Self::AuditLog => "Audit Log",
            Self::FileTransfer => "File Transfer",
            Self::Messaging => "Messaging",
        }
    }

    /// Convert 1-based index to `TabId`. Returns `None` for out-of-range.
    pub fn from_index(index: u32) -> Option<Self> {
        match index {
            1 => Some(Self::Terminal),
            2 => Some(Self::AuditLog),
            3 => Some(Self::FileTransfer),
            4 => Some(Self::Messaging),
            _ => None,
        }
    }

    /// 1-based tab index.
    pub fn index(self) -> u32 {
        self as u32
    }

    fn next(self) -> Self {
        Self::from_index((self.index() % 4) + 1).unwrap()
    }

    fn prev(self) -> Self {
        Self::from_index(((self.index() + 2) % 4) + 1).unwrap()
    }
}

const ALL_TABS: [TabId; 4] = [
    TabId::Terminal,
    TabId::AuditLog,
    TabId::FileTransfer,
    TabId::Messaging,
];

/// Horizontal tab bar with 4 tabs and keyboard shortcuts.
///
/// Right-Ctrl + ArrowDown cycles forward; Right-Ctrl + ArrowUp cycles back.
#[component]
pub fn TabBar(
    /// Currently active tab.
    active: ReadSignal<TabId>,
    /// Writer for active tab.
    set_active: WriteSignal<TabId>,
) -> impl IntoView {
    // Right-Ctrl + Arrow keyboard navigation.
    // We track the right Ctrl key separately because KeyboardEvent.ctrlKey
    // doesn't distinguish left from right.
    Effect::new(move |_| {
        let right_ctrl = Rc::new(Cell::new(false));

        let rc = Rc::clone(&right_ctrl);
        let keydown = Closure::wrap(Box::new(move |ev: web_sys::KeyboardEvent| {
            if ev.key() == "Control" && ev.location() == 2 {
                rc.set(true);
                return;
            }
            if !rc.get() {
                return;
            }
            match ev.key().as_str() {
                "ArrowUp" => {
                    ev.prevent_default();
                    set_active.update(|t| *t = t.prev());
                }
                "ArrowDown" => {
                    ev.prevent_default();
                    set_active.update(|t| *t = t.next());
                }
                _ => {}
            }
        }) as Box<dyn FnMut(web_sys::KeyboardEvent)>);

        let rc = Rc::clone(&right_ctrl);
        let keyup = Closure::wrap(Box::new(move |ev: web_sys::KeyboardEvent| {
            if ev.key() == "Control" && ev.location() == 2 {
                rc.set(false);
            }
        }) as Box<dyn FnMut(web_sys::KeyboardEvent)>);

        if let Some(w) = web_sys::window() {
            let _ =
                w.add_event_listener_with_callback("keydown", keydown.as_ref().unchecked_ref());
            let _ = w.add_event_listener_with_callback("keyup", keyup.as_ref().unchecked_ref());
        }
        keydown.forget();
        keyup.forget();
    });

    view! {
        <nav class="tab-bar">
            {ALL_TABS.into_iter().map(|tab| {
                let is_active = move || active.get() == tab;
                view! {
                    <button
                        class="tab-button"
                        class:active=is_active
                        on:click=move |_| set_active.set(tab)
                    >
                        {tab.label()}
                    </button>
                }
            }).collect_view()}
        </nav>
    }
}
