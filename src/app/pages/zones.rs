//! Zones listing page component.
//!
//! Shows all available zones using Dioxus resources.

use crate::app::api::{
    HqpMatrixProfilesResponse, HqpProfile, LinkedDeviceInfo, NowPlaying, Zone, ZonesResponse,
};
use crate::app::components::{ErrorAlert, HqpControlsCompact, Layout, VolumeControlsCompact};
use crate::app::sse::{use_sse, SseEvent};
use crate::app::Route;
use dioxus::prelude::*;
use std::collections::HashMap;

/// Control request body
#[derive(Clone, serde::Serialize)]
struct ControlRequest {
    zone_id: String,
    action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<f64>,
}

/// Fetch now playing for all zones
async fn fetch_all_now_playing(zones: &[Zone]) -> HashMap<String, NowPlaying> {
    let mut np_map = HashMap::new();
    for zone in zones {
        let url = format!(
            "/now_playing?zone_id={}",
            urlencoding::encode(&zone.zone_id)
        );
        if let Ok(np) = crate::app::api::fetch_json::<NowPlaying>(&url).await {
            np_map.insert(zone.zone_id.clone(), np);
        }
    }
    np_map
}

/// Fetch now playing for a single zone by ID
async fn fetch_zone_now_playing(zone_id: &str) -> Option<NowPlaying> {
    let url = format!("/now_playing?zone_id={}", urlencoding::encode(zone_id));
    crate::app::api::fetch_json::<NowPlaying>(&url).await.ok()
}

