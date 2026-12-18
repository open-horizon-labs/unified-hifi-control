import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Basic as Basic
import QtQuick.Layouts
import QtQuick.Window

// Track details for the pinned room: facts and credits, lyrics that follow
// the playback position, and questions about the record. Nothing here
// changes playback except tapping a timed lyric line in a seekable room.
Item {
    id: root
    required property var host

    readonly property var track: host.track
    readonly property var lyrics: backend.lyrics
    // Backend republishes the whole map on every change; the list only resets
    // when the lyrics themselves change, so scrolling and following hold.
    readonly property string lyricsKey: [lyrics.text || "", (lyrics.lines || []).length, lyrics.positionMs ?? ""].join("\u001f")
    property var lines: []
    readonly property string lyricText: lyrics.text || ""
    readonly property string attribution: [lyrics.author, lyrics.publisher].filter(Boolean).join(" · ")
    readonly property bool canAsk: backend.agentAvailable
    readonly property string tab: !canAsk && host.trackTab === "ask" ? "info" : host.trackTab
    readonly property string trackRevision: host.trackRevision

    // A bridge can report a position with its lyrics but not with the live track.
    // Freeze that fallback when paused and restart the same clock on resume.
    property var lyricSample: ({ position: -1, at: 0, playing: false })
    readonly property real positionMs: host.hasPosition ? host.position * 1000
        : lyricSample.position < 0 ? -1
        : lyricSample.position + (lyricSample.playing ? Math.max(0, host.now - lyricSample.at) : 0)
    readonly property bool synced: lines.length > 0 && positionMs >= 0
    readonly property int currentLine: synced ? lineAt(positionMs) : -1
    property bool follow: true

    property string asked: ""
    property string answer: ""
    property bool waiting: false
    readonly property bool thinking: waiting && backend.busy

    implicitHeight: tabs.implicitHeight + 12 + (tab === "lyrics" ? lyricsHeight : tab === "ask" ? askColumn.implicitHeight : infoColumn.implicitHeight)
    readonly property real lyricsHeight: synced ? Math.max(160, lyricList.contentHeight + 8)
        : lyricColumn.implicitHeight

    onLyricsKeyChanged: syncLyrics()
    Component.onCompleted: {
        syncLyrics()
        Qt.callLater(readDetails)
    }
    onTrackRevisionChanged: {
        waiting = false
        asked = ""
        answer = ""
        follow = true
        question?.clear()
        if (showSources)
            showSources.checked = false
        if (infoView)
            infoView.contentY = 0
        Qt.callLater(readDetails)
    }
    Connections {
        target: root.host
        function onPlayingChanged() {
            const sample = root.lyricSample
            if (!root.host.hasPosition && sample.position >= 0) {
                const now = Date.now()
                root.lyricSample = {
                    position: sample.position + (sample.playing ? Math.max(0, now - sample.at) : 0),
                    at: now,
                    playing: root.host.playing
                }
            }
        }
    }
    Connections {
        target: root.Window.window
        function onActiveFocusItemChanged() { root.revealFocused() }
    }
    onThinkingChanged: {
        if (!thinking && waiting) {
            answer = backend.status
            waiting = false
        }
    }
    onCurrentLineChanged: if (follow) followLyrics(true)
    onTabChanged: {
        if (tab === "lyrics") {
            follow = true
            Qt.callLater(followLyrics, false)
        }
    }

    function readDetails() {
        if (host.panel === "details" && host.hasTrack)
            backend.details()
    }

    function syncLyrics() {
        lines = lyrics.lines || []
        lyricSample = { position: lyrics.positionMs ?? -1, at: Date.now(), playing: host.playing }
        follow = true
        Qt.callLater(followLyrics, false)
    }

    function revealFocused() {
        const view = tab === "info" ? infoView : tab === "ask" ? askView : synced ? null : plainLyrics
        if (!view || !view.visible)
            return
        const item = root.Window.window?.activeFocusItem
        for (let ancestor = item; ancestor; ancestor = ancestor.parent) {
            if (ancestor === view.contentItem) {
                const top = view.contentItem.mapFromItem(item, 0, 0).y
                const bottom = top + item.height
                if (top < view.contentY)
                    view.contentY = Math.max(0, top - 6)
                else if (bottom > view.contentY + view.height)
                    view.contentY = Math.min(Math.max(0, view.contentHeight - view.height), bottom - view.height + 6)
                return
            }
        }
    }

    function seekLine(index: int) {
        if (index >= 0 && index < lines.length
                && host.seekTo(lines[index].ms / 1000, trackRevision))
            follow = true
    }

    function lineAt(ms: real): int {
        let low = 0, high = lines.length - 1, found = -1
        while (low <= high) {
            const middle = (low + high) >> 1
            if (lines[middle].ms <= ms) {
                found = middle
                low = middle + 1
            } else {
                high = middle - 1
            }
        }
        return found
    }

    function followLyrics(animated: bool) {
        if (!synced || currentLine < 0 || tab !== "lyrics")
            return
        const from = lyricList.contentY
        lyricList.positionViewAtIndex(currentLine, ListView.Center)
        const to = lyricList.contentY
        if (!animated || !root.visible)
            return
        lyricList.contentY = from
        scrollLyrics.to = to
        scrollLyrics.restart()
    }

    function choose(name: string) {
        host.trackTab = name
        Qt.callLater(focusFirst)
    }

    function focusFirst() {
        if (tab === "ask" && question.visible && question.enabled)
            question.forceActiveFocus()
        else
            tabRepeater.itemAt(Math.max(0, tabNames.indexOf(tab)))?.forceActiveFocus()
    }

    function submit() {
        const text = question.text.trim()
        if (text === "" || backend.busy)
            return
        if (backend.ask(text, backend.trackRevision)) {
            asked = text
            answer = ""
            waiting = true
            question.clear()
        }
    }

    function clock(seconds: real): string {
        const whole = Math.max(0, Math.floor(seconds))
        const hours = Math.floor(whole / 3600)
        const minutes = Math.floor(whole / 60) % 60
        const rest = String(whole % 60).padStart(2, "0")
        return hours > 0 ? hours + ":" + String(minutes).padStart(2, "0") + ":" + rest : minutes + ":" + rest
    }

    readonly property var tabNames: canAsk ? ["info", "lyrics", "ask"] : ["info", "lyrics"]

    component Copy: Basic.Label {
        color: root.host.ink
        font.pixelSize: 13
        textFormat: Text.PlainText
        wrapMode: Text.Wrap
    }

    component Selectable: TextEdit {
        color: root.host.ink
        selectionColor: root.host.accent
        selectedTextColor: root.host.accentInk
        font.pixelSize: 14
        textFormat: TextEdit.PlainText
        wrapMode: TextEdit.Wrap
        readOnly: true
        selectByMouse: true
        activeFocusOnTab: true
    }

    component PanelButton: Basic.Button {
        id: button
        property bool primary: false
        property bool selected: false
        implicitHeight: 32
        horizontalPadding: 12
        verticalPadding: 4
        hoverEnabled: true
        font.pixelSize: 12
        font.weight: Font.DemiBold
        ToolTip.visible: hovered && caption.truncated
        ToolTip.text: text
        ToolTip.delay: 550

        background: Rectangle {
            radius: root.host.corner
            color: button.primary && button.enabled ? root.host.accent
                : button.selected ? root.host.hoverSurface
                : button.down || button.hovered ? root.host.hoverSurface : root.host.surface
            border.color: button.visualFocus ? root.host.accent
                : button.selected ? root.host.rule : "transparent"
        }
        contentItem: Basic.Label {
            id: caption
            text: button.text
            font: button.font
            color: button.primary && button.enabled ? root.host.accentInk
                : button.selected ? root.host.accent : root.host.ink
            opacity: button.enabled ? 1 : 0.55
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
            elide: Text.ElideRight
        }
    }

    NumberAnimation {
        id: scrollLyrics
        target: lyricList
        property: "contentY"
        duration: 260
        easing.type: Easing.OutCubic
    }

    ColumnLayout {
        anchors.fill: parent
        spacing: 12

        Flow {
            id: tabs
            Layout.fillWidth: true
            Layout.minimumWidth: 0
            spacing: 6

            Repeater {
                id: tabRepeater
                model: root.tabNames
                delegate: PanelButton {
                    required property string modelData
                    objectName: "trackTab-" + modelData
                    text: modelData === "info" ? qsTr("Info") : modelData === "lyrics" ? qsTr("Lyrics") : qsTr("Ask")
                    selected: root.tab === modelData
                    Accessible.role: Accessible.PageTab
                    Accessible.checkable: true
                    Accessible.checked: selected
                    onClicked: root.choose(modelData)
                }
            }
            PanelButton {
                visible: root.tab !== "ask"
                enabled: !backend.detailsLoading
                width: Math.min(tabs.width, implicitWidth)
                text: root.tab === "lyrics" ? qsTr("Refresh lyrics") : qsTr("Refresh details")
                onClicked: root.readDetails()
            }
        }

        // Info
        Flickable {
            id: infoView
            visible: root.tab === "info"
            Layout.fillWidth: true
            Layout.fillHeight: true
            contentWidth: width
            contentHeight: infoColumn.implicitHeight
            boundsBehavior: Flickable.StopAtBounds
            clip: true
            ScrollBar.vertical: ScrollBar {}

            ColumnLayout {
                id: infoColumn
                width: infoView.width - (infoView.contentHeight > infoView.height ? 10 : 0)
                spacing: 10

                GridLayout {
                    Layout.fillWidth: true
                    columns: 2
                    columnSpacing: 14
                    rowSpacing: 6

                    Repeater {
                        model: {
                            const facts = []
                            if (root.track.album)
                                facts.push(qsTr("Album"), root.track.album)
                            if (root.host.duration > 0)
                                facts.push(qsTr("Duration"), root.clock(root.host.duration))
                            if (root.host.roomName)
                                facts.push(qsTr("Room"), root.host.roomName)
                            return facts
                        }
                        delegate: Copy {
                            required property int index
                            required property string modelData
                            Layout.fillWidth: index % 2 === 1
                            Layout.alignment: Qt.AlignTop
                            text: modelData
                            color: index % 2 === 0 ? root.host.quietInk : root.host.ink
                            font.weight: index % 2 === 0 ? Font.DemiBold : Font.Normal
                        }
                    }
                }
                Rectangle {
                    Layout.fillWidth: true
                    Layout.preferredHeight: 1
                    color: root.host.rule
                    visible: details.visible
                }
                Selectable {
                    id: details
                    Layout.fillWidth: true
                    visible: text !== ""
                    text: backend.detailsText
                }
                Copy {
                    visible: backend.detailsLoading || !backend.detailsText
                    color: root.host.quietInk
                    text: backend.detailsLoading ? qsTr("Reading track details…") : qsTr("No additional details for this track.")
                }
                PanelButton {
                    id: showSources
                    visible: Boolean(backend.detailSources)
                    text: checked ? qsTr("Hide sources") : qsTr("Sources")
                    checkable: true
                }
                Selectable {
                    Layout.fillWidth: true
                    visible: showSources.checked && text !== ""
                    text: backend.detailSources
                    color: root.host.quietInk
                    font.pixelSize: 12
                    wrapMode: TextEdit.WrapAnywhere
                }
                Flow {
                    id: trackSearch
                    Layout.fillWidth: true
                    Layout.minimumWidth: 0
                    Layout.topMargin: 4
                    visible: root.host.canSearch
                    spacing: 6

                    PanelButton {
                        visible: Boolean(root.track.artist?.trim())
                        enabled: root.host.canSubmitSearch
                        width: Math.min(trackSearch.width, implicitWidth)
                        text: qsTr("Search for %1").arg(root.track.artist || "")
                        onClicked: root.host.openSearch(root.track.artist, false)
                    }
                    PanelButton {
                        visible: root.host.canMix && Boolean(root.track.artist?.trim())
                        enabled: root.host.canSubmitSearch
                        width: Math.min(trackSearch.width, implicitWidth)
                        text: qsTr("Mix from this artist")
                        onClicked: root.host.openSearch(root.track.artist, true)
                    }
                    PanelButton {
                        visible: Boolean(root.track.album?.trim())
                        enabled: root.host.canSubmitSearch
                        width: Math.min(trackSearch.width, implicitWidth)
                        text: qsTr("Find this album")
                        onClicked: root.host.openSearch(root.track.album, false)
                    }
                }
            }
        }

        // Lyrics
        Item {
            visible: root.tab === "lyrics"
            Layout.fillWidth: true
            Layout.fillHeight: true

            ListView {
                id: lyricList
                objectName: "syncedLyrics"
                anchors.fill: parent
                visible: root.synced
                clip: true
                spacing: 8
                boundsBehavior: Flickable.StopAtBounds
                model: root.synced ? root.lines : []
                Accessible.name: qsTr("Lyrics")
                activeFocusOnTab: visible && root.host.canSeek
                keyNavigationEnabled: activeFocusOnTab
                ScrollBar.vertical: ScrollBar {}
                onMovementStarted: {
                    root.follow = false
                    scrollLyrics.stop()
                }
                onHeightChanged: if (root.follow) Qt.callLater(root.followLyrics, false)
                onActiveFocusChanged: {
                    if (activeFocus) {
                        root.follow = false
                        currentIndex = Math.max(0, root.currentLine)
                    }
                }
                Keys.onReturnPressed: root.seekLine(currentIndex)
                Keys.onEnterPressed: root.seekLine(currentIndex)
                Keys.onSpacePressed: root.seekLine(currentIndex)

                delegate: AbstractButton {
                    id: line
                    required property int index
                    required property var modelData
                    readonly property bool current: index === root.currentLine
                    readonly property bool past: index < root.currentLine
                    width: ListView.view.width - 12
                    implicitHeight: words.implicitHeight + 6
                    enabled: root.host.canSeek
                    hoverEnabled: enabled
                    focusPolicy: Qt.NoFocus
                    Accessible.name: words.text
                    Accessible.description: enabled ? qsTr("Play from this line") : ""
                    onClicked: root.seekLine(index)

                    background: Rectangle {
                        color: root.host.hoverSurface
                        radius: root.host.smallCorner
                        visible: lyricList.activeFocus && line.ListView.isCurrentItem
                    }

                    contentItem: Copy {
                        id: words
                        text: line.modelData.text || "♪"
                        color: line.current ? root.host.accent : line.hovered ? root.host.ink : root.host.quietInk
                        opacity: line.past && !line.hovered ? 0.62 : 1
                        font.pixelSize: line.current ? 19 : 16
                        font.weight: line.current ? Font.Bold : Font.Normal
                        Behavior on font.pixelSize { NumberAnimation { duration: 160 } }
                    }
                }

                footer: Copy {
                    width: lyricList.width - 12
                    topPadding: 12
                    visible: root.attribution !== ""
                    text: root.attribution
                    color: root.host.quietInk
                    font.pixelSize: 11
                }
            }

            PanelButton {
                anchors.horizontalCenter: parent.horizontalCenter
                anchors.bottom: parent.bottom
                anchors.bottomMargin: 6
                visible: root.synced && !root.follow
                primary: true
                text: qsTr("Follow lyrics")
                onClicked: {
                    root.follow = true
                    root.followLyrics(true)
                }
            }

            Flickable {
                id: plainLyrics
                anchors.fill: parent
                visible: !root.synced
                contentWidth: width
                contentHeight: lyricColumn.implicitHeight
                boundsBehavior: Flickable.StopAtBounds
                clip: true
                ScrollBar.vertical: ScrollBar {}

                ColumnLayout {
                    id: lyricColumn
                    width: plainLyrics.width - (plainLyrics.contentHeight > plainLyrics.height ? 10 : 0)
                    spacing: 10

                    Selectable {
                        Layout.fillWidth: true
                        visible: text !== ""
                        text: root.lyricText
                        font.pixelSize: 16
                    }
                    Copy {
                        Layout.fillWidth: true
                        visible: root.lyricText !== "" && root.attribution !== ""
                        text: root.attribution
                        color: root.host.quietInk
                        font.pixelSize: 11
                    }
                    Copy {
                        Layout.fillWidth: true
                        visible: root.lyricText === ""
                        color: root.host.quietInk
                        text: backend.detailsLoading ? qsTr("Reading lyrics…")
                            : qsTr("This player hasn’t shared lyrics for this track.")
                    }
                    Copy {
                        Layout.fillWidth: true
                        visible: root.lyricText !== "" && root.lines.length > 0 && !root.synced
                        color: root.host.quietInk
                        font.pixelSize: 11
                        text: qsTr("Timed lyrics follow along once the room reports its playback position.")
                    }
                }
            }
        }

        // Ask
        Flickable {
            id: askView
            visible: root.tab === "ask"
            Layout.fillWidth: true
            Layout.fillHeight: true
            contentWidth: width
            contentHeight: askColumn.implicitHeight
            boundsBehavior: Flickable.StopAtBounds
            clip: true
            ScrollBar.vertical: ScrollBar {}

            ColumnLayout {
                id: askColumn
                width: askView.width - (askView.contentHeight > askView.height ? 10 : 0)
                spacing: 10

                Copy {
                    Layout.fillWidth: true
                    visible: !backend.signedIn
                    color: root.host.quietInk
                    text: qsTr("Sign in with ChatGPT in Settings to ask about tracks. Info and lyrics work without it.")
                }
                PanelButton {
                    visible: !backend.signedIn
                    primary: true
                    text: qsTr("Open settings")
                    onClicked: root.host.settings()
                }

                RowLayout {
                    Layout.fillWidth: true
                    visible: backend.signedIn
                    spacing: 6

                    Basic.TextField {
                        id: question
                        objectName: "trackQuestion"
                        Layout.fillWidth: true
                        Layout.minimumWidth: 0
                        implicitHeight: 38
                        leftPadding: 10
                        rightPadding: 10
                        color: root.host.ink
                        placeholderText: qsTr("Ask about this track")
                        placeholderTextColor: root.host.quietInk
                        selectionColor: root.host.accent
                        selectedTextColor: root.host.accentInk
                        selectByMouse: true
                        font.pixelSize: 14
                        enabled: !root.thinking
                        Accessible.name: placeholderText
                        onAccepted: root.submit()
                        background: Rectangle {
                            radius: root.host.corner
                            color: root.host.surface
                            border.color: question.activeFocus ? root.host.accent : root.host.rule
                        }
                    }
                    PanelButton {
                        primary: true
                        text: qsTr("Ask")
                        enabled: !backend.busy && question.text.trim() !== ""
                        onClicked: root.submit()
                    }
                }
                Flow {
                    id: suggestedQuestions
                    Layout.fillWidth: true
                    Layout.minimumWidth: 0
                    visible: backend.signedIn && root.asked === "" && question.text === ""
                    spacing: 6
                    Repeater {
                        model: [qsTr("Who plays on this?"), qsTr("What's the story behind this song?"),
                                qsTr("Where does this album fit in their work?")]
                        delegate: PanelButton {
                            required property string modelData
                            text: modelData
                            width: Math.min(suggestedQuestions.width, implicitWidth)
                            font.weight: Font.Medium
                            onClicked: {
                                question.text = modelData
                                question.forceActiveFocus()
                            }
                        }
                    }
                }
                Copy {
                    Layout.fillWidth: true
                    visible: root.asked !== ""
                    text: root.asked
                    font.weight: Font.DemiBold
                }
                RowLayout {
                    Layout.fillWidth: true
                    visible: root.thinking
                    spacing: 8
                    Copy {
                        Layout.fillWidth: true
                        color: root.host.quietInk
                        text: qsTr("Thinking…")
                    }
                    PanelButton {
                        text: qsTr("Cancel")
                        onClicked: backend.cancel()
                    }
                }
                Selectable {
                    objectName: "trackAnswer"
                    Layout.fillWidth: true
                    visible: text !== ""
                    text: root.answer
                }
                Copy {
                    Layout.fillWidth: true
                    visible: backend.signedIn
                    color: root.host.quietInk
                    font.pixelSize: 11
                    text: qsTr("Answers can be wrong. Asking never changes playback.")
                }
            }
        }
    }
}
