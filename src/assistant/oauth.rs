//! OpenAI's documented Sign in with ChatGPT public-client flow. The temporary
//! listener is not part of UHC's main router and never receives its owner cookie.

use std::{
    future::IntoFuture,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::{
    extract::Query,
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
    Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    net::TcpListener,
    sync::{oneshot, Mutex},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::app::assistant::Connection;

const ISSUER: &str = "https://auth.openai.com";
const AUTHORIZE: &str = "https://auth.openai.com/api/accounts/authorize";
const TOKEN: &str = "https://auth.openai.com/api/accounts/oauth/token";
// Exact URLs published in OpenAI's OIDC discovery document. Never use JWT jku/x5u.
const JWKS: &str = "https://auth.openai.com/.well-known/jwks.json";
const REVOKE: &str = "https://auth.openai.com/api/accounts/oauth/revoke";
pub(super) const API: &str = "https://api.openai.com/v1";
const DYNAMIC: &str = "dynamic_agent_client";
const SCOPE: &str = "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
const WAIT_LIMIT: Duration = Duration::from_secs(300);

#[derive(Serialize, Deserialize)]
struct LocalRegistration {
    host: String,
    account: Option<Registration>,
}

#[derive(Serialize, Deserialize)]
struct Registration {
    client_id: String,
    subject: String,
}

#[derive(Deserialize)]
struct Grant {
    access_token: String,
    refresh_token: String,
    id_token: Option<String>,
    expires_in: u64,
    token_type: String,
    scope: Option<String>,
}

struct Session {
    client_id: String,
    label: String,
    access: String,
    refresh: String,
    expires: Instant,
}

struct Pending(JoinHandle<Result<Session, &'static str>>);

impl Drop for Pending {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) struct OAuth {
    path: PathBuf,
    pending: Option<Pending>,
    session: Option<Session>,
    state: Connection,
    notice: Option<&'static str>,
}

impl OAuth {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            pending: None,
            session: None,
            state: Connection::SignedOut,
            notice: None,
        }
    }

    pub(super) async fn status(&mut self) -> (Connection, Option<String>, Option<&'static str>) {
        if let Some(mut attempt) = self.pending.take_if(|attempt| attempt.0.is_finished()) {
            match (&mut attempt.0).await {
                Ok(Ok(session)) => {
                    self.session = Some(session);
                    self.state = Connection::Connected;
                    self.notice = None;
                }
                Ok(Err(message)) => {
                    self.state = Connection::SignedOut;
                    self.notice = Some(message);
                }
                Err(_) => {
                    self.state = Connection::SignedOut;
                    self.notice = Some("Sign-in ended. Try again.");
                }
            }
        }
        (
            self.state,
            self.session.as_ref().map(|session| session.label.clone()),
            self.notice,
        )
    }

    pub(super) async fn start(
        &mut self,
        http: &reqwest::Client,
        different: bool,
        callback_port: u16,
    ) -> Result<String, &'static str> {
        self.status().await;
        if self.pending.is_some() || self.session.is_some() {
            return Err("Cancel the current sign-in or sign out first.");
        }
        let local = load_or_create(&self.path)
            .map_err(|_| "Could not open local ChatGPT registration storage.")?;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, callback_port))
            .await
            .map_err(|_| {
                if callback_port == 0 {
                    "Could not start the local sign-in listener."
                } else {
                    "Could not bind the configured ChatGPT callback port. Free the port or update both SSH forwards and UHC."
                }
            })?;
        let host = listener
            .local_addr()
            .map_err(|_| "Could not start the local sign-in listener.")?
            .to_string();
        let redirect = format!("http://{host}/auth/callback");
        let verifier = random_value();
        let state = random_value();
        let nonce = random_value();
        let client = (!different).then_some(local.account.as_ref()).flatten();
        let mut authorize =
            Url::parse(AUTHORIZE).map_err(|_| "OpenAI authorization is unavailable.")?;
        authorize.query_pairs_mut().extend_pairs([
            (
                "client_id",
                client.map_or(DYNAMIC, |account| &account.client_id),
            ),
            ("ext_agent_host_id", &local.host),
            ("response_type", "code"),
            ("redirect_uri", &redirect),
            ("scope", SCOPE),
            ("resource", API),
            ("state", &state),
            ("nonce", &nonce),
            ("code_challenge_method", "S256"),
            (
                "code_challenge",
                &B64.encode(Sha256::digest(verifier.as_bytes())),
            ),
        ]);
        if client.is_none() {
            authorize
                .query_pairs_mut()
                .append_pair("agent_name_hint", "Unified Hi-Fi Control");
        }
        let attempt = Attempt {
            state,
            nonce,
            verifier,
            host,
            redirect,
            local,
            different,
        };
        let (http, path) = (http.clone(), self.path.clone());
        let job = tokio::spawn(async move {
            let flow = async {
                let query = callback(listener, &attempt.state, &attempt.host).await?;
                exchange(&http, attempt, query, &path).await
            };
            tokio::time::timeout(WAIT_LIMIT, flow)
                .await
                .unwrap_or(Err("Sign-in timed out. Start again."))
        });
        self.pending = Some(Pending(job));
        self.state = Connection::Waiting;
        self.notice = None;
        Ok(authorize.into())
    }

    pub(super) async fn cancel(&mut self) {
        if let Some(mut attempt) = self.pending.take() {
            attempt.0.abort();
            let _ = (&mut attempt.0).await;
            self.state = Connection::SignedOut;
            self.notice = Some("Sign-in canceled.");
        }
    }

    pub(super) async fn access(&mut self, http: &reqwest::Client) -> Result<&str, &'static str> {
        self.status().await;
        let session = self.session.as_mut().ok_or("Connect ChatGPT first.")?;
        if session.expires <= Instant::now() + Duration::from_secs(60) {
            let result = token(
                http,
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", &session.client_id),
                    ("refresh_token", &session.refresh),
                    ("resource", API),
                ],
            )
            .await;
            match result {
                Ok(grant) if grant.valid(true) => {
                    session.expires = grant.expiry();
                    session.access = grant.access_token;
                    session.refresh = grant.refresh_token;
                }
                Ok(_) | Err(TokenError::Invalid) => {
                    self.require_reconnect();
                    return Err("ChatGPT authorization expired or was revoked. Connect again.");
                }
                Err(TokenError::Unavailable) => {
                    return Err("ChatGPT could not renew the connection. Try again shortly.")
                }
            }
        }
        self.session
            .as_ref()
            .map(|session| session.access.as_str())
            .ok_or("Connect ChatGPT first.")
    }

    pub(super) fn require_reconnect(&mut self) {
        self.session = None;
        self.state = Connection::Reconnect;
        self.notice = Some("ChatGPT authorization expired or was revoked. Connect again.");
    }

    pub(super) async fn sign_out(&mut self, http: &reqwest::Client) {
        self.status().await;
        self.cancel().await;
        self.state = Connection::SignedOut;
        self.notice = None;
        if let Some(session) = self.session.take() {
            let revoke = || {
                http.post(REVOKE)
                    .form(&[
                        ("client_id", session.client_id.as_str()),
                        ("token", &session.refresh),
                        ("token_type_hint", "refresh_token"),
                    ])
                    .send()
            };
            let mut result = revoke().await;
            if result
                .as_ref()
                .map_or(true, |response| response.status().is_server_error())
            {
                tokio::time::sleep(Duration::from_millis(400)).await;
                result = revoke().await;
            }
            if !result.is_ok_and(|response| response.status() == StatusCode::OK) {
                self.notice = Some("Signed out locally. OpenAI revocation was not confirmed; disconnect UHC in ChatGPT settings.");
            }
        }
    }
}