/// Zones listing page component.
#[component]
pub fn Zones() -> Element {
    let sse = use_sse();

    // Load zones resource
    let mut zones = use_resource(|| async {
        crate::app::api::fetch_json::<ZonesResponse>("/zones")
            .await
            .ok()
    });

    // Now playing state (populated after zones load and refreshed on SSE events)
    let mut now_playing = use_signal(HashMap::<String, NowPlaying>::new);

    // Track zones list for now_playing refresh
    let zones_list_signal = use_memo(move || {
        zones
            .read()
            .clone()
            .flatten()
            .map(|r| r.zones)
            .unwrap_or_default()
    });

    // Load now playing for each zone when zones change
    use_effect(move || {
        let zone_list = zones_list_signal();
        if !zone_list.is_empty() {
            spawn(async move {
                let np_map = fetch_all_now_playing(&zone_list).await;
                now_playing.set(np_map);
            });
        }
    });

    // Refresh on SSE events
    use_effect(move || {
        let _ = (sse.event_count)();
        let event = (sse.last_event)();

        // Refresh zones list on structural changes
        if matches!(
            event.as_ref(),
            Some(
                SseEvent::ZoneDiscovered { .. }
                    | SseEvent::ZoneUpdated { .. }
                    | SseEvent::ZoneRemoved { .. }
                    | SseEvent::RoonConnected
                    | SseEvent::RoonDisconnected
                    | SseEvent::LmsConnected
                    | SseEvent::LmsDisconnected
            )
        ) {
            zones.restart();
        }

        // Refresh now_playing on playback/volume changes
        // Use selective per-zone fetching to avoid race conditions when multiple
        // zones update rapidly (fixes issue #109 - wrong album art display)
        if let Some(ref evt) = event {
            match evt {
                // Zone-scoped events: fetch only the specific zone that changed
                // ZoneUpdated includes state changes (play/pause) that affect is_playing
                SseEvent::NowPlayingChanged { .. } | SseEvent::ZoneUpdated { .. } => {
                    if let Some(zone_id) = evt.zone_id() {
                        let zone_id = zone_id.to_string();
                        spawn(async move {
                            if let Some(np) = fetch_zone_now_playing(&zone_id).await {
                                now_playing.with_mut(|map| {
                                    map.insert(zone_id, np);
                                });
                            }
                        });
                    }
                }
                // Volume/LMS events: fetch all zones and merge atomically
                // (output_id/player_id don't map directly to zone_id)
                SseEvent::VolumeChanged { .. } | SseEvent::LmsPlayerStateChanged { .. } => {
                    let zone_list = zones_list_signal();
                    if !zone_list.is_empty() {
                        spawn(async move {
                            let np_map = fetch_all_now_playing(&zone_list).await;
                            now_playing.with_mut(|map| {
                                for (k, v) in np_map {
                                    map.insert(k, v);
                                }
                            });
                        });
                    }
                }
                // SeekPositionChanged doesn't affect track/artist/album art - no fetch needed
                _ => {}
            }
        }
    });

    // Control handler. `value` carries the seek position in seconds; other actions pass `None`.
    let mut control_error = use_signal(|| None::<String>);
    let control = move |(zone_id, action, value): (String, String, Option<f64>)| {
        let is_seek = action == "seek";
        spawn(async move {
            let req = ControlRequest {
                zone_id,
                action,
                value,
            };
            if let Err(e) = crate::app::api::post_json_no_response("/control", &req).await {
                #[cfg(target_arch = "wasm32")]
                web_sys::console::warn_1(&format!("Control request failed: {e}").into());
                #[cfg(not(target_arch = "wasm32"))]
                tracing::warn!("Control request failed: {e}");
                // Seek is the one control the user can't see fail by the state not changing.
                if is_seek {
                    control_error.set(Some(format!("Seek: {e}")));
                }
            } else if is_seek {
                control_error.set(None);
            }
        });
    };

    // HQPlayer state (shared across all HQP zones)
    let mut hqp_profiles = use_signal(Vec::<HqpProfile>::new);
    let mut hqp_matrix = use_signal(|| None::<HqpMatrixProfilesResponse>);
    let mut hqp_error = use_signal(|| None::<String>);

    // Check if any zone has HQP
    let has_any_hqp = use_memo(move || {
        zones_list_signal().iter().any(|z| {
            z.dsp
                .as_ref()
                .map(|d| d.r#type.as_deref() == Some("hqplayer"))
                .unwrap_or(false)
        })
    });

    // Fetch HQP profiles/matrix when there are HQP zones
    use_effect(move || {
        if has_any_hqp() {
            spawn(async move {
                if let Ok(profiles) =
                    crate::app::api::fetch_json::<Vec<HqpProfile>>("/hqplayer/profiles").await
                {
                    hqp_profiles.set(profiles);
                }
                if let Ok(matrix) = crate::app::api::fetch_json::<HqpMatrixProfilesResponse>(
                    "/hqplayer/matrix/profiles",
                )
                .await
                {
                    hqp_matrix.set(Some(matrix));
                }
            });
        }
    });

    // Load profile handler
    let load_profile = move |profile: String| {
        hqp_error.set(None);
        spawn(async move {
            #[derive(serde::Serialize)]
            struct ProfileRequest {
                profile: String,
            }
            let req = ProfileRequest { profile };
            match crate::app::api::post_json_no_response("/hqplayer/profile", &req).await {
                Ok(()) => {
                    if let Ok(profiles) =
                        crate::app::api::fetch_json::<Vec<HqpProfile>>("/hqplayer/profiles").await
                    {
                        hqp_profiles.set(profiles);
                    }
                }
                Err(e) => {
                    hqp_error.set(Some(format!("Profile load failed: {e}")));
                }
            }
        });
    };

    // Set matrix profile handler
    let set_matrix = move |profile_name: String| {
        hqp_error.set(None);
        spawn(async move {
            #[derive(serde::Serialize)]
            struct MatrixRequest {
                setting: &'static str,
                value: String,
            }
            let req = MatrixRequest {
                setting: "matrix_profile",
                value: profile_name,
            };
            match crate::app::api::post_json_no_response("/hqp/pipeline", &req).await {
                Ok(_) => {
                    // Refresh matrix after change
                    if let Ok(matrix) = crate::app::api::fetch_json::<HqpMatrixProfilesResponse>(
                        "/hqplayer/matrix/profiles",
                    )
                    .await
                    {
                        hqp_matrix.set(Some(matrix));
                    }
                }
                Err(e) => {
                    hqp_error.set(Some(format!("Matrix profile failed: {e}")));
                }
            }
        });
    };

    // Linked-device commands (#774): power and input. Volume is not here -- a linked zone's
    // volume buttons already drive the device through `/control`. `device_busy` disables every
    // device strip while one command is in flight.
    let mut device_error = use_signal(|| None::<String>);
    let mut device_busy = use_signal(|| false);
    let device_command = move |(device_id, action, value): (String, String, Option<String>)| {
        if device_busy() {
            return;
        }
        device_error.set(None);
        device_busy.set(true);
        spawn(async move {
            let value = value.map(serde_json::Value::String);
            match crate::app::api::control_device(&device_id, &action, value).await {
                // Re-read /zones so the strip shows the device's readback, not our guess.
                Ok(_) => zones.restart(),
                Err(e) => device_error.set(Some(format!("Device: {e}"))),
            }
            device_busy.set(false);
        });
    };

    let is_loading = zones.read().is_none();
    let zones_list = zones
        .read()
        .clone()
        .flatten()
        .map(|r| r.zones)
        .unwrap_or_default();
    let np_map = now_playing();

    let profiles = hqp_profiles();
    let matrix = hqp_matrix();

    // Group *consecutive* same-source zones, preserving the order `/zones` delivered.
    //
    // `/zones` arrives ordered by `crate::zone_list` -- the user's explicit order, then
    // alphabetical -- and that order is the whole point of the zone-list settings. This page used to
    // bucket zones by source into a `HashMap` and sort the buckets by a fixed provider priority
    // (Roon, LMS, OpenHome, UPnP, other), which rendered every Roon zone before every LMS zone no
    // matter what the user arranged. A user who put an LMS zone at the top never saw it there.
    //
    // Runs of the same source still get one heading, so the grouping affordance survives; a source
    // that appears in two places in the user's order simply gets two headings, which is a truthful
    // rendering of what they asked for rather than a reshuffle behind their back.
    let grouped_zones: Vec<(String, Vec<Zone>)> = {
        let mut runs: Vec<(String, Vec<Zone>)> = Vec::new();
        for zone in zones_list.iter() {
            let source = zone.source.clone().unwrap_or_else(|| "Other".to_string());
            match runs.last_mut() {
                Some((current, zones)) if *current == source => zones.push(zone.clone()),
                _ => runs.push((source, vec![zone.clone()])),
            }
        }
        runs
    };

    let content = if is_loading {
        rsx! {
            div { class: "card p-6", aria_busy: "true", "Loading zones..." }
        }
    } else if zones_list.is_empty() {
        rsx! {
            div { class: "card p-6", "No zones available. Check that adapters are connected." }
        }
    } else {
        rsx! {
            for (source, group_zones) in grouped_zones {
                div { class: "mb-8",
                    h3 { class: "text-lg font-semibold mb-4 text-muted", "{source}" }
                    div { class: "grid gap-4 grid-cols-1 md:grid-cols-2 lg:grid-cols-3",
                        for zone in group_zones {
                            ZoneCard {
                                key: "{zone.zone_id}",
                                zone: zone.clone(),
                                now_playing: np_map.get(&zone.zone_id).cloned(),
                                hqp_profiles: profiles.clone(),
                                hqp_matrix: matrix.clone(),
                                on_control: control,
                                on_load_profile: load_profile,
                                on_set_matrix: set_matrix,
                                on_device: device_command,
                                device_busy: device_busy(),
                            }
                        }
                    }
                }
            }
        }
    };

    rsx! {
        Layout {
            title: "Zones".to_string(),
            nav_active: "zones".to_string(),

            h1 { class: "text-2xl font-bold mb-6", "Zones" }

            // Seek error display
            if let Some(error) = control_error() {
                ErrorAlert {
                    message: error,
                    on_dismiss: move |_| control_error.set(None),
                }
            }

            // HQP error display
            if let Some(error) = hqp_error() {
                ErrorAlert {
                    message: error,
                    on_dismiss: move |_| hqp_error.set(None),
                }
            }

            // Linked-device error display
            if let Some(error) = device_error() {
                ErrorAlert {
                    message: error,
                    on_dismiss: move |_| device_error.set(None),
                }
            }

            section { id: "zones",
                {content}
            }
        }
    }
}

/// Zone card component
#[component]
fn ZoneCard(
    zone: Zone,
    now_playing: Option<NowPlaying>,
    hqp_profiles: Vec<HqpProfile>,
    hqp_matrix: Option<HqpMatrixProfilesResponse>,
    on_control: EventHandler<(String, String, Option<f64>)>,
    on_load_profile: EventHandler<String>,
    on_set_matrix: EventHandler<String>,
    // (device_id, action, input id for `select_input`)
    on_device: EventHandler<(String, String, Option<String>)>,
    device_busy: bool,
) -> Element {
    let zone_id = zone.zone_id.clone();
    let zone_id_prev = zone_id.clone();
    let zone_id_play = zone_id.clone();
    let zone_id_next = zone_id.clone();
    let zone_id_vol_down = zone_id.clone();
    let zone_id_vol_up = zone_id.clone();
    let zone_id_seek = zone_id.clone();

    let np = now_playing.as_ref();
    let is_playing = np.map(|n| n.is_playing).unwrap_or(false);

    let has_hqp = zone
        .dsp
        .as_ref()
        .map(|d| d.r#type.as_deref() == Some("hqplayer"))
        .unwrap_or(false);

    // Extract volume info for component
    let volume = np.and_then(|n| n.volume);
    let volume_type = np.and_then(|n| n.volume_type.clone());
    let volume_step = np.and_then(|n| n.volume_step);

    // Album art URL with cache-busting image_key
    let base_image_url = np.and_then(|n| n.image_url.clone()).unwrap_or_default();
    let image_key = np.and_then(|n| n.image_key.clone());
    let image_url = if let Some(key) = image_key {
        let sep = if base_image_url.contains('?') {
            "&"
        } else {
            "?"
        };
        format!("{}{}k={}", base_image_url, sep, key)
    } else {
        base_image_url
    };
    let has_image = !image_url.is_empty();
    // #581: the API returns origin-absolute art paths, so behind an ingress
    // prefix they must be mapped before becoming an `<img src>` or they
    // escape the proxy and 404 against Home Assistant itself.
    let image_url = crate::app::base_path::href(&image_url);

    // Now playing display
    let (track, artist) = np
        .map(|n| {
            if n.line1.as_deref().unwrap_or("Idle") != "Idle" {
                (
                    n.line1.clone().unwrap_or_default(),
                    n.line2.clone().unwrap_or_default(),
                )
            } else {
                (String::new(), String::new())
            }
        })
        .unwrap_or_default();

    // Seek row. The web client is not told per-zone seekability (`is_seekable` stays server-side),
    // so gate on providers whose `/control` seek is known to work: Roon and HQPlayer. Other
    // providers either refuse seek or only support it in some states.
    let supports_seek = zone_id.starts_with("roon:") || zone_id.starts_with("hqplayer:") || has_hqp;
    let seek_length = np.and_then(|n| n.length).unwrap_or(0);
    let seek_position = np
        .and_then(|n| n.seek_position)
        .unwrap_or(0)
        .clamp(0, seek_length as i64) as u32;
    let show_seek = supports_seek && seek_length > 0 && !track.is_empty();
    // Position being dragged, if any; while set it wins over incoming now-playing updates.
    let mut drag_position = use_signal(|| None::<u32>);
    let shown_position = drag_position().unwrap_or(seek_position).min(seek_length);

    // HQP matrix info
    let has_matrix = hqp_matrix.is_some();
    let matrix_profiles = hqp_matrix
        .as_ref()
        .map(|m| m.profiles.clone())
        .unwrap_or_default();
    let matrix_current = hqp_matrix
        .as_ref()
        .and_then(|m| m.current.as_ref().map(|profile| profile.name.clone()));

    rsx! {
        article { class: "zone-card",
            // Main content with album art and info (same layout as zone detail)
            div { class: "flex gap-3 sm:gap-5 items-start overflow-hidden",
                // Album art (smaller on mobile, 96px on larger screens)
                if has_image {
                    img {
                        src: "{image_url}",
                        alt: "Album art",
                        class: "w-16 h-16 sm:w-24 sm:h-24 object-cover rounded-lg bg-elevated flex-shrink-0"
                    }
                } else {
                    div { class: "w-16 h-16 sm:w-24 sm:h-24 rounded-lg bg-elevated flex items-center justify-center text-muted text-2xl sm:text-3xl flex-shrink-0",
                        "♪"
                    }
                }

                // Zone info
                div { class: "flex-1 min-w-0",
                    // Header with zone name and HQP badge
                    h3 { class: "flex items-center gap-2 mb-2 text-base font-semibold",
                        span { class: "truncate", "{zone.zone_name}" }
                        if has_hqp {
                            span { class: "badge badge-primary", "HQP" }
                        }
                    }

                    // Now playing info
                    if !track.is_empty() {
                        p { class: "font-medium text-sm truncate mb-1", "{track}" }
                        p { class: "text-sm text-muted truncate", "{artist}" }
                        if show_seek {
                            div { class: "flex items-center gap-2 mt-2 text-xs text-muted tabular-nums",
                                span { "aria-label": "Elapsed", "{format_seek_time(shown_position)}" }
                                input {
                                    class: "hqp-seek !h-6 flex-1 min-w-0",
                                    r#type: "range",
                                    min: "0",
                                    max: "{seek_length}",
                                    value: "{shown_position}",
                                    "aria-label": "Seek position",
                                    // Track the thumb locally while dragging; only `onchange`
                                    // (release / keyboard commit) talks to the server.
                                    oninput: move |event| {
                                        if let Ok(p) = event.value().parse::<f64>() {
                                            drag_position.set(Some(p.max(0.0) as u32));
                                        }
                                    },
                                    onchange: move |event| {
                                        drag_position.set(None);
                                        if let Ok(p) = event.value().parse::<f64>() {
                                            on_control.call((
                                                zone_id_seek.clone(),
                                                "seek".to_string(),
                                                Some(p.max(0.0).floor()),
                                            ));
                                        }
                                    },
                                }
                                span { "aria-label": "Track length", "{format_seek_time(seek_length)}" }
                            }
                        }
                    } else {
                        p { class: "text-sm text-muted", "Nothing playing" }
                    }
                }
            }

            // HQP controls (for HQP zones only)
            if has_hqp && (!hqp_profiles.is_empty() || has_matrix) {
                HqpControlsCompact {
                    profiles: hqp_profiles,
                    matrix_profiles: matrix_profiles,
                    matrix_available: has_matrix,
                    active_matrix: matrix_current,
                    on_profile_select: on_load_profile,
                    on_matrix_select: on_set_matrix,
                }
            }

            // Transport controls
            div { class: "flex flex-wrap items-center gap-2 mt-4",
                button {
                    class: "btn btn-ghost",
                    "aria-label": "Previous track",
                    onclick: move |_| on_control.call((zone_id_prev.clone(), "previous".to_string(), None)),
                    svg { class: "w-5 h-5", fill: "currentColor", view_box: "0 0 24 24",
                        path { d: "M6 6h2v12H6zm3.5 6l8.5 6V6z" }
                    }
                }
                button {
                    class: "btn btn-primary",
                    "aria-label": if is_playing { "Pause" } else { "Play" },
                    onclick: move |_| on_control.call((zone_id_play.clone(), "play_pause".to_string(), None)),
                    if is_playing {
                        svg { class: "w-5 h-5", fill: "currentColor", view_box: "0 0 24 24",
                            path { d: "M6 19h4V5H6v14zm8-14v14h4V5h-4z" }
                        }
                    } else {
                        svg { class: "w-5 h-5", fill: "currentColor", view_box: "0 0 24 24",
                            path { d: "M8 5v14l11-7z" }
                        }
                    }
                }
                button {
                    class: "btn btn-ghost",
                    "aria-label": "Next track",
                    onclick: move |_| on_control.call((zone_id_next.clone(), "next".to_string(), None)),
                    svg { class: "w-5 h-5", fill: "currentColor", view_box: "0 0 24 24",
                        path { d: "M6 18l8.5-6L6 6v12zM16 6v12h2V6h-2z" }
                    }
                }

                VolumeControlsCompact {
                    volume: volume,
                    volume_type: volume_type,
                    volume_step: volume_step,
                    on_vol_down: move |_| on_control.call((zone_id_vol_down.clone(), "vol_down".to_string(), None)),
                    on_vol_up: move |_| on_control.call((zone_id_vol_up.clone(), "vol_up".to_string(), None)),
                }
            }

            if let Some(device) = zone.device.clone() {
                DeviceStrip { device, busy: device_busy, on_device }
            }

            // Library browse moved off the zone card and onto the Library
            // home page (#550) -- one browse surface instead of one per
            // zone. This is just a deep link that arms this zone as the
            // Library page's play target and opens its source. Gated on the
            // server-reported `browse_supported` -- whether `/api/collections`
            // actually implements this zone's provider -- so LMS and Roon
            // zones light up as their slices land without a web change.
            if zone.browse_supported {
                if let Some(source) = zone.source.clone() {
                    div { class: "mt-3 border-t border-subtle pt-3",
                        Link {
                            class: "btn btn-ghost text-sm",
                            onclick: {
                                let zone_id = zone.zone_id.clone();
                                move |_| super::library::save_last_zone(&zone_id)
                            },
                            to: Route::LibrarySource { source: crate::app::LibrarySegment(source) },
                            "Browse →"
                        }
                    }
                }
            }
        }
    }
}

/// Linked-device strip under a zone's volume controls (#774, alpha).
///
/// Power and input only: the zone's own -/+ buttons already drive the device's volume. Input is
/// never switched automatically (D2) -- when the device is on another input than the one this zone
/// arrives on we say so and offer a button; the user clicks it or nothing happens.
#[component]
fn DeviceStrip(
    device: LinkedDeviceInfo,
    busy: bool,
    on_device: EventHandler<(String, String, Option<String>)>,
) -> Element {
    let disabled = busy || !device.present;
    let is_on = device.power == "on";
    let (badge_class, badge_text) = if !device.present {
        ("badge badge-secondary", "Offline")
    } else {
        match device.power.as_str() {
            "on" => ("badge badge-success", "On"),
            "standby" => ("badge badge-secondary", "Standby"),
            _ => ("badge badge-secondary", "?"),
        }
    };
    let power_label = if is_on { "Standby" } else { "Turn on" };
    let power_action = if is_on { "power_off" } else { "power_on" };

    // D2 notice: only when the link names an input and the device is known to be elsewhere.
    let mismatch = match (device.source_label(), device.on_linked_input) {
        (Some(source), Some(false)) => {
            let current = device
                .input_name
                .clone()
                .or_else(|| device.input.clone())
                .unwrap_or_else(|| "another input".to_string());
            Some((source, current))
        }
        _ => None,
    };

    let device_id = device.device_id.clone();
    let id_power = device_id.clone();
    let id_input = device_id.clone();
    let id_switch = device_id.clone();
    let source_id = device.source_id.clone();
    let current_input = device.input.clone();
    let settings_href = crate::app::base_path::href(&format!("/ui/devices#device-{device_id}"));

    rsx! {
        div { class: "mt-3 border-t border-subtle pt-3 text-xs",
            div { class: "flex flex-wrap items-center gap-2",
                span { class: "{badge_class}", "{badge_text}" }
                span { class: "font-medium truncate", "{device.name}" }
                button {
                    class: "btn btn-outline btn-sm",
                    disabled: disabled,
                    onclick: move |_| on_device.call((id_power.clone(), power_action.to_string(), None)),
                    "{power_label}"
                }
                if !device.inputs.is_empty() {
                    select {
                        class: "input",
                        "aria-label": "Device input",
                        disabled: disabled,
                        onchange: move |evt| {
                            let input = evt.value();
                            if !input.is_empty() {
                                on_device.call((id_input.clone(), "select_input".to_string(), Some(input)));
                            }
                        },
                        // Device is on an input we cannot name: leave the select blank rather
                        // than implying the first entry is selected.
                        if current_input.is_none() {
                            option { value: "", selected: true, disabled: true, "Input…" }
                        }
                        for input in device.inputs.iter() {
                            option {
                                key: "{input.id}",
                                value: "{input.id}",
                                selected: current_input.as_deref() == Some(input.id.as_str()),
                                "{input.label()}"
                            }
                        }
                    }
                }
            }
            if let Some((source, current)) = mismatch {
                div { class: "mt-2 flex flex-wrap items-center gap-2 text-muted",
                    span { "Device is on {current}; this zone arrives on {source}." }
                    button {
                        class: "btn btn-outline btn-sm",
                        disabled: disabled,
                        onclick: move |_| {
                            if let Some(source_id) = source_id.clone() {
                                on_device.call((id_switch.clone(), "select_input".to_string(), Some(source_id)));
                            }
                        },
                        "Switch to {source}"
                    }
                }
            }
            div { class: "mt-2",
                a { class: "text-muted", href: "{settings_href}", "Device settings →" }
            }
        }
    }
}

/// `m:ss` for the zone card's seek row.
fn format_seek_time(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}
