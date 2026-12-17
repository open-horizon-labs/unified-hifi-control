# Apple Music iPhone companion

**DJ** and **Controls** share a pinned room. Play, skip, adjust volume or
change rooms from either tab. You don’t need a separate server.
For a remote system, choose **Controls → Open UHC server**.

When Apple Intelligence is available, type a request or tap the mic to
dictate on device. Review the text, then send. A music request starts playing
as soon as DJ finds and verifies an opener. Try “Lively rock instead of EDM,”
then “More bluesy.” Ask for a **preview** to choose before playing, or ask
about the recording without changing the music. **Search**, **Mix from
history** and ordinary controls work without Apple Intelligence.

DJ prepares more music while the app is open if it can read and confirm
the room’s queue. The player keeps its queue when you lock the phone.
**End set** stops new picks without clearing queued tracks. If another
controller changes the queue, DJ won’t automatically take it back.

**Settings → Music on this device** lets you enable Apple Music or pair it
with a UHC server. Neither is required for local players. AirPlay output,
listening preferences and listening memory are also in Settings.

In the standalone **DJ** tab, choose **Connect local players → Roon → Connect**.
Allow Local Network access. In Roon, select the same server, open
**Settings → Extensions** and enable **Hi-Fi Control DJ (iOS)**. This is
separate from **Unified Hi-Fi Control** on your NAS. If the entry is missing,
keep DJ open, tap **Request approval again** and check Roon on another device.
If several servers answer, choose yours. The app
remembers the server, not its IP address. For a server outside the phone’s
local IPv4 range or a network that blocks discovery, turn on **Enter address manually**.

Turn on **Roon library** for the separate native connection. Pin a Roon room,
choose **Library**, then choose a listener. Browse **Favorites**, **Listen Later**
(including played albums) or **Search**. Open an exact album or track to
play, queue, add or remove a favorite. Albums can also be added to Listen Later,
marked played or unplayed, and removed. DJ feedback is local, not a Roon favorite.

Tap the cover for recording details, **Lyrics** for available Roon lyrics,
or **Queue** to see what the player reports. Tap or hold volume controls
or release the slider to change the room’s level. **Listening preferences**
guides the DJ across sessions. Clear local observations and feedback in
**Listening memory**. The room can supply additional history when you
reconnect. Past queue entries alone don’t count as listens.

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
