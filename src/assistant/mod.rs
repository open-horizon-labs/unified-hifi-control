//! A local, single-user assistant. OpenAI can suggest a canonical UHC call;
//! only the current controller session can authorize a write to the bridge.

mod inference;
mod oauth;
mod policy;

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde_json::{json, Value};
use tokio::sync::{MappedMutexGuard, Mutex, MutexGuard};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    api::{controller_auth::AssistantOwner, AppState},
    app::assistant::{Access, Connection, Proposal, Reply, Request, Room},
};
use inference::Failure;
use policy::{Call, Effect, Grant};

const MAX_MESSAGE: usize = 4000;
const MAX_ROUNDS: usize = 5;
const MAX_CALLS: usize = 8;
const MAX_RESULT: usize = 96 * 1024;
const TURN_LIMIT: Duration = Duration::from_secs(85);
const APPROVAL_TTL: Duration = Duration::from_secs(120);

#[derive(Clone)]
pub struct Assistant(Option<Arc<Runtime>>);

struct Runtime {
    boundary: Loopback,
    http: reqwest::Client,
    owner: Mutex<Option<OwnerSession>>,
    turn: Mutex<()>,
}

struct OwnerSession {
    identity: AssistantOwner,
    oauth: oauth::OAuth,
    lifetime: CancellationToken,
    proposal: Option<Pending>,
}

impl Drop for OwnerSession {
    fn drop(&mut self) {
        self.lifetime.cancel();
    }
}

struct Pending {
    id: String,
    expires_at: Instant,
    grant: Grant,
    call: Call,
}

struct Loopback {
    authority: String,
    callback_port: u16,
}

impl Loopback {
    fn new(local: SocketAddr, callback_port: Option<&str>) -> Result<Self, &'static str> {
        let callback_port = match callback_port {
            Some(port) => port.parse::<u16>().ok().filter(|p| *p >= 1024 && *p != local.port())
                .ok_or("UHC_CHATGPT_CALLBACK_PORT must be an unprivileged port different from the UHC HTTP port")?,
            None if local.ip() == Ipv4Addr::LOCALHOST => 0,
            None => return Err("A fixed UHC_CHATGPT_CALLBACK_PORT is required for SSH loopback forwarding"),
        };
        if local.ip() != Ipv4Addr::LOCALHOST && local.ip() != Ipv4Addr::UNSPECIFIED {
            return Err("The assistant requires an IPv4 loopback or wildcard listener");
        }
        Ok(Self {
            authority: SocketAddr::from((Ipv4Addr::LOCALHOST, local.port())).to_string(),
            callback_port,
        })
    }

    fn allows(&self, peer: SocketAddr, headers: &HeaderMap) -> bool {
        peer.ip() == Ipv4Addr::LOCALHOST && loopback_headers(headers, &self.authority)
    }
}

fn loopback_headers(headers: &HeaderMap, authority: &str) -> bool {
    let mut host = headers.get_all(header::HOST).iter();
    host.next()
        .is_some_and(|host| host.as_bytes() == authority.as_bytes())
        && host.next().is_none()
        && !headers.keys().any(|name| {
            name == "forwarded"
                || name == "x-ingress-path"
                || name.as_str().starts_with("x-forwarded-")
        })
}

impl Assistant {
    pub fn for_listener(local: SocketAddr) -> Self {
        if std::env::var("UHC_CHATGPT_ASSISTANT").as_deref() != Ok("1") {
            return Self(None);
        }
        let port = std::env::var_os("UHC_CHATGPT_CALLBACK_PORT");
        let boundary = match Loopback::new(
            local,
            port.as_deref().map(|port| port.to_str().unwrap_or("")),
        ) {
            Ok(boundary) => boundary,
            Err(message) => {
                tracing::warn!("ChatGPT assistant disabled: {message}");
                return Self(None);
            }
        };
        let http = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .build();
        let Ok(http) = http else {
            tracing::warn!("ChatGPT assistant disabled: OpenAI HTTPS client could not start");
            return Self(None);
        };
        Self(Some(Arc::new(Runtime {
            boundary,
            http,
            owner: Mutex::new(None),
            turn: Mutex::new(()),
        })))
    }

    fn local_runtime(&self, peer: SocketAddr, headers: &HeaderMap) -> Option<&Runtime> {
        self.0
            .as_deref()
            .filter(|runtime| runtime.boundary.allows(peer, headers))
    }
}

