import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Basic as Basic
import QtQuick.Window

// The Material popup paints its background through a shadow layer, which
// disappears on Qt Quick's software renderer. Paint the surface directly.
ComboBox {
    id: picker
    required property var host
    property real menuWidth: width
    property real menuTopMargin: 8

    popup: Basic.Popup {
        id: menu
        x: picker.mirrored ? 0 : picker.width - width
        y: picker.height + 4
        width: picker.menuWidth
        height: Math.min(contentItem.implicitHeight + 2 * padding,
                         picker.Window.height - topMargin - bottomMargin)
        margins: 8
        topMargin: picker.menuTopMargin
        padding: 4
        dim: false
        background: Rectangle {
            color: picker.host.color
            border.color: picker.host.rule
            radius: 4
        }
        contentItem: ListView {
            clip: true
            implicitHeight: contentHeight
            model: picker.delegateModel
            currentIndex: picker.highlightedIndex
            highlightMoveDuration: 0
            boundsBehavior: Flickable.StopAtBounds
            Basic.ScrollBar.vertical: Basic.ScrollBar {}
        }
    }

    delegate: Basic.ItemDelegate {
        id: row
        required property int index
        required property var modelData
        readonly property bool selected: index === picker.currentIndex
        width: menu.availableWidth
        implicitHeight: Math.max(34, implicitContentHeight + 12)
        horizontalPadding: 12
        highlighted: index === picker.highlightedIndex
        text: picker.textRole ? modelData[picker.textRole] : modelData
        Accessible.selected: selected
        contentItem: Label {
            text: row.text
            textFormat: Text.PlainText
            color: row.selected ? picker.host.accent : picker.host.ink
            font.pixelSize: 13
            font.weight: row.selected ? Font.DemiBold : Font.Normal
            verticalAlignment: Text.AlignVCenter
            elide: Text.ElideRight
        }
        background: Rectangle {
            color: row.highlighted || row.down ? picker.host.rule : "transparent"
            radius: 2
            Rectangle {
                visible: row.selected
                x: row.mirrored ? parent.width - width : 0
                y: 7
                width: 3
                height: parent.height - 2 * y
                color: picker.host.accent
            }
        }
    }
}