struct Attempt {
    state: String,
    nonce: String,
    verifier: String,
    host: String,
    redirect: String,
    local: LocalRegistration,
    different: bool,
}

#[derive(Deserialize)]
struct Callback {
    state: String,
    code: Option<String>,
    client_id: Option<String>,
    error: Option<String>,
    iss: Option<String>,
}

fn valid_callback(query: &Callback, state: &str) -> bool {
    query.iss.as_deref().is_none_or(|iss| iss == ISSUER)
        && crate::api::controller_auth::constant_time_eq(query.state.as_bytes(), state.as_bytes())
}

async fn callback(
    listener: TcpListener,
    expected: &str,
    host: &str,
) -> Result<Callback, &'static str> {
    let (tx, rx) = oneshot::channel();
    let tx = std::sync::Arc::new(Mutex::new(Some(tx)));
    let (expected, host) = (expected.to_owned(), host.to_owned());
    let router = Router::new().route("/auth/callback", get(move |headers: HeaderMap, Query(query): Query<Callback>| {
        let (tx, expected, host) = (tx.clone(), expected.clone(), host.clone());
        async move {
            let (code, message) = if !super::loopback_headers(&headers, &host) || !valid_callback(&query, &expected) {
                (StatusCode::BAD_REQUEST, "This sign-in response does not match the local request.")
            } else if let Some(tx) = tx.lock().await.take() {
                let _ = tx.send(query);
                (StatusCode::OK, "Return to Unified Hi-Fi Control to check your ChatGPT connection. You can close this tab.")
            } else {
                (StatusCode::GONE, "This sign-in attempt has already ended.")
            };
            (code, [(header::CACHE_CONTROL, "no-store"), (header::REFERRER_POLICY, "no-referrer")], message).into_response()
        }
    }));
    let close = CancellationToken::new();
    let server = axum::serve(listener, router)
        .with_graceful_shutdown(close.clone().cancelled_owned())
        .into_future();
    tokio::pin!(server);
    let result = tokio::select! {
        query = rx => query.map_err(|_| "The local sign-in listener stopped."),
        _ = &mut server => return Err("The local sign-in listener stopped."),
    };
    close.cancel();
    let _ = tokio::time::timeout(Duration::from_millis(500), server).await;
    result
}