impl Runtime {
    async fn owner(
        &self,
        identity: AssistantOwner,
    ) -> Result<MappedMutexGuard<'_, OwnerSession>, &'static str> {
        let mut owner = self.owner.lock().await;
        if owner
            .as_ref()
            .is_some_and(|session| session.identity.expired())
        {
            *owner = None;
        }
        if identity.expired() {
            return Err("Unlock UHC owner access again.");
        }
        match owner.as_ref() {
            Some(session) if session.identity != identity => {
                return Err("ChatGPT is connected to a different UHC owner session.")
            }
            Some(_) => {}
            None => {
                *owner = Some(OwnerSession {
                    identity,
                    oauth: oauth::OAuth::new(crate::config::get_config_file_path(
                        "chatgpt-registration.json",
                    )),
                    lifetime: CancellationToken::new(),
                    proposal: None,
                })
            }
        }
        MutexGuard::try_map(owner, Option::as_mut).map_err(|_| "Unlock UHC owner access again.")
    }
}

fn response(reply: Reply) -> Response {
    (
        [(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        )],
        Json(reply),
    )
        .into_response()
}

fn disabled() -> Response {
    response(Reply { notice: Some("ChatGPT is off here. Enable the assistant and open the bridge at its numeric 127.0.0.1 address, locally or through the owner-only SSH forwards.".into()), ..Reply::default() })
}

pub async fn status(
    State(state): State<AppState>,
    Extension(assistant): Extension<Assistant>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let Some(runtime) = assistant.local_runtime(peer, &headers) else {
        return disabled();
    };
    let identity = match state.controller_auth.assistant_owner(&headers, false).await {
        Ok(owner) => owner,
        Err(error) => return error.into_response(),
    };
    match runtime.owner(identity).await {
        Ok(mut owner) => response(reply(&mut owner, &state).await),
        Err(message) => (StatusCode::FORBIDDEN, message).into_response(),
    }
}

pub async fn command(
    State(state): State<AppState>,
    Extension(assistant): Extension<Assistant>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(request): Json<Request>,
) -> Response {
    let Some(runtime) = assistant.local_runtime(peer, &headers) else {
        return disabled();
    };
    let identity = match state.controller_auth.assistant_owner(&headers, true).await {
        Ok(owner) => owner,
        Err(error) => return error.into_response(),
    };
    let mut owner = match runtime.owner(identity).await {
        Ok(owner) => owner,
        Err(message) => return (StatusCode::FORBIDDEN, message).into_response(),
    };
    let session = &mut owner;
    let mut notice = None;
    let mut authorization_url = None;
    let mut receipts = Vec::new();
    match request {
        Request::Start { different_account } => {
            match session
                .oauth
                .start(
                    &runtime.http,
                    different_account,
                    runtime.boundary.callback_port,
                )
                .await
            {
                Ok(url) => authorization_url = Some(url),
                Err(message) => notice = Some(message),
            }
        }
        Request::Cancel => session.oauth.cancel().await,
        Request::SignOut => {
            session.lifetime.cancel();
            session.proposal = None;
            session.oauth.sign_out(&runtime.http).await;
            session.lifetime = CancellationToken::new();
        }
        Request::Chat {
            message,
            access,
            zone,
        } => {
            drop(owner);
            return response(
                chat(runtime, identity, &state, message, Grant { access, zone }).await,
            );
        }
        Request::Confirm { id } => match confirm(session, &state, &runtime.http, &id).await {
            Ok(receipt) => receipts.push(receipt),
            Err(error) => notice = Some(error),
        },
        Request::Decline { id } => match take_proposal(&mut session.proposal, &id) {
            Ok(_) => notice = Some("Change declined. Nothing was applied."),
            Err(error) => notice = Some(error),
        },
    }
    let mut result = reply(session, &state).await;
    if let Some(notice) = notice {
        result.notice = Some(notice.into());
    }
    result.authorization_url = authorization_url;
    result.receipts = receipts;
    response(result)
}

async fn reply(session: &mut OwnerSession, state: &AppState) -> Reply {
    let (connection, account, notice) = session.oauth.status().await;
    let rooms = if connection == Connection::Connected {
        crate::zone_list::visible_zones(state)
            .await
            .into_iter()
            .map(|zone| Room {
                id: zone.zone_id,
                name: zone.zone_name,
            })
            .collect()
    } else {
        Vec::new()
    };
    Reply {
        connection,
        account,
        notice: notice.map(str::to_owned),
        rooms,
        ..Reply::default()
    }
}

fn take_proposal(pending: &mut Option<Pending>, id: &str) -> Result<Pending, &'static str> {
    const EXPIRED: &str = "That confirmation has expired or was already used. Ask again.";
    if !pending
        .as_ref()
        .is_some_and(|pending| pending.id == id && pending.expires_at > Instant::now())
    {
        return Err(EXPIRED);
    }
    pending.take().ok_or(EXPIRED)
}

