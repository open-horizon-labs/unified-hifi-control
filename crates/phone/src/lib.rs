//! Only the byte ownership boundary is unsafe. Hosts call this synchronously on worker
//! threads. One runtime owns every adapter task, including detached children.
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::{json, Map, Value};
use std::{
    ffi::{c_char, CStr, CString},
    sync::{Arc, RwLock},
};
use tokio::runtime::{Builder, Runtime};
use unified_hifi_control::{
    phone,
    standalone::{StandaloneConfig, StandaloneEngine},
};

struct Session {
    engine: Arc<StandaloneEngine>,
    runtime: Runtime,
}

// A slow artwork or library read must not block volume. Shutdown takes exclusive
// ownership only after every outstanding call, including a `changes` wait bounded by
// its heartbeat, has released its runtime borrow.
static SESSION: RwLock<Option<Session>> = RwLock::new(None);

/// Pairing tokens, device links and the journal live in the host's private folder.
/// Without one they would land in (or read from) a server's settings on the same machine.
fn private_config_dir() -> bool {
    // Match the shared config resolver's precedence, including an empty override.
    std::env::var("UHC_CONFIG_DIR")
        .or_else(|_| std::env::var("CONFIG_DIR"))
        .is_ok_and(|dir| std::path::Path::new(&dir).is_absolute())
}

async fn local(engine: &StandaloneEngine, mut request: Value) -> Result<Value> {
    match request["op"].as_str() {
        Some("tools") => Ok(Value::Object(Map::from_iter([(
            "tools".into(),
            serde_json::to_value(engine.tools())?,
        )]))),
        Some("tool") => {
            let Value::String(name) = request["name"].take() else {
                bail!("Name the tool to call.");
            };
            let arguments = match request["arguments"].take() {
                Value::Null => None,
                Value::Object(arguments) => Some(arguments),
                _ => bail!("Tool arguments must be an object."),
            };
            engine.call_tool(name, arguments).await
        }
        Some("changes") => Ok(Value::Bool(engine.changes().await?)),
        _ => phone::companion_request(engine, request).await,
    }
}

fn run(bytes: &[u8]) -> Result<Value> {
    let mut request: Value = serde_json::from_slice(bytes)?;
    if request["op"] == "discoverRoon" {
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let servers =
            runtime.block_on(unified_hifi_control::standalone::roon_discovery::discover())?;
        return Ok(serde_json::to_value(servers)?);
    }
    let unavailable = || anyhow!("Restart the app to reconnect.");
    match request["op"].as_str() {
        Some("start") => {
            let mut active = SESSION.write().map_err(|_| unavailable())?;
            let config: StandaloneConfig = serde_json::from_value(request["config"].take())
                .map_err(|_| anyhow!("Check your player settings."))?;
            if active.is_some() {
                return Err(anyhow!("Disconnect before changing players."));
            }
            ensure!(
                private_config_dir(),
                "Set UHC_CONFIG_DIR or CONFIG_DIR to the app's absolute private folder before starting."
            );
            let runtime = Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?;
            let engine = runtime.block_on(runtime.spawn(StandaloneEngine::start(config)))??;
            let status = json!({"roonIssue": engine.roon_issue});
            *active = Some(Session {
                engine: Arc::new(engine),
                runtime,
            });
            Ok(status)
        }
        Some("stop") => {
            // Don't let a new start reuse files until the last worker exits.
            let mut active = SESSION.write().map_err(|_| unavailable())?;
            if let Some(Session { runtime, engine }) = active.take() {
                // Every request holds the read guard until its worker has finished.
                let engine = Arc::try_unwrap(engine).map_err(|_| unavailable())?;
                runtime.block_on(runtime.spawn(engine.shutdown()))?;
                drop(runtime);
            }
            Ok(Value::Null)
        }
        _ => {
            let active = SESSION.read().map_err(|_| unavailable())?;
            let session = active
                .as_ref()
                .ok_or_else(|| anyhow!("Connect your local players first."))?;
            // GCD and Java worker stacks may be small. Poll the command on Tokio.
            let engine = Arc::clone(&session.engine);
            let job = session
                .runtime
                .spawn(async move { local(&engine, request).await });
            session.runtime.block_on(job)?
        }
    }
}