async fn exchange(
    http: &reqwest::Client,
    mut attempt: Attempt,
    query: Callback,
    path: &Path,
) -> Result<Session, &'static str> {
    if query.error.is_some() {
        return Err("ChatGPT consent was declined or could not be completed.");
    }
    let previous = if attempt.different {
        None
    } else {
        attempt.local.account.as_ref()
    };
    let client = match (previous, query.client_id.as_deref()) {
        (Some(previous), None) => previous.client_id.as_str(),
        (Some(previous), Some(id)) if previous.client_id == id => id,
        (None, Some(id)) if valid_client_id(id) => id,
        _ => return Err("ChatGPT registration did not match the sign-in request."),
    };
    let code = query
        .code
        .filter(|code| !code.is_empty())
        .ok_or("ChatGPT did not return an authorization code.")?;
    let grant = token(
        http,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client),
            ("code", &code),
            ("code_verifier", &attempt.verifier),
            ("redirect_uri", &attempt.redirect),
            ("resource", API),
        ],
    )
    .await
    .map_err(|_| "ChatGPT could not exchange the authorization code. Try again.")?;
    let jwt = grant
        .id_token
        .as_deref()
        .ok_or("ChatGPT did not return an identity token.")?;
    let identity = verify_identity(http, jwt, client, &attempt.nonce)
        .await
        .ok_or("ChatGPT identity could not be verified. Try again.")?;
    if previous.is_some_and(|known| identity.sub != known.subject) {
        return Err(
            "The returned ChatGPT account did not match. Choose a different account explicitly.",
        );
    }
    let expires = grant.expiry();
    if !grant.valid(false) {
        return Err("ChatGPT plan usage was not granted. Connect again and allow it.");
    }
    let refresh = grant.refresh_token;
    let session = Session {
        client_id: client.to_owned(),
        label: identity
            .email
            .filter(|email| email.len() <= 320)
            .unwrap_or_else(|| "ChatGPT account".into()),
        access: grant.access_token,
        refresh,
        expires,
    };
    attempt.local.account = Some(Registration {
        client_id: session.client_id.clone(),
        subject: identity.sub,
    });
    save_private(path, &attempt.local).map_err(|_| "Could not save local ChatGPT registration.")?;
    Ok(session)
}

