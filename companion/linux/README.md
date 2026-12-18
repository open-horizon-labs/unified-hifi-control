# HiPhi DJ

Pin a room and play music directly from Linux. No bridge or account is required. Use **Players & network** to connect Roon, Lyrion, Music Assistant, HQPlayer, OpenHome, UPnP or an amplifier.

For Roon, select your server. We recommend enabling **HiPhi DJ (Linux)** in **Roon → Settings → Extensions**. This is separate from your iPhone and NAS approvals. Once approved, DJ uses the extension wherever possible and connects directly only for features the extension doesn’t support.

If **Use direct while waiting for approval** appears in **Players & network**, you can choose it for that server. **Stop direct connection** ends that access without disconnecting other players. DJ won’t remember the choice for a new approval request. Enable **Roon library** and choose a listener to use Favorites and Listen Later, including played albums.

Search with **Ctrl+F**, or press **Ctrl+Enter** to preview a request without playing anything. Pick a recording, edit a mix, play now or add to the queue. **Surprise me** and **More like this** use your local players. A set stops steering if you pause or someone else changes the queue. **Ctrl+H** opens listening history. Clearing it removes this app’s listening journal, not your player’s own history.

Pair a source room with HQPlayer in **Players & network**, or pin HQPlayer itself. **Ctrl+Shift+Q** shows the running signal and processing choices. Pairing doesn’t route audio. The panel controls HQPlayer’s digital gain, not the room amplifier. Mute sets the minimum; raise the level explicitly to listen again. Loading a saved profile restarts HQPlayer.

## Optional ChatGPT and remote access

Install the Codex CLI and sign in from Settings for natural-language requests, questions and voice. You can also connect to an existing UHC bridge in Settings instead of connecting directly. Use its one-time controller token if required, and HTTPS outside a trusted LAN.

For private phone and PC access, finish setup on Linux, quit the tray app and start `hiphidj-remote` (requires jq and Tailscale). With an unused Tailscale Serve HTTPS listener, run `tailscale serve --bg http://127.0.0.1:17891` and open the printed HTTPS address on devices signed into the same Tailscale account. The browser shares the desktop room, conversation and taste profile. Keep the app running. Disable this dedicated listener with `tailscale serve --https=443 off`. Use only on a trusted single-user machine: local processes can supply the identity headers. Never expose port 17891 via another proxy.

“Start a set” asks Luna for one opener. After playback starts and the queue is low, Sol chooses follow-ups. Normal single-song requests do not opt into ongoing playback. Pause bypasses the models.

For a voice command, tap the mic or press Ctrl+Shift+J in the Linux app or Alt+Shift+J in the browser. Speak, then tap or press again to send. Escape discards. The 30-second limit discards rather than sending. The device you use records the audio; the browser sends it to the Linux app over private HTTPS. The app uses ChatGPT audio input (gpt-6.3-astra via Codex app-server) to transcribe it, then sends the transcript as a normal DJ request without another confirmation. This is push-to-talk, not a two-way Realtime call. Linux capture requires PipeWire's pw-record. To bind a global shortcut while DJ is running, use `busctl --user call org.openhorizonlabs.HiPhiDJ /org/openhorizonlabs/HiPhiDJ org.freedesktop.Application Voice`.

## Build and install

Use the repository's Rust toolchain, Qt 6 Quick, Network, DBus, SVG and Test, CMake, pkg-config, libsoup 3 and Python 3. From `companion/linux`:

```sh
make -C ../.. css
CMAKE_BUILD_PARALLEL_LEVEL=2 bin/test
cmake --install build --prefix ~/.local
```

Launch `hiphidj`. Ctrl+P opens your profile and previous versions. Escape backs out or hides the window. Reopen from the tray, by launching again, or with Ctrl+Alt+J if granted by the desktop shortcut portal.

When the queue runs low, the DJ checks the pinned room's playback and queue before appending. It cannot start or replace playback in the background. End the session to stop steering. Open **Track details** for credits and lyrics from the connected player. Timed lyrics follow playback, and you can select a line to seek if the room supports it. Extra HiPhi Cloud details require a paired bridge.

Drag the volume slider and release to set the room’s level, or tap − and + for fine adjustments. Rapid taps combine into one change. The range, ceiling and step come from the room or its linked amplifier. Only you control volume, not the DJ agent. On the web, tap the album cover for track details and the list icon for the queue. **Ask about this track** answers without changing playback. **Conversation** opens the full exchange. Use the three dots beside the title to change rooms, edit your listening profile, reload the app, or end a session.

The heart shows where **Like** and **Unlike** apply, on Linux and in the browser. With a direct connection, it shows the current track’s status in **Roon** Favorites (choose a profile in **Library**, Ctrl+L, if asked) or shared **LMS** Favorites for local tracks. A confirmed change also updates DJ. If the service can’t confirm a change, refresh before trying again.

**DJ** means local feedback only. This includes bridge connections, Roon without a writable library, and LMS streams. DJ remembers the title, artist and album across rooms and can share likes with the model. **Next** skips the track. Skipping, disliking, clearing feedback and clearing history never remove a favorite from your music service.

Say or type **“Move playback to hqp”** to take the current queue to another Roon room, or move between two Music Assistant rooms. Use the room’s name and pause any playback there first. The bridge must support queue transfer. DJ keeps the conversation and follows the set only after the first room stops playing and the same recording is playing in the new room. Choosing a room manually just changes which room you control.

Between two Lyrion (LMS) rooms, try **“Move playback to Kitchen”**, **“Copy this queue to Kitchen”** or **“Swap queues with Kitchen”**. Start from a playing or paused queue. DJ follows your music after a verified move or swap. Copy leaves DJ and the original queue where they are. Swap needs music in both rooms.

If Kitchen already has a queue, even a paused one, DJ asks first. Reply **“Yes”** or **“No”** within 90 seconds. The answer applies only to that request and the queue DJ checked. You can also say **“Copy this to Kitchen and overwrite its queue”**. If the queue changes or the connection drops, check both rooms before asking again. DJ won’t retry the change.

When a request depends on the room, DJ can read that room’s notes from UHC, such as equipment, acoustic treatment or favorite styles. Notes used by DJ can reach OpenAI. DJ can’t change them, and they stay separate from your personal profile.

**Shape my DJ** is optional. Open Profile (Ctrl+P) or the web player menu → Listening profile. Pick styles and artists, choose how far to explore, and flag what to avoid. Skip any step. Artist suggestions include the current artist, the pinned room’s listening history when available, and examples from your picks. Playback is not a vote. Only your selections and additions enter the preview. Review before saving, or discard. **Save & draft set** puts an editable request in the prompt without starting music. Reopen the guide to revise choices, or undo a save in your profile.

The app stores the profile and revisions, room, bridge address and controller session locally under the application data directory. Protect this directory like a credential. ChatGPT sign-in uses a separate Codex home there. The profile, conversation context, music requests and tool results can reach OpenAI. The bundled skill is `src/DJ.md`; the app supplies its JSON turn context and a room-scoped MCP proxy. Guided setup reads room artists from UHC without calling a model or changing playback.