async fn valid_room(state: &AppState, grant: &Grant) -> Result<(), &'static str> {
    if matches!(grant.access, Access::Control | Access::Configure) {
        let zone = grant
            .zone
            .as_deref()
            .ok_or("Select a room before requesting a change.")?;
        if !crate::zone_list::visible_zones(state)
            .await
            .iter()
            .any(|known| known.zone_id == zone)
        {
            return Err("That room is no longer available. Refresh rooms and try again.");
        }
    }
    Ok(())
}

async fn confirm(
    session: &mut OwnerSession,
    state: &AppState,
    http: &reqwest::Client,
    id: &str,
) -> Result<Value, &'static str> {
    let pending = take_proposal(&mut session.proposal, id)?;
    session.oauth.access(http).await?;
    valid_room(state, &pending.grant).await?;
    let call = policy::prepare(
        &policy::catalog(),
        &pending.grant,
        pending.call.name,
        pending.call.args,
    )?;
    if session.identity.expired()
        || pending.expires_at <= Instant::now()
        || call.effect == Effect::Read
    {
        return Err("That approval is no longer valid. Ask again.");
    }
    // Serialize the write against sign-out. The confirmation is consumed
    // before dispatch, so a retry or an interrupted browser cannot repeat it.
    Ok(policy::execute(state, call, Some(id)).await)
}

async fn chat(
    runtime: &Runtime,
    identity: AssistantOwner,
    state: &AppState,
    message: String,
    grant: Grant,
) -> Reply {
    let error = |notice: &str| Reply {
        connection: Connection::Connected,
        notice: Some(notice.into()),
        ..Reply::default()
    };
    let Ok(_turn) = runtime.turn.try_lock() else {
        return error("Another assistant turn is in progress.");
    };
    if message.trim().is_empty() || message.len() > MAX_MESSAGE {
        return error("Enter a request up to 4,000 bytes.");
    }
    if policy::sensitive(&message) {
        return error("Remove credentials from the message before sending it to OpenAI.");
    }
    if let Err(message) = valid_room(state, &grant).await {
        return error(message);
    }
    let (lifetime, token) = {
        let mut owner = match runtime.owner(identity).await {
            Ok(owner) => owner,
            Err(message) => return error(message),
        };
        let session = &mut owner;
        session.proposal = None;
        let lifetime = session.lifetime.clone();
        match session.oauth.access(&runtime.http).await {
            Ok(token) => (lifetime, token.to_owned()),
            Err(message) => {
                let mut result = reply(session, state).await;
                result.notice = Some(message.into());
                return result;
            }
        }
    };
    let canceled = || Reply {
        connection: Connection::SignedOut,
        notice: Some("The assistant connection ended. No proposed change was applied.".into()),
        ..Reply::default()
    };
    let run = run_turn(&runtime.http, state, &token, message, &grant, identity);
    let finished = tokio::select! {
        biased;
        _ = lifetime.cancelled() => return canceled(),
        result = tokio::time::timeout(TURN_LIMIT.min(identity.remaining()), run) => result.unwrap_or(Err(Failure::Unavailable)),
    };
    let mut owner = match runtime.owner(identity).await {
        Ok(owner) => owner,
        Err(_) => return canceled(),
    };
    if lifetime.is_cancelled() {
        return canceled();
    }
    let session = &mut owner;
    match finished {
        Ok(turn) => {
            let mut result = reply(session, state).await;
            result.answer = turn.answer;
            result.receipts = turn.receipts;
            if let Some(call) = turn.proposal {
                let id = Uuid::new_v4().to_string();
                result.proposal = Some(Proposal {
                    id: id.clone(),
                    tool: call.name.clone(),
                    arguments: json!(call.args),
                });
                session.proposal = Some(Pending {
                    id,
                    expires_at: Instant::now() + APPROVAL_TTL,
                    grant,
                    call,
                });
            }
            result
        }
        Err(failure) => {
            if failure == Failure::Disconnected {
                session.oauth.require_reconnect();
            }
            let mut result = reply(session, state).await;
            result.notice = Some(failure.message().into());
            result
        }
    }
}

#[derive(Default)]
struct TurnResult {
    answer: Option<String>,
    proposal: Option<Call>,
    receipts: Vec<Value>,
}

