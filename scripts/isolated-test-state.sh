#!/bin/sh
set -eu
state=$(mktemp -d "${TMPDIR:-/tmp}/uhc-test.XXXXXXXX")
trap 'rm -rf -- "$state"' EXIT
export UHC_CONFIG_DIR="$state/config" UHC_DATA_DIR="$state/data"
mkdir "$UHC_CONFIG_DIR" "$UHC_DATA_DIR"
"$@"
