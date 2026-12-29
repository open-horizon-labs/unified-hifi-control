# Unified Hi-Fi Control

[![Build](https://github.com/open-horizon-labs/unified-hifi-control/actions/workflows/build.yml/badge.svg?branch=v4)](https://github.com/open-horizon-labs/unified-hifi-control/actions/workflows/build.yml)
[![GitHub Release](https://img.shields.io/github/v/release/open-horizon-labs/unified-hifi-control)](https://github.com/open-horizon-labs/unified-hifi-control/releases/latest)
[Downloads](https://github.com/open-horizon-labs/unified-hifi-control/releases)

Control your music from a physical knob, an e-paper display, your TV, your wrist, a browser, or an AI assistant. **Unified Hi-Fi Control (UHC)** connects those controls to Roon, Lyrion Music Server (LMS), and OpenHome/UPnP on your home network.

Part of [HiPhi by Open Horizon Labs](https://hiphi.audio/), UHC is free for personal, noncommercial use. Install one bridge and choose the controls that suit each room. Local playback control works without a cloud account; optional [HiPhi Cloud](https://app.hiphi.audio/) adds authenticated remote access and Garmin watch control.

## Choose how you listen

- **[HiPhi DJ for Linux](companion/linux/README.md)** — Pin a room, ask for music, or build a mix from listening history. Connect to players directly or use your bridge.
- **[HiPhi DJ for Android](INSTALL.md#android)** and **[iPhone and iPad](companion/apple_music_ios/README.md)** — Pin a room and control local players without a bridge. Choose an on-device language model for music requests or use Search without one.
- **[HiPhi Dial](https://hiphi.audio/controllers.html#dial)** — Browse your library, start playback, and turn a physical knob for volume.
- **[HiPhi Frame](https://hiphi.audio/controllers.html#frame)** — Put album art on a color e-paper display. Frame and Dial support BLE media remotes.
- **[Roku](https://github.com/muness/roon-knob/tree/integration/v2.8.4/roku)** — Album artwork and music controls on your TV, installed through Roku developer mode.
- **[Garmin watch](https://apps.garmin.com/en-US/apps/c070e7ce-4ea1-4779-853d-56a8b080c1fa)** — Control your home hi-fi from your wrist through HiPhi Cloud. [Connect your bridge](INSTALL.md#hiphi-cloud-and-garmin), then install the Connect IQ app.
- **Web browser** — Open `http://your-bridge:8088` for the built-in controls.
- **[MCP-compatible AI clients](#mcp-server-claude-integration)** — Ask an assistant to find music and control playback. Community members have reported success with OpenClaw and Codex across its CLI, desktop app, and VS Code extension in the [Roon discussion](https://community.roonlabs.com/t/ai-assistant-integration-for-roon/314508).
- **iPhone, iPad & Apple Watch** — In alpha testing. [Request TestFlight access](https://github.com/open-horizon-labs/unified-hifi-control/issues/new?title=Request%20Apple%20Music%20Companion%20TestFlight%20access).

[Get started](INSTALL.md) · [Explore HiPhi](https://hiphi.audio/) · [Support on Buy Me a Coffee](https://buymeacoffee.com/muness)

## Artwork for every screen

UHC adapts album artwork to each display, including the circular Dial and HALO. Face and attention analysis helps keep the subject visible, and cached analysis is shared across display sizes. See [artwork composition](docs/artwork-smartcrop.md) for the implementation and options.

## Installation

See [INSTALL.md](INSTALL.md) for every supported installation and companion path.

### Docker (Recommended)

```bash
docker pull muness/unified-hifi-control:latest
```

### Synology NAS (DSM 7)

Download the SPK package from [Releases](https://github.com/open-horizon-labs/unified-hifi-control/releases):
- `unified-hifi-control-x86_64-*-dsm7.spk` — Synology x86_64 platform family
- `unified-hifi-control-armv8-*-dsm7.spk` — Synology ARMv8 platform family

In Package Center, choose **Manual Install** and select the SPK matching the NAS's
Package Architecture. DSM 7 warns before installing third-party packages; this is
expected because DSM 7 no longer uses third-party package signing.

### QNAP NAS

Download the QPKG package from [Releases](https://github.com/open-horizon-labs/unified-hifi-control/releases):
- `unified-hifi-control_*_x86_64.qpkg` — Intel/AMD x86_64
- `unified-hifi-control_*_arm_64.qpkg` — ARM64

### LMS Plugin

Add this repository URL in LMS Settings → Plugins → Additional Repositories:
```text
https://raw.githubusercontent.com/open-horizon-labs/unified-hifi-control/v4/lms-plugin/repo.xml
```
Then install "Unified Hi-Fi Control" from the plugin list. The plugin automatically downloads and manages the bridge binary.

**Beta channel.** To test pre-releases instead, use this URL — it always points at the newest beta, so LMS picks up each one without you re-pointing it:
```text
https://raw.githubusercontent.com/open-horizon-labs/unified-hifi-control/v4/lms-plugin/repo-beta.xml
```
Betas are less soaked than releases. Use one channel or the other, not both at once — LMS would see two entries for the same plugin.

### Home Assistant Add-on

Runs the bridge as a Supervisor-managed container on your Home Assistant box —
no separate server, no Docker Compose, no terminal. In Home Assistant, go to
**Settings → Add-ons → Add-on Store → ⋮ → Repositories** and add:

```text
https://github.com/open-horizon-labs/uhc-home-assistant-addon
```

Then install **Unified Hi-Fi Control** from the store. It runs with host
networking for Roon/mDNS discovery, opens inside Home Assistant through ingress,
and also remains available to trusted-LAN controllers at
`http://<your-ha-host>:8088`. Full setup and security behavior are in the
[add-on repo's DOCS.md](https://github.com/open-horizon-labs/uhc-home-assistant-addon/blob/main/unified-hifi-control/DOCS.md).

### Binary Downloads

Pre-built binaries available for Linux (x64, arm64, armv7), macOS (x64, arm64), and Windows from [Releases](https://github.com/open-horizon-labs/unified-hifi-control/releases).

### Verifying Release Artifacts

Every release ships a `SHA256SUMS` file covering all attached binaries and
packages, plus keyless [cosign](https://docs.sigstore.dev/cosign/overview/)
signatures on the Docker images (no key import needed - verified against
GitHub's OIDC issuer). Once the project's GPG signing key is enrolled (see
`docs/release-signing/gpg-public-key.asc`), releases also carry a detached
`SHA256SUMS.asc` signature.

```bash
# Checksum a downloaded file
sha256sum -c SHA256SUMS --ignore-missing

# Verify Docker images
cosign verify muness/unified-hifi-control:<version> \
  --certificate-identity-regexp 'https://github.com/open-horizon-labs/unified-hifi-control/.*' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

Full verification steps (including GPG) and current per-platform signing
status: [docs/gh-release.md#release-signing](docs/gh-release.md#release-signing).

## Quick Start (Docker)

```yaml
# docker-compose.yml
services:
  unified-hifi-control:
    image: muness/unified-hifi-control:latest
    # Required for Roon/UPnP discovery. Also publishes the bridge port (8088 by
    # default) on every interface the host has, unauthenticated — see
    # "Security and Network Exposure" below.
    network_mode: host
    volumes:
      - ./data:/data
    environment:
      - CONFIG_DIR=/data
      # - UHC_PORT=8088       # Bridge port (default: 8088)
      # - RUST_LOG=info       # Log level: trace, debug, info, warn, error
    restart: unless-stopped
```

```bash
docker compose up -d
# Access http://localhost:8088
```

### Environment Variables

| Variable | Description | Default |
|----------|-------------|---------|
| `UHC_PORT` | Bridge HTTP port | `8088` |
| `CONFIG_DIR` | Directory for config/state files | `/data` |
| `RUST_LOG` | Log filter (e.g., `info`, `debug`, `unified_hifi_control=debug`) | `info` |
| `UHC_LOG_DIR` | Write daily rotating UHC logs here; unset uses stdout | — |
| `UHC_LOG_RETENTION_DAYS` | Completed daily log files to retain (`1`–`365`) | `7` |
| `LMS_HOST` | Auto-configure LMS backend (used by LMS plugin) | — |
| `LMS_PORT` | LMS server port | `9000` |

Legacy aliases: `PORT` (→ `UHC_PORT`), `LOG_LEVEL` (→ `RUST_LOG`)

UHC owns daily rotation and bounded retention whenever `UHC_LOG_DIR` is set.
Native packages set that destination automatically. Docker and systemd leave it
unset so the container log driver or journal remains the single log authority.

**Note:** Port 8088 is also HQPlayer's default. If running both on the same host, change one.

## Security and Network Exposure

**Unified Hi-Fi Control is unauthenticated by design. Treat it as a trusted-LAN service and do not port-forward it.**

The bridge listens on `0.0.0.0` — every interface the host has — and the web UI, the REST API, and the MCP endpoint all accept requests without credentials. That is deliberate: the ESP32 knobs, the iOS companion, browsers, and AI agents all need to reach it, and none of them have a way to hold a secret. It also matches the backends it sits in front of, which are themselves open on the LAN (Lyrion Music Server, for instance, requires no auth by default).

The port is `8088` unless you change it. `UHC_PORT` wins, then legacy `PORT`, then a `port` entry in the config file, then the default — so if you have set any of those, read "the bridge port" below rather than `8088`.

What that means in practice:

- **Anything on your network can control playback.** A guest's phone, an IoT gadget, or a compromised TV can change zones, volume, transport, and HQPlayer DSP settings. The blast radius is your music, not your data — there is no file access, no shell, and no credential store behind these endpoints.
- **Do not expose the bridge port to the internet.** `network_mode: host` in the Docker example publishes it on every interface, so a router port-forward or a permissive cloud firewall is all it takes. If you need remote access, use a VPN or an authenticating reverse proxy rather than forwarding the port.
- **Agents connected over MCP inherit that control.** If the agent you connect also reads untrusted text — web pages, track and playlist names, email — a prompt-injection attack could steer it into these tools. Connect agents you trust, and be aware that "control my stereo" is the ceiling of what they can be talked into here.

If your network is flat and you would rather not have guest devices reach the bridge, put it on a VLAN or restrict the bridge port at the firewall to the devices that need it.

## HQPlayer DSP Integration

If you route audio through HQPlayer for upsampling or filtering, this bridge lets you control HQPlayer's DSP settings (profiles, filters, shapers) alongside your zone controls.

Set up your source-to-HQPlayer route through Roon, LMS/BubbleUPnP, or OpenHome. UHC can also provide an optional NAA proxy relay for the HQPlayer-to-output path; enable it only for an output that needs that relay. DSP controls and zone linking remain available without the relay.

### Setup

1. Open the web UI at `/hqplayer`
2. Enter your HQPlayer host IP and ports (native: 4321, web: 8088)
3. Link zones to HQPlayer instances — each zone can use a different HQPlayer
4. Zone now-playing info will include HQPlayer pipeline status

## Streaming Providers (Alpha)

Beyond the always-on Roon/LMS/UPnP/OpenHome/HQPlayer adapters, three
direct/peer streaming providers are available as opt-in, **Alpha**
adapters. Enable each from **Settings**; expect rough edges while these
mature:

- **Spotify** — controls existing Spotify Connect devices via the
  standard OAuth authorization-code flow. UHC does not act as a Connect
  receiver itself.
- **Apple Music** — pairs with the native iOS/macOS companion
  (`companion/apple_music_ios`, `companion/apple_music`) to control a
  `SystemMusicPlayer` session from UHC. [Request TestFlight access](https://github.com/open-horizon-labs/unified-hifi-control/issues/new?title=Request%20Apple%20Music%20Companion%20TestFlight%20access)
  for iPhone/iPad, or download the Apple Silicon companion DMG named
  `unified-hifi-applemusic-companion-macos-arm64-*.dmg` from
  [Releases](https://github.com/open-horizon-labs/unified-hifi-control/releases/latest).
- **Music Assistant** — an optional peer adapter for an existing Music
  Assistant server, using its authenticated JSON API and a long-lived
  access token.

See [docs/streaming-adapters.md](docs/streaming-adapters.md) for the
full provider-boundary and authorization details.

## Home Assistant Integration (Alpha)

Two independent, **Alpha** ways to reach Home Assistant, both opt-in from
**Settings**:

- **MQTT discovery publisher** — publishes every UHC zone (and any
  paired knob) to HA over MQTT discovery: state `sensor`, `image`,
  volume `number`, mute `switch`, and transport `button`s per zone, with
  inbound HA commands routed back through UHC's adapters.
- **[HACS custom integration](docs/home_assistant_integration.md)**
  (`custom_components/unified_hifi_control`) — a native `media_player`
  entity per zone with HA voice control and dashboard cards, installed
  via [HACS](https://hacs.xyz/) by adding this repository as a custom
  repository.

Both are new; see
[docs/home_assistant_integration.md](docs/home_assistant_integration.md)
for setup and current limitations.

There's also a Supervisor-managed **Home Assistant add-on** (with an embedded UI through
Home Assistant ingress) for OS/Supervised/Home Assistant Green installs — no
manual container setup required:

[![Add add-on repository to my Home Assistant](https://my.home-assistant.io/badges/supervisor_add_addon_repository.svg)](https://my.home-assistant.io/redirect/supervisor_add_addon_repository/?repository_url=https%3A%2F%2Fgithub.com%2Fopen-horizon-labs%2Fuhc-home-assistant-addon)

See the [uhc-home-assistant-addon](https://github.com/open-horizon-labs/uhc-home-assistant-addon)
repository for install details.

## Architecture

```
┌─────────────────────────────────────────────────────────────────────┐
│                   Unified Hi-Fi Control Bridge                       │
│  ┌────────┐  ┌────────┐  ┌──────────┐  ┌────────┐  ┌──────────┐    │
│  │  Roon  │  │ Lyrion │  │ OpenHome │  │  UPnP  │  │ HQPlayer │    │
│  │        │  │  /LMS  │  │          │  │  /DLNA │  │   DSP    │    │
│  └────────┘  └────────┘  └──────────┘  └────────┘  └──────────┘    │
│                                                                      │
│  HTTP API + SSE                                                       │
└─────────────────────────────────────────────────────────────────────┘
                              │
              ┌───────────────┴───────────────┐
              ▼                               ▼
           ESP32                           Web UI
           Knob
```

<a id="mcp-server-claude-integration"></a>

## MCP Server (AI client integration)

Control your hi-fi with natural language. The bridge includes an MCP server so compatible AI clients can search, play and queue music, adjust volume, and switch HQPlayer profiles. Available operations depend on the music provider.

### Setup

1. Start the bridge (`docker compose up -d`)
2. Configure your client to connect to the bridge’s Streamable HTTP endpoint. For clients that use an `mcpServers` JSON configuration, the entry looks like this:

```json
{
  "mcpServers": {
    "unified-hifi-control": {
      "type": "http",
      "url": "http://<your-bridge-host>:8088/mcp"
    }
  }
}
```

### Available Tools

| Tool | Description |
|------|-------------|
| `hifi_zones` | List available zones (including Spotify Connect devices) |
| `hifi_now_playing` | Get current track, artist, album, play state |
| `hifi_listening_history` | Recall or group recent plays by room, provider, time, genre, artist, album or recording |
| `hifi_control` | Play, pause, next, previous, volume control and Roon sleep timers |
| `hifi_roon_connection` | Check, start or stop a permitted direct Roon connection on the server |
| `hifi_admin` | Read and change server adapter switches and Roon permissions (alpha, opt-in) |
| `hifi_search` | Search provider catalogs *(Roon, LMS, Spotify)* |
| `hifi_play` | Search and play/queue in one command *(Roon, LMS, Spotify)* |
| `hifi_play_ref` | Play or queue an exact search result |
| `hifi_queue` | Read and edit queues; move between rooms on Roon, LMS or Music Assistant, or copy and swap LMS queues |
| `hifi_album` | Find editions, tracks, credits, reviews and descriptions |
| `hifi_artist` | Read artist details, related performers and appearances |
| `hifi_profiles` | List listener profiles |
| `hifi_library` | Browse albums, tracks, tags and genres; check or add an album |
| `hifi_favorites` | List favorite albums; inspect or change album and track favorites |
| `hifi_listen_later` | List, save, mark played or remove albums |
| `hifi_playlist` | Browse and edit regular playlists, preview and manage smart playlists |
| `hifi_spotify` | Access Spotify playlists/liked tracks and create/edit playlists |
| `hifi_status` | Overall bridge status |
| `hifi_hqplayer_status` | HQPlayer Embedded status and pipeline |
| `hifi_hqplayer_profiles` | List saved HQPlayer profiles |
| `hifi_hqplayer_load_profile` | Switch HQPlayer profile |
| `hifi_hqplayer_set_pipeline` | Change filter, shaper, dither settings |

*Spotify is a controller for existing Spotify Connect devices, not a receiver. Spotify search, exact play/queue-add, queue read, playlists, liked tracks, repeat, and shuffle require the corresponding OAuth scopes. New Development Mode applications cannot use the removed categories, featured-playlists, or new-releases browse endpoints; UHC defaults to that mode. Existing Extended Quota applications can explicitly retain those legacy browse calls with `UHC_SPOTIFY_QUOTA_MODE=extended`. Spotify exposes no active-queue jump/reorder/remove/clear/transfer operations, and Transfer Playback selects one device rather than synchronizing a multiroom group. Transport controls work with all enabled adapters.*

### Sleep timers and crossfade for DJ apps

Call `hifi_capabilities` with `zone_id`. Each supported room lists `playback_settings`
with separate `read` and `write` flags. Use `hifi_control` with the same `zone_id`:

| Read action | Write action | Value | Result in `structuredContent.data` |
|---|---|---|---|
| `sleep_timer` | `set_sleep_timer` | `minutes`: 1–720, or 0 to cancel | `sleep.on`, `sleep.minutes`, `sleep.ends` (UTC or null) |
| `crossfade` | `set_crossfade` | `seconds`: 1–`max_seconds`, or 0 to disable | `crossfade.on`, `crossfade.seconds` |

Use whole numbers. Writes return `status: "confirmed"` only after readback. The player
runs the timer even if the DJ app closes. Roon reports the saved duration; check `on`
before displaying it. LMS reports remaining minutes rounded up.

- **Direct Roon:** crossfade goes up to 30 seconds. A temporary playback session can
  set a timer but needs write permission to change persistent crossfade settings.
- **LMS:** crossfade uses the sync master's preference. The whole group must support
  transitions (up to 10 seconds). Smart transitions and playback format can still
  suppress a fade. Sleep targets the selected player; at expiry LMS stops playback
  and powers it off, which can affect synced players. Writes list `affected_zone_ids`.

### Finding music before paging

For `hifi_library`, check the room's `library_filters` and `library_sorts` under
`albums` or `tracks`. Combine fields with AND; alternatives in one list use OR.
For example, on a direct Roon zone, use an ID from `hifi_profiles`:

```json
{"action":"albums","zone_id":"roon:af","profile_id":"listener","filters":{"genres":["Jazz","Soul"],"year_min":1960,"year_max":1979,"not_played_within_days":90},"sort":"added","limit":10}
```

Pass an `item_ref` to `hifi_play_ref` to play or queue a result. No playlist is created.
Years and play counts are inclusive. Rates are in Hz. History is per Roon profile
but shared across the LMS server.

| Query | Supported filters |
|---|---|
| Roon albums | `genres`, `labels`, `year_min`, `year_max`, `formats`, `sample_rate_min`, `bit_depth_min`, `favorite: true`, history windows |
| Roon tracks | `source` (local, tidal, qobuz), `play_count_min`, `play_count_max`, history windows |
| LMS albums | `genres`, `year_min`, `year_max` |
| LMS tracks | LMS album filters plus `formats`, `sample_rate_min`, `bit_depth_min`, `source` (local, remote), `play_count_min`, `play_count_max`, history windows |

History windows are `played_within_days`, `not_played_within_days` and `added_within_days`.
Roon albums sort by `artist`, `title`, `year`, `added` or `random`; Roon tracks keep
native order. LMS supports those five sorts plus `play_count` and `last_played`.
LMS random results may change between pages, and its album history views use server
limits and played albums. If LMS statistics are disabled or unavailable, history
queries are not advertised. If an LMS year range or text intersection needs more than
250 candidates, narrow the query; the bridge refuses rather than filtering a partial page.

### Manage adapters through MCP (alpha)

In **Settings → Capabilities**, turn on **Allow agents to manage settings via MCP**.
It defaults to off. This lets **every client with access to this server's MCP endpoint**
change adapters, allow Roon edits and choose whose Roon history to share. Use it only
on a trusted network. Turning it off blocks further admin calls without undoing prior changes.

1. Call `hifi_admin` with `{"action":"settings_read"}` to list the switches and their saved values.
2. With the user's confirmation, change one switch, for example
   `{"action":"set","setting":"roon_direct","enabled":true,"confirm":true}`.
   `roon_native_writes` is a separate choice. The response lists the updated settings.
3. Check `hifi_roon_connection` with `{"action":"status"}` for direct Roon, or `hifi_status`
   and `hifi_zones` for playback. An enabled adapter may still need setup.

The tool cannot grant itself access or read or change credentials. It is not available in
WebMCP or embedded players. HTTP clients can set `capabilities.mcp_admin` in the full
`/api/settings` document; omitting it preserves the current choice.

### Extended music controls

Call `hifi_capabilities` with `zone_id` from `hifi_zones`. A zone's `music_actions` lists live extensions to the provider baseline. When an extension disappears, refresh discovery before using its references. The HTTP mirrors accept the same typed fields as MCP: `POST /api/album`, `/api/artist`, `/api/profiles`, `/api/library`, `/api/favorites`, `/api/listen_later` and `/api/playlist`.

For example, use `hifi_profiles` to select a listener. Pass `{"zone_id":"roon:office","mode":"catalog","profile_id":"listener","query":"Keith Jarrett"}` to `hifi_search` or `POST /api/search`. Copy an album's `item_ref` into `{"zone_id":"roon:office","action":"versions","ref":"…"}` for `hifi_album` or `POST /api/album`. To play an edition, use `hifi_play_ref` with `kind` set to `album_version`, its `ref`, the parent `album_ref`, `profile_id` and the same `zone_id`. `hifi_collections` browses streaming services. Use `hifi_now_playing` with `extended: true` for recording metadata and `hifi_music_details` for attributed HiPhi Cloud facts (requires pairing).

In Roon, enable **Unified Hi-Fi Control** under **Settings → Extensions**. UHC uses the official extension for playback, volume, seek, repeat, shuffle, auto radio, ordinary queue reads and transfers, and standard search and browse. A failed command is never replayed on the other connection.

#### Which Roon permissions do I need?

For normal playback, volume and queue transfers, the official extension is enough. Both Roon switches in **Settings → Capabilities** default to off.

- **Allow direct Roon connection** lets you browse profiles, Favorites, Listen Later and catalog details on your paired Roon Server. This unofficial connection is read-only unless you also allow edits. You don't need to enter an IP address.
- **Allow edits through the direct Roon connection** (`roon_native_writes`) lets apps and agents with access to UHC change Roon itself. For example, they can mark a track as a Favorite, add an album to your library, mark a Listen Later album as played, edit a playlist or remove tracks from a room's queue. This is a standing permission, not approval for a single change. Turning it off blocks future direct edits without undoing earlier ones.

If you only want to browse or [import past plays](#optional-roon-profile-backfill), leave edits off. If you also enable [MCP administration](#manage-adapters-through-mcp-alpha), any MCP client can turn edits back on.

Existing installations can still pin `UHC_ROON_NATIVE_CORE_ID` and `UHC_ROON_NATIVE_HOST` (LAN IP, TCP 9332); supply `UHC_ROON_NATIVE_BROKER_ID` (32 hex digits) for non-UUID IDs. A pin enables direct access unless Settings explicitly disables it.

Before approval, **Use direct while waiting** permits playback for this registration only, not library edits. Approval hands the rooms to the extension. **Stop direct connection** leaves the extension running.

For automation, read `GET /roon/status` (`direct`) or `hifi_status` (`roon.direct`). Use `hifi_roon_connection` with `{"action":"status"}` first. Pass the returned `session_id` with `use_while_waiting` (only at the listener's request), `stop`, or `start` (resume a stopped paired connection). The same command goes in `POST /api/settings` as `{"capabilities":{"roon_connection":{"action":"stop","session_id":"…"}}}`. Commands never save preferences. To change permission, use `hifi_admin` after opt-in or update `capabilities.roon_direct` or `capabilities.roon_native_writes` in the full settings document.

#### Queue transfers and edits

The standard Roon extension can read up to 50 queue items and move playback, including the queue, between rooms. Pause the destination first. In the Library room picker, choose **Transfer**, or use `hifi_queue` with `{"action":"transfer","zone_id":"roon:office","target_zone_id":"roon:kitchen"}`. Replace both IDs with distinct zones from `hifi_zones`. An accepted transfer is not confirmation: check both rooms with `hifi_now_playing`. Do not retry a timed-out transfer blindly.

For direct Roon queue edits, request a page with `{"zone_id":"roon:office","action":"read","offset":0}`. Use its `queue_revision` with the matching `queue_ref`; `clear` keeps the current item. Refresh after a reconnect or concurrent edit.

If `refusal.reason` is `outcome_unknown`, **do not repeat the write**. Roon may have applied all or part of it. The response includes `retry_safe: false` and `reconcile_with: "hifi_queue"`. Once the connection is ready, read again with `offset: 0`, paging as needed. Compare queue item IDs, order and current position, not titles or counts. Use only the new guards for any further edit.

In the Library's room picker, **Move** takes the music to another room, **Copy** keeps the original queue, and **Swap** exchanges two queues. Use two separate, ungrouped LMS players on the same server. This does not join a sync group.

For LMS, use `hifi_queue` or `POST /api/queue` with `zone_id`, `target_zone_id` and `action` (`transfer`, `copy` or `swap`). Read the **destination** with `action: "read"` before replacing music. If it isn't empty, confirm the replacement with the listener, then pass that read's `queue_ref` and `queue_revision`. A changed queue needs fresh confirmation. If a handoff is interrupted, inspect both rooms before taking further action.

**The local MCP endpoint is unauthenticated by default.** Only expose it to people and clients you trust with playback and listening history. To require [controller authentication](docs/controller-auth.md), set `UHC_REQUIRE_CONTROLLER_AUTH=1`. See [Security and Network Exposure](#security-and-network-exposure).

### Listening history

Ask “What jazz did I play on Friday nights?” For example, call `hifi_listening_history` with:

```json
{"weekdays":["fri"],"start_time":"21:00","end_time":"02:00","timezone":"America/New_York","genre":"Jazz","group_by":"album"}
```

This includes Friday at 21:00 but excludes Saturday at 02:00. `start_date` and `end_date` are inclusive local dates (`YYYY-MM-DD`), anchored to the start of an overnight window. Time defaults to UTC. Add `zone_id` for one room or `provider` for one service. Omit `group_by` for newest plays first. `limit` caps returned rows (default 25, maximum 100), not the plays counted in a summary.

UHC keeps up to 28 days of observations in memory across providers. Restarting clears them. Check `coverage` before interpreting an empty result. A play starts when UHC observes playback, not when it receives a command. Repeated status updates and pauses are not new plays. `observed_seconds` counts sampled playback, not time offline or a preference. Genre comes from the provider or an explicit, unambiguous current-item HiPhi Cloud details read; asking about history never contacts Cloud. Missing genres won't match a genre filter.

Whole-home queries omit hidden zones and Apple Music. Specify the exact Apple Music owner zone for its history. An unfiltered owner read can also return `explicit_feedback` separately; it is not attributed to a play.

#### Optional Roon profile backfill

The official extension supplies live plays. To share past plays from **one profile** with MCP clients, go to **Settings → Capabilities**, allow the direct Roon connection and wait for **Direct connection ready** on your paired server. Under **Roon listening history**, choose a profile and click **Import history**. UHC never picks a profile for you. This works on QNAP without Node.js or edit permission.

UHC reads up to 10,000 plays from the past 28 days on connection and refreshes every 15 minutes. Disconnecting clears imported plays from memory. Reconnecting uses the saved profile. Choose **Off → Stop importing** to clear the selection and imported plays without deleting anything in Roon.

With MCP administration enabled, use `hifi_profiles` to identify the listener. After confirmation, call `hifi_admin` with `{"action":"set","setting":"roon_history","enabled":true,"profile_id":"…","confirm":true}`. To stop, set `enabled` to `false` and omit `profile_id`. HTTP clients can set `capabilities.roon_history_profile_id` in the full `/api/settings` document. Omit it to preserve the selection or send `""` to clear it.

Call `hifi_listening_history` with `{"provider":"roon"}` **without** `zone_id`. Check `coverage.roon_backfill`:

- `unavailable`: No profile is selected, the connection is down, or the import is still loading or failed. This does **not** mean the profile has no plays.
- `partial`: UHC received a bounded history snapshot, which can be empty. Roon doesn't identify rooms, so unmatched plays have `zone_id: null`. Completion is not a rating.
- `excluded`: the query leaves out profile history, for example because it names a room.

Upgrading from the Node.js exporter? UHC no longer runs it or uses `UHC_ROON_HISTORY_*`. Choose the profile in Settings to resume imports.

### WebMCP (alpha)

UHC's web UI also exposes these same tools in-page via
[WebMCP](https://blog.cloudflare.com/webmcp/) (`document.modelContext`), an
emerging browser standard shipping *experimentally* in Chrome 146 at the time
of writing. A WebMCP-capable browser agent visiting the web UI can discover
and call the playback/content tools above with no MCP client configuration.
Owner/admin operations are excluded by an explicit tool allowlist — see
[docs/webmcp.md](docs/webmcp.md) for the bridge design and tool policy.

### Example Usage

Ask your connected assistant: "Play some jazz piano" or "Queue Hotel California" or "What's playing?" or "Turn the volume down"

<details>
<summary><strong>Firmware Updates (roon-knob)</strong></summary>

The bridge automatically downloads new [roon-knob](https://github.com/muness/roon-knob) firmware from GitHub every 6 hours. Knobs check `/firmware/version` on startup and OTA update from the bridge.

| Variable | Description | Default |
|----------|-------------|---------|
| `FIRMWARE_AUTO_UPDATE` | Enable/disable auto-download | `true` |
| `FIRMWARE_POLL_INTERVAL_MINUTES` | Check interval | `360` (6 hours) |

</details>

<details>
<summary><strong>Version History (for nerds)</strong></summary>

| Version | Stack | Notes |
|---------|-------|-------|
| **v1** | Node.js | Proof of concept — validated the idea of a unified control surface |
| **v2** | Node.js | Production release — in-memory event bus, multi-backend support |
| **v3** | Rust | Complete rewrite — native packages (Synology, QNAP, LMS plugin), 10x smaller memory footprint, single static binary |
| **v4** | Rust | Streaming services, native companions, Home Assistant/Music Assistant, and optional authenticated HiPhi remote access |

The v3 rewrite was motivated by packaging requests (NAS users wanted native packages, not Docker) and the opportunity to dramatically reduce resource usage. The Rust binary uses ~15MB RAM vs ~150MB for Node.js.

</details>

<details>
<summary><strong>Development</strong></summary>

### Prerequisites

- Rust 1.84+ with `wasm32-unknown-unknown` target
- [Dioxus CLI](https://dioxuslabs.com/learn/0.7/getting_started)

```bash
rustup target add wasm32-unknown-unknown
cargo install dioxus-cli@0.7.10 --locked
cp scripts/pre-commit .git/hooks/
```

### Build & Run

```bash
UHC_PORT=8088 make web-run   # Build matching server + WASM, then run
```

For hot reload during development:
```bash
PORT=8088 dx serve --release --platform web --features web --port 8088
```

### Test & Lint

```bash
cargo test --workspace
cargo fmt --check && cargo clippy -- -D warnings
```

**Note:** Never use `cargo run` for the web UI. `make web-run` is the only
local runner: it always builds the server and its matching WASM bundle together.

</details>

## Support

If UHC is useful to you, you can [buy me a coffee](https://buymeacoffee.com/muness).

## License

As of v2.5.0, this project is licensed under the [PolyForm Noncommercial 1.0.0](https://polyformproject.org/licenses/noncommercial/1.0.0/) license.

Versions up to and including v2.4.1-prior-license were released under a custom source-available license (see [docs/LICENSE-PRIOR.md](docs/LICENSE-PRIOR.md)).

Free for individuals to use on their own systems for noncommercial purposes. Installers, integrators, dealers, and anyone deploying for clients or as part of a paid service need a [commercial license](COMMERCIAL-LICENSE.md). The [PolyForm Noncommercial 1.0.0 license](LICENSE) contains the governing terms.
