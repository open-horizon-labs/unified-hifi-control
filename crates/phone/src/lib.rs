//! Only the byte ownership boundary is unsafe. Swift calls this synchronously on
//! worker queues. One runtime owns every adapter task, including detached children.
use anyhow::{anyhow, Result};
use serde_json::{json, Value};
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
// ownership only after every outstanding call has released its runtime borrow.
static SESSION: RwLock<Option<Session>> = RwLock::new(None);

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
            let mut active = SESSION.write().map_err(|_| unavailable())?;
            if let Some(Session { runtime, engine }) = active.take() {
                // Every request holds the read guard until its worker has finished.
                let engine = Arc::try_unwrap(engine).map_err(|_| unavailable())?;
                runtime.block_on(runtime.spawn(engine.shutdown()))?;
                runtime.shutdown_background();
            }
            Ok(Value::Null)
        }
        _ => {
            let active = SESSION.read().map_err(|_| unavailable())?;
            let session = active
                .as_ref()
                .ok_or_else(|| anyhow!("Connect your local players first."))?;
            // block_on polls its argument on the calling thread. The full command
            // tree can overflow a GCD stack, so only poll the join handle here.
            let request = serde_json::from_value(request)?;
            let engine = Arc::clone(&session.engine);
            let job = session
                .runtime
                .spawn(async move { phone::dispatch(&engine, request).await });
            session.runtime.block_on(job)?
        }
    }
}

/// # Safety
/// `input` must remain a valid NUL-terminated UTF-8 JSON string throughout the call.
/// Release the returned buffer exactly once using `uhc_phone_free`.
#[no_mangle]
pub unsafe extern "C" fn uhc_phone_call(input: *const c_char) -> *mut c_char {
    let bytes = unsafe { CStr::from_ptr(input) }.to_bytes();
    let reply = match run(bytes) {
        Ok(data) => json!({"data":data}),
        Err(error) => json!({"error":error.to_string()}),
    };
    // JSON escapes every NUL, even if a provider supplied one in a title.
    CString::new(reply.to_string())
        .expect("serialized JSON contains no NUL")
        .into_raw()
}

/// # Safety
/// `buffer` must be the unmodified, still-owned result of `uhc_phone_call`.
#[no_mangle]
pub unsafe extern "C" fn uhc_phone_free(buffer: *mut c_char) {
    drop(unsafe { CString::from_raw(buffer) });
}