async fn run_turn(
    http: &reqwest::Client,
    state: &AppState,
    token: &str,
    message: String,
    grant: &Grant,
    identity: AssistantOwner,
) -> Result<TurnResult, Failure> {
    let model = inference::model(http, token).await?;
    let tools = policy::catalog();
    let definitions = policy::wire_tools(&tools);
    let mut context = format!("The local user chose {:?} for this request. Read permits no changes; Control and Configure require the selected room; Manage is for cross-room and media account operations. All changes still require UHC confirmation.", grant.access);
    // The selected room is context for inference, not a grant from the model.
    if let Some(zone) = grant
        .zone
        .as_deref()
        .filter(|zone| !policy::sensitive(zone))
    {
        use std::fmt::Write as _;
        let _ = write!(
            context,
            " The exact room ID for changes is {}.",
            json!(zone)
        );
    }
    let mut input = vec![
        json!({"role":"developer","content":context}),
        json!({"role":"user","content":message}),
    ];
    let mut result = TurnResult::default();
    for _ in 0..MAX_ROUNDS {
        if identity.expired() {
            return Err(Failure::Disconnected);
        }
        let turn = inference::run(http, token, &model, &input, &definitions).await?;
        if turn.calls.is_empty() {
            result.answer = Some(policy::safe_text(&turn.text).chars().take(12000).collect());
            return Ok(result);
        }
        for function in turn.calls {
            if result.receipts.len() >= MAX_CALLS || identity.expired() {
                return Err(Failure::Incomplete);
            }
            let prepared = function
                .args()
                .ok_or("The model sent invalid tool arguments.")
                .and_then(|args| policy::prepare(&tools, grant, function.name.clone(), args));
            let (receipt, continuation) = match prepared {
                Ok(call) if call.effect != Effect::Read => {
                    // Never run a model's write, even if it supplied confirm=true.
                    result.proposal = Some(call);
                    return Ok(result);
                }
                Ok(call) => {
                    let args = call.args.clone();
                    let receipt = policy::execute(state, call, None).await;
                    let output = if receipt.to_string().len() > MAX_RESULT {
                        policy::refusal(
                            "The tool returned too much data. Request a smaller result.",
                        )
                    } else {
                        receipt
                    };
                    let continuation = function.continuation(Some(&args), output.clone());
                    (output, continuation)
                }
                Err(message) => {
                    let receipt = policy::refusal(message);
                    let continuation = function.continuation(None, receipt.clone());
                    (receipt, continuation)
                }
            };
            result.receipts.push(receipt);
            input.extend(continuation);
        }
    }
    Err(Failure::Incomplete)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(expires_at: Instant) -> Pending {
        Pending {
            expires_at,
            id: "one".into(),
            grant: Grant {
                access: Access::Configure,
                zone: Some("roon:a".into()),
            },
            call: Call {
                name: "hifi_devices".into(),
                args: Default::default(),
                effect: Effect::Configure,
            },
        }
    }

    #[test]
    fn loopback_assistant_rejects_network_proxy_and_invalid_callback_configuration() {
        let local = "127.0.0.1:8088".parse().unwrap();
        let wildcard = "0.0.0.0:8088".parse().unwrap();
        assert_eq!(Loopback::new(local, None).unwrap().callback_port, 0);
        assert!(Loopback::new(wildcard, None).is_err());
        for invalid in ["", "0", "443", "65536", "8088", "port"] {
            assert!(Loopback::new(local, Some(invalid)).is_err());
            assert!(Loopback::new(wildcard, Some(invalid)).is_err());
        }
        let boundary = Loopback::new(wildcard, Some("1455")).unwrap();
        assert_eq!(boundary.callback_port, 1455);
        let mut headers = HeaderMap::new();
        let forwarded = "127.0.0.1:45912".parse().unwrap();
        let network = "192.168.1.2:45912".parse().unwrap();
        for forbidden in ["localhost:8088", "0.0.0.0:8088", "127.0.0.1:1455"] {
            headers.insert(header::HOST, HeaderValue::from_static(forbidden));
            assert!(!boundary.allows(forwarded, &headers));
        }
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:8088"));
        assert!(!boundary.allows(network, &headers));
        assert!(boundary.allows(forwarded, &headers));
        for name in ["forwarded", "x-ingress-path", "x-forwarded-port"] {
            headers.insert(name, HeaderValue::from_static("ignored"));
            assert!(!boundary.allows(forwarded, &headers));
            headers.remove(name);
        }
    }

    #[test]
    fn approval_is_bound_to_one_id_one_use_and_expiry() {
        let mut proposal = Some(pending(Instant::now() + APPROVAL_TTL));
        assert!(take_proposal(&mut proposal, "other").is_err());
        assert!(take_proposal(&mut proposal, "one").is_ok());
        assert!(take_proposal(&mut proposal, "one").is_err());
        assert!(take_proposal(&mut Some(pending(Instant::now())), "one").is_err());
    }
}
