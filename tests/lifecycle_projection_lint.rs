//! Deterministic lifecycle/projection architecture checks.
//!
//! The adapter-boundary lint prevents new surface-to-adapter bypasses. This
//! suite protects the recovery half of that contract using parsed Rust syntax:
//! every composed observer must be able to re-admit a full snapshot, Core loss
//! must remove its projection, and every coordinator/API stop route must cover
//! every observer before it retires a shared projection.

use syn::visit::{self, Visit};
use syn::{Expr, ImplItem, Item};

#[cfg(feature = "server")]
#[allow(dead_code)]
#[path = "mock_servers/roon_core.rs"]
mod roon_core;

fn parse(source: &str) -> syn::File {
    syn::parse_file(source).expect("production Rust must parse")
}

fn named_body<'a>(file: &'a syn::File, name: &str) -> &'a syn::Block {
    fn find<'a>(items: &'a [Item], name: &str) -> Option<&'a syn::Block> {
        for item in items {
            match item {
                Item::Fn(function) if function.sig.ident == name => return Some(&function.block),
                Item::Mod(module) => {
                    if let Some((_, children)) = &module.content {
                        if let Some(block) = find(children, name) {
                            return Some(block);
                        }
                    }
                }
                Item::Impl(implementation) => {
                    for member in &implementation.items {
                        if let ImplItem::Fn(function) = member {
                            if function.sig.ident == name {
                                return Some(&function.block);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        None
    }
    if let Some(block) = find(&file.items, name) {
        return block;
    }
    panic!("missing function `{name}`")
}

#[derive(Default)]
struct SyntaxFacts {
    method_calls: Vec<String>,
    paths: Vec<String>,
}

#[derive(Default)]
struct AwaitFacts {
    awaits_task: bool,
}

impl<'ast> Visit<'ast> for AwaitFacts {
    fn visit_expr_await(&mut self, expression: &'ast syn::ExprAwait) {
        let mut base = SyntaxFacts::default();
        base.visit_expr(&expression.base);
        self.awaits_task |= base.paths.iter().any(|path| path == "task");
        visit::visit_expr_await(self, expression);
    }
}

#[derive(Default)]
struct PrefixFacts {
    prefixes: Vec<String>,
}

impl<'ast> Visit<'ast> for PrefixFacts {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "starts_with" {
            if let Some(Expr::Lit(literal)) = call.args.first() {
                if let syn::Lit::Str(prefix) = &literal.lit {
                    self.prefixes.push(prefix.value());
                }
            }
        }
        visit::visit_expr_method_call(self, call);
    }
}

impl<'ast> Visit<'ast> for SyntaxFacts {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.method_calls.push(call.method.to_string());
        visit::visit_expr_method_call(self, call);
    }

    fn visit_path_segment(&mut self, segment: &'ast syn::PathSegment) {
        self.paths.push(segment.ident.to_string());
        visit::visit_path_segment(self, segment);
    }
}

fn facts(block: &syn::Block) -> SyntaxFacts {
    let mut facts = SyntaxFacts::default();
    facts.visit_block(block);
    facts
}

#[derive(Default)]
struct StopFacts {
    events: Vec<&'static str>,
}

impl<'ast> Visit<'ast> for StopFacts {
    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(path) = call.func.as_ref() {
            if path
                .path
                .segments
                .last()
                .is_some_and(|segment| segment.ident == "stop_adapter_and_flush")
            {
                self.events.push("flush");
                self.events.push("stop");
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "stop_adapter_and_flush" {
            self.events.push("flush");
            self.events.push("stop");
        }
        if call.method == "publish" {
            let mut arguments = SyntaxFacts::default();
            for argument in &call.args {
                arguments.visit_expr(argument);
            }
            if arguments.paths.iter().any(|path| path == "AdapterStopping") {
                self.events.push("flush");
            }
        }
        if call.method == "stop" {
            self.events.push("stop");
        }
        visit::visit_expr_method_call(self, call);
    }
}

fn stop_events(block: &syn::Block) -> Vec<&'static str> {
    let mut facts = StopFacts::default();
    facts.visit_block(block);
    facts.events
}

fn requires_snapshot_bridge(
    source: &str,
    bridge_method: &str,
    observer_publish: &str,
    observer_name: &str,
) {
    let file = parse(source);
    let bridge = facts(named_body(&file, bridge_method));
    assert!(
        bridge.paths.iter().any(|path| path == "Snapshot"),
        "the reliable bridge must publish ProjectionKind::Snapshot, not a lossy delta"
    );
    let observer = facts(named_body(&file, observer_name));
    assert!(
        observer
            .method_calls
            .iter()
            .any(|call| call == observer_publish),
        "{observer_name} must re-publish an authoritative zone through `{observer_publish}`"
    );
}

#[test]
fn lms_reconnect_can_republish_unchanged_players_as_snapshots() {
    requires_snapshot_bridge(
        include_str!("../src/adapters/lms.rs"),
        "publish",
        "publish_zone",
        "update_players_internal",
    );
}

/// LMS has two observer paths.  A CLI `client disconnect` is authoritative
/// membership evidence in its own right: waiting for the slowed-down poller
/// leaves a dead zone controllable for up to one poll interval.
#[test]
fn lms_cli_disconnect_retires_its_projection_immediately() {
    let cli = facts(named_body(
        &parse(include_str!("../src/adapters/lms.rs")),
        "handle_cli_event",
    ));
    assert!(
        cli.method_calls
            .iter()
            .any(|call| call == "publish_removed"),
        "the LMS CLI disconnect path must publish a reliable removal"
    );
    assert!(
        cli.paths.iter().any(|path| path == "ZoneRemoved"),
        "the LMS CLI disconnect path must preserve the legacy bus fallback"
    );
}

// Exercise both projection paths. Loss may arrive as an SDK event or a closed
// event channel. Neither may leave rooms visible to the reconnecting client.
#[cfg(feature = "server")]
#[tokio::test]
async fn roon_core_loss_retires_every_projected_zone() {
    use std::{sync::Arc, time::Duration};
    use unified_hifi_control::{
        adapters::roon::{RoonAdapter, RoonRuntimeBridge},
        aggregator::ZoneAggregator,
        bus::{create_bus, runtime::build_runtime, BusEvent},
        knobs::KnobStore,
    };

    for reliable in [false, true] {
        let core = roon_core::FakeRoonCore::start().await;
        core.set_zones(vec![
            roon_core::default_zone("one", "Desk"),
            roon_core::default_zone("two", "Office"),
        ])
        .await;
        let dir = tempfile::tempdir().unwrap();
        let bus = create_bus();
        let mut events = bus.subscribe();
        let aggregate = Arc::new(ZoneAggregator::new(bus.clone()));
        let bridge = reliable.then(|| {
            let runtime = build_runtime(aggregate.clone(), 1, 1);
            tokio::spawn(runtime.projection_actor.run());
            Arc::new(RoonRuntimeBridge::new(
                runtime.projection_ingress,
                runtime.commands,
            ))
        });
        let adapter = RoonAdapter::new_configured_with_runtime(
            bus,
            "http://test.invalid".into(),
            KnobStore::new(),
            bridge,
        )
        .with_state_path_for_tests(dir.path().join("roon_state.json"));
        let runner = adapter.clone();
        let (ip, port) = (core.ip(), core.port());
        let run = tokio::spawn(async move {
            runner
                .run_event_loop_against_core_for_tests(ip, &port)
                .await
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while adapter.get_zones().await.len() != 2
                || (reliable && aggregate.zone_count().await != 2)
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            core.disconnect().await;
            let mut removed = Vec::new();
            loop {
                match events.recv().await.unwrap() {
                    BusEvent::ZoneRemoved { zone_id } => removed.push(zone_id.to_string()),
                    BusEvent::RoonDisconnected => break,
                    _ => {}
                }
            }
            assert!(adapter.get_zones().await.is_empty());
            if reliable {
                assert_eq!(aggregate.zone_count().await, 0);
            } else {
                removed.sort();
                assert_eq!(removed, ["roon:one", "roon:two"]);
            }
            assert!(run.await.unwrap().is_err());
        })
        .await
        .expect("Core loss must retire both rooms before restart");
    }
}

#[test]
fn openhome_and_upnp_pollers_republish_cached_devices_as_snapshots() {
    requires_snapshot_bridge(
        include_str!("../src/adapters/openhome.rs"),
        "publish_zone",
        "publish_zone",
        "poll_device",
    );
    requires_snapshot_bridge(
        include_str!("../src/adapters/upnp.rs"),
        "publish_zone",
        "publish_zone",
        "poll_renderer",
    );
}

#[test]
fn every_production_stop_route_flushes_before_stopping() {
    for (name, source, function) in [(
        "shared stop and flush",
        include_str!("../src/coordinator.rs"),
        "stop_adapter_and_flush",
    )] {
        let events = stop_events(named_body(&parse(source), function));
        let flush = events
            .iter()
            .position(|event| *event == "flush")
            .unwrap_or_else(|| panic!("{name} must publish AdapterStopping"));
        let stop = events
            .iter()
            .position(|event| *event == "stop")
            .unwrap_or_else(|| panic!("{name} must stop adapters"));
        assert!(flush < stop, "{name} must flush the projection before stop");
    }
}

#[test]
fn lms_reconfiguration_cancels_both_observers_before_retiring_lms_projection() {
    let coordinator = parse(include_str!("../src/coordinator.rs"));
    let group_stop = named_body(&coordinator, "stop_adapters_then_flush");
    let events = stop_events(group_stop);
    let first_flush = events
        .iter()
        .position(|event| *event == "flush")
        .expect("group lifecycle must retire the shared projection");
    assert!(
        events[..first_flush]
            .iter()
            .filter(|event| **event == "stop")
            .count()
            >= 1,
        "group lifecycle must cancel its observers before retirement"
    );

    let api = parse(include_str!("../src/api/mod.rs"));
    let configure = facts(named_body(&api, "lms_configure_handler"));
    // Specifically the acknowledgement-waiting variant. Reconfiguration restarts the
    // observers immediately, so the plain stop path lets an unapplied flush land after
    // the restarted poller's first publication and delete the zone it just published.
    assert!(
        configure
            .method_calls
            .iter()
            .any(|call| call == "stop_adapter_and_companions_then_await_flush"),
        "LMS reconfiguration must wait for the projection flush acknowledgement"
    );
    assert!(
        configure
            .method_calls
            .iter()
            .any(|call| call == "start_adapter_and_companions"),
        "LMS reconfiguration must restart the CLI companion with the poller"
    );
    let settings = facts(named_body(&api, "api_settings_post_handler"));
    assert!(
        settings
            .method_calls
            .iter()
            .any(|call| call == "stop_adapter_and_companions_then_flush"),
        "settings disable must stop LMS's complete observer group"
    );
    assert!(
        settings
            .method_calls
            .iter()
            .any(|call| call == "start_adapter_and_companions"),
        "settings enable must start LMS's complete observer group"
    );

    let paired_stop = facts(named_body(
        &coordinator,
        "stop_adapter_and_companions_then_flush",
    ));
    assert!(
        paired_stop.paths.iter().any(|path| path == "companions"),
        "the LMS lifecycle must include the CLI observer"
    );
    assert!(
        paired_stop
            .method_calls
            .iter()
            .any(|call| call == "stop_adapters_then_flush"),
        "the LMS pair must be retired through the coordinator"
    );
    let shutdown = facts(named_body(&coordinator, "stop_all"));
    assert!(
        shutdown
            .method_calls
            .iter()
            .any(|call| call == "stop_adapter_and_companions_then_flush"),
        "coordinator shutdown must use the paired-observer stop path"
    );

    for (name, body) in [
        (
            "LMS poller",
            named_body(
                &parse(include_str!("../src/adapters/lms.rs")),
                "stop_internal",
            ),
        ),
        (
            "LMS CLI",
            named_body(&parse(include_str!("../src/adapters/lms.rs")), "stop"),
        ),
    ] {
        let stop = facts(body);
        let mut awaits = AwaitFacts::default();
        awaits.visit_block(body);
        assert!(
            stop.method_calls.iter().any(|call| call == "take") && awaits.awaits_task,
            "{name} stop must join its supervisor, not merely signal cancellation"
        );
    }
}

#[test]
fn aggregator_subscribes_before_starting_any_adapter() {
    let facts = facts(named_body(&parse(include_str!("../src/main.rs")), "run"));
    let subscription = facts
        .method_calls
        .iter()
        .position(|call| call == "run_with_ready")
        .expect("startup must use the aggregator readiness barrier");
    let starts = facts
        .method_calls
        .iter()
        .position(|call| call == "start_all_enabled")
        .expect("startup must use AdapterCoordinator::start_all_enabled");
    assert!(
        subscription < starts,
        "adapter startup must not precede the aggregator subscription barrier"
    );
}

#[test]
fn controller_recognizes_every_prefixed_provider() {
    let file = parse(include_str!("../src/knobs/routes.rs"));
    let mut facts = PrefixFacts::default();
    facts.visit_file(&file);
    for prefix in ["roon:", "lms:", "openhome:", "upnp:", "hqplayer:"] {
        assert!(
            facts.prefixes.iter().any(|actual| actual == prefix),
            "controller does not recognize `{prefix}`"
        );
    }
    assert!(
        !facts.prefixes.iter().any(|prefix| prefix == "hqp:"),
        "hqp: is not a valid provider prefix"
    );
}
