#!/usr/bin/env bash
# Pin the Home Assistant add-on (open-horizon-labs/uhc-home-assistant-addon)
# to a published stable UHC release.
#
# usage: ha-addon-bump.sh VERSION ADDON_REPO_DIR RELEASE_NOTES_FILE
#
# Exits 0 without changes when the add-on already pins VERSION, and refuses to
# move the add-on to an older version. The add-on's own
# test/version_pin_test.sh must pass afterwards.
set -euo pipefail

version=$1
repo=$2
notes=$3

[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "Not a stable version: $version" >&2; exit 1; }

addon="$repo/unified-hifi-control"
config="$addon/config.yaml"
build="$addon/build.yaml"
changelog="$addon/CHANGELOG.md"

current=$(sed -n 's/^version: *"\([^"]*\)".*/\1/p' "$config")
[[ -n "$current" ]] || { echo "Could not read the add-on version from $config" >&2; exit 1; }
if [[ "$current" == "$version" ]]; then
    echo "Add-on already pins UHC $version."
    exit 0
fi
if [[ "$(printf '%s\n%s\n' "$current" "$version" | sort -V | tail -n1)" != "$version" ]]; then
    echo "Refusing to move the add-on from $current to older $version." >&2
    exit 1
fi

sed -i "s|^version: \"$current\"|version: \"$version\"|" "$config"
sed -i -E "s#^(  (amd64|aarch64): docker\.io/muness/unified-hifi-control:).*\$#\1$version#" "$build"

# Release notes become the changelog entry: drop the generated download guide
# and a leading H1, nest headings under the version heading, and point bare
# PR references at the UHC repository instead of the add-on's.
entry=$(mktemp)
{
    echo "## $version"
    echo
    sed '/^## Download Guide/,$d' "$notes" \
        | sed '1{/^# /d}' \
        | perl -pe 's/^(#{1,5}) /#$1 /; s{(?<![\w/\]])#(\d+)\b}{open-horizon-labs/unified-hifi-control#$1}g' \
        | perl -0pe 's/\A\s+//; s/\s+\z/\n/'
    echo
    echo "- Pin both amd64 and aarch64 to the published UHC $version image."
    echo
} > "$entry"

# Insert the entry before the first existing version heading.
ENTRY="$entry" perl -0pi -e '
    BEGIN { local $/; open my $fh, "<", $ENV{ENTRY} or die $!; $entry = <$fh>; }
    s/^(## )/$entry$1/m or die "No version heading in CHANGELOG.md\n";
' "$changelog"
rm -f "$entry"

echo "Add-on moved from UHC $current to $version."
