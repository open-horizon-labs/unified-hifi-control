use std::{fs, path::PathBuf};

const DEVELOPMENT_BRANCH: &str = "v4";

fn workflow(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(".github/workflows")
        .join(name);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

fn job(source: &str, name: &str) -> String {
    source
        .split(&format!("\n  {name}:"))
        .nth(1)
        .unwrap_or_else(|| panic!("build.yml has no {name} job"))
        .lines()
        .take_while(|line| line.trim().is_empty() || line.starts_with("    "))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn development_pull_requests_run_rust_and_api_contract_checks() {
    let build = workflow("build.yml");
    assert!(job(&build, "lint").contains("cargo clippy --workspace -- -D warnings"));
    let test = job(&build, "test");
    assert!(test.contains("cargo nextest run --workspace --locked --no-fail-fast"));
    assert!(test.contains("cargo test --workspace --locked --doc"));
    for name in ["build.yml", "api-guard.yml"] {
        let source = workflow(name);
        let pull_request = source
            .split("pull_request:")
            .nth(1)
            .unwrap_or_else(|| panic!("{name} has no pull_request trigger"));
        let trigger = pull_request.split("jobs:").next().unwrap_or(pull_request);
        assert!(
            trigger.contains(DEVELOPMENT_BRANCH),
            "{name} must run for pull requests targeting {DEVELOPMENT_BRANCH}"
        );
    }
}

#[test]
fn development_home_assistant_changes_run_the_ha_workflow() {
    let source = workflow("ha-integration.yml");
    let development_branch_triggers = source
        .lines()
        .filter(|line| {
            line.trim_start().starts_with("branches:") && line.contains(DEVELOPMENT_BRANCH)
        })
        .count();
    assert_eq!(
        development_branch_triggers, 2,
        "HA integration must cover v4 push and pull-request triggers"
    );
}

#[test]
fn development_does_not_enable_edge_image_publication() {
    let source = workflow("docker.yml");
    let development_branch_triggers = source.lines().any(|line| {
        line.trim_start().starts_with("branches:") && line.contains(DEVELOPMENT_BRANCH)
    });
    assert!(
        !development_branch_triggers,
        "v4 work must not enter the Docker edge publication workflow"
    );
}

// The contract is the capability, not the machine. Pinning `nuc14` here is what
// let the workflow name a host that no longer exists: the test agreed with the
// workflow and both were wrong together. A capability label is placeable by the
// broker on whatever machine currently serves it.
#[test]
fn trusted_expensive_linux_jobs_ask_for_a_capability_with_a_hosted_fork_fallback() {
    let source = workflow("build.yml");
    let trust = "vars.LOCAL_LINUX_CI_ENABLED == 'true' && (github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository)";

    for name in [
        "lint",
        "test",
        "build-wasm",
        "build-linux-x64",
        "build-linux-arm",
    ] {
        let body = job(&source, name);
        assert!(
            body.split_whitespace()
                .collect::<String>()
                .contains(&trust.split_whitespace().collect::<String>())
                && body.contains(r#"["self-hosted","linux","x64""#)
                && body.contains("|| 'ubuntu-latest'"),
            "{name} must ask for an approved capability/builder for trusted work and ubuntu-latest for fork PRs"
        );
        let header = body.split("steps:").next().unwrap();
        if name.starts_with("build-") || name == "test" {
            assert!(header.contains("builder:"));
            assert!(
                !header.contains("linux-general"),
                "prepared runners must not match the generic pool"
            );
        } else {
            assert!(header.contains("linux-general"));
        }
        assert!(
            !body.contains("nuc14"),
            "{name} still names a host rather than a capability"
        );
    }
}

#[test]
fn jobs_that_need_playwright_or_docker_stay_on_hosted_ubuntu() {
    let source = workflow("build.yml");

    // synology-package-test joined this list after a fleet migration moved it and
    // its lifecycle script died on `docker: command not found`. The job runs
    // inside a container with no docker CLI and no host socket; granting one
    // would hand every job the container engine, so the job stays hosted.
    for name in ["smoke-test", "build-qnap-x64", "synology-package-test"] {
        assert!(
            job(&source, name).contains("runs-on: ubuntu-latest"),
            "{name} requires tooling absent from the ephemeral fleet runner image"
        );
    }
}

#[test]
fn linux_builds_activate_prepared_baseline_then_current_stable_tools() {
    let source = workflow("build.yml");
    let setup = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("build/prepared-builders/source.yml"),
    )
    .unwrap();
    assert!(setup.contains("cargo install cargo-zigbuild --version 0.24.0 --locked"));
    assert!(setup.contains("test -x \"$STAGED_ROOT/zig\""));
    for name in ["build-linux-x64", "build-linux-arm"] {
        let body = job(&source, name);
        assert!(body.contains("builder:"));
        assert!(body.contains("CARGO_HOME=/opt/gh-builder/cargo"));
        assert!(body.contains("cat /opt/gh-builder/path"));
        assert!(body.contains("credentials:"));
        assert!(body.contains("secrets.GITHUB_TOKEN"));
        assert!(
            body.contains("|| ''"),
            "fleet must not request a nested job container"
        );
        // The published builder is a baseline. Current stable compilers are
        // activated in isolated mutable directories until it is republished.
        assert!(body.contains("name: Isolate mutable tool state"));
        assert!(body.contains("name: Setup Rust"));
        assert!(body.contains("name: Install zig"));
        assert!(body.contains("name: Ensure cargo-zigbuild"));
        assert!(body.contains("0.17.0"));
        assert!(body.contains("0.24.0"));
        assert!(body.find("name: Setup Rust") < body.find("cargo zigbuild --release"));
        assert!(body.find("name: Install zig") < body.find("cargo zigbuild --release"));
        assert!(body.find("name: Ensure cargo-zigbuild") < body.find("cargo zigbuild --release"));
        assert!(
            body.find("name: Activate prepared builder") < body.find("cargo zigbuild --release")
        );
    }
}

#[test]
fn server_artifacts_include_the_naa_proxy() {
    let source = workflow("build.yml");

    for name in [
        "build-linux-x64",
        "build-linux-arm",
        "build-macos-x64",
        "build-macos-arm64",
        "build-windows-cross",
    ] {
        let body = job(&source, name);
        assert!(
            body.contains("--features naa-proxy"),
            "{name} must compile the installed server artifact with the NAA relay"
        );
    }
}

#[test]
fn dioxus_is_prepared_once_and_wasm_retains_exact_output_reuse() {
    let source = workflow("build.yml");
    let wasm = job(&source, "build-wasm");
    let setup = fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("build/prepared-builders/source.yml"),
    )
    .unwrap();
    assert!(setup.contains("cargo install dioxus-cli@0.7.10 --locked"));
    assert!(wasm.contains("CARGO_HOME=/opt/gh-builder/cargo"));
    assert!(!wasm.contains("cargo install dioxus-cli"));
    assert!(wasm.contains("steps.cache-wasm.outputs.cache-hit"));
    assert!(wasm.contains("steps.check-cache.outputs.needs_build == 'true'"));
    assert!(wasm.contains("build/prepared-builders/source.yml"));
}

#[test]
fn ephemeral_fleet_containers_use_stable_tool_paths_without_shared_mutable_mounts() {
    let source = workflow("build.yml");
    for name in ["lint", "test"] {
        let body = job(&source, name);
        assert!(body.contains("CARGO_HOME=${HOME}/.cargo"));
        assert!(body.contains("RUSTUP_HOME=${HOME}/.rustup"));
        assert!(!body.contains("RUNNER_NAME}/cargo"));
    }
    for name in ["build-wasm", "build-linux-x64", "build-linux-arm"] {
        let body = job(&source, name);
        assert!(body.contains("CARGO_HOME=/opt/gh-builder/cargo"));
        assert!(body.contains("RUSTUP_HOME=/opt/gh-builder/rustup"));
        assert!(!body.contains("volumes:"));
    }
}

#[test]
fn blocking_rust_setups_share_one_reviewed_baseline() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let pin =
        fs::read_to_string(root.join("rust-toolchain.toml")).expect("reviewed baseline is missing");
    let channel = pin
        .lines()
        .find(|line| line.starts_with("channel = "))
        .expect("pin needs a channel");
    let release = channel.split('"').nth(1).unwrap();
    let parts: Vec<_> = release.split('.').collect();
    assert!(
        parts.len() == 3
            && parts
                .iter()
                .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit())),
        "blocking baseline must name an exact release"
    );
    let action = fs::read_to_string(root.join(".github/actions/setup-rust/action.yml")).unwrap();
    assert!(action.contains("rust-toolchain.toml"));
    assert!(action.contains("RUSTUP_TOOLCHAIN="));
    for entry in fs::read_dir(root.join(".github/workflows")).unwrap() {
        let path = entry.unwrap().path();
        let source = fs::read_to_string(&path).unwrap();
        let baseline_source = if source.contains("\n  lint-latest-stable:") {
            source.replace(&job(&source, "lint-latest-stable"), "")
        } else {
            source.clone()
        };
        assert!(
            !baseline_source.contains("dtolnay/rust-toolchain@"),
            "{} bypasses the reviewed setup action",
            path.display()
        );
        assert!(
            !source.contains("dtolnay/rust-toolchain@stable"),
            "{} floats a blocking Rust setup",
            path.display()
        );
    }
}

