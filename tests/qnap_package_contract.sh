#!/bin/bash

# Contract checks for the QNAP x86_64 package path.  The package is assembled
# from the Linux musl artifact, so this test deliberately validates the
# workflow contract rather than invoking QDK (which is only available in the
# builder image used by CI).

set -uo pipefail

ROOT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
QNAP_DIR="${ROOT_DIR}/build/qnap"
WORKFLOW="${ROOT_DIR}/.github/workflows/build.yml"
FAILURES=0

fail() {
    echo "FAIL: $*" >&2
    FAILURES=$((FAILURES + 1))
}

assert_contains() {
    local file=$1
    local pattern=$2
    local message=$3

    if ! grep -Eq -- "$pattern" "$file"; then
        fail "$message"
    fi
}

assert_contains "${QNAP_DIR}/qpkg.cfg" '^QPKG_NAME="unified-hifi-control"$' \
    "QNAP metadata must retain the stable package name"
assert_contains "${QNAP_DIR}/qpkg.cfg" '^QDK_DATA_DIR_SHARED="shared"$' \
    "QNAP metadata must use the shared QDK2 payload directory"
assert_contains "${QNAP_DIR}/qpkg.cfg" '^QPKG_SERVICE_PROGRAM="unified-hifi-control.sh"$' \
    "QNAP metadata must register the service wrapper"

# A fresh package must provide a private, stable config root for the server's
# encrypted provider credential store.  The wrapper may still be overridden
# by an operator-managed secret volume, but the default cannot depend on an
# interactive shell environment.
assert_contains "${QNAP_DIR}/shared/install.sh" 'mkdir -p .*QPKG_ROOT.*/config' \
    "QNAP install must create the package-owned config directory"
assert_contains "${QNAP_DIR}/shared/install.sh" 'chmod 700 .*QPKG_ROOT.*/config' \
    "QNAP config directory must be owner-only"
assert_contains "${QNAP_DIR}/shared/unified-hifi-control.sh" 'UHC_CONFIG_DIR=.*QPKG_ROOT.*/config' \
    "QNAP service must default UHC_CONFIG_DIR to the package config directory"
assert_contains "${QNAP_DIR}/shared/install.sh" 'touch .*QPKG_ROOT.*/config/hiphi.env' \
    "QNAP install must create the persistent HiPhi connector environment"
assert_contains "${QNAP_DIR}/shared/install.sh" 'chmod 600 .*QPKG_ROOT.*/config/hiphi.env' \
    "QNAP HiPhi connector environment must be owner-only"
assert_contains "${QNAP_DIR}/shared/unified-hifi-control.sh" 'HIPHI_ENV_FILE=.*UHC_CONFIG_DIR.*/hiphi.env' \
    "QNAP service must load persistent HiPhi connector settings"
assert_contains "${QNAP_DIR}/shared/unified-hifi-control.sh" 'UHC_HIPHI_SESSION_ISSUER_KEYS' \
    "QNAP service must load the dedicated session verifier ring"
assert_contains "${QNAP_DIR}/shared/unified-hifi-control.sh" 'UHC_HIPHI_COMMAND_ISSUER_KEYS' \
    "QNAP service must load the dedicated command verifier ring"

