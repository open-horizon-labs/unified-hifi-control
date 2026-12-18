# HiPhi DJ for iPhone and iPad

**DJ** and **Controls** share a pinned room. Play, skip, adjust volume or
change rooms from either tab. You don’t need a separate server.
To open an existing server, choose **Controls → Unified Hi-Fi Control**.

Tap **Surprise me** to start a new set in the pinned room, even if music
is already queued. In Roon, the DJ can pick a track from your library
without a language model. **Search**, **Mix from history** and playback
controls also work without one.

Choose the language model in **Settings → Language model**: Apple
Intelligence, or Gemma 4 on this iPhone. Gemma doesn’t need Apple
Intelligence. Tap **Download Gemma 4** to fetch it (about 2.5 GB, over Wi‑Fi)
from Hugging Face; HiPhi checks the file before using it. You can cancel,
resume after an interruption, or delete it there. Gemma is recommended for
iPhones with 6 GB of memory or more. HiPhi never switches models on its own.

With a language model, type a request or tap the mic to dictate. Try
“Lively rock instead of EDM,” then “More bluesy.” Send starts the music.
Hold Send to preview instead. Questions about the track don’t change playback.

**Not this** starts a different track. **More like this** adds similar
music to the queue while a track plays, or starts it now if paused.
If you ask for music **after this** and another song is already next,
**Add to end** leaves that song in place.

DJ prepares more music while the app is open if it can read and confirm
the room’s queue. The player keeps its queue when you lock the phone.
**End set** stops new picks without clearing queued tracks. If another
controller changes the queue, DJ won’t automatically take it back.

**Settings → Music on this device** lets you enable Apple Music or pair it
with a UHC server. Neither is required for local players. AirPlay output,
listening preferences and listening history are also in Settings.

In the standalone **DJ** tab, open **Connect local players** and turn on **Roon**.
The app looks for your server and saves valid player settings automatically.
Tap **Done** to leave the settings. Allow Local Network access when prompted.
If several servers answer, choose yours. The app remembers the server,
not its IP address. For a server outside the phone’s local IPv4 range or a
network that blocks discovery, turn on **Enter address manually**.

We recommend enabling **HiPhi DJ (iOS)** in **Roon → Settings → Extensions**
on that server. It’s separate from **Unified Hi-Fi Control** on your NAS.
If the entry is missing, keep DJ open, tap **Request approval again** and
check Roon on another device.

To start listening sooner, tap **Use direct while waiting for approval**
if offered. This applies only to the current request on that server. Open
**Local network settings** to check progress or tap **Stop direct connection**
without disconnecting other players. Once you approve the extension, DJ uses
the direct connection only for features the extension doesn’t support.
If approval is revoked or a new request starts, you’ll need to opt in again.

To keep using the library after approval, turn on **Roon library**. Pin a
Roon room, open **Library**, then choose your Roon profile. This profile
also guides DJ’s picks while connected directly. Browse **Favorites**, **Listen Later**
(including played albums) or **Search**. Open an exact album or track to
play, queue, add or remove a favorite. Albums can also be added to Listen Later,
marked played or unplayed, and removed.

Tap the heart on Now Playing to add or remove the current track in **Roon Favorites**
for your selected profile or in **LMS Favorites** for everyone on that server.
The filled heart means the player confirmed the favorite. Touch and hold for DJ feedback.
For players without writable Favorites, **Like in DJ** stays on this device.
Dislike and skip never change Favorites or ban tracks.

For HQPlayer, enter the server and control port in **Local network settings**.
Pin the source room, then choose **Controls → Pair HQPlayer**. This adds a
control panel, not an audio route. Pinning HQPlayer itself opens the same
controls without pairing. Open **HQPlayer** from Controls or the waveform
button on DJ to see the running signal, choose processing settings, or
control playback and volume directly. Mute sets the minimum volume; raise
it explicitly to listen again. For saved profiles, add the HQPlayer Embedded
web login on a trusted LAN. Loading a profile restarts HQPlayer.

