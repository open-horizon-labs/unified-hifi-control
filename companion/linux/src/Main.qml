import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Basic as Basic
import QtQuick.Controls.Material
import QtQuick.Layouts
import QtQuick.Shapes
import QtQuick.Window

ApplicationWindow {
    id: win

    flags: Qt.Tool | Qt.FramelessWindowHint | Qt.WindowStaysOnTopHint
    minimumWidth: Math.min(340, Screen.width - 16)
    // A Wayland configure can replace the initial height while the room loads.
    // Keep the final row reachable as panels and playback arrive asynchronously.
    readonly property int deckHeight: Math.min(Math.ceil(deck.implicitHeight) + 2 * deck.anchors.margins, Screen.height - 80, 760)
    minimumHeight: Math.min(deckHeight, 440)
    width: Math.min(560, Screen.width - 32)
    height: deckHeight
    onDeckHeightChanged: Qt.callLater(fitDeck)
    function fitDeck() {
        if (visible && deckHeight > 0)
            height = deckHeight
    }
    x: Screen.virtualX + Math.round((Screen.width - width) / 2)
    y: Screen.virtualY + Math.round((Screen.height - height) / 2)
    visible: true
    title: "HiPhi DJ"
    // HiPhi's own canvas and accent (iPhone build 10); light or dark and the
    // corner radius still follow the desktop live.
    color: theme.canvas

    Material.theme: theme.light ? Material.Light : Material.Dark
    Material.accent: accent
    Material.background: color
    Material.foreground: ink

    readonly property bool rightToLeft: Qt.application.layoutDirection === Qt.RightToLeft
    readonly property color accent: theme.brand
    readonly property color accentInk: theme.brandForeground
    readonly property color ink: theme.ink
    readonly property color quietInk: Qt.tint(ink, Qt.rgba(color.r, color.g, color.b, 0.24))
    readonly property color surface: tint(0.055)
    readonly property color hoverSurface: tint(0.105)
    readonly property color rule: tint(0.19)
    readonly property int corner: theme.radius
    readonly property int smallCorner: Math.min(4, corner)
    readonly property bool narrow: width < 460
    readonly property int coverSize: Math.min(168, Math.round(width * 0.31))

    // The shared HiPhi engine on this computer, or the bridge when one is set.
    readonly property var dj: backend.companion
    readonly property bool canOpenHqp: localRunning && backend.hqp.paired
    onCanOpenHqpChanged: {
        if (!canOpenHqp) {
            if (panel === "hqp")
                backOrHide()
            backStack = backStack.filter(name => name !== "hqp")
        }
    }
    readonly property bool localMode: dj.local
    readonly property bool localRunning: dj.running
    readonly property var roon: dj.connection
    readonly property string direct: localMode && roon.state === "authorizing" && roon.directID ? roon.direct ?? "" : ""
    readonly property bool authorizing: localMode && roon.state === "authorizing" && !direct
    readonly property bool connected: localMode || backend.url !== ""
    readonly property bool chat: backend.signedIn
    readonly property bool roonRoom: backend.zoneId.startsWith("roon:")
    readonly property string roomName: zoneIndex >= 0 ? String(backend.zones[zoneIndex].name || "") : ""
    readonly property bool roomAvailable: ready && (!localMode || localRunning)
    readonly property bool canSearch: roomAvailable && track.canSearch === true
    readonly property bool canReadQueue: roomAvailable && track.canReadQueue === true
    readonly property bool canCue: localRunning && canSearch && track.canQueue === true
    readonly property bool canMix: localRunning && canSearch
    readonly property bool canRate: localRunning && backend.canRate && !interviewing
    readonly property bool canBrowse: localRunning && ready && roonRoom
    readonly property bool canOpenProfile: localMode || backend.agentAvailable || backend.profile !== ""
    readonly property bool canSubmitModel: roomAvailable && chat && !interviewing
    readonly property bool canSubmitSearch: canSearch && !dj.busy && dj.confirmation === "" && !interviewing
    property bool cuePending: false
    property string djMessage: ""

    readonly property var track: backend.track
    readonly property string trackRevision: backend.trackRevision
    readonly property bool hasTrack: Boolean(track.title || track.artist || track.album || track.art)
    // The player stamps each authoritative sample, including play/pause and seek.
    // Unrelated map updates and the passage of time don't replace that sample.
    readonly property real duration: Number(track.duration) > 0 ? Number(track.duration) : 0
    readonly property double sampledAt: Number(track.positionAt) || 0
    readonly property bool hasPosition: sampledAt > 0 && typeof track.position === "number"
    readonly property bool canSeek: hasPosition && duration > 0 && track.canSeek === true && !interviewing
    property double now: Date.now()
    readonly property real position: hasPosition ? Math.max(0, Math.min(duration > 0 ? duration : Number.MAX_VALUE,
        track.position + (playing ? Math.max(0, now - sampledAt) / 1000 : 0))) : 0
    onTrackRevisionChanged: {
        feedbackMenu?.close()
        keyboardSeek?.stop()
    }
    onCanRateChanged: if (!canRate) feedbackMenu?.close()
    onHasTrackChanged: if (!hasTrack && panel === "details") backOrHide()
    readonly property int zoneIndex: {
        const zones = backend.zones
        for (let i = 0; i < zones.length; ++i) {
            if (zones[i].id === backend.zoneId)
                return i
        }
        return -1
    }
    // Setup never waits for a ChatGPT sign-in: a pinned room is enough to listen.
    readonly property bool ready: zoneIndex >= 0
    onReadyChanged: if (ready && commandView && !zonePicker?.activeFocus) Qt.callLater(focusCurrent)
    readonly property bool commandView: panel === "" || panel === "conversation"
    readonly property bool stageView: commandView || panel === "details"
    readonly property bool showInterviewOffer: canSubmitModel && !backend.interviewed && !backend.active
    readonly property bool interviewing: backend.interviewMode
    readonly property var taste: backend.tasteStep
    readonly property int tasteIndex: taste.index ?? -1
    readonly property bool answered: Boolean(taste.answered || tasteEntry.text.trim())
    onTasteIndexChanged: {
        if (!tasteEntry) return
        tasteEntry.clear()
        tasteScroll.contentY = 0
    }
    onInterviewingChanged: {
        if (interviewing) {
            openPanel("taste")
        } else if (panel === "taste") {
            backOrHide()
        }
    }
    readonly property string trackSeed: String(track.album || track.title || track.artist || "")
    readonly property bool playing: String(track.state || "").toLowerCase() === "playing"
    readonly property int setupStep: ready ? 2 : !connected || authorizing ? 0 : 1
    // The wash behind the header leans toward the record on the deck.
    property color washTone: toned(hasTrack && stageView ? trackSeed : "", theme.light ? 0.7 : 0.4, 1)
    Behavior on washTone { ColorAnimation { duration: 420; easing.type: Easing.OutCubic } }

    property string panel: ""
    property var backStack: []
    // Settings drafts can outlive a visit to the Players panel.
    readonly property var panelFiles: ({
        details: "TrackPanel.qml", library: "LibraryPanel.qml",
        search: "SearchPanel.qml", history: "HistoryPanel.qml", diagnostics: "DiagnosticsPanel.qml",
        queue: "QueuePanel.qml", hqp: "HqpPanel.qml"
    })
    readonly property bool filePanel: panel === "network" || panelFiles[panel] !== undefined
    property string trackTab: "info"
    property string searchQuery: ""
    property bool searchMix: false
    readonly property string roomId: backend.zoneId
    onRoomIdChanged: {
        searchQuery = ""
        searchMix = false
        feedbackMenu?.close()
    }
    onPanelChanged: {
        if (panel === "network") {
            if (!networkLoader.item)
                networkLoader.setSource(Qt.resolvedUrl("NetworkPanel.qml"), { host: win })
        } else {
            networkLoader.item?.leavePanel()
        }
        const file = panelFiles[panel]
        if (file)
            detailLoader.setSource(Qt.resolvedUrl(file), { host: win })
        else
            detailLoader.source = ""
    }
    readonly property string currentProfile: backend.profile
    readonly property string currentUrl: backend.url
    property string savedProfile: ""
    property string profileDraft: ""
    property string savedUrl: ""
    property string urlDraft: ""
    readonly property bool profileDirty: profileDraft !== savedProfile

    function tint(strength: real): color {
        return Qt.tint(color, Qt.rgba(ink.r, ink.g, ink.b, strength))
    }

    function hashOf(text: string): real {
        let h = 2166136261
        for (let i = 0; i < text.length; ++i) {
            h ^= text.charCodeAt(i)
            h = Math.imul(h, 16777619)
        }
        return h >>> 0
    }

    // Every record gets its own hue, kept near the HiPhi accent so it never fights the palette.
    function hueFor(seed: string): real {
        const base = accent.hslHue >= 0 ? accent.hslHue : 0.56
        if (seed === "")
            return base
        return (base + ((hashOf(seed) % 9) - 4) * 0.03 + 1) % 1
    }

    function toned(seed: string, lightness: real, strength: real): color {
        const saturation = Math.max(0.3, Math.min(0.6, accent.hslSaturation)) * strength
        return Qt.hsla(hueFor(seed), Math.min(0.7, saturation), lightness, 1)
    }

    function initialOf(seed: string): string {
        const text = seed.trim()
        return text === "" ? "" : String.fromCodePoint(text.codePointAt(0)).toUpperCase()
    }

    function suggest(text: string) {
        prompt.text = text
        prompt.forceActiveFocus()
        prompt.cursorPosition = prompt.length
    }

    function focusCurrent() {
        if (!visible)
            return
        if (commandView) {
            if (prompt.visible)
                prompt.forceActiveFocus()
            else if (zonePicker.visible && zonePicker.enabled)
                zonePicker.forceActiveFocus()
            else if (findPlayers.visible)
                findPlayers.forceActiveFocus()
            else if (retryApproval.visible && retryApproval.enabled)
                retryApproval.forceActiveFocus()
            else
                settingsButton.forceActiveFocus()
        } else if (panel === "taste")
            tasteNext.forceActiveFocus()
        else if (panel === "profile")
            profileEditor.forceActiveFocus()
        else if (panel === "settings")
            playersButton.forceActiveFocus()
        else if (filePanel && panelLoader.panel && typeof panelLoader.panel.focusFirst === "function")
            panelLoader.panel.focusFirst()
        else
            panelBack.forceActiveFocus()
    }

    function showWindow() {
        show()
        raise()
        requestActivate()
    }

    function summon() {
        backStack = interviewing ? [""] : []
        panel = interviewing ? "taste" : ""
        showWindow()
        Qt.callLater(focusCurrent)
    }

    function voiceRequest() {
        backend.toggleVoice()
        Qt.callLater(focusCurrent)
    }

    function showProfile() {
        showWindow()
        openPanel("profile")
    }

    function settings() {
        showWindow()
        openPanel("settings")
    }

    function openPanel(name: string) {
        if ((interviewing && name !== "taste") || (name === "hqp" && !canOpenHqp))
            return
        if (panel !== name) {
            const previous = backStack.lastIndexOf(name)
            backStack = previous >= 0 ? backStack.slice(0, previous) : backStack.concat(panel)
            panel = name
        }
        Qt.callLater(focusCurrent)
    }

    function backOrHide() {
        if (interviewing) {
            backend.answerTaste(tasteIndex > 0 ? "back" : "discard")
            return
        }
        if (panel === "") {
            hide()
            return
        }
        panel = backStack[backStack.length - 1] ?? ""
        backStack = backStack.slice(0, -1)
        Qt.callLater(focusCurrent)
    }

    function togglePanel(name: string) {
        if (panel === name)
            backOrHide()
        else
            openPanel(name)
    }

    function syncProfile() {
        // Asynchronous profile updates must not replace a draft the user is editing.
        if (profileDraft === savedProfile)
            profileDraft = currentProfile
        savedProfile = currentProfile
    }

    function syncUrl() {
        if (urlDraft === savedUrl)
            urlDraft = currentUrl
        savedUrl = currentUrl
    }

    function connectBridge() {
        const address = bridgeUrl.text.trim()
        if (backend.busy || address === "")
            return
        const previous = currentUrl
        urlDraft = address
        backend.connectBridge(address, bridgeToken.text)
        if (currentUrl !== previous)
            urlDraft = currentUrl
        bridgeToken.clear()
    }

    // Explicit HQPlayer requests open its separate controls. Signed-out music
    // requests and Ctrl+Enter still preview tracks without playing anything.
    function submitPrompt(preview: bool) {
        const text = prompt.text.trim()
        if (text === "")
            return
        if (preview) {
            if (!openSearch(text, false))
                return
        } else if (!chat) {
            if (!(canOpenHqp && backend.routeHqpRequest(text)) && !openSearch(text, false))
                return
        } else if (!canSubmitModel || !backend.send(text)) {
            return
        }
        prompt.clear()
        if (panel === "")
            prompt.forceActiveFocus()
    }

    // Opens Search (or Mix) for the pinned room. A query starts the preview
    // right away; nothing plays until a track is chosen there.
    function openSearch(query: string, mix: bool): bool {
        if (!canSearch || interviewing || (mix && !canMix))
            return false
        const term = query.trim()
        if (mix || term !== "") {
            if (!canSubmitSearch)
                return false
            searchQuery = term
            searchMix = mix
            dj.search(term, mix)
        }
        showWindow()
        openPanel("search")
        return true
    }

    function cue(action: string) {
        if (!roomAvailable || !localRunning || dj.busy || interviewing
                || (action === "accept" ? dj.confirmation === "" : !canCue || dj.confirmation !== ""))
            return
        dj.cue(action, [], "")
        cuePending = dj.busy
    }

    function endSet() {
        if (localRunning)
            dj.cue("end", [], "")
    }

    function showTrack(tab: string) {
        if (!hasTrack || interviewing)
            return
        trackTab = tab
        if (panel === "details") {
            Qt.callLater(focusCurrent)
            return
        }
        showWindow()
        openPanel("details")
    }

    function seekTo(seconds: real, revision: string): bool {
        if (!canSeek || revision !== trackRevision)
            return false
        return backend.seek(Math.max(0, Math.min(duration, seconds)), revision)
    }

    function clock(seconds: real): string {
        const whole = Math.max(0, Math.floor(seconds))
        const hours = Math.floor(whole / 3600)
        const minutes = Math.floor(whole / 60) % 60
        const rest = String(whole % 60).padStart(2, "0")
        return hours > 0 ? hours + ":" + String(minutes).padStart(2, "0") + ":" + rest : minutes + ":" + rest
    }

    function refreshRooms() {
        if (localMode)
            dj.refresh()
        else
            backend.refresh()
    }

    function startInterview() {
        if (profileDirty) {
            showProfile()
            return
        }
        backend.interview()
    }

    function saveTaste(draft: bool) {
        const request = taste.starter
        if (backend.answerTaste("save") && draft) {
            summon()
            suggest(request)
        }
    }

    function skipInterview() {
        backend.skip()
    }

    function toggleDetails() {
        if (panel === "details")
            backOrHide()
        else
            showTrack("info")
    }

    Component.onCompleted: {
        syncProfile()
        syncUrl()
        if (interviewing) openPanel("taste")
        Qt.callLater(focusCurrent)
    }
    onClosing: event => {
        if (backend.recording)
            backend.cancel()
        if (panel === "network")
            networkLoader.item?.leavePanel()
        event.accepted = false
        hide()
    }

    onCurrentProfileChanged: syncProfile()
    onCurrentUrlChanged: syncUrl()

    Timer {
        interval: 500
        repeat: true
        running: win.visible && win.playing && (win.hasPosition || win.panel === "details")
        onRunningChanged: if (running) win.now = Date.now()
        onTriggered: win.now = Date.now()
    }

    Connections {
        target: backend
        function onHqpRequested() {
            win.showWindow()
            win.openPanel("hqp")
        }
    }
    Connections {
        target: win.dj
        function onBusyChanged() {
            if (!win.dj.busy)
                win.cuePending = false
        }
        function onMessage(text) {
            win.djMessage = text
            djMessageTimeout.restart()
        }
    }
    Timer {
        id: djMessageTimeout
        interval: 9000
        onTriggered: win.djMessage = ""
    }

    Shortcut {
        sequence: "Escape"
        enabled: !zonePicker.popup.visible && !feedbackMenu.visible
            && !(win.panel === "hqp" && panelLoader.panel?.openChoice)
        onActivated: backend.recording ? backend.cancel() : win.backOrHide()
    }
    Shortcut {
        sequence: "Ctrl+Shift+J"
        autoRepeat: false
        enabled: win.canSubmitModel && (!backend.busy || backend.recording)
        onActivated: win.voiceRequest()
    }
    onVisibleChanged: if (!visible && backend.recording) backend.cancel()
    Shortcut { sequence: "Ctrl+P"; onActivated: win.showProfile() }
    Shortcut { sequence: "Ctrl+,"; onActivated: win.settings() }
    Shortcut { sequence: "F1"; onActivated: win.togglePanel("shortcuts") }
    Shortcut {
        sequences: ["Ctrl+Return", "Ctrl+Enter"]
        enabled: win.commandView && win.canSubmitSearch
        onActivated: win.submitPrompt(true)
    }
    Shortcut {
        sequence: "Ctrl+F"
        enabled: win.canSearch && !win.interviewing
        onActivated: win.openSearch(win.commandView && win.canSubmitSearch ? prompt.text : "", false)
    }
    Shortcut {
        sequence: "Ctrl+L"
        enabled: win.canBrowse && !win.interviewing
        onActivated: { win.showWindow(); win.openPanel("library") }
    }
    Shortcut {
        sequence: "Ctrl+H"
        enabled: win.localRunning && !win.interviewing
        onActivated: { win.showWindow(); win.openPanel("history") }
    }
    Shortcut { sequence: "Ctrl+I"; enabled: win.hasTrack && !win.interviewing; onActivated: win.showTrack("info") }
    Shortcut { sequence: "Ctrl+Shift+L"; enabled: win.hasTrack && !win.interviewing; onActivated: win.showTrack("lyrics") }
    Shortcut {
        sequence: "Ctrl+Shift+A"
        enabled: win.hasTrack && backend.agentAvailable && !win.interviewing
        onActivated: win.showTrack("ask")
    }
    Shortcut {
        sequence: "Ctrl+Shift+U"
        enabled: win.canReadQueue && !win.interviewing
        onActivated: { win.showWindow(); win.openPanel("queue") }
    }
    Shortcut {
        sequence: "Ctrl+Shift+Q"
        enabled: win.canOpenHqp && !win.interviewing
        onActivated: { win.showWindow(); win.togglePanel("hqp") }
    }
    Shortcut {
        sequence: "Ctrl+Shift+N"
        enabled: !win.interviewing
        onActivated: { win.showWindow(); win.openPanel("network") }
    }
    Shortcut {
        sequence: "Ctrl+Shift+D"
        enabled: !win.interviewing
        onActivated: { win.showWindow(); win.openPanel("diagnostics") }
    }
    Shortcut {
        sequence: "Ctrl+Shift+P"
        enabled: backend.transportAction !== "" && !win.interviewing && win.panel !== "hqp"
        onActivated: backend.transport(backend.transportAction)
    }
    Shortcut {
        sequence: "Alt+Right"
        enabled: backend.canNext && win.panel !== "hqp"
        onActivated: backend.nextTrack(backend.trackRevision)
    }
    Shortcut {
        sequence: "Alt+Left"
        enabled: backend.canPrevious && win.panel !== "hqp"
        onActivated: backend.previousTrack(backend.trackRevision)
    }
    Shortcut {
        sequence: "Alt+Up"
        enabled: Boolean(levelRow.control.revision) && !win.interviewing && win.panel !== "hqp"
        onActivated: levelRow.nudge(1)
    }
    Shortcut {
        sequence: "Alt+Down"
        enabled: Boolean(levelRow.control.revision) && !win.interviewing && win.panel !== "hqp"
        onActivated: levelRow.nudge(-1)
    }
    Shortcut {
        sequence: "Alt+Shift+Right"
        enabled: win.canSeek && win.panel !== "hqp"
        onActivated: win.seekTo(win.position + 10, win.trackRevision)
    }
    Shortcut {
        sequence: "Alt+Shift+Left"
        enabled: win.canSeek && win.panel !== "hqp"
        onActivated: win.seekTo(win.position - 10, win.trackRevision)
    }

    component Copy: Label {
        color: win.ink
        font.pixelSize: 13
        textFormat: Text.PlainText
        wrapMode: Text.Wrap
    }

    component MutedCopy: Copy {
        color: win.quietInk
        font.pixelSize: 12
    }

    component Heading: Copy {
        font.pixelSize: 17
        font.weight: Font.DemiBold
    }

    component Display: Copy {
        font.pixelSize: 24
        font.weight: Font.DemiBold
        font.letterSpacing: -0.3
        lineHeight: 1.04
        maximumLineCount: 2
        elide: Text.ElideRight
    }

    component Glyph: Shape {
        id: glyph
        property string drawing
        property color stroke: win.quietInk
        property color fill: "transparent"
        implicitWidth: 16
        implicitHeight: 16
        Accessible.ignored: true

        ShapePath {
            strokeColor: glyph.stroke
            strokeWidth: 1.4
            fillColor: glyph.fill
            capStyle: ShapePath.RoundCap
            joinStyle: ShapePath.RoundJoin
            PathSvg { path: glyph.drawing }
        }
    }

    component DeckButton: Basic.Button {
        id: button
        property bool primary: false
        property bool quiet: false
        implicitHeight: 32
        horizontalPadding: 11
        verticalPadding: 4
        hoverEnabled: true
        font.pixelSize: 12
        font.weight: Font.DemiBold

        background: Rectangle {
            radius: win.corner
            color: button.primary && button.enabled
                ? (button.down || button.hovered ? Qt.tint(win.accent, Qt.rgba(
                    win.accentInk.r, win.accentInk.g, win.accentInk.b, 0.12))
                    : win.accent)
                : button.down || button.hovered ? win.hoverSurface
                : button.quiet ? "transparent" : win.surface
            border.color: button.visualFocus ? (button.primary && button.enabled
                ? win.accentInk : win.accent) : "transparent"
        }

        contentItem: Copy {
            text: button.text
            font: button.font
            color: button.primary && button.enabled ? win.accentInk : win.ink
            opacity: button.enabled ? 1 : 0.55
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
            wrapMode: Text.NoWrap
            elide: Text.ElideRight
        }
    }

    component IconButton: DeckButton {
        id: iconButton
        property string drawing
        quiet: true
        implicitWidth: 32
        padding: 0

        contentItem: Item {
            Glyph {
                anchors.centerIn: parent
                drawing: iconButton.drawing
                stroke: iconButton.hovered || iconButton.visualFocus ? win.ink : win.quietInk
            }
        }
        ToolTip.visible: hovered
        ToolTip.delay: 550
        ToolTip.text: text
    }

    component DeckField: Basic.TextField {
        id: field
        implicitHeight: 38
        leftPadding: 10
        rightPadding: 10
        color: win.ink
        placeholderTextColor: win.quietInk
        selectionColor: win.accent
        selectedTextColor: win.accentInk
        selectByMouse: true
        font.pixelSize: 14

        background: Rectangle {
            radius: win.corner
            color: win.surface
            border.color: field.activeFocus ? win.accent : win.rule
        }
    }

    // Three bars that dance while a record plays; absent whenever nothing moves.
    component Equalizer: Row {
        id: equalizer
        spacing: 2
        height: 12
        Accessible.ignored: true

        Repeater {
            model: [380, 520, 450]
            delegate: Rectangle {
                id: bar
                required property int modelData
                property real level: 0.3
                anchors.bottom: parent.bottom
                width: 3
                height: 3 + level * 9
                radius: 1
                color: win.accent

                SequentialAnimation {
                    running: equalizer.visible && win.visible
                    loops: Animation.Infinite
                    NumberAnimation { target: bar; property: "level"; to: 1; duration: bar.modelData; easing.type: Easing.InOutSine }
                    NumberAnimation { target: bar; property: "level"; to: 0.15; duration: bar.modelData; easing.type: Easing.InOutSine }
                }
            }
        }
    }

    // The cover. Real artwork wins; without it, a record in a sleeve whose colour belongs to the album.
    component Sleeve: Item {
        id: sleeve
        property string seed: ""
        property string art: ""
        property bool spinning: false
        property real popScale: 1
        property real hoverScale: 1
        readonly property bool artReady: cover.status === Image.Ready
        property real armAngle: spinning ? 0 : -30
        property color paper: win.toned(seed, theme.light ? 0.86 : 0.2, 1)
        readonly property color vinyl: Qt.hsla(win.hueFor(seed), 0.2, 0.055, 1)
        readonly property color label: win.toned(seed, theme.light ? 0.5 : 0.6, 1.15)
        readonly property color ornament: win.toned(seed, theme.light ? 0.36 : 0.7, 0.9)
        readonly property color armColor: Qt.rgba(win.ink.r, win.ink.g, win.ink.b, 0.78)

        implicitWidth: win.coverSize
        implicitHeight: win.coverSize
        scale: popScale * hoverScale
        Accessible.ignored: true
        Behavior on hoverScale { NumberAnimation { duration: 180; easing.type: Easing.OutCubic } }
        Behavior on armAngle { NumberAnimation { duration: 750; easing.type: Easing.OutCubic } }
        Behavior on paper { ColorAnimation { duration: 350 } }

        function pop() {
            popAnimation.restart()
        }

        NumberAnimation {
            id: popAnimation
            target: sleeve
            property: "popScale"
            from: 0.955
            to: 1
            duration: 420
            easing.type: Easing.OutCubic
        }

        Repeater {
            model: [{ g: 12, a: 0.05, dy: 10 }, { g: 6, a: 0.07, dy: 6 }, { g: 1, a: 0.12, dy: 2 }]
            delegate: Rectangle {
                required property var modelData
                x: -modelData.g
                y: modelData.dy - modelData.g
                width: sleeve.width + 2 * modelData.g
                height: sleeve.height + 2 * modelData.g
                radius: modelData.g
                color: Qt.rgba(0, 0, 0, modelData.a * (theme.light ? 0.6 : 1))
            }
        }

        Rectangle {
            id: board
            anchors.fill: parent
            color: sleeve.paper
        }

        Copy {
            x: sleeve.width * 0.075
            y: sleeve.height * 0.04
            text: win.initialOf(sleeve.seed)
            color: sleeve.ornament
            font.pixelSize: Math.round(sleeve.height * 0.2)
            font.weight: Font.DemiBold
            wrapMode: Text.NoWrap
            visible: text !== ""
        }

        Item {
            id: disc
            width: sleeve.width * 0.76
            height: width
            x: sleeve.width * 0.08
            y: sleeve.height * 0.2

            Item {
                id: platter
                anchors.fill: parent

                Rectangle {
                    anchors.fill: parent
                    radius: width / 2
                    color: sleeve.vinyl
                }
                Repeater {
                    model: 5
                    delegate: Rectangle {
                        required property int index
                        anchors.centerIn: parent
                        width: platter.width * (0.94 - index * 0.1)
                        height: width
                        radius: width / 2
                        color: "transparent"
                        border.color: Qt.rgba(1, 1, 1, index % 2 === 0 ? 0.07 : 0.04)
                    }
                }
                Rectangle {
                    anchors.centerIn: parent
                    width: platter.width * 0.34
                    height: width
                    radius: width / 2
                    color: sleeve.label

                    Rectangle {
                        anchors.horizontalCenter: parent.horizontalCenter
                        anchors.top: parent.top
                        anchors.topMargin: parent.height * 0.12
                        width: 2
                        height: parent.height * 0.18
                        radius: 1
                        color: Qt.rgba(0, 0, 0, 0.45)
                    }
                    Rectangle {
                        anchors.centerIn: parent
                        width: parent.width * 0.14
                        height: width
                        radius: width / 2
                        color: sleeve.vinyl
                    }
                }

                RotationAnimator on rotation {
                    from: 0
                    to: 360
                    duration: 22000
                    loops: Animation.Infinite
                    running: sleeve.spinning && !sleeve.artReady && win.visible
                }
            }

            Shape {
                anchors.fill: parent
                ShapePath {
                    strokeColor: "transparent"
                    fillGradient: ConicalGradient {
                        centerX: disc.width / 2
                        centerY: disc.height / 2
                        angle: 24
                        GradientStop { position: 0.0; color: Qt.rgba(1, 1, 1, 0) }
                        GradientStop { position: 0.07; color: Qt.rgba(1, 1, 1, 0.13) }
                        GradientStop { position: 0.15; color: Qt.rgba(1, 1, 1, 0) }
                        GradientStop { position: 0.5; color: Qt.rgba(1, 1, 1, 0) }
                        GradientStop { position: 0.57; color: Qt.rgba(1, 1, 1, 0.1) }
                        GradientStop { position: 0.65; color: Qt.rgba(1, 1, 1, 0) }
                        GradientStop { position: 1.0; color: Qt.rgba(1, 1, 1, 0) }
                    }
                    PathAngleArc {
                        centerX: disc.width / 2
                        centerY: disc.height / 2
                        radiusX: disc.width / 2
                        radiusY: disc.height / 2
                        startAngle: 0
                        sweepAngle: 360
                    }
                }
            }
        }

        // The tonearm waits off the record and sets its needle down when music moves.
        Shape {
            anchors.fill: parent
            transform: Rotation {
                origin.x: sleeve.width * 0.88
                origin.y: sleeve.height * 0.12
                angle: sleeve.armAngle
            }

            ShapePath {
                strokeColor: sleeve.armColor
                strokeWidth: 2
                fillColor: "transparent"
                capStyle: ShapePath.RoundCap
                joinStyle: ShapePath.RoundJoin
                startX: sleeve.width * 0.88
                startY: sleeve.height * 0.12
                PathLine { x: sleeve.width * 0.69; y: sleeve.height * 0.64 }
                PathLine { x: sleeve.width * 0.64; y: sleeve.height * 0.7 }
            }
            ShapePath {
                strokeColor: "transparent"
                fillColor: sleeve.armColor
                PathAngleArc {
                    centerX: sleeve.width * 0.88
                    centerY: sleeve.height * 0.12
                    radiusX: 4.5
                    radiusY: 4.5
                    startAngle: 0
                    sweepAngle: 360
                }
            }
        }

        Image {
            id: cover
            anchors.fill: parent
            source: sleeve.art
            sourceSize: Qt.size(360, 360)
            fillMode: Image.PreserveAspectCrop
            asynchronous: true
            opacity: status === Image.Ready ? 1 : 0
            Behavior on opacity { NumberAnimation { duration: 320; easing.type: Easing.OutCubic } }
        }

        Rectangle {
            anchors.fill: parent
            color: "transparent"
            border.color: Qt.rgba(win.ink.r, win.ink.g, win.ink.b, 0.14)
        }
    }

    Item {
        anchors.fill: parent
        LayoutMirroring.enabled: win.rightToLeft
        LayoutMirroring.childrenInherit: true

        Rectangle {
            anchors.top: parent.top
            anchors.left: parent.left
            anchors.right: parent.right
            height: 230
            gradient: Gradient {
                GradientStop { position: 0; color: Qt.rgba(win.washTone.r, win.washTone.g, win.washTone.b, theme.light ? 0.3 : 0.26) }
                GradientStop { position: 1; color: Qt.rgba(win.washTone.r, win.washTone.g, win.washTone.b, 0) }
            }
        }

        Rectangle {
            anchors.fill: parent
            color: "transparent"
            border.color: win.rule
            radius: win.corner
        }

        ColumnLayout {
            id: deck
            anchors.fill: parent
            anchors.margins: win.narrow ? 12 : 16
            spacing: win.narrow ? 10 : 14

            RowLayout {
                Layout.fillWidth: true
                spacing: 6

                Image {
                    Layout.preferredWidth: 22
                    Layout.preferredHeight: 22
                    source: "qrc:/hiphidj.png"
                    sourceSize: Qt.size(44, 44)
                    Accessible.ignored: true
                }
                Copy {
                    Layout.fillWidth: true
                    Layout.leftMargin: 2
                    text: win.title
                    Layout.minimumWidth: 0
                    // At compact widths keep the dial and the window drag area.
                    opacity: truncated ? 0 : 1
                    DragHandler {
                        target: null
                        onActiveChanged: if (active) win.startSystemMove()
                    }
                    color: win.quietInk
                    font.pixelSize: 12
                    font.weight: Font.DemiBold
                    font.capitalization: Font.AllUppercase
                    font.letterSpacing: 1.2
                    elide: Text.ElideRight
                    wrapMode: Text.NoWrap
                }

                DeckComboBox {
                    id: zonePicker
                    host: win
                    menuWidth: Math.max(width, Math.min(244, win.width - 2 * deck.anchors.margins))
                    menuTopMargin: deck.anchors.margins + parent.y + y + height + 4
                    visible: win.stageView || win.panel === "settings"
                    Layout.minimumWidth: 0
                    Layout.preferredWidth: Math.min(214, win.width * 0.36)
                    implicitHeight: 32
                    model: backend.zones
                    textRole: "name"
                    valueRole: "id"
                    currentIndex: win.zoneIndex
                    enabled: count > 0 && !backend.busy
                    displayText: currentIndex >= 0 ? currentText
                        : count > 0 ? qsTr("Pin a room") : qsTr("No rooms yet")
                    Accessible.name: qsTr("Pinned room")
                    Accessible.description: qsTr("DJ, controls and search all use the pinned room")
                    Material.roundedScale: theme.radius
                    leftPadding: mirrored ? 25 : 8
                    rightPadding: mirrored ? 8 : 25
                    topPadding: 0
                    bottomPadding: 0
                    onActivated: index => backend.selectZone(valueAt(index))

                    background: Rectangle {
                        radius: win.corner
                        color: zonePicker.hovered || zonePicker.down ? win.hoverSurface : win.surface
                        border.color: zonePicker.down || zonePicker.visualFocus || (zonePicker.count > 0 && win.zoneIndex < 0)
                            ? win.accent : win.rule
                    }
                    contentItem: RowLayout {
                        spacing: 5
                        Glyph {
                            Layout.alignment: Qt.AlignVCenter
                            implicitWidth: 14
                            implicitHeight: 14
                            drawing: "M5.5 2 H10.5 L9.5 6.5 L11.5 9 H4.5 L6.5 6.5 Z M8 9 V14"
                            stroke: win.zoneIndex >= 0 ? win.accent : win.quietInk
                            fill: win.zoneIndex >= 0 ? win.accent : "transparent"
                        }
                        Copy {
                            Layout.fillWidth: true
                            Layout.minimumWidth: 0
                            text: zonePicker.displayText
                            color: zonePicker.currentIndex >= 0 ? win.ink : win.quietInk
                            font.pixelSize: 12
                            font.weight: zonePicker.currentIndex >= 0 ? Font.DemiBold : Font.Normal
                            elide: Text.ElideRight
                            wrapMode: Text.NoWrap
                            verticalAlignment: Text.AlignVCenter
                        }
                    }
                    indicator: Glyph {
                        x: zonePicker.mirrored ? 5 : zonePicker.width - width - 5
                        y: Math.round((zonePicker.height - height) / 2)
                        drawing: zonePicker.down ? "M4.5 10 L8 6.5 L11.5 10" : "M4.5 6.5 L8 10 L11.5 6.5"
                    }
                }

                IconButton {
                    objectName: "searchButton"
                    visible: !win.interviewing && win.canSearch
                    text: qsTr("Search music (Ctrl+F)")
                    Accessible.name: qsTr("Search music")
                    drawing: "M11 7 A4 4 0 1 1 3 7 A4 4 0 1 1 11 7 M10 10 L14 14"
                    onClicked: win.panel === "search" ? win.backOrHide() : win.openSearch("", false)
                }
                IconButton {
                    objectName: "libraryButton"
                    visible: !win.interviewing && win.canBrowse
                    text: qsTr("Library (Ctrl+L)")
                    Accessible.name: qsTr("Library")
                    drawing: "M2.5 2.5 V13.5 M5.5 2.5 V13.5 M8.5 3 L12.5 13"
                    onClicked: win.togglePanel("library")
                }
                IconButton {
                    visible: !win.interviewing && win.canOpenProfile
                    text: qsTr("Profile")
                    drawing: "M10.5 5 A2.5 2.5 0 1 1 5.5 5 A2.5 2.5 0 1 1 10.5 5 M3 13.5 C3 9 13 9 13 13.5"
                    onClicked: win.showProfile()
                }
                IconButton {
                    id: settingsButton
                    visible: !win.interviewing
                    text: qsTr("Settings")
                    drawing: "M2 4 H7 M11 4 H14 M2 8 H10 M13 8 H14 M2 12 H4 M7 12 H14 M8 2.5 V5.5 M11 6.5 V9.5 M5 10.5 V13.5"
                    onClicked: win.settings()
                }
            }

            Item {
                id: stageHost
                Layout.fillWidth: true
                // Shrinks the cover, never the controls, when the screen is short.
                Layout.preferredHeight: !win.hasTrack ? Math.max(168, emptyStage.implicitHeight)
                    : win.panel === "details" ? Math.min(win.coverSize, 112) : Math.max(win.coverSize, 130)
                Layout.minimumHeight: win.hasTrack ? Math.min(96, Layout.preferredHeight) : emptyStage.implicitHeight
                visible: (win.stageView && win.hasTrack) || (win.panel === "" && !win.hasTrack)
                transform: Translate { id: stageShift }
                readonly property int cover: Math.max(0, Math.min(win.coverSize, Math.round(height)))

                ParallelAnimation {
                    id: reveal
                    NumberAnimation { target: stageHost; property: "opacity"; from: 0; to: 1; duration: 260; easing.type: Easing.OutCubic }
                    NumberAnimation { target: stageShift; property: "y"; from: 10; to: 0; duration: 360; easing.type: Easing.OutCubic }
                }
                Connections {
                    target: win
                    function onVisibleChanged() {
                        if (win.visible)
                            reveal.restart()
                    }
                }

                Basic.AbstractButton {
                    id: nowPlaying
                    anchors.fill: parent
                    visible: win.stageView && win.hasTrack
                    padding: 0
                    hoverEnabled: true
                    Accessible.name: win.panel === "details"
                        ? qsTr("Hide details for %1").arg(win.track.title || qsTr("this track"))
                        : qsTr("Show details for %1").arg(win.track.title || qsTr("this track"))
                    Accessible.description: [win.track.artist, win.track.album].filter(Boolean).join(", ")
                    onClicked: win.toggleDetails()

                    readonly property string trackKey: [win.track.title, win.track.artist, win.track.album, win.track.art].join("\u001f")
                    onTrackKeyChanged: {
                        if (!visible)
                            return
                        nowSleeve.pop()
                        trackIn.restart()
                    }

                    background: Rectangle {
                        anchors.fill: parent
                        anchors.margins: -8
                        color: nowPlaying.hovered || nowPlaying.down || win.panel === "details"
                            ? win.tint(0.04) : "transparent"
                        border.color: nowPlaying.visualFocus ? win.accent : "transparent"
                        radius: win.corner
                    }

                    contentItem: RowLayout {
                        spacing: win.narrow ? 14 : 20

                        Sleeve {
                            id: nowSleeve
                            implicitWidth: stageHost.cover
                            implicitHeight: stageHost.cover
                            Layout.preferredWidth: stageHost.cover
                            Layout.preferredHeight: stageHost.cover
                            Layout.alignment: Qt.AlignTop
                            seed: win.trackSeed
                            art: win.stageView ? (win.track.art || "") : ""
                            spinning: win.playing || backend.busy || win.dj.busy
                            hoverScale: nowPlaying.hovered ? 1.015 : 1
                        }

                        ColumnLayout {
                            id: nowText
                            Layout.fillWidth: true
                            Layout.fillHeight: true
                            spacing: 4
                            transform: Translate { id: nowShift }

                            ParallelAnimation {
                                id: trackIn
                                NumberAnimation { target: nowText; property: "opacity"; from: 0; to: 1; duration: 320; easing.type: Easing.OutCubic }
                                NumberAnimation { target: nowShift; property: "y"; from: 8; to: 0; duration: 380; easing.type: Easing.OutCubic }
                            }

                            RowLayout {
                                spacing: 7
                                visible: stateText.text !== ""

                                Equalizer { visible: win.playing }
                                MutedCopy {
                                    id: stateText
                                    Layout.fillWidth: true
                                    text: win.track.state || ""
                                    font.pixelSize: 11
                                    font.weight: Font.DemiBold
                                    font.capitalization: Font.AllUppercase
                                    font.letterSpacing: 1.2
                                    elide: Text.ElideRight
                                    wrapMode: Text.NoWrap
                                }
                            }
                            Display {
                                Layout.fillWidth: true
                                Layout.topMargin: 4
                                text: win.track.title || qsTr("Current track")
                                maximumLineCount: stageHost.height < 150 ? 1 : 2
                            }
                            Copy {
                                Layout.fillWidth: true
                                visible: text !== ""
                                text: win.track.artist || ""
                                font.pixelSize: 15
                                font.weight: Font.Medium
                                elide: Text.ElideRight
                                wrapMode: Text.NoWrap
                            }
                            MutedCopy {
                                Layout.fillWidth: true
                                visible: text !== "" && stageHost.height >= 120
                                text: win.track.album || ""
                                font.pixelSize: 13
                                font.italic: true
                                elide: Text.ElideRight
                                wrapMode: Text.NoWrap
                            }

                            Item { Layout.fillHeight: true }

                            // Straight to a tab of the track panel, as on iPhone.
                            RowLayout {
                                spacing: 2
                                Layout.leftMargin: -8
                                Repeater {
                                    model: backend.agentAvailable ? ["info", "lyrics", "ask"] : ["info", "lyrics"]
                                    delegate: DeckButton {
                                        required property string modelData
                                        readonly property bool current: win.panel === "details" && win.trackTab === modelData
                                        objectName: "trackLink-" + modelData
                                        quiet: !current
                                        implicitHeight: 28
                                        horizontalPadding: 8
                                        font.weight: current ? Font.DemiBold : Font.Medium
                                        text: modelData === "info" ? qsTr("Info")
                                            : modelData === "lyrics" ? qsTr("Lyrics") : qsTr("Ask")
                                        Accessible.name: modelData === "info" ? qsTr("Track info")
                                            : modelData === "lyrics" ? qsTr("Lyrics") : qsTr("Ask about this track")
                                        Accessible.checkable: true
                                        Accessible.checked: current
                                        onClicked: win.showTrack(modelData)
                                    }
                                }
                            }
                        }
                    }
                }

                RowLayout {
                    id: emptyStage
                    anchors.fill: parent
                    visible: win.panel === "" && !win.hasTrack
                    spacing: 20

                    Sleeve {
                        visible: !win.narrow
                        Layout.preferredWidth: win.coverSize
                        Layout.preferredHeight: win.coverSize
                        Layout.alignment: Qt.AlignTop
                        seed: ""
                        spinning: backend.busy || win.dj.busy || (win.connected && zonePicker.count === 0)
                    }

                    ColumnLayout {
                        Layout.fillWidth: true
                        Layout.fillHeight: true
                        spacing: 8

                        Row {
                            spacing: 4
                            visible: win.setupStep < 2
                            Accessible.ignored: true

                            Repeater {
                                model: 3
                                delegate: Rectangle {
                                    required property int index
                                    width: 26
                                    height: 3
                                    radius: 1.5
                                    color: index <= win.setupStep ? win.accent : win.rule
                                    opacity: index < win.setupStep ? 0.5 : 1
                                }
                            }
                        }
                        Display {
                            Layout.fillWidth: true
                            Layout.topMargin: 2
                            font.pixelSize: 26
                            text: win.authorizing && !win.ready ? qsTr("Authorize in Roon")
                                : !win.connected ? qsTr("Play music on your network")
                                : zonePicker.count === 0 ? qsTr("Looking for rooms")
                                : win.zoneIndex < 0 ? qsTr("Pin a room")
                                : qsTr("Nothing playing")
                        }
                        Copy {
                            objectName: "setupHint"
                            Layout.fillWidth: true
                            color: win.quietInk
                            text: win.authorizing && !win.ready
                                ? qsTr("In Roon on %1, open Settings → Extensions and enable %2. You can approve it from any Roon app.")
                                    .arg(win.roon.serverName || win.roon.name || qsTr("your server"))
                                    .arg(win.roon.extensionName || "HiPhi DJ")
                                : !win.connected
                                ? qsTr("HiPhi plays Roon, Lyrion, Music Assistant, HQPlayer, OpenHome and UPnP players directly. No account or server needed.")
                                : zonePicker.count === 0
                                ? (win.direct === "available" || win.direct === "unavailable"
                                    ? qsTr("Open Players & network for Roon connection options while you wait for approval.")
                                    : win.direct === "connecting" ? qsTr("Connecting directly to %1…").arg(win.roon.serverName)
                                    : !win.localMode ? qsTr("No rooms found. Check the bridge address and reconnect in Settings.")
                                    : win.roon.state === "connected" ? qsTr("Roon is authorized. Enable a zone in Roon under Settings → Audio.")
                                    : win.localRunning ? qsTr("Rooms appear here as your players answer.")
                                    : win.dj.busy ? qsTr("Starting HiPhi on this computer…")
                                    : qsTr("Local players are stopped. Refresh rooms to reconnect."))
                                : win.zoneIndex < 0 ? qsTr("Choose where to listen from the room menu above. DJ, controls and search all use that room.")
                                : win.chat ? qsTr("Ask for an album, an artist or a mood. Nothing plays until you send or choose.")
                                : win.canCue ? qsTr("Search, mix from your history or let HiPhi surprise you. Nothing plays until you choose.")
                                : win.canSearch ? qsTr("Search for tracks, then choose what to play.")
                                : qsTr("Start playing in your room’s music app to see what’s on here.")
                        }
                        Flow {
                            Layout.fillWidth: true
                            Layout.topMargin: 4
                            visible: !win.ready && (!win.connected || win.authorizing || zonePicker.count === 0)
                            spacing: 6

                            DeckButton {
                                id: findPlayers
                                objectName: "findPlayers"
                                visible: !win.authorizing
                                primary: !win.connected
                                text: win.connected ? qsTr("Players & network") : qsTr("Find players")
                                onClicked: win.openPanel("network")
                            }
                            DeckButton {
                                id: retryApproval
                                visible: win.authorizing
                                primary: true
                                text: qsTr("Request approval again")
                                enabled: !win.dj.busy
                                onClicked: win.dj.retryApproval()
                            }
                            DeckButton {
                                visible: win.authorizing
                                text: qsTr("Players & network")
                                onClicked: win.openPanel("network")
                            }
                            DeckButton {
                                visible: !win.connected
                                text: qsTr("Use a bridge")
                                onClicked: win.settings()
                            }
                            DeckButton {
                                visible: win.localMode && !win.authorizing && zonePicker.count === 0
                                text: qsTr("Refresh rooms")
                                enabled: !backend.busy && !win.dj.busy
                                onClicked: win.refreshRooms()
                            }
                        }
                        DeckButton {
                            visible: win.ready && !win.chat && backend.agentAvailable
                            Layout.topMargin: 2
                            quiet: true
                            horizontalPadding: 0
                            text: qsTr("Sign in for free-form requests")
                            Accessible.description: qsTr("Opens Settings to sign in with ChatGPT for typed and spoken requests")
                            onClicked: win.settings()
                        }
                        Flow {
                            Layout.fillWidth: true
                            Layout.topMargin: 4
                            visible: win.ready && win.chat
                            spacing: 6

                            Repeater {
                                model: [
                                    qsTr("Warm jazz tonight"),
                                    qsTr("Long-drive album"),
                                    qsTr("Start a late-night soul set")
                                ]
                                delegate: DeckButton {
                                    required property string modelData
                                    text: modelData
                                    font.weight: Font.Medium
                                    enabled: !backend.busy
                                    onClicked: win.suggest(modelData)
                                }
                            }
                        }
                        Item { Layout.fillHeight: true }
                    }
                }
            }

            // Where the record is. Draggable when the room can seek, a quiet
            // progress line when it can't.
            RowLayout {
                id: seekRow
                Layout.fillWidth: true
                spacing: 8
                visible: win.stageView && win.hasTrack && win.duration > 0 && win.hasPosition

                MutedCopy {
                    Layout.minimumWidth: 38
                    horizontalAlignment: Text.AlignRight
                    wrapMode: Text.NoWrap
                    font.pixelSize: 11
                    text: win.clock(seek.pressed ? seek.value : win.position)
                }
                Basic.Slider {
                    id: seek
                    objectName: "seekSlider"
                    Layout.fillWidth: true
                    Layout.minimumWidth: 60
                    implicitHeight: 24
                    padding: 2
                    from: 0
                    to: Math.max(1, win.duration)
                    stepSize: 5
                    enabled: win.canSeek
                    Accessible.name: qsTr("Track position")
                    Accessible.description: enabled ? "" : qsTr("This room can't seek")
                    property bool movedByUser: false
                    property string gestureRevision: ""
                    property real gestureTarget: 0
                    Binding on value {
                        when: !seek.pressed && !keyboardSeek.running
                        value: win.position
                        restoreMode: Binding.RestoreNone
                    }
                    onPressedChanged: {
                        if (pressed) {
                            keyboardSeek.stop()
                            gestureRevision = win.trackRevision
                            movedByUser = false
                        } else if (movedByUser) {
                            win.seekTo(gestureTarget, gestureRevision)
                            movedByUser = false
                        }
                    }
                    onMoved: {
                        if (pressed) {
                            gestureTarget = value
                            movedByUser = true
                        } else {
                            keyboardSeek.target = value
                            keyboardSeek.revision = win.trackRevision
                            keyboardSeek.restart()
                        }
                    }
                    Timer {
                        id: keyboardSeek
                        interval: 380
                        property real target: 0
                        property string revision: ""
                        onTriggered: win.seekTo(target, revision)
                    }
                    background: Rectangle {
                        x: seek.leftPadding
                        width: seek.availableWidth
                        height: seek.hovered || seek.pressed ? 5 : 3
                        radius: height / 2
                        anchors.verticalCenter: parent.verticalCenter
                        color: win.rule
                        Rectangle {
                            height: parent.height
                            width: parent.width * seek.visualPosition
                            x: seek.mirrored ? parent.width - width : 0
                            color: seek.enabled ? win.accent : win.quietInk
                            radius: height / 2
                        }
                    }
                    handle: Rectangle {
                        visible: seek.enabled
                        x: seek.leftPadding + seek.visualPosition * (seek.availableWidth - width)
                        anchors.verticalCenter: parent.verticalCenter
                        width: seek.pressed || seek.hovered || seek.visualFocus ? 13 : 9
                        height: width
                        radius: width / 2
                        color: seek.pressed ? win.ink : win.accent
                        border.color: seek.visualFocus ? win.ink : "transparent"
                        border.width: 2
                        Behavior on width { NumberAnimation { duration: 120 } }
                    }
                }
                MutedCopy {
                    Layout.minimumWidth: 38
                    wrapMode: Text.NoWrap
                    font.pixelSize: 11
                    text: win.clock(win.duration)
                }
            }

            RowLayout {
                id: transportRow
                Layout.fillWidth: true
                spacing: 6
                visible: win.stageView && (win.hasTrack || win.canReadQueue || win.canOpenHqp || backend.transportAction !== "")

                // Equal side groups keep the play cluster centred.
                RowLayout {
                    Layout.fillWidth: true
                    Layout.preferredWidth: 1
                    Layout.minimumWidth: 0
                    spacing: 4
                    DeckButton {
                        id: likeButton
                        objectName: "likeTrack"
                        Layout.minimumWidth: 36
                        Layout.preferredWidth: win.narrow ? 36 : 140
                        Layout.maximumWidth: win.narrow ? 36 : 150
                        readonly property bool compact: width < 122
                        horizontalPadding: compact ? 0 : 10
                        verticalPadding: compact ? 1 : 4
                        readonly property bool liked: backend.liked
                        readonly property string target: backend.likeProvider || "DJ"
                        property string pressedRevision: ""
                        property bool desired: false
                        visible: backend.canRate
                        enabled: backend.canLike
                        text: backend.likePending ? qsTr("Checking %1…").arg(target)
                            : backend.likeError !== "" ? qsTr("%1 Favorites").arg(target)
                            : (liked ? qsTr("Unlike in %1") : qsTr("Like in %1")).arg(target)
                        Accessible.name: text
                        Accessible.description: backend.likeError || (target === "Roon"
                            ? qsTr("Changes your Roon Favorites and DJ likes.")
                            : target === "LMS" ? qsTr("Changes shared LMS Favorites and your DJ likes.")
                            : qsTr("Only changes DJ likes on this computer."))
                        Accessible.checkable: true
                        Accessible.checked: liked
                        ToolTip.visible: hovered
                        ToolTip.delay: 550
                        ToolTip.text: Accessible.description
                        onPressed: {
                            pressedRevision = backend.likeRevision
                            desired = !liked
                        }
                        onClicked: backend.setLiked(desired, pressedRevision)
                        contentItem: GridLayout {
                            columns: likeButton.compact ? 1 : 2
                            rowSpacing: 0
                            columnSpacing: 6
                            Glyph {
                                Layout.alignment: Qt.AlignCenter
                                drawing: "M8 13.5 C3.5 10.5 2 8 2 6 A3 3 0 0 1 8 5 A3 3 0 0 1 14 6 C14 8 12.5 10.5 8 13.5 Z"
                                stroke: likeButton.liked ? win.accent : win.ink
                                fill: likeButton.liked ? win.accent : "transparent"
                                opacity: likeButton.enabled ? 1 : 0.55
                            }
                            Copy {
                                Layout.fillWidth: true
                                Layout.minimumWidth: 0
                                text: likeButton.compact ? likeButton.target : likeButton.text
                                font.pixelSize: likeButton.compact ? 10 : likeButton.font.pixelSize
                                font.weight: likeButton.font.weight
                                opacity: likeButton.enabled ? 1 : 0.55
                                horizontalAlignment: likeButton.compact ? Text.AlignHCenter : Text.AlignLeft
                                verticalAlignment: Text.AlignVCenter
                                elide: Text.ElideRight
                                wrapMode: Text.NoWrap
                            }
                        }
                    }
                    IconButton {
                        id: feedbackButton
                        objectName: "feedbackMenu"
                        visible: win.canRate
                        text: qsTr("More feedback")
                        Accessible.name: text
                        Accessible.description: qsTr("Saved on this computer. Doesn't change your library.")
                        drawing: "M3 8.5 V13.5 H5 V8.5 Z M5 8.5 L8 3 C9.5 3 9.8 4 9.5 5.5 L9 7.5 H12.5 C13.6 7.5 14 8.4 13.7 9.3 L12.6 12.6 C12.4 13.2 11.9 13.5 11.3 13.5 H5"
                        onClicked: {
                            feedbackMenu.revision = win.trackRevision
                            feedbackMenu.open()
                        }

                        Menu {
                            id: feedbackMenu
                            y: feedbackButton.height
                            background: Rectangle {
                                color: win.color
                                border.color: win.rule
                                radius: win.smallCorner
                            }
                            property string revision: ""
                            function rate(vote) {
                                if (win.canRate && revision === win.trackRevision)
                                    backend.rate(vote, revision)
                            }

                            MenuItem {
                                text: qsTr("Dislike")
                                onTriggered: feedbackMenu.rate("dislike")
                            }
                            MenuItem {
                                text: qsTr("Mark as skipped")
                                onTriggered: feedbackMenu.rate("skip")
                            }
                            MenuItem {
                                text: qsTr("Clear feedback")
                                onTriggered: feedbackMenu.rate("clear")
                            }
                        }
                    }
                    Item { Layout.fillWidth: true }
                }

                IconButton {
                    objectName: "previousTrack"
                    quiet: false
                    visible: backend.canPrevious
                    text: qsTr("Previous track (Alt+Left)")
                    Accessible.name: qsTr("Previous track")
                    drawing: "M12.5 3.5 L6 8 L12.5 12.5 Z M3.5 3.5 V12.5"
                    onClicked: backend.previousTrack(backend.trackRevision)
                }
                IconButton {
                    id: transportToggle
                    objectName: "transportToggle"
                    readonly property string command: backend.transportAction
                    primary: true
                    quiet: false
                    implicitWidth: 46
                    implicitHeight: 36
                    visible: command !== ""
                    text: command === "pause" ? qsTr("Pause") : qsTr("Play")
                    Accessible.name: text
                    drawing: command === "pause" ? "M5.5 3.5 V12.5 M10.5 3.5 V12.5" : "M5.5 3 L12.5 8 L5.5 13 Z"
                    onClicked: backend.transport(command)
                    contentItem: Item {
                        Glyph {
                            anchors.centerIn: parent
                            drawing: transportToggle.drawing
                            stroke: transportToggle.enabled ? win.accentInk : win.quietInk
                            fill: transportToggle.command === "pause" ? "transparent"
                                : transportToggle.enabled ? win.accentInk : "transparent"
                        }
                    }
                }
                IconButton {
                    objectName: "nextTrack"
                    quiet: false
                    visible: backend.canNext
                    text: qsTr("Next track (Alt+Right)")
                    Accessible.name: qsTr("Next track")
                    drawing: "M3.5 3.5 L10 8 L3.5 12.5 Z M12.5 3.5 V12.5"
                    onClicked: backend.nextTrack(backend.trackRevision)
                }

                RowLayout {
                    Layout.fillWidth: true
                    Layout.preferredWidth: 1
                    Layout.minimumWidth: 0
                    spacing: 4
                    Item { Layout.fillWidth: true }
                    IconButton {
                        objectName: "hqpButton"
                        visible: win.canOpenHqp
                        text: qsTr("HQPlayer (Ctrl+Shift+Q)")
                        Accessible.name: qsTr("HQPlayer")
                        drawing: "M2.5 8 H4.5 L6 4 L8.5 12 L11 5 L12.5 8 H14"
                        onClicked: win.togglePanel("hqp")
                    }
                    IconButton {
                        objectName: "queueButton"
                        visible: win.canReadQueue
                        text: qsTr("Queue (Ctrl+Shift+U)")
                        Accessible.name: qsTr("Queue")
                        drawing: "M2.5 4 H13.5 M2.5 8 H13.5 M2.5 12 H9.5"
                        onClicked: win.togglePanel("queue")
                    }
                }
            }

            MutedCopy {
                visible: transportRow.visible && backend.likeError !== ""
                Layout.fillWidth: true
                text: backend.likeError
                maximumLineCount: 2
                elide: Text.ElideRight
                ToolTip.visible: errorHover.hovered && truncated
                ToolTip.text: text
                HoverHandler { id: errorHover }
            }

            RowLayout {
                id: levelRow
                readonly property var control: backend.volume
                Layout.fillWidth: true
                spacing: 6
                visible: win.commandView && Boolean(control.revision)

                function nudge(direction) {
                    const next = control.value + direction * control.step
                    backend.setVolume(Math.min(control.max, Math.max(control.min, next)), control.revision)
                }

                IconButton {
                    objectName: "volumeDown"
                    text: qsTr("Volume down")
                    drawing: "M2.5 8 L13.5 8"
                    quiet: false
                    enabled: levelRow.control.value > level.from
                    autoRepeat: true
                    autoRepeatInterval: 95
                    onClicked: levelRow.nudge(-1)
                }
                Basic.Slider {
                    id: level
                    objectName: "volumeSlider"
                    Layout.fillWidth: true
                    Layout.minimumWidth: 50
                    implicitHeight: 34
                    Accessible.name: qsTr("Volume")
                    from: levelRow.control.min ?? 0
                    to: levelRow.control.max ?? 1
                    stepSize: levelRow.control.step ?? 1
                    snapMode: Slider.SnapAlways
                    padding: 3
                    property string gesture: ""
                    property bool movedByUser: false
                    Binding on value {
                        when: !level.pressed
                        value: levelRow.control.value ?? 0
                        restoreMode: Binding.RestoreNone
                    }
                    onPressedChanged: {
                        if (pressed) {
                            gesture = levelRow.control.revision
                            movedByUser = false
                        } else if (movedByUser) {
                            backend.setVolume(value, gesture)
                            movedByUser = false
                        }
                    }
                    onMoved: {
                        if (pressed) movedByUser = true
                        else backend.setVolume(value, levelRow.control.revision)
                    }
                    background: Rectangle {
                        x: level.leftPadding + level.handle.width / 2
                        width: level.availableWidth - level.handle.width
                        height: 4
                        radius: 2
                        anchors.verticalCenter: parent.verticalCenter
                        color: win.rule
                        Rectangle {
                            height: parent.height
                            width: parent.width * level.position
                            color: win.accent
                            radius: 2
                        }
                    }
                    handle: Rectangle {
                        x: level.leftPadding + level.visualPosition * (level.availableWidth - width)
                        anchors.verticalCenter: parent.verticalCenter
                        width: 16
                        height: width
                        radius: width / 2
                        color: level.pressed ? win.ink : win.accent
                        border.color: level.visualFocus ? win.ink : "transparent"
                        border.width: 2
                    }
                }
                IconButton {
                    objectName: "volumeUp"
                    text: qsTr("Volume up")
                    drawing: "M2.5 8 L13.5 8 M8 2.5 L8 13.5"
                    quiet: false
                    enabled: levelRow.control.value < level.to
                    autoRepeat: true
                    autoRepeatInterval: 95
                    onClicked: levelRow.nudge(1)
                }
                Copy {
                    objectName: "volumeReadout"
                    Layout.minimumWidth: 64
                    horizontalAlignment: Text.AlignRight
                    wrapMode: Text.NoWrap
                    color: level.pressed || levelRow.control.pending ? win.accent : win.ink
                    text: {
                        const language = translator.language
                        const v = levelRow.control
                        const unit = v.scale === "decibel" ? " dB" : v.scale === "percentage" ? "%" : ""
                        const value = level.pressed ? level.value : (v.value ?? 0)
                        const digits = Number.isInteger(value) ? 0 : v.step < 0.1 ? 3 : 1
                        const label = value.toLocaleString(Qt.locale(), "f", digits) + unit
                        return v.is_muted ? qsTr("Muted · %1").arg(label) : label
                    }
                }
            }

            // The shared DJ's state: what it's doing, what it asks before
            // touching the queue, and always a way to stop.
            Rectangle {
                id: direction
                objectName: "djDirection"
                readonly property bool asking: win.localRunning && win.dj.confirmation !== ""
                readonly property bool performing: win.localRunning && win.cuePending
                readonly property bool active: win.localRunning && win.dj.active
                readonly property int previewCount: win.dj.preview.length
                Layout.fillWidth: true
                Layout.preferredHeight: directionColumn.implicitHeight + 20
                visible: win.panel === "" && win.roomAvailable && (performing || active || asking || previewCount > 0)
                color: asking ? Qt.rgba(win.accent.r, win.accent.g, win.accent.b, 0.1) : win.surface
                radius: win.corner
                border.color: asking ? win.accent : win.rule

                ColumnLayout {
                    id: directionColumn
                    anchors.fill: parent
                    anchors.margins: 10
                    anchors.leftMargin: 12
                    spacing: 8

                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 8

                        Rectangle {
                            Layout.preferredWidth: 7
                            Layout.preferredHeight: 7
                            Layout.alignment: Qt.AlignTop
                            Layout.topMargin: 5
                            radius: 3.5
                            color: direction.performing || direction.active ? win.accent : win.quietInk
                            SequentialAnimation on opacity {
                                running: direction.performing && win.visible
                                loops: Animation.Infinite
                                alwaysRunToEnd: true
                                NumberAnimation { to: 0.25; duration: 520; easing.type: Easing.InOutSine }
                                NumberAnimation { to: 1; duration: 520; easing.type: Easing.InOutSine }
                            }
                        }
                        Copy {
                            objectName: "djNotice"
                            Layout.fillWidth: true
                            text: direction.asking ? win.dj.confirmation
                                : win.dj.notice !== "" ? win.dj.notice
                                : direction.performing ? qsTr("Finding music…")
                                : direction.active ? qsTr("The DJ is choosing what plays next.")
                                : qsTr("%n tracks ready to preview", "", direction.previewCount)
                            font.weight: direction.asking ? Font.DemiBold : Font.Normal
                        }
                        DeckButton {
                            objectName: "djStop"
                            visible: (direction.performing || direction.active) && !direction.asking
                            quiet: true
                            text: direction.performing ? qsTr("Cancel") : qsTr("End set")
                            Accessible.description: qsTr("Stops the DJ without changing the queue")
                            onClicked: win.endSet()
                        }
                    }
                    Flow {
                        Layout.fillWidth: true
                        spacing: 6
                        visible: direction.asking || direction.previewCount > 0 || win.dj.diagnostics.length > 0

                        DeckButton {
                            objectName: "djAccept"
                            visible: direction.asking
                            primary: true
                            text: qsTr("Add to end")
                            enabled: !win.dj.busy
                            onClicked: win.cue("accept")
                        }
                        DeckButton {
                            objectName: "djDecline"
                            visible: direction.asking
                            text: qsTr("Cancel")
                            onClicked: win.endSet()
                        }
                        DeckButton {
                            visible: direction.previewCount > 0 && !direction.asking
                            text: qsTr("Review preview")
                            onClicked: win.openPanel("search")
                        }
                        DeckButton {
                            visible: win.dj.diagnostics.length > 0 && !direction.asking
                            quiet: true
                            text: qsTr("DJ diagnostics")
                            onClicked: win.openPanel("diagnostics")
                        }
                    }
                }
            }

            // Direct cues: model-free and available without a sign-in.
            Flow {
                id: cues
                objectName: "djCues"
                Layout.fillWidth: true
                visible: win.panel === "" && (win.canCue || win.canMix)
                spacing: 6

                DeckButton {
                    objectName: "cueSimilar"
                    visible: win.canCue && Boolean(win.track.artist?.trim()) && (!win.playing || win.canReadQueue)
                    text: qsTr("More like this")
                    font.weight: Font.Medium
                    enabled: win.canSubmitSearch
                    Accessible.description: win.playing ? qsTr("Adds similar music to the queue") : qsTr("Starts similar music now")
                    onClicked: win.cue("similar")
                }
                DeckButton {
                    objectName: "cueSurprise"
                    visible: win.canCue
                    text: qsTr("Surprise me")
                    font.weight: Font.Medium
                    enabled: win.canSubmitSearch
                    Accessible.description: win.roonRoom
                        ? qsTr("Picks something from your library you haven't heard lately")
                        : qsTr("Picks something based on your listening history")
                    onClicked: win.cue("surprise")
                }
                DeckButton {
                    objectName: "cueReject"
                    visible: win.canCue && win.trackRevision !== ""
                    text: qsTr("Not this")
                    font.weight: Font.Medium
                    enabled: win.canSubmitSearch
                    Accessible.description: qsTr("Steers away from this track")
                    onClicked: win.cue("reject")
                }
                DeckButton {
                    objectName: "cueMix"
                    visible: win.canMix
                    text: qsTr("Mix from history")
                    font.weight: Font.Medium
                    quiet: true
                    enabled: win.canSubmitSearch
                    onClicked: win.openSearch("", true)
                }
            }

            Rectangle {
                Layout.fillWidth: true
                Layout.preferredHeight: 54
                visible: win.commandView && (win.canSubmitModel || win.canSearch)
                color: win.surface
                radius: win.corner
                border.color: prompt.activeFocus ? win.accent : win.rule

                Item {
                    anchors.left: parent.left
                    anchors.right: parent.right
                    anchors.bottom: parent.bottom
                    anchors.leftMargin: win.corner + 2
                    anchors.rightMargin: win.corner + 2
                    anchors.bottomMargin: 1
                    height: 2
                    clip: true
                    visible: backend.busy

                    Rectangle {
                        id: busySweep
                        width: parent.width * 0.3
                        height: parent.height
                        radius: 1
                        color: win.accent

                        NumberAnimation on x {
                            from: -busySweep.width
                            to: busySweep.parent.width
                            duration: 1100
                            loops: Animation.Infinite
                            running: backend.busy && win.visible
                        }
                    }
                }

                RowLayout {
                    anchors.fill: parent
                    anchors.leftMargin: win.narrow ? 8 : 14
                    anchors.rightMargin: 9
                    spacing: win.narrow ? 4 : 8

                    Glyph {
                        visible: !win.narrow
                        drawing: "M2.5 4 L6.5 8 L2.5 12 M8.5 12 H13.5"
                        stroke: prompt.activeFocus ? win.accent : win.quietInk
                    }
                    DeckField {
                        id: prompt
                        objectName: "prompt"
                        Layout.fillWidth: true
                        Layout.minimumWidth: 0
                        leftPadding: 4
                        rightPadding: 4
                        font.pixelSize: win.narrow ? 15 : 17
                        placeholderText: win.chat ? qsTr("What should we play?") : qsTr("Search songs, artists or albums")
                        Accessible.name: win.chat ? qsTr("Ask HiPhi DJ") : qsTr("Search music")
                        background: null
                        onAccepted: win.submitPrompt(false)
                    }
                    DeckButton {
                        objectName: "previewRequest"
                        visible: win.chat && win.canSearch && prompt.text.trim() !== ""
                        quiet: true
                        text: qsTr("Preview")
                        enabled: win.canSubmitSearch
                        ToolTip.visible: hovered
                        ToolTip.delay: 550
                        ToolTip.text: qsTr("Show matching tracks without playing (Ctrl+Enter)")
                        onClicked: win.submitPrompt(true)
                    }
                    IconButton {
                        objectName: "voiceButton"
                        visible: win.canSubmitModel
                        enabled: !backend.busy || backend.recording
                        text: backend.recording ? qsTr("Send recording") : qsTr("Voice request (Ctrl+Shift+J)")
                        Accessible.name: text
                        drawing: backend.recording ? "M4 4 H12 V12 H4 Z"
                            : "M6 4 A2 2 0 0 1 10 4 V8 A2 2 0 0 1 6 8 Z M3.5 7.5 A4.5 4.5 0 0 0 12.5 7.5 M8 12 V15"
                        onClicked: win.voiceRequest()
                    }
                    DeckButton {
                        objectName: "sendRequest"
                        text: win.chat ? qsTr("Send") : qsTr("Search")
                        primary: true
                        enabled: prompt.text.trim() !== ""
                            && (win.chat ? win.canSubmitModel && !backend.busy : win.canSubmitSearch)
                        onClicked: win.submitPrompt(false)
                    }
                }
            }

            Rectangle {
                Layout.fillWidth: true
                Layout.preferredHeight: 46
                visible: win.panel === "" && win.showInterviewOffer
                color: win.surface
                radius: win.corner

                RowLayout {
                    anchors.fill: parent
                    anchors.leftMargin: 14
                    anchors.rightMargin: 7
                    spacing: 8

                    MutedCopy {
                        Layout.fillWidth: true
                        text: qsTr("Pick artists and tune discovery.")
                        wrapMode: Text.NoWrap
                        elide: Text.ElideRight
                    }
                    DeckButton {
                        objectName: "startTaste"
                        text: qsTr("Shape my DJ")
                        enabled: !backend.busy
                        onClicked: win.startInterview()
                    }
                    DeckButton {
                        text: qsTr("Skip")
                        quiet: true
                        enabled: !backend.busy
                        onClicked: win.skipInterview()
                    }
                }
            }

            ColumnLayout {
                visible: win.panel === "taste"
                Layout.fillWidth: true
                Layout.fillHeight: true
                spacing: 12

                RowLayout {
                    Layout.fillWidth: true
                    Display {
                        Layout.fillWidth: true
                        Layout.minimumWidth: 0
                        font.pixelSize: win.narrow ? 19 : 22
                        text: win.taste.title || ""
                    }
                    DeckButton {
                        text: qsTr("Discard")
                        quiet: true
                        onClicked: backend.answerTaste("discard")
                    }
                }
                MutedCopy {
                    Layout.fillWidth: true
                    text: win.taste.review ? qsTr("Nothing plays until you send a request.") : win.taste.hint || ""
                }
                Flickable {
                    id: tasteScroll
                    Layout.fillWidth: true
                    Layout.fillHeight: true
                    Layout.preferredHeight: Math.max(110, Math.min(250, tasteBody.implicitHeight + 4))
                    clip: true
                    contentWidth: width
                    contentHeight: tasteBody.implicitHeight
                    boundsBehavior: Flickable.StopAtBounds
                    ScrollBar.vertical: ScrollBar {}

                    ColumnLayout {
                        id: tasteBody
                        width: Math.max(0, tasteScroll.width - 8)
                        spacing: 10
                        Flow {
                            id: choices
                            Layout.fillWidth: true
                            visible: !win.taste.review
                            spacing: 7
                            Repeater {
                                model: win.taste.choices || []
                                delegate: DeckButton {
                                    required property string modelData
                                    required property int index
                                    id: tasteChoice
                                    objectName: "tasteChoice" + index
                                    text: modelData
                                    primary: (win.taste.selected || []).includes(modelData)
                                    Accessible.checkable: true
                                    Accessible.checked: primary
                                    width: win.taste.placeholder ? Math.min(choices.width, implicitWidth) : choices.width
                                    implicitHeight: Math.max(38, contentItem.implicitHeight + 14)
                                    contentItem: Copy {
                                        font.weight: tasteChoice.primary ? Font.DemiBold : Font.Medium
                                        text: tasteChoice.text
                                        horizontalAlignment: Text.AlignHCenter
                                        verticalAlignment: Text.AlignVCenter
                                        color: tasteChoice.primary ? win.accentInk : win.ink
                                    }
                                    onClicked: backend.answerTaste("pick", modelData)
                                }
                            }
                        }
                        Copy {
                            visible: Boolean(win.taste.review)
                            Layout.fillWidth: true
                            lineHeight: 1.35
                            text: win.taste.preview || qsTr("No preferences selected. You can add them later in Profile.")
                        }
                        Copy {
                            visible: Boolean(win.taste.starter)
                            Layout.fillWidth: true
                            color: win.accent
                            text: qsTr("First request: %1").arg(win.taste.starter || "")
                        }
                    }
                }

                RowLayout {
                    visible: Boolean(win.taste.placeholder)
                    Layout.fillWidth: true
                    DeckField {
                        id: tasteEntry
                        objectName: "tasteEntry"
                        Layout.fillWidth: true
                        Layout.minimumWidth: 0
                        placeholderText: win.taste.placeholder || ""
                        Accessible.name: placeholderText
                        onAccepted: if (addTaste.enabled) addTaste.clicked()
                    }
                    DeckButton {
                        id: addTaste
                        text: qsTr("Add")
                        enabled: tasteEntry.text.trim() !== ""
                        onClicked: if (backend.answerTaste("add", tasteEntry.text)) {
                            tasteEntry.clear()
                            Qt.callLater(() => tasteScroll.contentY = Math.max(0, tasteScroll.contentHeight - tasteScroll.height))
                        }
                    }
                }
                MutedCopy {
                    Layout.fillWidth: true
                    visible: backend.status !== ""
                    text: backend.status
                }
                RowLayout {
                    Layout.fillWidth: true
                    spacing: 4
                    DeckButton {
                        text: qsTr("Back")
                        visible: win.tasteIndex > 0
                        quiet: true
                        onClicked: backend.answerTaste("back")
                    }
                    MutedCopy {
                        visible: !win.taste.review
                        text: qsTr("%1 of %2").arg(win.tasteIndex + 1).arg(win.taste.total || 0)
                    }
                    Item { Layout.fillWidth: true }
                    DeckButton {
                        visible: win.answered && win.tasteIndex + 1 < win.taste.total
                        text: qsTr("Review now")
                        quiet: true
                        onClicked: backend.answerTaste("review", tasteEntry.text)
                    }
                    DeckButton {
                        id: tasteNext
                        objectName: "tasteNext"
                        primary: !draftSet.visible
                        text: win.taste.review ? (win.taste.modified ? qsTr("Save profile") : qsTr("Done"))
                            : !win.answered ? qsTr("Skip")
                            : win.tasteIndex + 1 === win.taste.total ? qsTr("Review") : qsTr("Next")
                        onClicked: {
                            if (win.taste.review)
                                win.saveTaste(false)
                            else
                                backend.answerTaste("next", tasteEntry.text)
                        }
                    }
                    DeckButton {
                        id: draftSet
                        objectName: "draftSet"
                        visible: Boolean(win.taste.starter) && prompt.text === "" && win.ready && win.chat
                        primary: true
                        text: win.taste.modified ? qsTr("Save & draft set") : qsTr("Draft set")
                        onClicked: win.saveTaste(true)
                    }
                }
            }
            RowLayout {
                visible: win.panel !== "" && !win.interviewing
                Layout.fillWidth: true
                spacing: 8
                Display {
                    Layout.fillWidth: true
                    font.pixelSize: 20
                    text: {
                        switch (win.panel) {
                        case "settings": return qsTr("Settings")
                        case "profile": return qsTr("Listening profile")
                        case "details": return qsTr("Track details")
                        case "conversation": return qsTr("Conversation")
                        case "shortcuts": return qsTr("Keyboard shortcuts")
                        case "network": return qsTr("Players & network")
                        case "hqp": return qsTr("HQPlayer")
                        case "library": return qsTr("Library")
                        case "search": return win.searchMix ? qsTr("Mix") : qsTr("Search")
                        case "history": return qsTr("Listening history")
                        case "diagnostics": return qsTr("DJ diagnostics")
                        case "queue": return win.roomName ? qsTr("Queue · %1").arg(win.roomName) : qsTr("Queue")
                        default: return ""
                        }
                    }
                    maximumLineCount: 1
                }
                DeckButton {
                    id: panelBack
                    objectName: "panelBack"
                    text: qsTr("Back")
                    onClicked: win.backOrHide()
                }
            }

            Flickable {
                id: drawer
                Layout.fillWidth: true
                Layout.fillHeight: true
                Layout.preferredHeight: Math.min(420, drawerContent.implicitHeight)
                Layout.minimumHeight: Math.min(120, drawerContent.implicitHeight)
                visible: win.panel !== "" && !win.interviewing && !win.filePanel
                contentWidth: width
                contentHeight: drawerContent.implicitHeight
                boundsBehavior: Flickable.StopAtBounds
                clip: true

                ScrollBar.vertical: ScrollBar {}

                function revealLatest() {
                    contentY = win.panel === "conversation" ? Math.max(0, contentHeight - height) : 0
                }
                function revealFocused() {
                    if (!visible)
                        return
                    const item = win.activeFocusItem
                    for (let ancestor = item; ancestor; ancestor = ancestor.parent) {
                        if (ancestor === drawerContent) {
                            const top = contentItem.mapFromItem(item, 0, 0).y
                            const bottom = top + item.height
                            if (top < contentY)
                                contentY = Math.max(0, top - 6)
                            else if (bottom > contentY + height)
                                contentY = Math.min(Math.max(0, contentHeight - height), bottom - height + 6)
                            return
                        }
                    }
                }
                Connections {
                    target: win
                    function onPanelChanged() { Qt.callLater(drawer.revealLatest) }
                    function onActiveFocusItemChanged() { drawer.revealFocused() }
                }
                onContentHeightChanged: {
                    if (win.panel === "conversation")
                        Qt.callLater(revealLatest)
                }

                ColumnLayout {
                    id: drawerContent
                    width: Math.max(0, drawer.width - (drawer.contentHeight > drawer.height ? 10 : 0))
                    spacing: 12

                    ColumnLayout {
                        visible: win.panel === "settings"
                        Layout.fillWidth: true
                        spacing: 9

                        Heading { text: qsTr("Players") }
                        GridLayout {
                            Layout.fillWidth: true
                            columns: win.narrow ? 1 : 2
                            columnSpacing: 8
                            rowSpacing: 6

                            Copy {
                                objectName: "playersStatus"
                                Layout.fillWidth: true
                                Layout.minimumWidth: 0
                                text: win.direct === "ready" ? qsTr("Connected directly to %1").arg(win.roon.serverName)
                                    : win.authorizing || win.direct ? qsTr("Waiting for approval in Roon")
                                    : win.localMode && win.localRunning && win.roon.state === "connected"
                                        ? qsTr("Playing on this network · Roon: %1").arg(win.roon.serverName || win.roon.name || "")
                                    : win.localMode && win.localRunning ? qsTr("Playing on this network")
                                    : win.localMode && win.dj.busy ? qsTr("Starting HiPhi on this computer…")
                                    : win.localMode ? qsTr("Local players are stopped")
                                    : zonePicker.count > 0 ? qsTr("Using the bridge below")
                                    : backend.url !== "" ? qsTr("Bridge configured")
                                    : qsTr("Not connected")
                            }
                            DeckButton {
                                id: playersButton
                                objectName: "playersButton"
                                primary: !win.connected
                                text: win.localMode ? qsTr("Players & network") : qsTr("Find players")
                                onClicked: win.openPanel("network")
                            }
                        }
                        MutedCopy {
                            Layout.fillWidth: true
                            text: qsTr("Roon, Lyrion, Music Assistant, HQPlayer, OpenHome, UPnP and amplifiers connect directly from this computer. No account or separate server needed.")
                        }
                        Flow {
                            Layout.fillWidth: true
                            visible: win.localMode
                            spacing: 6

                            DeckButton {
                                quiet: true
                                text: qsTr("Stop local players")
                                enabled: !win.dj.busy
                                onClicked: win.dj.disconnectLocal()
                            }
                            DeckButton {
                                text: qsTr("Refresh rooms")
                                enabled: !backend.busy && !win.dj.busy
                                onClicked: win.refreshRooms()
                            }
                        }

                        Rectangle {
                            Layout.fillWidth: true
                            Layout.preferredHeight: 1
                            color: win.rule
                        }

                        Heading { text: qsTr("Bridge (optional)") }
                        MutedCopy {
                            Layout.fillWidth: true
                            text: qsTr("Already run Unified Hi-Fi Control elsewhere? Connect to it instead of local players.")
                        }
                        Copy { text: qsTr("Bridge URL") }
                        DeckField {
                            id: bridgeUrl
                            Layout.fillWidth: true
                            text: win.urlDraft
                            placeholderText: "http://bridge.local:8088"
                            inputMethodHints: Qt.ImhUrlCharactersOnly | Qt.ImhNoPredictiveText
                            Accessible.name: qsTr("Bridge URL")
                            onTextEdited: win.urlDraft = text
                            onAccepted: bridgeToken.forceActiveFocus()
                        }
                        Copy { text: qsTr("Bridge token") }
                        DeckField {
                            id: bridgeToken
                            Layout.fillWidth: true
                            echoMode: TextInput.Password
                            inputMethodHints: Qt.ImhSensitiveData | Qt.ImhNoPredictiveText
                            Accessible.name: qsTr("Bridge token")
                            placeholderText: qsTr("One-time controller token, if required")
                            onAccepted: win.connectBridge()
                        }
                        MutedCopy {
                            Layout.fillWidth: true
                            text: qsTr("For the same URL, leave the token blank to keep the saved one.")
                        }
                        RowLayout {
                            Layout.fillWidth: true
                            spacing: 8

                            DeckButton {
                                text: qsTr("Connect")
                                primary: true
                                enabled: !backend.busy && bridgeUrl.text.trim() !== ""
                                onClicked: win.connectBridge()
                            }
                            DeckButton {
                                text: qsTr("Refresh rooms")
                                visible: !win.localMode && zonePicker.count > 0
                                enabled: !backend.busy && !win.dj.busy
                                onClicked: win.refreshRooms()
                            }
                        }

                        Rectangle {
                            Layout.fillWidth: true
                            Layout.preferredHeight: 1
                            color: win.rule
                            visible: backend.agentAvailable || backend.signedIn
                        }

                        Heading {
                            visible: backend.agentAvailable || backend.signedIn
                            text: qsTr("ChatGPT (optional)")
                        }
                        GridLayout {
                            Layout.fillWidth: true
                            visible: backend.agentAvailable || backend.signedIn
                            columns: win.narrow ? 1 : 2
                            columnSpacing: 8
                            rowSpacing: 6

                            Copy {
                                Layout.fillWidth: true
                                Layout.minimumWidth: 0
                                text: backend.signedIn ? qsTr("Signed in to ChatGPT")
                                    : qsTr("Sign in for typed and spoken requests, longer sets and questions about tracks.")
                            }
                            DeckButton {
                                id: signIn
                                primary: !backend.signedIn && win.ready
                                text: backend.signedIn ? qsTr("Sign out") : qsTr("Sign in with ChatGPT")
                                enabled: !backend.busy
                                onClicked: backend.signedIn ? backend.logout() : backend.login()
                            }
                        }
                        MutedCopy {
                            Layout.fillWidth: true
                            visible: backend.agentAvailable || backend.signedIn
                            text: qsTr("An account isn’t needed for playback or the local DJ.")
                        }

                        Rectangle {
                            Layout.fillWidth: true
                            Layout.preferredHeight: 1
                            color: win.rule
                        }

                        Heading { text: qsTr("Listening") }
                        Flow {
                            Layout.fillWidth: true
                            spacing: 6
                            DeckButton {
                                visible: win.canOpenProfile
                                text: qsTr("Listening profile")
                                onClicked: win.openPanel("profile")
                            }
                            DeckButton {
                                visible: win.localRunning
                                text: qsTr("Listening history")
                                onClicked: win.openPanel("history")
                            }
                            DeckButton {
                                text: qsTr("DJ diagnostics")
                                onClicked: win.openPanel("diagnostics")
                            }
                            DeckButton {
                                text: qsTr("Keyboard shortcuts")
                                onClicked: win.openPanel("shortcuts")
                            }
                        }
                    }

                    ColumnLayout {
                        visible: win.panel === "profile"
                        Layout.fillWidth: true
                        spacing: 9

                        RowLayout {
                            Layout.fillWidth: true
                            MutedCopy {
                                Layout.fillWidth: true
                                Layout.minimumWidth: 0
                                text: backend.active ? qsTr("End the set to use guided setup.")
                                    : qsTr("Edit your notes or choose artists, discovery and exclusions.")
                            }
                            DeckButton {
                                text: qsTr("Shape my DJ")
                                enabled: !backend.busy && !backend.active && !win.profileDirty
                                onClicked: win.startInterview()
                            }
                        }
                        ScrollView {
                            Layout.fillWidth: true
                            Layout.preferredHeight: win.narrow ? 120 : 152
                            Layout.minimumWidth: 0
                            contentWidth: availableWidth
                            ScrollBar.horizontal.policy: ScrollBar.AlwaysOff
                            clip: true

                            Basic.TextArea {
                                id: profileEditor
                                objectName: "profileEditor"
                                text: win.profileDraft
                                textFormat: TextEdit.PlainText
                                wrapMode: TextEdit.Wrap
                                placeholderText: qsTr("Your listening preferences")
                                Accessible.name: qsTr("Listening profile")
                                font.pixelSize: 14
                                color: win.ink
                                placeholderTextColor: win.quietInk
                                selectionColor: win.accent
                                selectedTextColor: win.accentInk
                                selectByMouse: true
                                padding: 10
                                onTextChanged: win.profileDraft = text

                                background: Rectangle {
                                    radius: win.corner
                                    color: win.surface
                                    border.color: profileEditor.activeFocus ? win.accent : win.rule
                                }
                            }
                        }
                        RowLayout {
                            Layout.fillWidth: true
                            spacing: 8

                            DeckButton {
                                text: qsTr("Save profile")
                                primary: true
                                enabled: win.profileDirty && !backend.busy
                                onClicked: backend.saveProfile(win.profileDraft)
                            }
                            DeckButton {
                                visible: win.profileDirty
                                text: qsTr("Revert edits")
                                onClicked: win.profileDraft = win.savedProfile
                            }
                            DeckButton {
                                visible: !win.profileDirty && backend.canUndo
                                text: qsTr("Undo last revision")
                                enabled: backend.revisions.length > 0 && !backend.busy
                                onClicked: backend.undo()
                            }
                        }

                        Heading {
                            visible: backend.canUndo
                            text: qsTr("Revision history")
                        }

                        Repeater {
                            model: win.panel === "profile" ? backend.revisions : []
                            delegate: ColumnLayout {
                                required property var modelData
                                Layout.fillWidth: true
                                spacing: 4

                                MutedCopy {
                                    Layout.fillWidth: true
                                    visible: text !== ""
                                    text: modelData.date || ""
                                }
                                Copy {
                                    Layout.fillWidth: true
                                    text: modelData.text || qsTr("Empty profile")
                                }
                            }
                        }
                    }

                    ColumnLayout {
                        Layout.fillWidth: true
                        visible: win.panel === "conversation"
                        spacing: 9

                        Copy {
                            Layout.fillWidth: true
                            text: backend.conversation || (win.chat ? qsTr("No messages yet. Use the prompt to ask the DJ for music.")
                                : qsTr("Sign in with ChatGPT in Settings to talk with the DJ."))
                        }
                        RowLayout {
                            Layout.fillWidth: true
                            visible: backend.active
                            spacing: 8
                            DeckButton {
                                enabled: !backend.busy
                                text: qsTr("End session")
                                onClicked: {
                                    backend.endSession()
                                }
                            }
                        }
                    }

                    GridLayout {
                        Layout.fillWidth: true
                        visible: win.panel === "shortcuts"
                        columns: 2
                        columnSpacing: 16
                        rowSpacing: 10

                        Repeater {
                            model: [
                                "Enter", qsTr("Send the prompt, or search when signed out"),
                                "Ctrl+Enter", qsTr("Preview matching tracks without playing"),
                                "Ctrl+Shift+J", qsTr("Start or send a voice request"),
                                "Esc", qsTr("Go back, then hide the palette"),
                                "Ctrl+Shift+P", qsTr("Play or pause"),
                                "Alt+Left / Alt+Right", qsTr("Previous or next track"),
                                "Alt+Shift+Left / Right", qsTr("Seek back or ahead 10 seconds"),
                                "Alt+Up / Alt+Down", qsTr("Volume up or down"),
                                "Ctrl+F", qsTr("Search music"),
                                "Ctrl+L", qsTr("Open the Roon library"),
                                "Ctrl+Shift+U", qsTr("Show the queue"),
                                "Ctrl+I", qsTr("Track info"),
                                "Ctrl+Shift+L", qsTr("Lyrics"),
                                "Ctrl+Shift+A", qsTr("Ask about this track"),
                                "Ctrl+H", qsTr("Listening history"),
                                "Ctrl+P", qsTr("Open your listening profile"),
                                "Ctrl+Shift+N", qsTr("Players & network"),
                                "Ctrl+Shift+Q", qsTr("Open HQPlayer for the current room"),
                                "Ctrl+Shift+D", qsTr("DJ diagnostics"),
                                "Ctrl+,", qsTr("Open Settings"),
                                "F1", qsTr("Show or hide keyboard shortcuts")
                            ]
                            delegate: Rectangle {
                                id: cell
                                required property int index
                                required property string modelData
                                readonly property bool isKey: index % 2 === 0
                                Layout.fillWidth: !isKey
                                Layout.minimumWidth: 0
                                Layout.maximumWidth: isKey ? Math.floor(drawer.width * 0.42) : Number.POSITIVE_INFINITY
                                Layout.alignment: Qt.AlignVCenter | Qt.AlignLeft
                                implicitWidth: label.implicitWidth + (isKey ? 18 : 0)
                                implicitHeight: label.implicitHeight + (isKey ? 10 : 0)
                                color: isKey ? win.surface : "transparent"
                                radius: win.smallCorner
                                border.color: isKey ? win.rule : "transparent"

                                Copy {
                                    id: label
                                    anchors.left: parent.left
                                    anchors.right: parent.right
                                    anchors.verticalCenter: parent.verticalCenter
                                    anchors.leftMargin: cell.isKey ? 9 : 0
                                    anchors.rightMargin: cell.isKey ? 9 : 0
                                    text: cell.modelData
                                    font.weight: cell.isKey ? Font.DemiBold : Font.Normal
                                    wrapMode: Text.Wrap
                                }
                            }
                        }
                    }
                }
            }

            // Panels in their own files (see panelFiles). Each sets implicitHeight
            // and scrolls inside the height it gets here.
            Item {
                id: panelLoader
                objectName: "panelLoader"
                readonly property var panel: win.panel === "network" ? networkLoader.item : detailLoader.item
                Layout.fillWidth: true
                Layout.fillHeight: true
                Layout.minimumWidth: 0
                Layout.preferredWidth: 0
                Layout.preferredHeight: panel ? Math.min(520, Math.ceil(panel.implicitHeight)) : 0
                Layout.minimumHeight: panel ? Math.min(140, Math.ceil(panel.implicitHeight)) : 0
                visible: win.filePanel && !win.interviewing && panel !== null
                clip: true

                Loader {
                    id: networkLoader
                    anchors.fill: parent
                    visible: win.panel === "network"
                }
                Loader {
                    id: detailLoader
                    anchors.fill: parent
                    visible: win.panel !== "network"
                }
            }

            Flickable {
                id: reply
                objectName: "latestReply"
                Layout.fillWidth: true
                Layout.preferredHeight: Math.min(180, answer.implicitHeight)
                Layout.maximumHeight: 180
                Layout.minimumHeight: Math.min(40, answer.implicitHeight)
                Layout.fillHeight: true
                visible: win.panel === "" && win.ready && !backend.busy && backend.status !== ""
                contentWidth: width
                contentHeight: answer.implicitHeight
                clip: true
                boundsBehavior: Flickable.StopAtBounds
                ScrollBar.vertical: ScrollBar {}
                Copy {
                    id: answer
                    width: reply.width - 12
                    text: backend.status
                    font.pixelSize: 14
                    lineHeight: 1.15
                    onTextChanged: reply.contentY = 0
                }
            }

            RowLayout {
                visible: !win.interviewing
                Layout.fillWidth: true
                spacing: 8

                Rectangle {
                    Layout.preferredWidth: 6
                    Layout.preferredHeight: 6
                    radius: 3
                    color: backend.busy || win.dj.busy ? win.accent : win.quietInk
                }
                MutedCopy {
                    id: statusLine
                    Layout.fillWidth: true
                    maximumLineCount: 2
                    elide: Text.ElideRight
                    property int elapsed: 0
                    Timer {
                        interval: 1000
                        repeat: true
                        running: backend.busy
                        onRunningChanged: statusLine.elapsed = 0
                        onTriggered: statusLine.elapsed++
                    }
                    text: backend.busy ? (backend.status || qsTr("Working…"))
                                         + (elapsed >= 3 ? "  " + elapsed + "s" : "")
                        : win.djMessage !== "" ? win.djMessage
                        : reply.visible ? qsTr("Ready")
                        : backend.status || (win.ready ? qsTr("Ready") : qsTr("Setup needed"))
                    ToolTip.visible: statusHover.hovered && truncated
                    ToolTip.text: text
                    ToolTip.delay: 400
                    HoverHandler { id: statusHover }
                }
                DeckButton {
                    visible: backend.busy
                    quiet: true
                    text: qsTr("Cancel")
                    onClicked: backend.cancel()
                }
                DeckButton {
                    visible: win.chat || backend.conversation !== ""
                    quiet: true
                    text: qsTr("Conversation")
                    onClicked: win.togglePanel("conversation")
                }
                IconButton {
                    text: qsTr("Keyboard shortcuts")
                    drawing: "M3 4 H13 A1 1 0 0 1 14 5 V11 A1 1 0 0 1 13 12 H3 A1 1 0 0 1 2 11 V5 A1 1 0 0 1 3 4 M5 7 H5.1 M8 7 H8.1 M11 7 H11.1 M5.5 9.5 H10.5"
                    onClicked: win.togglePanel("shortcuts")
                }
            }
        }
    }
}
