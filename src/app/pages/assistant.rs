use dioxus::prelude::*;
use serde_json::Value;

use crate::app::{
    api,
    assistant::{Access, Connection, Reply, Request, PATH},
    components::Layout,
    Route,
};

const USAGE: &str = "https://chatgpt.com/settings/usage";

#[component]
pub fn ChatAssistant() -> Element {
    let mut view = use_signal(|| None::<Reply>);
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut prompt = use_signal(String::new);
    let mut access = use_signal(Access::default);
    let mut zone = use_signal(String::new);
    let mut sent = use_signal(|| None::<String>);
    let mut turn = use_signal(Reply::default);

    let refresh = use_callback(move |()| {
        spawn(async move {
            match api::fetch_json::<Reply>(PATH).await {
                Ok(reply) => {
                    // Polling keeps the outgoing URL visible while consent is pending.
                    let url = view
                        .peek()
                        .as_ref()
                        .and_then(|old| old.authorization_url.clone());
                    let reply = if reply.connection == Connection::Waiting {
                        Reply {
                            authorization_url: url,
                            ..reply
                        }
                    } else {
                        reply
                    };
                    if reply.connection != Connection::Connected
                        && reply.connection != Connection::Waiting
                    {
                        turn.set(Reply::default());
                        sent.set(None);
                    }
                    view.set(Some(reply));
                    error.set(None);
                }
                Err(message) => {
                    error.set(api::suppress_controller_unauthorized(message).or_else(|| {
                        Some("Unlock UHC owner access, then check the connection again.".into())
                    }))
                }
            }
        });
    });
    use_future(move || async move {
        refresh.call(());
    });
    #[cfg(target_arch = "wasm32")]
    use_future(move || async move {
        loop {
            gloo_timers::future::TimeoutFuture::new(1500).await;
            if !busy()
                && view
                    .peek()
                    .as_ref()
                    .is_some_and(|reply| reply.connection == Connection::Waiting)
            {
                refresh.call(());
            }
        }
    });

    let send = use_callback(move |request: Request| {
        if busy() {
            return;
        }
        busy.set(true);
        error.set(None);
        let is_chat = matches!(request, Request::Chat { .. });
        let is_approval = matches!(request, Request::Confirm { .. } | Request::Decline { .. });
        if is_chat {
            sent.set(None);
            turn.set(Reply::default());
        }
        spawn(async move {
            match api::post_json::<_, Reply>(PATH, &request).await {
                Ok(reply) => {
                    if is_chat
                        && (reply.answer.is_some()
                            || reply.proposal.is_some()
                            || !reply.receipts.is_empty())
                    {
                        if let Request::Chat { message, .. } = &request {
                            sent.set(Some(message.clone()));
                        }
                        prompt.set(String::new());
                    }
                    if is_chat || is_approval {
                        turn.set(reply.clone());
                    }
                    if matches!(request, Request::SignOut)
                        || reply.connection == Connection::Reconnect
                    {
                        turn.set(Reply::default());
                        sent.set(None);
                        prompt.set(String::new());
                        access.set(Access::Read);
                        zone.set(String::new());
                    }
                    view.set(Some(reply));
                }
                Err(message) => error.set(
                    api::suppress_controller_unauthorized(message)
                        .or_else(|| Some("Unlock UHC owner access, then try again.".into())),
                ),
            }
            busy.set(false);
        });
    });

    let snapshot = view();
    let connection = snapshot.as_ref().map(|reply| reply.connection);
    let current = turn();
    let awaiting = current.proposal.is_some();
    let selected_room = zone();
    let current_access = access();
    let needs_room = matches!(current_access, Access::Control | Access::Configure);
    let can_send = !busy()
        && !awaiting
        && !prompt().trim().is_empty()
        && (!needs_room || !selected_room.is_empty());

    rsx! {
        Layout { title: "Assistant".to_string(), nav_active: "assistant".to_string(),
            section { class: "mx-auto max-w-3xl space-y-6",
                header { class: "space-y-2",
                    h1 { class: "text-2xl font-bold", "Assistant" }
                    p { class: "text-secondary", "Ask about listening, playback, or supported bridge configuration. UHC shows the exact change before you approve it." }
                }
                if let Some(message) = error() {
                    p { role: "alert", class: "text-error text-sm", "{message}" }
                }
                if let Some(note) = snapshot.as_ref().and_then(|reply| reply.notice.as_ref()) {
                    p { role: "status", class: "text-sm text-secondary", "{note}" }
                }
                if connection == Some(Connection::Connected) {
                    div { class: "flex flex-wrap items-center gap-x-4 gap-y-2 border-y border-default py-3 text-sm",
                        strong { "Using ChatGPT plan" }
                        if let Some(account) = snapshot.as_ref().and_then(|reply| reply.account.as_ref()) {
                            span { class: "break-all text-secondary", "{account}" }
                        }
                        a { class: "underline", href: USAGE, target: "_blank", rel: "noopener noreferrer", "Manage usage" }
                        button { class: "btn btn-outline ml-auto", disabled: busy(), onclick: move |_| send.call(Request::SignOut), "Sign out" }
                    }
                    if let Some(message) = sent() {
                        div { class: "space-y-1",
                            h2 { class: "text-sm font-semibold", "Your request" }
                            p { class: "whitespace-pre-wrap break-words text-secondary", "{message}" }
                        }
                    }
                    if let Some(answer) = current.answer.as_ref() {
                        div { class: "space-y-1", aria_live: "polite",
                            h2 { class: "text-sm font-semibold", "ChatGPT" }
                            p { class: "whitespace-pre-wrap break-words", "{answer}" }
                        }
                    }
                    if let Some(proposal) = current.proposal.as_ref() {
                        div { class: "card space-y-3 p-4", aria_live: "polite",
                            h2 { class: "font-semibold", "Approve this change?" }
                            p { class: "text-sm text-secondary", "UHC has not applied it. The approval expires in two minutes." }
                            p { class: "break-words font-mono text-sm", "{proposal.tool}" }
                            pre { class: "overflow-auto whitespace-pre-wrap break-words text-sm", "{format_args(&proposal.arguments)}" }
                            div { class: "flex flex-wrap gap-2",
                                button { class: "btn btn-primary", disabled: busy(), onclick: { let id = proposal.id.clone(); move |_| send.call(Request::Confirm { id: id.clone() }) }, "Apply change" }
                                button { class: "btn btn-outline", disabled: busy(), onclick: { let id = proposal.id.clone(); move |_| send.call(Request::Decline { id: id.clone() }) }, "Decline" }
                            }
                        }
                    }
                    if !current.receipts.is_empty() {
                        details { class: "border-y border-default py-3",
                            summary { class: "cursor-pointer text-sm font-medium", "UHC tool outcomes" }
                            ul { class: "mt-2 space-y-2",
                                for (index, receipt) in current.receipts.iter().enumerate() {
                                    li { key: "{index}", class: "space-y-1 text-sm",
                                        p { class: "font-semibold", "{receipt_name(receipt)}: {receipt_status(receipt)}" }
                                        if let Some(detail) = receipt["detail"].as_str() {
                                            p { class: "text-secondary", "{detail}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    form { class: "space-y-3", onsubmit: move |event| {
                            event.prevent_default();
                            if !can_send { return; }
                            let zone = zone();
                            send.call(Request::Chat { message: prompt(), access: access(), zone: (!zone.is_empty()).then_some(zone) });
                        },
                        div { class: "grid gap-3 sm:grid-cols-2",
                            label { class: "space-y-1 text-sm font-medium", "Allow this request to"
                                select { class: "input w-full", value: access_value(current_access), disabled: busy() || awaiting,
                                    onchange: move |e| access.set(parse_access(&e.value())),
                                    option { value: "read", "Read only" }
                                    option { value: "control", "Control selected room" }
                                    option { value: "configure", "Configure selected room" }
                                    option { value: "manage", "Manage installation and media accounts" }
                                }
                            }
                            if needs_room {
                                label { class: "space-y-1 text-sm font-medium", "Room for changes"
                                    select { class: "input w-full", value: "{selected_room}", disabled: busy() || awaiting,
                                        onchange: move |e| zone.set(e.value()),
                                        option { value: "", "Select a room" }
                                        for room in snapshot.iter().flat_map(|reply| &reply.rooms) {
                                            option { key: "{room.id}", value: "{room.id}", "{room.name}" }
                                        }
                                    }
                                }
                            }
                        }
                        label { class: "block space-y-1 text-sm font-medium", "Message"
                            textarea { class: "input min-h-24 w-full", rows: "3", maxlength: "4000", value: "{prompt}",
                                disabled: busy() || awaiting, oninput: move |event| prompt.set(event.value()),
                                placeholder: "What’s playing in the living room?" }
                        }
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            p { class: "text-sm text-secondary", "Messages and relevant tool results go to OpenAI. Never paste passwords or keys." }
                            button { class: "btn btn-primary", disabled: !can_send, r#type: "submit", if busy() { "Working…" } else { "Send" } }
                        }
                    }
                } else {
                    div { class: "card max-w-2xl space-y-4 p-5",
                        h2 { class: "text-lg font-semibold", "Use your ChatGPT plan" }
                        p { class: "text-sm text-secondary", "ChatGPT does not log you into UHC or grant UHC permissions. OpenAI receives your messages and selected tool results, which may include room names, listening activity, and configuration. UHC does not send its owner credential or provider credentials. Only use this on a bridge and computer you control." }
                        if connection == Some(Connection::Waiting) {
                            p { role: "status", class: "text-sm", "Waiting for approval in OpenAI. Return here when you’re done." }
                            div { class: "flex flex-wrap gap-2",
                                if let Some(url) = snapshot.as_ref().and_then(|reply| reply.authorization_url.as_ref()) {
                                    a { class: "btn btn-primary", href: "{url}", target: "_blank", rel: "noopener noreferrer", "Continue to OpenAI" }
                                }
                                button { class: "btn btn-outline", disabled: busy(), onclick: move |_| send.call(Request::Cancel), "Cancel sign-in" }
                            }
                        } else if matches!(connection, Some(Connection::SignedOut | Connection::Reconnect)) {
                            div { class: "flex flex-wrap gap-2",
                                button { class: "btn btn-primary", disabled: busy(), onclick: move |_| send.call(Request::Start { different_account: false }), "Continue with ChatGPT" }
                                button { class: "btn btn-outline", disabled: busy(), onclick: move |_| send.call(Request::Start { different_account: true }), "Use a different account" }
                            }
                        } else if connection.is_none() {
                            button { class: "btn btn-outline", onclick: move |_| refresh.call(()), "Check connection" }
                        }
                        if connection == Some(Connection::Disabled) {
                            details { class: "space-y-2 text-sm",
                                summary { class: "cursor-pointer font-medium", "Using a QNAP and a laptop?" }
                                p { "In the package’s config/assistant.env, set UHC_CHATGPT_ASSISTANT=1 and UHC_CHATGPT_CALLBACK_PORT=1455 on separate lines, then restart UHC. On your laptop, forward both loopback ports over one SSH connection:" }
                                pre { class: "overflow-auto whitespace-pre-wrap break-words", "ssh -NT -o ExitOnForwardFailure=yes -L 127.0.0.1:8088:127.0.0.1:8088 -L 127.0.0.1:1455:127.0.0.1:1455 user@nas" }
                                p { "While the connection is open, visit http://127.0.0.1:8088 on your laptop. Use the same ports on both ends. Do not sign in from the NAS’s LAN address." }
                            }
                        }
                        p { class: "text-sm text-secondary", "Playback and Settings still work without ChatGPT."
                            " " Link { to: Route::Settings {}, class: "underline", "Open Settings" }
                        }
                    }
                }
            }
        }
    }
}

fn access_value(access: Access) -> &'static str {
    match access {
        Access::Read => "read",
        Access::Control => "control",
        Access::Configure => "configure",
        Access::Manage => "manage",
    }
}

fn parse_access(value: &str) -> Access {
    match value {
        "control" => Access::Control,
        "configure" => Access::Configure,
        "manage" => Access::Manage,
        _ => Access::Read,
    }
}

fn receipt_name(value: &Value) -> &str {
    value["tool"].as_str().unwrap_or("Assistant policy")
}

fn receipt_status(value: &Value) -> &str {
    match value["outcome"].as_str() {
        Some("ok") => "Read completed",
        Some("accepted") => "Accepted by UHC; final state may be unverified",
        Some("denied") => "Denied",
        Some("unsupported") => "Unavailable",
        Some("invalid") => "Invalid request",
        _ => "Failed",
    }
}

fn format_args(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}