#[cfg(target_os = "android")]
mod android;

fn reply(bytes: &[u8]) -> String {
    match run(bytes) {
        Ok(data) => Value::Object(Map::from_iter([("data".into(), data)])),
        Err(error) => json!({"error":error.to_string()}),
    }
    .to_string()
}

/// # Safety
/// `input` must remain a valid NUL-terminated UTF-8 JSON string throughout the call.
/// Release the returned buffer exactly once using `uhc_phone_free`.
#[no_mangle]
pub unsafe extern "C" fn uhc_phone_call(input: *const c_char) -> *mut c_char {
    let bytes = unsafe { CStr::from_ptr(input) }.to_bytes();
    // JSON escapes every NUL, even if a provider supplied one in a title.
    CString::new(reply(bytes))
        .expect("serialized JSON contains no NUL")
        .into_raw()
}

/// # Safety
/// `buffer` must be the unmodified, still-owned result of `uhc_phone_call`.
#[no_mangle]
pub unsafe extern "C" fn uhc_phone_free(buffer: *mut c_char) {
    drop(unsafe { CString::from_raw(buffer) });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(request: Value) -> Value {
        let input = CString::new(request.to_string()).unwrap();
        let output = unsafe { uhc_phone_call(input.as_ptr()) };
        let reply = serde_json::from_slice(unsafe { CStr::from_ptr(output) }.to_bytes()).unwrap();
        unsafe { uhc_phone_free(output) };
        reply
    }

    // One test owns the process-wide session and environment for this crate.
    #[test]
    fn one_private_session_serves_tools_changes_and_typed_ops_until_stopped() {
        std::env::remove_var("UHC_CONFIG_DIR");
        std::env::remove_var("CONFIG_DIR");
        let start = json!({"op":"start","config":{}});
        assert!(call(start.clone())["error"].is_string());
        assert!(call(json!({"op":"rooms"}))["error"].is_string());

        let directory = std::env::temp_dir().join(format!("uhc-phone-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let server_key = directory.join("server-settings/credential.key");
        std::env::remove_var("UHC_CREDENTIAL_KEY");
        std::env::set_var("UHC_CREDENTIAL_KEY_FILE", &server_key);
        // An empty UHC_CONFIG_DIR wins over the legacy key in the config
        // resolver. Reject it rather than starting against the working directory.
        std::env::set_var("CONFIG_DIR", &directory);
        std::env::set_var("UHC_CONFIG_DIR", "");
        assert!(call(start.clone())["error"].is_string());
        std::env::remove_var("UHC_CONFIG_DIR");
        assert!(call(start.clone())["data"].is_object());
        assert!(
            !server_key.exists(),
            "starting local players must not initialize server credentials"
        );
        assert!(
            call(start)["error"].is_string(),
            "a second start must not replace players"
        );

        let tools = call(json!({"op":"tools"}));
        let names: Vec<_> = tools["data"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"hifi_zones"));
        assert!(!names.iter().any(|name| name.starts_with("hifi_hqplayer")));

        let zones = call(json!({"op":"tool","name":"hifi_zones","arguments":{}}));
        assert_ne!(zones["data"]["isError"], true);
        let unknown = call(json!({"op":"tool","name":"hifi_missing"}));
        assert_eq!(
            unknown["data"]["isError"], true,
            "tool refusals stay MCP results"
        );
        assert!(call(json!({"op":"tool","name":"hifi_zones","arguments":[]}))["error"].is_string());

        assert!(call(json!({"op":"changes"}))["data"].is_boolean());
        assert!(call(json!({"op":"rooms"}))["data"].is_array());

        assert!(call(json!({"op":"stop"}))["data"].is_null());
        assert!(call(json!({"op":"changes"}))["error"].is_string());
        assert!(call(json!({"op":"stop"}))["data"].is_null());
        std::env::remove_var("CONFIG_DIR");
        std::env::remove_var("UHC_CREDENTIAL_KEY_FILE");
        std::fs::remove_dir_all(directory).unwrap();
    }
}
