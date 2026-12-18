# Install Unified Hi-Fi Control

Choose the host that already stays on with your hi-fi. All local playback and
discovery remain local; a HiPhi account is optional and is used only for hosted
features such as authenticated remote controllers and Spotify's secure callback.

Free for individuals to use on their own systems for noncommercial purposes. Installers, integrators, dealers, and anyone deploying for clients or as part of a paid service need a [commercial license](COMMERCIAL-LICENSE.md). The [PolyForm Noncommercial 1.0.0 license](LICENSE) contains the governing terms.

## Home Assistant OS, Green, or Supervised

The supported add-on is the shortest path: it runs UHC, embeds the UI through
Home Assistant ingress, and installs the matching `media_player` integration.

[![Add add-on repository to Home Assistant](https://my.home-assistant.io/badges/supervisor_add_addon_repository.svg)](https://my.home-assistant.io/redirect/supervisor_add_addon_repository/?repository_url=https%3A%2F%2Fgithub.com%2Fopen-horizon-labs%2Fuhc-home-assistant-addon)

Manual repository URL:

```text
https://github.com/open-horizon-labs/uhc-home-assistant-addon
```

Follow the add-on's [complete installation guide](https://github.com/open-horizon-labs/uhc-home-assistant-addon/blob/main/unified-hifi-control/DOCS.md).

## NAS, Docker, LMS, or standalone binary

- **QNAP and Synology:** download the matching QPKG or SPK from
  [Releases](https://github.com/open-horizon-labs/unified-hifi-control/releases/latest).
- **Docker:** use a versioned `muness/unified-hifi-control:<version>` image for
  reproducible installs. `latest` follows the newest stable release.
- **Lyrion Music Server:** add
  `https://raw.githubusercontent.com/open-horizon-labs/unified-hifi-control/v4/lms-plugin/repo.xml`
  under Additional Repositories.
- **Linux, macOS, and Windows:** download the matching standalone artifact from
  [Releases](https://github.com/open-horizon-labs/unified-hifi-control/releases/latest).

See the README's [installation section](README.md#installation) for package
names, Docker Compose, checksums, and signature verification.

## HiPhi DJ

- **Linux:** [Build and install the desktop app](companion/linux/README.md). Choose **Find players** to connect directly or **Use a bridge** to keep using your existing UHC server.
- **iPhone and iPad:** [Connect local players in the DJ tab](companion/apple_music_ios/README.md). You don’t need to pair Apple Music to use DJ.
- **Android:** [Build the ARM64 app](#android) and choose **Players**. No UHC server or AI account is required.

### Android

Use JDK 21, Gradle 8.14.3, the repository’s Rust toolchain and the Android SDK.
With `ANDROID_HOME` set, run from the repository root:

```sh
rustup target add aarch64-linux-android
"$ANDROID_HOME/cmdline-tools/latest/bin/sdkmanager" 'platforms;android-35' 'platforms;android-36' 'build-tools;35.0.0' 'ndk;28.2.13676358'
gradle -p companion/android :app:assembleDebug
adb -s DEVICE_SERIAL install -r companion/android/app/build/outputs/apk/debug/app-debug.apk
```

Join the player’s Wi-Fi. Open **Players** and turn on **Roon**. Discovery starts
automatically. For manual entries, tap **Done** on the keyboard to finish editing.
If more than one server answers, choose yours. In Roon, open **Settings → Extensions**
and enable **HiPhi DJ (Android)**. This is separate from iPhone, Linux and NAS approval.
Pin the room you want. Turn on **Roon library** and choose your Roon profile to
edit Favorites and Listen Later. Listening history, preferences and DJ feedback
stay on this installation.

**Search**, mixes and playback controls work without a model. In **Models**,
Gemini Nano is the default where available. For another local option, download
Gemma 4 E2B over Wi-Fi (about 2.5 GB). The app checks the download before use.
Luna and Sol need a compatible service, your API key and permission to send
requests to that service. A local model failure never sends a request to the cloud.
Dictation uses Android’s speech app, which may use its own network service.
Review the text before sending.

#### Play on this Android device with HiPhi Endpoint

For a personal build, add `-PpersonalRoonBridge=true` to the Gradle command above.
This requires `gh` access to the private Android audio projects listed in
`companion/android/endpoint/prepare.sh`, plus `curl`, `tar`, `unzip` and `sha256sum`.
The standard build has no installer or permission to install apps. Neither build
includes Roon software.

Open **Players → HiPhi Endpoint** and choose **Download and prepare**. This device
downloads Roon Bridge from Roon Labs, checks the files and signs a separate app locally.
Choose **Install HiPhi Endpoint** and confirm in Android. Keep DJ and its app data:
the key for updating HiPhi Endpoint lives there. Never share the resulting APK.
[Roon’s guidance to RoPieee](https://community.roonlabs.com/t/introducing-ropieee-a-roonbridge-to-go-image-for-the-raspberry-pi/24868/26)
recommends downloading at install time rather than distributing a copy. It does
not address Android packaging. See [Roon’s terms](https://roon.app/en/termsandconditions).

Open HiPhi Endpoint once for setup, then return to DJ to choose an output. Enable the
device in **Roon → Settings → Audio**, separately from extension approval.
Direct output never falls back to the Android mixer. Choose **Android audio**
explicitly for speakers or Bluetooth. HiPhi Endpoint runs its own playback service;
you can close DJ. After a reboot, open HiPhi Endpoint again.

## Apple Music companion

- **iPhone and iPad:** the companion is in alpha. [Request TestFlight access](https://github.com/open-horizon-labs/unified-hifi-control/issues/new?title=Request%20Apple%20Music%20Companion%20TestFlight%20access).
- **Apple Silicon Mac:** download
  `unified-hifi-applemusic-companion-macos-arm64-*.dmg` from the latest
  [release assets](https://github.com/open-horizon-labs/unified-hifi-control/releases/latest).

After installing the companion, open **UHC → Settings → Apple Music** and
confirm that the pairing code shown by UHC matches the companion.

## HiPhi Cloud and Garmin

UHC works without the cloud. To add authenticated remote access or a Garmin
watch, open **UHC → Settings → Connect HiPhi Cloud** and follow the owner-bound
enrollment flow. Never port-forward UHC's trusted-LAN HTTP port.
