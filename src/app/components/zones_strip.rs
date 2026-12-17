//! Persistent play-target strip (#550).
//!
//! Zones used to be the home page: a grid of cards, each with its own
//! transport, volume, and (for Music Assistant) an embedded library browse
//! panel. #550 inverts that -- the Library page is now home, and this strip
//! is what replaces the *play-target* half of a zone card: which zone is
//! armed, its now-playing state, transport/volume, and queue handoff.
//! Full zone management (rename, hide, reorder) stays
//! on the dedicated Zones page; this strip only picks a target and drives it.

use crate::app::api::{NowPlaying, QueueRequest, Zone};
use crate::app::components::VolumeControlsCompact;
use dioxus::prelude::*;

#[derive(Clone, PartialEq, Props)]
pub struct ZonesStripProps {
    /// Every known zone, in the user's configured order.
    pub zones: Vec<Zone>,
    /// Now-playing state for zones that have one loaded yet.
    pub now_playing: std::collections::HashMap<String, NowPlaying>,
    /// The currently-armed play target, if resolved.
    pub armed_zone_id: Option<String>,
    /// Fired when the user picks a different target zone from the strip.
    pub on_arm: EventHandler<String>,
    /// Fired for transport/volume actions: `(zone_id, action)`, same
    /// vocabulary as `/control` (`play_pause`, `next`, `previous`,
    /// `vol_up`, `vol_down`).
    pub on_control: EventHandler<(String, String)>,
}

fn transfer_provider(id: &str) -> Option<&str> {
    let (provider, player) = id.split_once(':')?;
    (!player.is_empty() && matches!(provider, "musicassistant" | "lms" | "roon"))
        .then_some(provider)
}

fn eligible_pair(source: &str, target: &str) -> bool {
    source != target
        && transfer_provider(source).is_some_and(|p| transfer_provider(target) == Some(p))
}

#[derive(Default)]
enum Step {
    #[default]
    Idle,
    Reading(&'static str),
    Confirm {
        request: QueueRequest,
        count: u64,
    },
    Sending,
    Message(String),
}

#[derive(serde::Deserialize)]
struct Destination {
    zone_id: String,
    count: u64,
    queue_ref: String,
    queue_revision: String,
}

#[derive(Default)]
struct Handoff {
    source: String,
    target: String,
    epoch: u64,
    step: Step,
}

impl Handoff {
    fn select(&mut self, source: &str, target: &str) {
        source.clone_into(&mut self.source);
        target.clone_into(&mut self.target);
        self.invalidate();
    }

    fn invalidate(&mut self) {
        // Even switching away and back must invalidate an outstanding read.
        self.epoch += 1;
        // A submitted write cannot be canceled. Keep the lock until it returns.
        if !matches!(self.step, Step::Sending) {
            self.step = Step::Idle;
        }
    }

    fn request(&self, action: &str) -> QueueRequest {
        QueueRequest {
            action: action.into(),
            zone_id: self.source.clone(),
            target_zone_id: Some(self.target.clone()),
            ..Default::default()
        }
    }

    fn start(&mut self, action: &'static str) -> Option<QueueRequest> {
        if !matches!(self.step, Step::Idle | Step::Message(_))
            || !eligible_pair(&self.source, &self.target)
        {
            return None;
        }
        if transfer_provider(&self.source) == Some("lms") {
            self.step = Step::Reading(action);
            Some(QueueRequest {
                zone_id: self.target.clone(),
                action: "read".into(),
                // count covers the entire queue, regardless of page size.
                limit: Some(1),
                ..Default::default()
            })
        } else if action == "transfer" {
            self.step = Step::Sending;
            Some(self.request(action))
        } else {
            None
        }
    }