With a language model available, ask in the panel or mention
“HQPlayer” in a DJ request. The assistant can read the settings and propose
a change. Tap the proposed action to apply it to that room. The panel
checks the pairing and available choices again before sending the command.
To use a different assistant, tap **Share** in HQPlayer. Choose where to
send the settings and profile names, then paste its suggested JSON back
into the same panel for review. This works without a language model.

Tap the cover for recording details, **Lyrics** for available Roon lyrics,
or **Queue** to see what the player reports. Tap or hold volume controls
or release the slider to change the room’s level. Set your taste in
**Listening preferences**. Clear local plays and feedback in **Listening
history**. Player history can reappear when you reconnect. Past queue
entries alone don’t count as listens.

After returning to Wi-Fi, tap **Refresh rooms** or pull down in the DJ tab.
The app reconnects to your saved Roon Server or requests a fresh room list
if already connected.

This iOS 17+ Swift Package is the native execution-owner side of UHC's
`applemusic:` adapter. A signed host app embeds it, requests the documented
MusicKit authorization, and pairs that app instance with UHC.

`SystemMusicPlayer` is used because the v1 product goal is to control the
Apple Music session the listener is using on the iPhone. The package wraps
the documented transport calls (`play`, `pause`, next, and previous), provides
the typed bridge client (pair/claim, snapshot publication, command polling,
acknowledgement, and revoke), exposes the MusicKit authorization request, and
contains native catalog/library search, playlist/recent/recommendation
retrieval, exact-play and queue primitives, and can project a bounded
current-player snapshot.

The iPhone command path synthesizes `toggle` from the documented
`SystemMusicPlayer` playback status (`pause` while playing, otherwise `play`).
Commands whose semantics are not exposed by the validated system-player
surface—stop, volume, mute, and repeat/shuffle—remain explicit refusals rather
than silently mapping to a different operation.
The content/queue methods are exposed through UHC's approved bridge transport.
Their queue, route, artwork, volume, and now-playing behavior remains subject
to physical-device acceptance (#465). Apple identifiers stay inside the
companion; results cross the bridge only as owner-scoped opaque references.
SystemMusicPlayer exposes `currentEntry` and supports replacing/inserting queue
items, but does not expose a readable entries collection. Accordingly,
`queue_read` returns an explicit `unsupported/queue_visibility_unavailable`
outcome rather than inventing provider queue state; UHC's listening plan remains
separate and truthful.

The package also exposes narrowly scoped native mutations for confirmed
playlist creation, metadata editing, and appending an exact song. It
deliberately does not offer generic playlist deletion/reorder/removal or
unfavorite operations; those remain refused until Apple documents a safe
operation and UHC has an ownership/conflict model (#484).

The host app owns authorization, lifecycle, snapshot publication, and the
bridge transport. `KeychainAppleMusicCompanionInstallationStore` persists the
stable installation identity and paired bridge bearer; Apple credentials and
tokens stay in the app's secure storage. UHC receives only the explicitly
paired snapshot/command contract.
UHC never receives or relays audio.

Release consumers should resolve this library as the
`AppleMusicIOSCompanion` product from the repository-root package and pin a
UHC release tag. The nested package remains available for development in this
repository; both entry points compile the same public source directory. A
private product shell must not copy these sources or replace this package with
a provider fork. The root manifest is a remote-consumption entry point; tests
remain in the nested provider and UHCKit development packages so macOS tests do
not attempt to compile this deliberately iOS-only target.

`AppleMusicCompanionHost` provides the host lifecycle: request authorization,
claim a pairing code, publish a bounded snapshot, poll/execute/acknowledge
commands, and revoke. The snapshot deliberately leaves volume and route
unknown; the exact observation surface still requires the physical-device
acceptance work in #465.

Build this package from an iOS/Xcode host. Linux, QNAP, and other non-iOS
builds do not compile it.
