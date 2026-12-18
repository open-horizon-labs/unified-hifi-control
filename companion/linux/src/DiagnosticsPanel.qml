import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Basic as Basic
import QtQuick.Layouts

// The companion's activity timeline: connections, DJ stages and errors, oldest first.
// Nothing leaves the device unless the user copies it.
Item {
    id: root

    required property var host
    readonly property var c: backend.companion
    readonly property color onAccent: luminance(host.accent) > 0.45 ? "#06141f" : "#ffffff"
    readonly property int count: entries.count
    property bool follow: true
    property string copied: ""

    implicitHeight: Math.min(390, head.implicitHeight + (count > 0 ? 8 + list.contentHeight : 0))

    function luminance(color) {
        return 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b
    }

    function same(a, b) {
        return String(a.stage ?? "") === String(b.stage ?? "") && String(a.detail ?? "") === String(b.detail ?? "")
    }

    function append(item) {
        entries.append({ stage: String(item.stage ?? ""), detail: String(item.detail ?? "") })
    }

    function positionLatest() {
        if (follow) {
            list.forceLayout()
            list.positionViewAtEnd()
        }
    }

    function trackScroll() { follow = list.atYEnd }

    // The engine also replaces a trace wholesale; its first and last stages
    // can match a previous trace even when the intervening steps changed.
    function sync() {
        const next = c.diagnostics
        const have = entries.count
        const common = Math.min(have, next.length)
        let start = 0
        while (start < common && same(next[start], entries.get(start)))
            ++start
        if (start === have && start === next.length)
            return
        if (start < have)
            entries.remove(start, have - start)
        for (let i = start; i < next.length; ++i)
            append(next[i])
        copied = ""
        if (follow)
            Qt.callLater(positionLatest)
    }

    function copyAll() {
        const n = count
        c.copyDiagnostics()
        copied = qsTr("Copied %n entries to the clipboard.", "", n)
    }

    function clearAll() {
        c.clearDiagnostics()
        copied = ""
        follow = true
    }

    function focusFirst() {
        if (copyButton.enabled)
            copyButton.forceActiveFocus()
        else
            root.forceActiveFocus()
    }

    Component.onCompleted: sync()

    ListModel { id: entries }

    Connections {
        target: root.c
        function onChanged() { root.sync() }
    }

    component Copy: Basic.Label {
        color: root.host.ink
        font.pixelSize: 13
        textFormat: Text.PlainText
        wrapMode: Text.Wrap
        Layout.fillWidth: true
        Layout.minimumWidth: 0
    }

    component Btn: Basic.Button {
        id: button
        property bool primary: false
        implicitHeight: 32
        horizontalPadding: 11
        verticalPadding: 4
        hoverEnabled: true
        font.pixelSize: 12
        font.weight: Font.DemiBold

        background: Rectangle {
            radius: root.host.corner
            color: button.primary && button.enabled
                ? (button.down || button.hovered ? Qt.tint(root.host.accent, Qt.rgba(
                    root.onAccent.r, root.onAccent.g, root.onAccent.b, 0.12)) : root.host.accent)
                : button.down || button.hovered ? root.host.hoverSurface : root.host.surface
            border.width: button.visualFocus ? 2 : 0
            border.color: button.primary && button.enabled ? root.onAccent : root.host.accent
        }

        contentItem: Label {
            text: button.text
            font: button.font
            color: button.primary && button.enabled ? root.onAccent : root.host.ink
            opacity: button.enabled ? 1 : 0.55
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
            elide: Text.ElideRight
        }
    }

    ColumnLayout {
        anchors.fill: parent
        spacing: 8

        ColumnLayout {
            id: head
            Layout.fillWidth: true
            spacing: 8

            Copy {
                color: root.host.quietInk
                font.pixelSize: 12
                text: qsTr("Recent connections, DJ steps and errors. Entries stay on this device until you copy them, and can include track, artist and room names. Review before sharing.")
            }
            Flow {
                Layout.fillWidth: true
                spacing: 8

                Btn {
                    id: copyButton
                    text: qsTr("Copy timeline")
                    primary: true
                    enabled: root.count > 0
                    onClicked: root.copyAll()
                }
                Btn {
                    text: qsTr("Clear timeline")
                    enabled: root.count > 0
                    onClicked: root.clearAll()
                }
                Btn {
                    text: qsTr("Jump to latest")
                    visible: root.count > 0 && !root.follow
                    onClicked: {
                        root.follow = true
                        root.positionLatest()
                    }
                }
            }
            Copy {
                visible: root.copied !== ""
                text: root.copied
                Accessible.role: Accessible.StatusBar
            }
            Copy {
                visible: root.count === 0
                color: root.host.quietInk
                text: qsTr("No activity yet. Connections, DJ requests and errors appear here as they happen.")
            }
        }

        Item {
            Layout.fillWidth: true
            Layout.fillHeight: true
            implicitHeight: list.contentHeight + 4
            visible: root.count > 0

            Rectangle {
                anchors.fill: parent
                radius: root.host.corner
                color: "transparent"
                border.width: list.activeFocus ? 2 : 0
                border.color: root.host.accent
                Accessible.ignored: true
            }

            ListView {
                id: list
                anchors.fill: parent
                anchors.margins: 2
                clip: true
                spacing: 6
                model: entries
                boundsBehavior: Flickable.StopAtBounds
                activeFocusOnTab: true
                Accessible.name: qsTr("Diagnostic timeline")
                Accessible.role: Accessible.List
                onMovementEnded: root.trackScroll()
                onContentYChanged: if (bar.pressed || moving) root.trackScroll()
                WheelHandler {
                    target: null
                    blocking: false
                    onWheel: Qt.callLater(root.trackScroll)
                }
                Keys.onPressed: event => {
                    const start = originY
                    const end = originY + Math.max(0, contentHeight - height)
                    const step = Math.max(1, height * 0.85)
                    switch (event.key) {
                    case Qt.Key_Home: contentY = start; break
                    case Qt.Key_End: contentY = end; break
                    case Qt.Key_PageUp: contentY = Math.max(start, contentY - step); break
                    case Qt.Key_PageDown: contentY = Math.min(end, contentY + step); break
                    default: return
                    }
                    root.follow = contentY === end
                    event.accepted = true
                }

                ScrollBar.vertical: ScrollBar {
                    id: bar
                    onPressedChanged: if (!pressed) root.follow = list.atYEnd
                }

                delegate: ColumnLayout {
                    id: row
                    required property string stage
                    required property string detail
                    width: Math.max(0, list.width - 12)
                    spacing: 1
                    Accessible.name: stage
                    Accessible.description: detail

                    Copy {
                        text: row.stage
                        font.weight: Font.DemiBold
                        Accessible.ignored: true
                    }
                    Copy {
                        visible: row.detail !== ""
                        text: row.detail
                        color: root.host.quietInk
                        font.pixelSize: 12
                        Accessible.ignored: true
                    }
                }
            }
        }
    }
}
