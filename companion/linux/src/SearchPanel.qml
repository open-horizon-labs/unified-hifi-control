import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Basic as Basic
import QtQuick.Layouts
import QtQuick.Window

// DJ search and mix: read-only preview of exact tracks, edit it, then play,
// append or place after the current track. Nothing is written to a player
// until one of those explicit actions.
Item {
    id: root

    required property var host
    readonly property var c: backend.companion
    readonly property var track: backend.track
    readonly property string room: backend.zoneId
    readonly property bool hasRoom: room !== "" && backend.zones.some(zone => zone.id === room)
    readonly property bool available: hasRoom && (!c.local || c.running)
    readonly property var preview: available ? c.preview : []
    readonly property bool canSearch: available && track.canSearch !== false
    readonly property bool canQueue: available && track.canQueue !== false
    readonly property bool idle: !c.busy
    readonly property bool hasTracks: preview.length > 0
    readonly property bool direct: c.local && c.running
    readonly property bool mixing: direct && host.searchMix
    readonly property bool confirming: available && direct && c.confirmation !== ""
    readonly property bool canWrite: canQueue && idle && !confirming
    property bool pendingCue: false

    implicitHeight: Math.min(390, column.implicitHeight)

    function find(mix) {
        const term = field.text.trim()
        if (!idle || confirming || !canSearch || (mix ? !direct : term === ""))
            return
        host.searchQuery = term
        host.searchMix = mix
        c.search(term, mix)
    }

    function perform(action, tracks) {
        if (action === "accept" ? !confirming || !idle : !canWrite)
            return
        pendingCue = direct
        c.cue(action, tracks, "")
        if (!c.busy)
            pendingCue = false
    }

    function play(tracks, action) {
        if (tracks.length > 0 && (action !== "afterCurrent" || direct))
            perform(action, tracks)
    }

    function focusRow(item: var) {
        item?.focusBody()
    }

    function focusFirst() {
        if (confirming)
            acceptButton.forceActiveFocus()
        else if (field.visible) {
            field.forceActiveFocus()
            field.selectAll()
        } else {
            scroll.forceActiveFocus()
        }
    }

    function revealFocused() {
        const item = root.Window.window?.activeFocusItem
        for (let p = item; p; p = p.parent) {
            if (p === column) {
                const top = scroll.contentItem.mapFromItem(item, 0, 0).y
                const bottom = top + item.height
                if (top < scroll.contentY)
                    scroll.contentY = Math.max(0, top - 6)
                else if (bottom > scroll.contentY + scroll.height)
                    scroll.contentY = Math.min(Math.max(0, scroll.contentHeight - scroll.height), bottom - scroll.height + 6)
                return
            }
        }
    }

    Component.onCompleted: field.text = host.searchQuery
    onRoomChanged: if (field) field.clear()
    Connections {
        target: root.host
        function onSearchQueryChanged() { field.text = root.host.searchQuery }
    }
    onIdleChanged: if (idle) pendingCue = false
    onConfirmingChanged: if (confirming) Qt.callLater(focusFirst)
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
            font: button.font
            color: button.primary && button.enabled ? root.host.color : root.host.ink
            opacity: button.enabled ? 1 : 0.55
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
            elide: Text.ElideRight
        }
    }

    Flickable {
        id: scroll
        anchors.fill: parent
        clip: true
        contentWidth: width
        contentHeight: column.implicitHeight
        boundsBehavior: Flickable.StopAtBounds
        ScrollBar.vertical: ScrollBar {}
    }
    ColumnLayout {
        id: column
        parent: scroll.contentItem
        width: Math.max(0, scroll.width - 12)
        spacing: 10

        Copy {
            visible: !root.hasRoom
            text: qsTr("Choose a playback room first.")
            Accessible.role: Accessible.StaticText
        }
        Copy {
            visible: root.hasRoom && !root.canSearch
            text: root.available ? qsTr("This room can’t be searched by HiPhi DJ. Pick another room, or play from its own app.")
                : qsTr("Local players are stopped. Reconnect in network settings.")
            Accessible.role: Accessible.StaticText
        }

        RowLayout {
            visible: root.canSearch
            Layout.fillWidth: true
            spacing: 6
            Basic.TextField {
                id: field
                Layout.fillWidth: true
                Layout.minimumWidth: 0
                implicitHeight: 36
                leftPadding: 10
                color: root.host.ink
                placeholderText: qsTr("Artist, album, track or mood")
                placeholderTextColor: root.host.quietInk
                selectionColor: root.host.accent
                selectedTextColor: root.host.color
                selectByMouse: true
                font.pixelSize: 14
                Accessible.name: qsTr("Search music")
                Accessible.description: qsTr("Separate several searches with semicolons")
                background: Rectangle {
                    radius: root.host.corner
                    color: root.host.surface
                    border.color: field.activeFocus ? root.host.accent : root.host.rule
                }
                onAccepted: root.find(root.mixing)
                Keys.onDownPressed: root.focusRow(list.itemAt(0))
            }
            Btn {
                text: qsTr("Search")
                primary: !root.mixing
                enabled: root.idle && !root.confirming && field.text.trim() !== ""
                onClicked: root.find(false)
            }
            Btn {
                text: qsTr("Mix")
                visible: root.direct
                primary: root.mixing
                enabled: root.idle && !root.confirming
                Accessible.description: qsTr("Build a mix from your listening history, optionally steered by the search text")
                onClicked: root.find(true)
            }
        }

        RowLayout {
            visible: root.available && root.c.busy
            Layout.fillWidth: true
            Muted {
                text: qsTr("Working…")
                Accessible.role: Accessible.StaticText
            }
            Btn {
                visible: root.pendingCue && root.direct
                text: qsTr("Cancel")
                onClicked: root.c.cue("end", [], "")
            }
        }
        Copy {
            visible: root.available && root.c.notice !== ""
            text: root.c.notice
            Accessible.role: Accessible.StaticText
            Accessible.name: text
        }
        Muted {
            visible: root.hasRoom && root.canSearch && !root.hasTracks && !root.c.busy && root.c.notice === ""
            text: root.direct ? qsTr("Search for exact tracks or build a mix, review the list, then play it.")
                : qsTr("Search for tracks, review the list, then play it.")
        }

        // Pending model-driven change awaiting an explicit decision.
        ColumnLayout {
            visible: root.confirming
            Layout.fillWidth: true
            spacing: 6
            Copy {
                text: root.c.confirmation
                font.weight: Font.DemiBold
                Accessible.role: Accessible.StaticText
                Accessible.name: text
            }
            RowLayout {
                spacing: 8
                Btn {
                    id: acceptButton
                    text: qsTr("Accept")
                    primary: true
                    enabled: root.idle
                    onClicked: root.perform("accept", [])
                }
                Btn {
                    text: qsTr("Cancel")
                    onClicked: root.c.cue("end", [], "")
                }
            }
        }

        // Whole-preview actions.
        ColumnLayout {
            visible: root.hasTracks
            Layout.fillWidth: true
            spacing: 6
            Copy {
                text: qsTr("%n tracks in preview", "", root.preview.length)
                font.weight: Font.DemiBold
                Accessible.role: Accessible.Heading
            }
            Flow {
                Layout.fillWidth: true
                spacing: 6
                Btn {
                    text: qsTr("Play now")
                    primary: true
                    enabled: root.canWrite
                    onClicked: root.play(root.preview, "play")
                }
                Btn {
                    text: qsTr("Add to end")
                    enabled: root.canWrite
                    onClicked: root.play(root.preview, "append")
                }
                Btn {
                    text: qsTr("Play after current")
                    visible: root.direct
                    enabled: root.canWrite
                    onClicked: root.play(root.preview, "afterCurrent")
                }
            }
            Muted {
                visible: !root.canQueue
                text: qsTr("This room can’t take queued items from HiPhi DJ.")
            }
        }

        Repeater {
            id: list
            model: root.preview
            delegate: RowLayout {
                id: entry
                required property var modelData
                required property int index
                Layout.fillWidth: true
                Layout.minimumWidth: 0
                spacing: 4
                function focusBody() { body.forceActiveFocus() }

                Basic.ItemDelegate {
                    id: body
                    Layout.fillWidth: true
                    Layout.minimumWidth: 0
                    hoverEnabled: true
                    leftPadding: 10
                    rightPadding: 10
                    topPadding: 5
                    bottomPadding: 5
                    enabled: root.canWrite
                    Accessible.role: Accessible.Button
                    Accessible.name: qsTr("Play %1").arg(entry.modelData.title)
                    Accessible.description: [entry.modelData.artist, entry.modelData.album].filter(Boolean).join(", ")
                    onClicked: root.play([entry.modelData], "play")
                    Keys.onReturnPressed: clicked()
                    Keys.onEnterPressed: clicked()
                    Keys.onDeletePressed: if (!root.confirming) root.c.removePreview(entry.index)
                    Keys.onDownPressed: root.focusRow(list.itemAt(entry.index + 1))
                    Keys.onUpPressed: entry.index > 0 ? root.focusRow(list.itemAt(entry.index - 1)) : field.forceActiveFocus()
                    background: Rectangle {
                        radius: root.host.smallCorner
                        color: body.hovered || body.down ? root.host.hoverSurface : "transparent"
                        border.color: body.visualFocus ? root.host.accent : "transparent"
                        border.width: 2
                    }
                    contentItem: RowLayout {
                        spacing: 6
                        ColumnLayout {
                            Layout.fillWidth: true
                            Layout.minimumWidth: 0
                            spacing: 1
                            Basic.Label {
                                Layout.fillWidth: true
                                text: entry.modelData.title
                                textFormat: Text.PlainText
                                color: root.host.ink
                                font.pixelSize: 14
                                font.weight: Font.DemiBold
                                elide: Text.ElideRight
                                Accessible.ignored: true
                            }
                            Basic.Label {
                                Layout.fillWidth: true
                                text: [entry.modelData.artist, entry.modelData.album].filter(Boolean).join(" · ")
                                textFormat: Text.PlainText
                                color: root.host.quietInk
                                font.pixelSize: 12
                                elide: Text.ElideRight
                                Accessible.ignored: true
                            }
                        }
                        Basic.Label {
                            text: qsTr("Play")
                            color: body.enabled ? root.host.accent : root.host.quietInk
                            font.pixelSize: 12
                            Accessible.ignored: true
                        }
                    }
                }
                Btn {
                    text: qsTr("Remove")
                    enabled: root.idle && !root.confirming
                    Accessible.name: qsTr("Remove %1 from preview").arg(entry.modelData.title)
                    onClicked: root.c.removePreview(entry.index)
                }
            }
        }

        // Steering the running set.
        ColumnLayout {
            visible: root.available && root.direct && (root.canQueue || root.c.active || root.pendingCue)
            Layout.fillWidth: true
            spacing: 6
            Copy {
                text: qsTr("Steer the set")
                font.weight: Font.DemiBold
                Accessible.role: Accessible.Heading
            }
            Flow {
                Layout.fillWidth: true
                spacing: 6
                Btn {
                    text: qsTr("Surprise me")
                    enabled: root.canWrite
                    onClicked: root.perform("surprise", [])
                }
                Btn {
                    text: qsTr("More like this")
                    enabled: root.canWrite && !!root.track.title
                    onClicked: root.perform("similar", [])
                }
                Btn {
                    text: qsTr("Not this")
                    enabled: root.canWrite && !!root.track.title
                    onClicked: root.perform("reject", [])
                }
                Btn {
                    text: qsTr("End set")
                    enabled: !root.confirming && root.c.active
                    onClicked: root.c.cue("end", [], "")
                }
            }
        }
    }
}
