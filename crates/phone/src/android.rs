//! Initialize platform TLS before starting any adapters. The Java host passes the
//! application context, never an Activity that could be retained across rotation.
use jni::{
    errors::{Error, ThrowRuntimeExAndDefault},
    objects::{JClass, JObject, JString},
    EnvUnowned,
};

#[no_mangle]
pub extern "system" fn Java_com_openhorizonlabs_hiphi_DJEngine_init<'a>(
    mut caller: EnvUnowned<'a>,
    _class: JClass<'a>,
    context: JObject<'a>,
) {
    caller
        .with_env(|env| rustls_platform_verifier::android::init_with_env(env, context))
        .resolve::<ThrowRuntimeExAndDefault>();
}

#[no_mangle]
pub extern "system" fn Java_com_openhorizonlabs_hiphi_DJEngine_request<'a>(
    mut caller: EnvUnowned<'a>,
    _class: JClass<'a>,
    input: JString<'a>,
) -> JString<'a> {
    caller
        .with_env(|env| -> Result<_, Error> {
            let request = input.to_string();
            JString::from_str(env, super::reply(request.as_bytes()))
        })
        .resolve::<ThrowRuntimeExAndDefault>()
}