fn valid_client_id(id: &str) -> bool {
    id != DYNAMIC
        && (8..=256).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

impl Grant {
    fn valid(&self, refreshing: bool) -> bool {
        self.token_type.eq_ignore_ascii_case("bearer")
            && !self.access_token.is_empty()
            && self.expires_in > 0
            && !self.refresh_token.is_empty()
            && self.scope.as_deref().map_or(refreshing, |scope| {
                ["resource.invoke", "chatgpt.tokens.use.direct"]
                    .iter()
                    .all(|required| {
                        scope
                            .split_ascii_whitespace()
                            .any(|scope| &scope == required)
                    })
            })
    }

    fn expiry(&self) -> Instant {
        Instant::now() + Duration::from_secs(self.expires_in.min(24 * 60 * 60))
    }
}

enum TokenError {
    Invalid,
    Unavailable,
}

async fn token(http: &reqwest::Client, form: &[(&str, &str)]) -> Result<Grant, TokenError> {
    let response = http
        .post(TOKEN)
        .form(form)
        .send()
        .await
        .map_err(|_| TokenError::Unavailable)?;
    if !response.status().is_success() {
        if matches!(
            response.status(),
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            return Err(TokenError::Invalid);
        }
        return Err(TokenError::Unavailable);
    }
    response.json().await.map_err(|_| TokenError::Unavailable)
}

#[derive(Deserialize)]
struct Identity {
    iss: String,
    aud: Audience,
    exp: u64,
    nonce: String,
    sub: String,
    email: Option<String>,
    azp: Option<String>,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}
#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    kid: String,
}
#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}
#[derive(Deserialize)]
struct Jwk {
    kid: String,
    kty: String,
    n: Option<String>,
    e: Option<String>,
}

impl Identity {
    fn valid(&self, client: &str, nonce: &str, now: u64) -> bool {
        let audience = match &self.aud {
            Audience::One(audience) => audience == client,
            Audience::Many(audience) => {
                audience.iter().any(|id| id == client)
                    && (audience.len() == 1 || self.azp.as_deref() == Some(client))
            }
        };
        audience
            && self.azp.as_deref().is_none_or(|party| party == client)
            && self.iss == ISSUER
            && self.exp > now
            && self.nonce == nonce
            && !self.sub.is_empty()
    }
}

async fn verify_identity(
    http: &reqwest::Client,
    jwt: &str,
    client: &str,
    nonce: &str,
) -> Option<Identity> {
    let (body, signature) = jwt.rsplit_once('.')?;
    let (header, payload) = body.split_once('.')?;
    let header: JwtHeader = serde_json::from_slice(&B64.decode(header).ok()?).ok()?;
    if header.alg != "RS256" {
        return None;
    }
    let jwks: Jwks = http
        .get(JWKS)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    let key = jwks
        .keys
        .into_iter()
        .find(|key| key.kty == "RSA" && key.kid == header.kid)?;
    let (n, e) = (B64.decode(key.n?).ok()?, B64.decode(key.e?).ok()?);
    ring::signature::RsaPublicKeyComponents { n: &n, e: &e }
        .verify(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            body.as_bytes(),
            &B64.decode(signature).ok()?,
        )
        .ok()?;
    let identity: Identity = serde_json::from_slice(&B64.decode(payload).ok()?).ok()?;
    identity
        .valid(
            client,
            nonce,
            SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs(),
        )
        .then_some(identity)
}

fn random_value() -> String {
    B64.encode(rand::random::<[u8; 32]>())
}

fn load_or_create(path: &Path) -> std::io::Result<LocalRegistration> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let local = LocalRegistration {
                host: format!("urn:uuid:{}", uuid::Uuid::new_v4()),
                account: None,
            };
            save_private(path, &local)?;
            return Ok(local);
        }
        Err(error) => return Err(error),
    };
    Ok(serde_json::from_slice(&bytes)?)
}