#[test]
fn every_lint_path_builds_css_before_compilation() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".github/workflows");
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let name = path.display();
        let source = fs::read_to_string(&path).unwrap();
        for id in source
            .lines()
            .filter(|line| {
                line.starts_with("  ") && !line.starts_with("    ") && line.ends_with(':')
            })
            .map(|line| line.trim().trim_end_matches(':'))
        {
            let body = job(&source, id);
            if !body.contains("cargo clippy") && !body.contains("cargo +stable clippy") {
                continue;
            }
            let compile = body
                .find("cargo clippy")
                .or_else(|| body.find("cargo +stable clippy"))
                .unwrap();
            assert!(
                body[..compile].contains("make css"),
                "{name} lint path lacks its embedded CSS prerequisite"
            );
            assert!(
                body.contains("-- -D warnings"),
                "{name} weakened lint enforcement"
            );
        }
    }
}

#[test]
fn latest_stable_lints_are_visible_and_advisory() {
    let source = workflow("build.yml");
    let advisory = job(&source, "lint-latest-stable");
    assert!(advisory.contains("continue-on-error: true"));
    assert!(advisory.contains("cargo +stable clippy -- -D warnings"));
    assert!(advisory.contains("if: always()"));
    assert!(advisory.contains("$GITHUB_STEP_SUMMARY"));
    assert!(job(&source, "lint").contains("$GITHUB_STEP_SUMMARY"));
    let blocking = job(&source, "lint");
    assert!(!blocking
        .lines()
        .any(|line| line.starts_with("    continue-on-error:")));
    let clippy = blocking
        .split("- name: Run clippy")
        .nth(1)
        .unwrap()
        .split("- name:")
        .next()
        .unwrap();
    assert!(!clippy.contains("continue-on-error:"));
    assert!(clippy.contains("cargo clippy --workspace -- -D warnings"));
}