    fn finish_read(
        &mut self,
        epoch: u64,
        result: Result<serde_json::Value, String>,
    ) -> Option<QueueRequest> {
        let Step::Reading(action) = self.step else {
            return None;
        };
        if epoch != self.epoch {
            return None;
        }
        let snapshot = match result.and_then(|data| {
            serde_json::from_value::<Destination>(data)
                .ok()
                .filter(|d| {
                    d.zone_id == self.target
                        && !d.queue_ref.trim().is_empty()
                        && !d.queue_revision.trim().is_empty()
                })
                .ok_or_else(|| {
                    "Could not verify the destination queue. Check the room and try again.".into()
                })
        }) {
            Ok(snapshot) => snapshot,
            Err(message) => {
                self.step = Step::Message(message);
                return None;
            }
        };
        if snapshot.count == 0 {
            if action == "swap" {
                self.step = Step::Message("Both rooms need a queue to swap.".into());
                return None;
            }
            self.step = Step::Sending;
            return Some(self.request(action));
        }
        self.step = Step::Confirm {
            request: QueueRequest {
                queue_ref: Some(snapshot.queue_ref),
                queue_revision: Some(snapshot.queue_revision),
                ..self.request(action)
            },
            count: snapshot.count,
        };
        None
    }

    fn confirm(&mut self) -> Option<QueueRequest> {
        if !matches!(self.step, Step::Confirm { .. }) {
            return None;
        }
        let Step::Confirm { request, .. } = std::mem::replace(&mut self.step, Step::Sending) else {
            unreachable!()
        };
        Some(request)
    }
}

async fn run_handoff(mut picker: Signal<Handoff>, epoch: u64, mut request: QueueRequest) {
    use crate::app::api::post_queue_action;

    if request.action == "read" {
        let result = post_queue_action(&request).await.and_then(|env| {
            if env.outcome != "ok" {
                return Err(env.error_detail());
            }
            env.data
                .ok_or_else(|| "No destination queue returned.".into())
        });
        let Some(write) = picker.write().finish_read(epoch, result) else {
            return;
        };
        request = write;
    }

    let result = post_queue_action(&request).await;
    let mut state = picker.write();
    if state.epoch != epoch {
        state.step = Step::Idle;
        return;
    }
    state.step = Step::Message(match result {
        Err(message) => message,
        Ok(env) if !env.is_ok() => env.error_detail(),
        Ok(env) if transfer_provider(&request.zone_id) == Some("lms") => {
            if env.data.as_ref().and_then(|d| d["status"].as_str()) != Some("confirmed") {
                "Not confirmed. Check both rooms before trying again.".into()
            } else {
                match request.action.as_str() {
                    "copy" => "Queue copied",
                    "swap" => "Queues swapped",
                    _ => "Queue moved",
                }
                .into()
            }
        }
        Ok(_) if transfer_provider(&request.zone_id) == Some("roon") => {
            "Transfer requested. Check both rooms for playback.".into()
        }
        Ok(_) => "Queue transferred".into(),
    });
}

/// Verbatim-URL contract, same as the armed target's art: `image_url` is
/// already a complete same-origin URL; `image_key` is only ever appended as a
/// cache-busting query param, never substituted in. Shared by the armed
/// target and every enriched picker row (#585) so the two don't drift.
fn resolve_image_url(np: Option<&NowPlaying>) -> String {
    let base_image_url = np.and_then(|n| n.image_url.clone()).unwrap_or_default();
    let image_key = np.and_then(|n| n.image_key.clone());
    if let Some(key) = image_key {
        let sep = if base_image_url.contains('?') {
            "&"
        } else {
            "?"
        };
        format!("{}{}k={}", base_image_url, sep, key)
    } else {
        base_image_url
    }
}

/// A picker row's now-playing summary: `None` when the zone is idle (no
/// `NowPlaying` entry yet, or its `line1` reads "Idle" -- same idle signal
/// the armed target uses), keeping idle rows compact per #585's design.
struct RowNowPlaying {
    track: String,
    is_playing: bool,
    image_url: String,
    has_image: bool,
    volume: Option<f32>,
    volume_type: Option<String>,
    volume_step: Option<f32>,
}

/// Source badge, rendered identically by the armed header and every picker
/// row (#596) so the two can't drift. A zone without a known source gets no
/// badge at all rather than an empty pill.
fn source_badge(source: Option<&str>) -> Element {
    let Some(source) = source.filter(|s| !s.is_empty()) else {
        return rsx! {};
    };
    let label = crate::app::api::source_label(source);
    rsx! {
        span { class: "badge badge-secondary zones-strip-source-badge", "{label}" }
    }
}

fn row_now_playing(np: Option<&NowPlaying>) -> Option<RowNowPlaying> {
    let np = np?;
    let track = np.line1.clone().unwrap_or_default();
    if track.is_empty() || track == "Idle" {
        return None;
    }
    // #581: same mapping the armed header applies -- picker rows are behind
    // the ingress prefix too, and an unmapped path 404s against Home
    // Assistant instead of reaching us.
    let image_url = crate::app::base_path::href(&resolve_image_url(Some(np)));
    Some(RowNowPlaying {
        track,
        is_playing: np.is_playing,
        has_image: !image_url.is_empty(),
        image_url,
        volume: np.volume,
        volume_type: np.volume_type.clone(),
        volume_step: np.volume_step,
    })
}

fn handoff_controls<'a>(
    mut picker: Signal<Handoff>,
    source: &Zone,
    target: &Zone,
    targets: impl Iterator<Item = &'a Zone>,
) -> Element {
    let state = picker.read();
    let epoch = state.epoch;
    let busy = matches!(state.step, Step::Reading(_) | Step::Sending);
    let lms = transfer_provider(&source.zone_id) == Some("lms");
    let submit = move |action: Option<&'static str>| {
        move |_: Event<MouseData>| {
            let mut current = picker.write();
            if current.epoch != epoch {
                return;
            }
            let request = match action {
                Some(action) => current.start(action),
                None => current.confirm(),
            };
            drop(current);
            if let Some(request) = request {
                spawn(run_handoff(picker, epoch, request));
            }
        }
    };
    let message = match &state.step {
        Step::Idle => String::new(),
        Step::Reading(_) => format!("Checking {}…", target.zone_name),
        Step::Sending => "Updating queues…".into(),
        Step::Message(message) => message.clone(),
        Step::Confirm { request, count } => {
            let from = &source.zone_name;
            let to = &target.zone_name;
            let tracks = if *count == 1 { "track" } else { "tracks" };
            match request.action.as_str() {
                "swap" => format!("Swap the queue in {from} with {count} {tracks} in {to}?"),
                "copy" => {
                    format!("Replace {count} {tracks} in {to} with a copy of the queue in {from}?")
                }
                _ => {
                    format!("Move the queue from {from} to {to}, replacing {count} {tracks} there?")
                }
            }
        }
    };

    rsx! {
        div { class: "zones-strip-transfer",
            span { class: "text-sm text-muted", if lms { "Queue destination:" } else { "Transfer queue to:" } }
            select {
                class: "form-select text-sm max-w-full",
                aria_label: "Queue destination",
                value: "{target.zone_id}",
                disabled: busy,
                onchange: move |evt| {
                    let mut current = picker.write();
                    if current.epoch == epoch && !matches!(current.step, Step::Sending) {
                        current.target = evt.value();
                        current.invalidate();
                    }
                },
                for zone in targets {
                    option { key: "{zone.zone_id}", value: "{zone.zone_id}", "{zone.zone_name}" }
                }
            }
            if !matches!(state.step, Step::Confirm { .. }) {
                button {
                    class: "btn btn-ghost text-sm",
                    r#type: "button",
                    disabled: busy,
                    onclick: submit(Some("transfer")),
                    if lms { "Move" } else { "Transfer" }
                }
                if lms {
                    button {
                        class: "btn btn-ghost text-sm",
                        r#type: "button",
                        disabled: busy,
                        onclick: submit(Some("copy")),
                        "Copy"
                    }
                    button {
                        class: "btn btn-ghost text-sm",
                        r#type: "button",
                        disabled: busy,
                        onclick: submit(Some("swap")),
                        "Swap"
                    }
                }
            }
            span { class: "text-sm min-w-0 break-words", role: "status", "{message}" }
            if let Step::Confirm { request, .. } = &state.step {
                button {
                    class: "btn btn-ghost text-sm",
                    r#type: "button",
                    onclick: move |_| {
                        let mut current = picker.write();
                        if current.epoch == epoch && matches!(current.step, Step::Confirm { .. }) {
                            current.invalidate();
                        }
                    },
                    "Cancel"
                }
                button {
                    class: "btn btn-primary text-sm",
                    r#type: "button",
                    onclick: submit(None),
                    if request.action == "swap" { "Confirm swap" } else { "Replace queue" }
                }
            }
        }
    }
}