fn save_private(path: &Path, value: &LocalRegistration) -> std::io::Result<()> {
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(parent)?;
    // tempfile creates an owner-only file on Unix, then persists atomically.
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(file.as_file_mut(), value)?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_wrong_callback_state_and_issuer() {
        let mut query = Callback {
            state: "current".into(),
            code: None,
            client_id: None,
            error: Some("access_denied".into()),
            iss: None,
        };
        assert!(!valid_callback(&query, "old"));
        assert!(valid_callback(&query, "current"));
        query.iss = Some("https://wrong.example".into());
        assert!(!valid_callback(&query, "current"));
    }

    #[tokio::test]
    async fn sign_out_invalidates_access_even_if_revocation_is_unreachable() {
        crate::tls::install_crypto_provider();
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(100))
            .resolve("auth.openai.com", address)
            .build()
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let mut oauth = OAuth::new(temp.path().join("registration"));
        oauth.state = Connection::Connected;
        oauth.session = Some(Session {
            client_id: "oaiapp_fixture".into(),
            label: "Fixture".into(),
            access: "fixture-access".into(),
            refresh: "fixture-refresh".into(),
            expires: Instant::now() + Duration::from_secs(600),
        });
        assert_eq!(oauth.access(&http).await.unwrap(), "fixture-access");
        oauth.sign_out(&http).await;
        assert_eq!(oauth.status().await.0, Connection::SignedOut);
        assert!(oauth.status().await.2.unwrap().contains("not confirmed"));
        assert!(oauth.access(&http).await.is_err());
    }

    #[test]
    fn identity_requires_audience_nonce_and_unexpired_claims() {
        let mut identity: Identity = serde_json::from_value(
            serde_json::json!({"iss": ISSUER, "aud": "a", "nonce": "n", "sub": "s", "exp": 20}),
        )
        .unwrap();
        assert!(identity.valid("a", "n", 19));
        assert!(!identity.valid("b", "n", 19));
        assert!(!identity.valid("a", "wrong", 19));
        assert!(!identity.valid("a", "n", 20));
        identity.aud = Audience::Many(vec!["a".into(), "b".into()]);
        assert!(!identity.valid("a", "n", 19));
    }

    #[tokio::test]
    async fn loopback_refuses_wrong_state_before_accepting_declined_consent() {
        crate::tls::install_crypto_provider();
        let temp = tempfile::tempdir().unwrap();
        let mut oauth = OAuth::new(temp.path().join("registration"));
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = Url::parse(&oauth.start(&http, false, 0).await.unwrap()).unwrap();
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().collect();
        let redirect = &pairs["redirect_uri"];
        let invalid = http
            .get(format!("{redirect}?state=wrong&error=access_denied"))
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);
        assert_eq!(oauth.status().await.0, Connection::Waiting);
        let denied = http
            .get(format!(
                "{redirect}?state={}&error=access_denied",
                pairs["state"]
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::OK);
        let status = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let status = oauth.status().await;
                if status.0 != Connection::Waiting {
                    break status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(status.0, Connection::SignedOut);
        assert!(status.2.unwrap().contains("declined"));
        assert!(oauth.access(&http).await.is_err());
    }

    #[tokio::test]
    async fn fixed_port_refuses_collision_and_is_reusable_after_cancellation() {
        crate::tls::install_crypto_provider();
        let temp = tempfile::tempdir().unwrap();
        let mut oauth = OAuth::new(temp.path().join("registration"));
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let occupied = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let port = occupied.local_addr().unwrap().port();
        let error = oauth.start(&http, false, port).await.unwrap_err();
        assert!(error.contains("configured ChatGPT callback port"));
        assert_eq!(oauth.status().await.0, Connection::SignedOut);
        drop(occupied);
        let url = Url::parse(&oauth.start(&http, false, port).await.unwrap()).unwrap();
        let expected = format!("http://127.0.0.1:{port}/auth/callback");
        assert_eq!(
            url.query_pairs()
                .find(|(key, _)| key == "redirect_uri")
                .unwrap()
                .1,
            expected
        );
        oauth.cancel().await;
        let _rebound = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn start_and_cancel_do_not_contact_openai() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("registration");
        let mut oauth = OAuth::new(path.clone());
        crate::tls::install_crypto_provider();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = Url::parse(&oauth.start(&http, false, 0).await.unwrap()).unwrap();
        assert_eq!(url.origin().ascii_serialization(), ISSUER);
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(pairs["client_id"], DYNAMIC);
        assert_eq!(pairs["code_challenge_method"], "S256");
        assert!(pairs["redirect_uri"].starts_with("http://127.0.0.1:"));
        assert!(pairs["redirect_uri"].ends_with("/auth/callback"));
        let host = pairs["ext_agent_host_id"].to_string();
        oauth.cancel().await;
        assert_eq!(oauth.status().await.0, Connection::SignedOut);
        assert_eq!(load_or_create(&path).unwrap().host, host);
        assert!(oauth.access(&http).await.is_err());
    }
}