#[test]
fn compiler_changes_invalidate_wasm_output_and_trigger_platform_validation() {
    let source = workflow("build.yml");
    let wasm = job(&source, "build-wasm");
    let key = wasm
        .lines()
        .find(|line| line.trim_start().starts_with("key: wasm-"))
        .expect("WASM cache key is missing");
    for input in [
        "rust-toolchain.toml",
        ".github/actions/setup-rust/action.yml",
    ] {
        assert!(
            key.contains(input),
            "WASM cache does not include compiler input {input}"
        );
        for name in ["hiphi-cloud-connector.yml", "windows-connector.yml"] {
            let source = workflow(name);
            let triggers = source.split("jobs:").next().unwrap();
            assert!(
                triggers.contains(input),
                "{name} skips validation for compiler input {input}"
            );
        }
    }
}

#[test]
fn installable_builds_share_release_optimization_and_macos_reuses_target_state() {
    let source = workflow("build.yml");
    assert!(!source.contains("CARGO_PROFILE_RELEASE_LTO"));
    assert!(!source.contains("CARGO_PROFILE_RELEASE_CODEGEN_UNITS"));
    let wasm = job(&source, "build-wasm");
    assert!(wasm.contains("Audit final browser assets"));
    for name in ["build-macos-x64", "build-macos-arm64"] {
        let body = job(&source, name);
        assert!(body.contains("Library/Caches/uhc-build/"));
        assert!(body.contains("ln -s \"$cache\" target"));
        assert!(body.contains("if: runner.environment == 'github-hosted'"));
    }
}

