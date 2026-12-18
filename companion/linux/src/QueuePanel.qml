import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Basic as Basic
import QtQuick.Layouts
import QtQuick.Window

// Read the selected player's queue. Only explicit preview actions write to it.
Item {
    id: root

    required property var host
    readonly property var c: backend.companion
    readonly property var queue: backend.queue
    readonly property string phase: queue.status || "idle"
    readonly property string room: backend.zoneId
    readonly property bool hasRoom: room !== "" && backend.zones.some(zone => zone.id === room)
    readonly property bool direct: c.local && c.running
    readonly property bool available: hasRoom && (!c.local || c.running)
    readonly property bool canRead: available && backend.track.canReadQueue !== false
    readonly property bool canQueue: available && backend.track.canQueue !== false
    readonly property bool queueReady: canRead && phase === "ready"
    readonly property bool hasNext: queueReady && typeof queue.next === "number" && queue.next > 0
    readonly property bool confirming: available && direct && c.confirmation !== ""
    readonly property bool canWrite: canQueue && !c.busy && !confirming
    readonly property var items: queueReady ? queue.items : []
    property bool pendingCue: false

    implicitHeight: Math.min(390, Math.max(120, list.contentHeight))

    function load() {
        if (canRead && phase !== "loading")
            backend.readQueue()
    }

    function send(action) {
        const accept = action === "accept"
        if (accept ? !confirming || c.busy : !canWrite || c.preview.length === 0)
            return
        pendingCue = direct
        c.cue(action, accept ? [] : c.preview, "")
        if (!c.busy)
            pendingCue = false
    }

    readonly property var header: list.headerItem
    function focusFirst() {
        header?.focusControl()
    }

    function revealFocused() {
        const item = root.Window.window?.activeFocusItem
        for (let p = item; p; p = p.parent) {
            if (p === list.contentItem) {
                const top = list.contentItem.mapFromItem(item, 0, 0).y
                const bottom = top + item.height
                if (top < list.contentY)
                    list.contentY = Math.max(list.originY, top - 6)
                else if (bottom > list.contentY + list.height)
                    list.contentY = Math.min(list.originY + Math.max(0, list.contentHeight - list.height), bottom - list.height + 6)
                return
            }
        }
    }

    function duration(seconds) {
        const total = Math.max(0, Math.round(seconds || 0))
        if (total === 0)
            return ""
        const m = Math.floor(total / 60), s = total % 60
        return m + ":" + (s < 10 ? "0" : "") + s
    }

    Component.onCompleted: Qt.callLater(load)
    onRoomChanged: Qt.callLater(load)
    onCanReadChanged: if (canRead) Qt.callLater(load)
    onConfirmingChanged: if (confirming) Qt.callLater(focusFirst)
    Connections {
        target: root.c
        function onBusyChanged() {
            if (!root.c.busy)
                root.pendingCue = false
        }
    }
    Keys.onPressed: event => {
        if (event.key === Qt.Key_F5 || (event.key === Qt.Key_R && (event.modifiers & Qt.ControlModifier))) {
            root.load()
            event.accepted = true
        }
    }
    Connections {
        target: root.Window.window
        function onActiveFocusItemChanged() { root.revealFocused() }
    }

    component Copy: Basic.Label {
        color: root.host.ink
        font.pixelSize: 13
        textFormat: Text.PlainText
        wrapMode: Text.Wrap
        Layout.fillWidth: true
        Layout.minimumWidth: 0
    }
    component Muted: Copy {
        color: root.host.quietInk
        font.pixelSize: 12
    }
    component Btn: Basic.Button {
        id: button
        property bool primary: false
        implicitHeight: 32
        horizontalPadding: 11
        hoverEnabled: true
        font.pixelSize: 12
        font.weight: Font.DemiBold
        Accessible.name: text
        background: Rectangle {
            radius: root.host.corner
            color: button.primary && button.enabled ? root.host.accent
                : button.down || button.hovered ? root.host.hoverSurface : root.host.surface
            border.color: button.visualFocus ? root.host.accent : "transparent"
            border.width: 2
        }
        contentItem: Label {
            text: button.text
            textFormat: Text.PlainText
            font: button.font
            color: button.primary && button.enabled ? root.host.color : root.host.ink
            opacity: button.enabled ? 1 : 0.55
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
            elide: Text.ElideRight
        }
    }

    ListView {
        id: list
        anchors.fill: parent
        clip: true
        spacing: 4
        boundsBehavior: Flickable.StopAtBounds
        activeFocusOnTab: true
        Accessible.name: qsTr("Up next")
        model: root.items
        reuseItems: true
        ScrollBar.vertical: ScrollBar {}

        header: ColumnLayout {
            width: Math.max(0, list.width - 12)
            spacing: 8

            function focusControl() {
                if (acceptButton.visible && acceptButton.enabled)
                    acceptButton.forceActiveFocus()
                else if (refreshButton.enabled)
                    refreshButton.forceActiveFocus()
                else
                    list.forceActiveFocus()
            }
            RowLayout {
                Layout.fillWidth: true
                spacing: 8
                Copy {
                    text: qsTr("Up next")
                    font.pixelSize: 17
                    font.weight: Font.DemiBold
                    Accessible.role: Accessible.Heading
                }
                Btn {
                    id: refreshButton
                    text: qsTr("Refresh")
                    enabled: root.canRead && root.phase !== "loading"
                    onClicked: root.load()
                }
            }

            Copy {
                visible: !root.hasRoom
                text: qsTr("Choose a playback room first.")
            }
            Copy {
                visible: root.hasRoom && !root.canRead
                text: root.available ? qsTr("This room doesn’t share its queue.")
                    : qsTr("Local players are stopped. Reconnect in network settings.")
            }
            Muted {
                visible: root.canRead && (root.phase === "loading" || root.phase === "idle")
                text: qsTr("Reading the queue…")
            }
            Copy {
                visible: root.canRead && root.phase === "unavailable"
                text: qsTr("The queue isn’t available right now. Refresh, or check the room’s player.")
            }
            Muted {
                visible: root.queueReady && root.items.length === 0
                text: qsTr("Nothing is queued.")
            }
            Copy {
                visible: root.available && root.c.notice !== ""
                text: root.c.notice
            }
            Copy {
                visible: root.confirming
                text: root.c.confirmation
                font.weight: Font.DemiBold
            }
            Flow {
                visible: root.confirming || (root.direct && root.pendingCue)
                Layout.fillWidth: true
                spacing: 8
                Btn {
                    id: acceptButton
                    visible: root.confirming
                    text: qsTr("Accept")
                    primary: true
                    enabled: !root.c.busy
                    onClicked: root.send("accept")
                }
                Btn {
                    text: qsTr("Cancel")
                    onClicked: root.c.cue("end", [], "")
                }
            }

            Copy {
                visible: root.available && root.c.preview.length > 0
                text: qsTr("%n tracks ready from search or mix", "", root.c.preview.length)
                font.weight: Font.DemiBold
                Accessible.role: Accessible.Heading
            }
            Flow {
                visible: root.available && root.c.preview.length > 0
                Layout.fillWidth: true
                spacing: 6
                Btn {
                    text: qsTr("Add to end")
                    enabled: root.canWrite
                    onClicked: root.send("append")
                }
                Btn {
                    text: qsTr("Play after current")
                    visible: root.direct
                    enabled: root.canWrite
                    onClicked: root.send("afterCurrent")
                }
                Btn {
                    text: qsTr("Review in Search")
                    onClicked: root.host.openPanel("search")
                }
            }
        }

        delegate: Control {
            id: row
            required property var modelData
            required property int index
            readonly property bool current: modelData.current === true
            readonly property string subtitle: [modelData.artist, modelData.album].filter(Boolean).join(" · ")
            width: Math.max(0, list.width - 12)
            padding: 8
            Accessible.role: Accessible.ListItem
            Accessible.name: current ? qsTr("Now playing: %1").arg(modelData.title) : modelData.title
            Accessible.description: [subtitle, root.duration(modelData.durationSeconds)].filter(Boolean).join(", ")
            background: Rectangle {
                radius: root.host.smallCorner
                color: row.current ? root.host.surface : "transparent"
                border.color: list.activeFocus && row.ListView.isCurrentItem ? root.host.accent : "transparent"
            }
            contentItem: RowLayout {
                spacing: 8
                Basic.Label {
                    text: row.current ? qsTr("Now") : String(row.index + 1)
                    color: row.current ? root.host.accent : root.host.quietInk
                    font.pixelSize: 12
                    Accessible.ignored: true
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    Layout.minimumWidth: 0
                    spacing: 1
                    Basic.Label {
                        Layout.fillWidth: true
                        text: row.modelData.title
                        textFormat: Text.PlainText
                        color: root.host.ink
                        font.pixelSize: 14
                        font.weight: row.current ? Font.Bold : Font.DemiBold
                        elide: Text.ElideRight
                        Accessible.ignored: true
                    }
                    Basic.Label {
                        visible: row.subtitle !== ""
                        Layout.fillWidth: true
                        text: row.subtitle
                        textFormat: Text.PlainText
                        color: root.host.quietInk
                        font.pixelSize: 12
                        elide: Text.ElideRight
                        Accessible.ignored: true
                    }
                }
                Basic.Label {
                    text: root.duration(row.modelData.durationSeconds)
                    color: root.host.quietInk
                    font.pixelSize: 12
                    Accessible.ignored: true
                }
            }
        }

        footer: ColumnLayout {
            width: Math.max(0, list.width - 12)
            spacing: 6
            Muted {
                visible: root.queueReady && root.queue.truncated === true && !root.hasNext
                text: qsTr("The player shows only part of its queue.")
            }
            Btn {
                visible: root.hasNext
                text: qsTr("Load more")
                onClicked: backend.loadMoreQueue()
            }
        }
    }
}
