#!/usr/bin/env bash
# Personal build only. Recompile the Android code, resources and manifests from
# the exact sources recorded in 1.0.5's BINARY-RELATIONSHIP.json. No vendor input.
set -euo pipefail
out=${1:?output directory}
[[ $out == "$PWD/build/inputs" ]] || exit 1
mkdir -p "$out"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

source_archive() {
    local repo=$1 rev=$2
    mkdir "$tmp/$repo"
    gh api "repos/muness/$repo/tarball/$rev" | tar -xz --strip-components=1 -C "$tmp/$repo"
}
source_archive android-roon-bridge 030d4f6c111e79ce908dc67da0ec80b4221df50b
source_archive android-dac-discovery c6a7e37c64f5be07a3ffdfd97e5d7c8b03504690
source_archive android-alsa-host db4aec5a0141d2b7922cf11dc36e076c361be25f
source_archive android-direct-dac e921edddb15335b27333fd23272a9e52d8ddfdcb
source_archive android-usb-dac 0d730e7212918c86f0e6ddd6b732f106705abc64

cd "$tmp"
# Reuse only the published native libraries, assets and notices. Never take
# code, signatures, resources or a manifest from a previously packed APK.
sha=21a36d2e087636e97fb39ca2b5bcb91c55f85c93e5bec58190d833361321aaee
curl -fsSL --proto '=https' "https://hiphi-roon-downloads.open-horizons.workers.dev/artifacts/$sha/roon-shell.apk" -o shell.apk
echo "$sha  shell.apk" | sha256sum -c -
mkdir -p main/java main/resources shared
unzip -q shell.apk 'lib/*' 'assets/*' -d main
mv main/lib main/jniLibs
unzip -q shell.apk 'META-INF/*.md' 'META-INF/*/LICENSE' -d main/resources
cp android-roon-bridge/android/app/src/main/AndroidManifest.xml main/
cp android-dac-discovery/endpoint-app/src/main/AndroidManifest.xml shared/
cp -R android-roon-bridge/android/app/src/main/res main/
for module in android-roon-bridge/android/app android-dac-discovery/{endpoint-app,discovery} \
              android-alsa-host/{alsa-host,audio-sink-api} android-direct-dac/direct-dac android-usb-dac/usb-dac; do
    cp -R "$module/src/main/java/." main/java/
done

# Android displays app_name; the service uses Endpoint.name() for its channel and notification.
name='HiPhi Endpoint'
endpoint=main/java/io/github/muness/androidnaa/RoonEndpoint.java
grep -q 'String NAME = "Roon endpoint";' "$endpoint"
sed -i "s/\"Roon endpoint\"/\"$name\"/" "$endpoint"
printf '<resources><string name="app_name">%s</string></resources>\n' "$name" > main/res/values/strings.xml

# Keep the upstream setup and permission handlers. Host their views and dialogs
# inside the physical panels instead of spanning an occluding fold.
ui=${endpoint%/*}
sed -i '/<application>/a\        <uses-library android:name="com.microsoft.device" android:required="false" />' shared/AndroidManifest.xml
sed -i -e 's/setContentView(page);/setContentView(new EndpointPanels(this, page, more, moreButton));/' \
       -e '/TextView view = new TextView(this);/a\        view.setTextAppearance(android.R.style.TextAppearance_Material_Body1);' "$ui/EndpointActivity.java"
sed -i 's/new AlertDialog.Builder(/new PanelDialog(/g' "$ui"/{ApprovalActivity,SetupCard}.java
sed -i '/outputChoices.addView(activity.label("Where will you listen?"/a\    outputChoices.addView(activity.label("For speakers or Bluetooth, open HiPhi DJ → Players → HiPhi Endpoint and select Android audio.", 14, false));' "$ui/SetupCard.java"
sed -i -e 's/"Start Roon Bridge"/"Start player"/' -e 's/"Stop Roon Bridge"/"Stop player"/' \
       -e 's/Use Roon Bridge Packager/Use HiPhi DJ/' "$ui/RoonMainActivity.java"
grep -q 'new EndpointPanels(' "$ui/EndpointActivity.java"
rm -rf "${out:?}/main" "$out/shared"
mv main shared "$out/"