for script in "${QNAP_DIR}/shared"/*.sh; do
    [[ -f "$script" ]] || continue
    sh -n "$script" || fail "$(basename "$script") has invalid POSIX shell syntax"
done

# Exercise the service as installed: supply QTS's two getcfg answers and use
# env in place of the daemon to observe what the child actually inherits.
check_assistant_launch() (
    set -euE
    trap 'echo "QNAP launch check failed on line $LINENO: $BASH_COMMAND" >&2' ERR
    root=$(mktemp -d)
    trap 'rm -rf "$root"' EXIT
    mkdir "$root/config"
    # Multicall coreutils selects the applet by argv[0]; a renamed symlink
    # to env is not a portable substitute for invoking env by its own name.
    printf '%s\n' '#!/bin/sh' 'exec /usr/bin/env' > "$root/unified-hifi-control"
    chmod 700 "$root/unified-hifi-control"
    {
        # Wait for the launcher child to finish writing its environment before
        # checking the log, regardless of how the service script exits.
        echo 'trap "wait" EXIT'
        echo 'getcfg() { case "$2" in Install_Path) echo "$ROOT";; Enable) echo TRUE;; esac; }'
        sed 's|/sbin/getcfg|getcfg|g' "${QNAP_DIR}/shared/unified-hifi-control.sh"
    } > "$root/service"
    launch() {
        /usr/bin/env -i PATH=/usr/bin:/bin ROOT="$root" /bin/sh "$root/service" start >/dev/null
        grep -Fqx "UHC_CONFIG_DIR=$root/config" "$root/unified-hifi-control-launcher.log" || {
            head -c 512 "$root/unified-hifi-control-launcher.log" >&2
            exit 1
        }
    }
    off() {
        launch
        if grep -q '^UHC_CHATGPT_' "$root/unified-hifi-control-launcher.log"; then
            exit 1
        fi
    }
    config="$root/config/assistant.env"
    off
    printf '%s\n' UHC_CHATGPT_ASSISTANT=1 UHC_CHATGPT_CALLBACK_PORT=1455 > "$config"
    launch
    grep -qx 'UHC_CHATGPT_ASSISTANT=1' "$root/unified-hifi-control-launcher.log"
    grep -qx 'UHC_CHATGPT_CALLBACK_PORT=1455' "$root/unified-hifi-control-launcher.log"
    mv "$config" "$root/other"
    ln -s "$root/other" "$config"
    off
    unlink "$config"
    for bad in 'UHC_CHATGPT_CALLBACK_PORT=0' 'UHC_CHATGPT_CALLBACK_PORT=65536' \
               'UHC_CHATGPT_CALLBACK_PORT=$(touch executed)' 'UHC_BIND_ADDRESS=0.0.0.0'; do
        printf '%s\n' UHC_CHATGPT_ASSISTANT=1 "$bad" > "$config"
        off
        test ! -e "$root/executed"
    done
    printf '%s\n' UHC_CHATGPT_ASSISTANT=1 UHC_CHATGPT_CALLBACK_PORT=1455 UHC_CHATGPT_CALLBACK_PORT=1456 > "$config"
    off
)
check_assistant_launch
if [[ $? != 0 ]]; then
    fail "QNAP must pass only explicit, valid assistant settings and still start the bridge on error"
fi

# Keep the x86_64 package tied to the hardened static Linux artifact.  These
# checks catch accidental ARM/host-binary substitutions before QDK packaging.
assert_contains "$WORKFLOW" 'build-qnap-x64:' \
    "workflow must retain a dedicated QNAP x86_64 job"
assert_contains "$WORKFLOW" 'name: binary-x86_64-unknown-linux-musl' \
    "QNAP x86_64 must download the x86_64 musl artifact"
assert_contains "$WORKFLOW" 'cp dist/bin/unified-hifi-linux-x64 qnap-build/shared/unified-hifi-control' \
    "QNAP x86_64 must package the Linux x64 binary"
assert_contains "$WORKFLOW" 'cp dist/bin/uhc-hiphi-pair-x64 qnap-build/shared/uhc-hiphi-pair' \
    "QNAP x86_64 must package the local HiPhi pairing helper"
assert_contains "$WORKFLOW" 'docker run --rm --platform linux/amd64' \
    "QDK must run with an explicit amd64 builder platform"
assert_contains "$WORKFLOW" 'unified-hifi-control_\$\{\{ needs\.plan\.outputs\.version \}\}_x86_64\.qpkg' \
    "QNAP x86_64 artifact must carry an x86_64 suffix"
assert_contains "$WORKFLOW" 'name: qnap-x86_64' \
    "QNAP x86_64 artifact must have a stable upload name"

if ((FAILURES > 0)); then
    echo "QNAP x86_64 package contract failed with ${FAILURES} finding(s)." >&2
    exit 1
fi

echo "QNAP x86_64 package contract passed."