#[component]
pub fn ZonesStrip(props: ZonesStripProps) -> Element {
    let mut picker_open = use_signal(|| false);
    let mut picker = use_signal(Handoff::default);

    let armed = props
        .armed_zone_id
        .as_ref()
        .and_then(|id| props.zones.iter().find(|z| &z.zone_id == id));

    let source = armed
        .filter(|_| picker_open())
        .map_or("", |z| z.zone_id.as_str());
    let targets = || {
        props
            .zones
            .iter()
            .filter(|z| eligible_pair(source, &z.zone_id))
    };
    let target = transfer_provider(source).and_then(|_| {
        let state = picker.read();
        targets()
            .find(|z| z.zone_id == state.target)
            .or_else(|| targets().next())
    });
    let target_id = target.map_or("", |z| z.zone_id.as_str());
    if picker.peek().source != source || picker.peek().target != target_id {
        picker.write().select(source, target_id);
    }
    let Some(armed) = armed else {
        // No zones at all -- nothing to arm. The Library page's own empty
        // state already explains this; the strip just stays out of the way.
        return rsx! {};
    };

    let np = props.now_playing.get(&armed.zone_id);
    let is_playing = np.map(|n| n.is_playing).unwrap_or(false);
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

    // #581: resolve through the runtime base path (identity in direct mode).
    let image_url = crate::app::base_path::href(&resolve_image_url(np));
    let has_image = !image_url.is_empty();

    let volume = np.and_then(|n| n.volume);
    let volume_type = np.and_then(|n| n.volume_type.clone());
    let volume_step = np.and_then(|n| n.volume_step);

    let armed_id = armed.zone_id.clone();
    let mut close_picker = move || {
        picker.write().select("", "");
        picker_open.set(false);
    };
    let on_control = props.on_control;
    let on_arm = props.on_arm;
    // #596: one handler factory per event shape instead of a cloned zone-id
    // binding per button. `ctl` covers click handlers, `vol_ctl` the
    // volume component's unit-typed callbacks.
    let ctl = |action: &'static str| {
        let id = armed_id.clone();
        move |_: Event<MouseData>| on_control.call((id.clone(), action.to_string()))
    };
    let vol_ctl = |action: &'static str| {
        let id = armed_id.clone();
        move |_: ()| on_control.call((id.clone(), action.to_string()))
    };
    let other_zones: Vec<Zone> = props
        .zones
        .iter()
        .filter(|z| z.zone_id != armed.zone_id)
        .cloned()
        .collect();

    rsx! {
        div { class: "zones-strip",
            // #573 (visual pass V4): Escape closes the zone picker. Key
            // events bubble from whichever picker control has focus, so the
            // strip container is the one place that hears them all.
            onkeydown: move |evt| {
                if evt.key() == Key::Escape {
                    close_picker();
                }
            },
            div { class: "zones-strip-inner",
                // Art + now playing, doubles as the picker trigger on small
                // screens. Transport/volume below are siblings of this
                // button, not descendants, so they already can't trigger the
                // picker toggle -- the "whole header row" the owner asked
                // about is this button, and it already is the full
                // clickable target with no propagation hazard from the
                // controls (owner feedback on #585).
                button {
                    class: "zones-strip-target",
                    r#type: "button",
                    aria_label: if picker_open() { "Collapse zone picker" } else { "Expand zone picker" },
                    title: if picker_open() { "Collapse" } else { "Expand" },
                    aria_expanded: picker_open(),
                    onclick: move |_| {
                        if picker_open() {
                            close_picker();
                        } else {
                            picker_open.set(true);
                        }
                    },
                    if has_image {
                        img {
                            class: "zones-strip-art",
                            src: "{image_url}",
                            alt: "Album art"
                        }
                    } else {
                        div { class: "zones-strip-art zones-strip-art--empty", "♪" }
                    }
                    div { class: "zones-strip-meta",
                        // #596: same name+badge grammar as the picker rows --
                        // the header is the elevated form of the same row,
                        // not a different layout.
                        div { class: "zones-strip-name-row",
                            span { class: "zones-strip-zone-name zones-strip-zone-name--armed", "{armed.zone_name}" }
                            {source_badge(armed.source.as_deref())}
                        }
                        if !track.is_empty() {
                            span { class: "zones-strip-track", "{track}" }
                            span { class: "zones-strip-artist", "{artist}" }
                        } else {
                            span { class: "zones-strip-track zones-strip-track--idle", "Nothing playing" }
                        }
                    }
                    // Owner feedback on #585: the chevron read as pure
                    // decoration. It now rotates with `picker_open` (same
                    // legibility signal as `aria_expanded`) and follows the
                    // library-play-btn convention -- visible at reduced
                    // opacity always (so touch devices see it), full
                    // strength on hover/focus rather than hover-only.
                    svg {
                        class: if picker_open() { "zones-strip-chevron zones-strip-chevron--open" } else { "zones-strip-chevron" },
                        fill: "none", view_box: "0 0 24 24", stroke: "currentColor", "stroke-width": "2",
                        path { "stroke-linecap": "round", "stroke-linejoin": "round", d: "M6 9l6 6 6-6" }
                    }
                }

                // #596: transport + volume live in one right-aligned rail
                // with fixed column widths, shared with every picker row, so
                // play / - / value / + sit on the same vertical axes across
                // the whole strip regardless of name/track length.
                div { class: "zones-strip-rail",
                    button {
                        class: "btn btn-ghost",
                        aria_label: "Previous track",
                        onclick: ctl("previous"),
                        svg { class: "w-5 h-5", fill: "currentColor", view_box: "0 0 24 24",
                            path { d: "M6 6h2v12H6zm3.5 6l8.5 6V6z" }
                        }
                    }
                    button {
                        class: "btn btn-primary",
                        aria_label: if is_playing { "Pause" } else { "Play" },
                        onclick: ctl("play_pause"),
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
                        aria_label: "Next track",
                        onclick: ctl("next"),
                        svg { class: "w-5 h-5", fill: "currentColor", view_box: "0 0 24 24",
                            path { d: "M6 18l8.5-6L6 6v12zM16 6v12h2V6h-2z" }
                        }
                    }

                    // Fixed-width volume slot (see `.zones-strip-volume`):
                    // tabular numerals in a fixed box so +/- never shift as
                    // digits change, reserved even for fixed-volume zones so
                    // the play column never drifts.
                    div { class: "zones-strip-volume",
                        VolumeControlsCompact {
                            volume: volume,
                            volume_type: volume_type,
                            volume_step: volume_step,
                            on_vol_down: vol_ctl("vol_down"),
                            on_vol_up: vol_ctl("vol_up"),
                        }
                    }
                }
            }

            if picker_open() {
                div { class: "zones-strip-picker",
                    if other_zones.is_empty() {
                        p { class: "text-sm text-muted p-3", "This is the only zone." }
                    } else {
                        ul { class: "zones-strip-picker-list",
                            for zone in other_zones {
                                {
                                    let zone_id = zone.zone_id.clone();
                                    let zone_id_arm = zone_id.clone();
                                    // Same handler-factory pattern as the
                                    // armed header (#596).
                                    let row_ctl = |action: &'static str| {
                                        let id = zone_id.clone();
                                        move |_: Event<MouseData>| on_control.call((id.clone(), action.to_string()))
                                    };
                                    let row_vol_ctl = |action: &'static str| {
                                        let id = zone_id.clone();
                                        move |_: ()| on_control.call((id.clone(), action.to_string()))
                                    };
                                    // Each row's own now-playing summary, read
                                    // straight from the map the Library page
                                    // already threads through props (#585) --
                                    // no new fetch, no new prop, selective
                                    // lookup per row like the armed target
                                    // above.
                                    let row_np = row_now_playing(props.now_playing.get(&zone.zone_id));
                                    rsx! {
                                        li { key: "{zone.zone_id}",
                                            div { class: "zones-strip-picker-row",
                                                // Row click arms the zone. A real <button>
                                                // (not a div with a click handler) so the row
                                                // stays keyboard-operable; the controls below
                                                // are a sibling, not a nested button, and stop
                                                // propagation so pause/volume don't also
                                                // re-arm/navigate (#585).
                                                button {
                                                    class: "zones-strip-picker-item",
                                                    r#type: "button",
                                                    onclick: move |_| {
                                                        close_picker();
                                                        on_arm.call(zone_id_arm.clone());
                                                    },
                                                    if let Some(np) = &row_np {
                                                        if np.has_image {
                                                            img {
                                                                class: "zones-strip-picker-art",
                                                                // base-path-ok: mapped in `row_now_playing`.
                                                                src: "{np.image_url}",
                                                                alt: "Album art"
                                                            }
                                                        } else {
                                                            div { class: "zones-strip-picker-art zones-strip-picker-art--empty", "♪" }
                                                        }
                                                    }
                                                    div { class: "zones-strip-picker-meta",
                                                        // #596: same name-row / zone-name / track
                                                        // classes as the armed header -- one
                                                        // grammar, the header merely elevated.
                                                        div { class: "zones-strip-name-row",
                                                            span { class: "zones-strip-zone-name", "{zone.zone_name}" }
                                                            {source_badge(zone.source.as_deref())}
                                                        }
                                                        if let Some(np) = &row_np {
                                                            div { class: "zones-strip-picker-np",
                                                                if np.is_playing {
                                                                    span { class: "library-eq", aria_label: "Playing",
                                                                        span {} span {} span {}
                                                                    }
                                                                }
                                                                span { class: "zones-strip-track zones-strip-track--muted", "{np.track}" }
                                                            }
                                                        }
                                                    }
                                                }
                                                if let Some(np) = row_np {
                                                    div {
                                                        // #596: same fixed-column rail as the
                                                        // armed header; the spacer stands in for
                                                        // the header's next-track column so the
                                                        // play buttons share a vertical axis.
                                                        class: "zones-strip-rail zones-strip-picker-controls",
                                                        // stop_propagation: these buttons
                                                        // control the row's zone directly, they
                                                        // must not also arm it (#585).
                                                        onclick: move |evt: Event<MouseData>| evt.stop_propagation(),
                                                        button {
                                                            class: "btn btn-outline btn-sm",
                                                            r#type: "button",
                                                            aria_label: if np.is_playing { "Pause" } else { "Play" },
                                                            onclick: row_ctl("play_pause"),
                                                            if np.is_playing {
                                                                svg { class: "w-4 h-4", fill: "currentColor", view_box: "0 0 24 24",
                                                                    path { d: "M6 19h4V5H6v14zm8-14v14h4V5h-4z" }
                                                                }
                                                            } else {
                                                                svg { class: "w-4 h-4", fill: "currentColor", view_box: "0 0 24 24",
                                                                    path { d: "M8 5v14l11-7z" }
                                                                }
                                                            }
                                                        }
                                                        span { class: "zones-strip-rail-spacer", aria_hidden: "true" }
                                                        div { class: "zones-strip-volume",
                                                            VolumeControlsCompact {
                                                                volume: np.volume,
                                                                volume_type: np.volume_type,
                                                                volume_step: np.volume_step,
                                                                on_vol_down: row_vol_ctl("vol_down"),
                                                                on_vol_up: row_vol_ctl("vol_up"),
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(target) = target {
                        {handoff_controls(picker, armed, target, targets())}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::*;
    use serde_json::json;

    fn snapshot(count: u64) -> serde_json::Value {
        json!({
            "zone_id": "lms:b", "count": count,
            "items": if count == 0 { vec![] } else { vec!["track"] },
            "queue_ref": "target-ref", "queue_revision": "target-revision"
        })
    }

    #[test]
    fn occupied_target_requires_single_use_confirmation_even_for_a_partial_page() {
        for action in ["transfer", "copy", "swap"] {
            let mut picker = Handoff::default();
            picker.select("lms:a", "lms:b");
            let read = picker.start(action).unwrap();
            assert_eq!(
                serde_json::to_value(read).unwrap(),
                json!({"action":"read","zone_id":"lms:b","limit":1})
            );
            assert!(picker.start(action).is_none());
            assert!(picker.finish_read(picker.epoch, Ok(snapshot(52))).is_none());
            assert!(matches!(picker.step, Step::Confirm { count: 52, .. }));
            assert!(picker.start(action).is_none());
            let req = picker.confirm().unwrap();
            assert_eq!(
                serde_json::to_value(req).unwrap(),
                json!({
                    "action": action, "zone_id":"lms:a", "target_zone_id":"lms:b",
                    "queue_ref":"target-ref", "queue_revision":"target-revision"
                })
            );
            assert!(picker.confirm().is_none());
            assert!(picker.start(action).is_none());
        }
    }

    #[test]
    fn changing_either_room_invalidates_inflight_reads_and_approval() {
        for pair in [("lms:c", "lms:b"), ("lms:a", "lms:c")] {
            let mut picker = Handoff::default();
            picker.select("lms:a", "lms:b");
            picker.start("transfer").unwrap();
            let old = picker.epoch;
            picker.select(pair.0, pair.1);
            picker.select("lms:a", "lms:b");
            picker.start("copy").unwrap();
            assert!(picker.finish_read(old, Ok(snapshot(0))).is_none());
            assert!(picker.finish_read(picker.epoch, Ok(snapshot(1))).is_none());
            assert!(matches!(picker.step, Step::Confirm { .. }));
            picker.select(pair.0, pair.1);
            assert!(picker.confirm().is_none());
        }
    }

    #[test]
    fn only_empty_move_and_copy_proceed_unguarded() {
        for action in ["transfer", "copy", "swap"] {
            let mut picker = Handoff::default();
            picker.select("lms:a", "lms:b");
            picker.start(action).unwrap();
            let req = picker.finish_read(picker.epoch, Ok(snapshot(0)));
            if action == "swap" {
                assert!(req.is_none());
                assert!(matches!(picker.step, Step::Message(_)));
            } else {
                assert_eq!(
                    serde_json::to_value(req.unwrap()).unwrap(),
                    json!({
                        "action":action, "zone_id":"lms:a", "target_zone_id":"lms:b"
                    })
                );
            }
        }
    }

    #[test]
    fn never_authorize_an_incomplete_or_mismatched_read() {
        for key in ["zone_id", "count", "queue_ref", "queue_revision"] {
            let mut data = snapshot(1);
            data[key] = json!(if key == "zone_id" { "lms:a" } else { "" });
            let mut picker = Handoff::default();
            picker.select("lms:a", "lms:b");
            picker.start("transfer").unwrap();
            assert!(picker.finish_read(picker.epoch, Ok(data)).is_none());
            assert!(picker.confirm().is_none());
        }
    }

    #[test]
    fn roon_and_music_assistant_only_move_between_distinct_rooms_without_lms_guards() {
        for provider in ["roon", "musicassistant"] {
            let mut picker = Handoff::default();
            let source = format!("{provider}:a");
            let target = format!("{provider}:b");
            picker.select(&source, "lms:b");
            assert!(picker.start("transfer").is_none());
            picker.select(&source, &source);
            assert!(picker.start("transfer").is_none());
            picker.select(&source, &target);
            assert!(picker.start("copy").is_none());
            assert!(picker.start("swap").is_none());
            assert_eq!(
                serde_json::to_value(picker.start("transfer").unwrap()).unwrap(),
                json!({"action":"transfer", "zone_id":source, "target_zone_id":target})
            );
        }
    }
}