#[test]
fn windows_compiles_on_linux_and_is_verified_before_release_publication() {
    let source = workflow("build.yml");
    let cross = job(&source, "build-windows-cross");
    assert!(cross.contains(
        "cargo xwin build --locked --release --target x86_64-pc-windows-msvc --features naa-proxy"
    ));
    assert!(cross.contains("Download WASM assets"));
    assert!(cross.contains("builder:"));
    assert!(cross.contains("binary-windows-cross"));
    for helper in [
        "unified-hifi-control.exe",
        "uhc-hiphi-pair.exe",
        "uhc-music-details.exe",
    ] {
        assert!(cross.contains(helper), "missing Windows binary {helper}");
    }
    let native = job(&source, "build-windows");
    assert!(native.contains("needs: [plan, build-windows-cross]"));
    assert!(native.contains("runs-on: windows-latest"));
    assert!(native.contains("./scripts/check-windows-runtime.ps1"));
    assert!(native.contains("signtool") || native.contains("SIGNTOOL"));
    assert!(native.contains("name: binary-windows"));
    assert!(!native.contains("cargo build"));
    assert!(!native.contains("continue-on-error"));
}

#[test]
fn integration_v4_pull_requests_run_build_and_api_checks() {
    for name in ["build.yml", "api-guard.yml"] {
        let source = workflow(name);
        let trigger = source
            .split("pull_request:")
            .nth(1)
            .unwrap()
            .split("types:")
            .next()
            .unwrap();
        assert!(
            trigger.contains("'integration/v4-*'"),
            "{name} must validate v4 integration PRs"
        );
    }
}

#[test]
fn artwork_attention_runtime_is_shipped_and_exercised_only_in_crop_ci() {
    for name in ["build.yml", "docker.yml"] {
        assert!(!job(&workflow(name), "test").contains("libvips-tools"));
    }
    let crop = workflow("attention-crop.yml");
    assert!(crop.contains("src/knobs/image.rs"));
    assert!(crop.contains("install -y libvips-tools"));
    assert!(crop.contains("cargo test --lib vips_attention_ -- --ignored"));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for name in ["Dockerfile.release", "Dockerfile.ci"] {
        let source = fs::read_to_string(root.join(name)).unwrap();
        assert!(
            source.contains("apk add --no-cache ca-certificates vips-tools"),
            "{name} needs vips at runtime"
        );
    }
    assert!(fs::read_to_string(root.join("Dockerfile"))
        .unwrap()
        .contains("libvips-tools"));
    let build = workflow("build.yml");
    assert_eq!(
        build.matches("--depends libvips-tools").count(),
        3,
        "every deb architecture must install the native runtime"
    );
    assert!(build.contains("--depends vips-tools"));
    assert!(fs::read_to_string(root.join("build/arch/PKGBUILD"))
        .unwrap()
        .contains("depends=('libvips')"));
}
