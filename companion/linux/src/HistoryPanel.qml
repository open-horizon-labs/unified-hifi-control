import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Basic as Basic
import QtQuick.Controls.Material as Styled
import QtQuick.Layouts
import QtQuick.Window

// Listening history from the shared Rust journal. Filters are sent to the engine; the
// feedback filter is applied here because the journal reports feedback per event.
Item {
    id: root

    required property var host
    readonly property var c: backend.companion
    readonly property color onAccent: luminance(host.accent) > 0.45 ? "#06141f" : "#ffffff"
    readonly property color danger: host.color.hslLightness < 0.5 ? "#ff9a8f" : "#b3261e"
    readonly property bool busy: c.busy

    // Filter state
    property bool filtersOpen: false
    property bool pinnedOnly: false
    property bool byDay: false
    property string day: ""
    property int weekday: 0
    property string fromTime: ""
    property string untilTime: ""
    property string feedbackFilter: ""
    property string artist: ""
    property string album: ""
    property string genre: ""
    property string query: ""

    // Request and result state
    property var rows: []
    property bool loaded: false
    property bool pendingLoad: false
    property bool initialized: false
    property string phase: ""
    property string requestRoom: ""
    property string appliedFeedback: ""
    readonly property string room: backend.zoneId !== "" && backend.zones.some(zone => zone.id === backend.zoneId)
        ? backend.zoneId : ""
    readonly property bool available: c.local && c.running
    property string failure: ""
    property string result: ""
    property bool confirmingClear: false

    readonly property string dayProblem: byDay && !validDay(day.trim())
        ? qsTr("Enter a date as YYYY-MM-DD, for example %1.").arg(today()) : ""
    readonly property string fromProblem: clockProblem(fromTime)
    readonly property string untilProblem: clockProblem(untilTime)
    readonly property bool valid: dayProblem === "" && fromProblem === "" && untilProblem === ""
    readonly property bool overnight: valid && untilTime.trim() !== "" && fromTime.trim() > untilTime.trim()
    readonly property bool filtering: Object.keys(filters()).length !== 0 || feedbackFilter !== ""
    property bool appliedFilters: false
    readonly property var shown: appliedFeedback === "" ? rows
        : rows.filter(e => appliedFeedback === "any" ? Boolean(e.feedback) : e.feedback === appliedFeedback)
    readonly property var counts: {
        const n = { like: 0, dislike: 0, skip: 0 }
        for (const e of shown) {
            if (e.feedback && n[e.feedback] !== undefined)
                n[e.feedback]++
        }
        return n
    }

    implicitHeight: Math.min(390, Math.max(220, list.contentHeight))

    function luminance(color) {
        return 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b
    }

    function pad(n) {
        return n < 10 ? "0" + n : String(n)
    }

    function today() {
        const now = new Date()
        return now.getFullYear() + "-" + pad(now.getMonth() + 1) + "-" + pad(now.getDate())
    }

    function validDay(value) {
        const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value)
        if (!m)
            return false
        const date = new Date(Number(m[1]), Number(m[2]) - 1, Number(m[3]))
        return date.getFullYear() === Number(m[1]) && date.getMonth() === Number(m[2]) - 1
            && date.getDate() === Number(m[3])
    }

    function clockProblem(value) {
        const time = value.trim()
        return time === "" || /^(?:[01]\d|2[0-3]):[0-5]\d$|^24:00$/.test(time)
            ? "" : qsTr("Enter a time as HH:MM, for example 22:30.")
    }

    function filters() {
        const f = {}
        if (pinnedOnly && room !== "")
            f.room = room
        if (byDay)
            f.date = day.trim()
        if (weekday !== 0)
            f.weekday = weekday
        if (fromTime.trim() !== "")
            f.from = fromTime.trim()
        if (untilTime.trim() !== "")
            f.to = untilTime.trim()
        if (artist.trim() !== "")
            f.artist = artist.trim()
        if (album.trim() !== "")
            f.album = album.trim()
        if (genre.trim() !== "")
            f.genre = genre.trim()
        if (query.trim() !== "")
            f.query = query.trim()
        return f
    }

    function request() {
        if (!available || !valid)
            return
        requestFilters = filters()
        requestFeedback = feedbackFilter
        requestPinnedOnly = pinnedOnly
        reload()
    }

    property var requestFilters: ({})
    property string requestFeedback: ""
    property bool requestPinnedOnly: false

    function reload() {
        pendingLoad = true
        Qt.callLater(load)
    }

    function load() {
        if (!initialized || !pendingLoad || !available || busy || phase !== "")
            return
        pendingLoad = false
        phase = "load"
        requestRoom = room
        loaded = false
        failure = ""
        rows = []
        c.loadHistory(requestFilters)
    }

    function clearFilters() {
        pinnedOnly = false
        byDay = false
        day = ""
        weekday = 0
        fromTime = ""
        untilTime = ""
        feedbackFilter = ""
        artist = ""
        album = ""
        genre = ""
        query = ""
        request()
    }

    function settle() {
        const kind = phase
        phase = ""
        if (kind === "" || !available || requestRoom !== room)
            return
        failure = c.notice
        if (failure !== "")
            return
        if (kind === "load" && !pendingLoad) {
            appliedFeedback = requestFeedback
            appliedFilters = Object.keys(requestFilters).length !== 0 || appliedFeedback !== ""
            rows = c.history
            loaded = true
        } else if (kind === "clear") {
            rows = []
            result = qsTr("History and feedback cleared on this device.")
            reload()
        }
    }

    function clearAll() {
        if (!available || busy)
            return
        confirmingClear = false
        phase = "clear"
        requestRoom = room
        failure = ""
        result = ""
        c.clearHistory()
    }

    function roomName(id) {
        for (const zone of backend.zones ?? []) {
            if (zone.id === id)
                return String(zone.name ?? "")
        }
        return ""
    }

    function when(event) {
        return event.startedAt === null || event.startedAt === undefined ? ""
            : new Date(event.startedAt * 1000).toLocaleString(Qt.locale(), Locale.ShortFormat)
    }

    function span(seconds) {
        const s = Math.max(0, Math.round(Number(seconds ?? 0)))
        return s >= 60 ? Math.floor(s / 60) + ":" + pad(s % 60) : qsTr("%1 s").arg(s)
    }

    function feedbackText(kind) {
        switch (kind) {
        case "like": return qsTr("Liked")
        case "dislike": return qsTr("Disliked")
        case "skip": return qsTr("Skipped")
        default: return ""
        }
    }

    function detail(event) {
        if (event.feedback)
            return feedbackText(event.feedback)
        return qsTr("Playback · %1").arg(span(event.observedSeconds))
    }

    function reveal(item) {
        if (!item)
            return
        for (let p = item; p; p = p.parent) {
            if (p === list.contentItem) {
                const top = list.contentItem.mapFromItem(item, 0, 0).y
                const bottom = top + item.height
                if (top < list.contentY)
                    list.contentY = Math.max(list.originY, top - 8)
                else if (bottom > list.contentY + list.height)
                    list.contentY = Math.min(list.originY + Math.max(0, list.contentHeight - list.height),
                                             bottom - list.height + 8)
                return
            }
        }
    }

    Component.onCompleted: {
        initialized = true
        reload()
    }

    onAvailableChanged: {
        if (!available) {
            phase = ""
            loaded = false
            rows = []
            confirmingClear = false
        } else if (initialized) {
            reload()
        }
    }

    readonly property var header: list.headerItem
    function focusFirst() {
        header?.focusControl()
    }

    onRoomChanged: {
        if (!initialized || !available)
            return
        if (requestPinnedOnly) {
            const next = Object.assign({}, requestFilters)
            if (room === "")
                delete next.room
            else
                next.room = room
            requestFilters = next
        }
        loaded = false
        rows = []
        reload()
    }

    Connections {
        target: root.c
        function onBusyChanged() {
            if (!root.c.busy) {
                root.settle()
                if (root.pendingLoad)
                    Qt.callLater(root.load)
            }
        }
    }

    Connections {
        target: root.Window.window
        function onActiveFocusItemChanged() {
            root.reveal(root.Window.window.activeFocusItem)
        }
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

    component Heading: Copy {
        font.pixelSize: 15
        font.weight: Font.DemiBold
        Accessible.role: Accessible.Heading
    }

    component Btn: Basic.Button {
        id: button
        property bool primary: false
        property bool destructive: false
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
            color: button.primary && button.enabled ? root.onAccent
                : button.destructive ? root.danger : root.host.ink
            opacity: button.enabled ? 1 : 0.55
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
            elide: Text.ElideRight
        }
    }

    component Toggle: Basic.Switch {
        id: toggle
        Layout.fillWidth: true
        implicitHeight: 34
        spacing: 10
        hoverEnabled: true
        font.pixelSize: 13

        indicator: Rectangle {
            implicitWidth: 38
            implicitHeight: 20
            x: toggle.mirrored ? toggle.width - width - toggle.rightPadding : toggle.leftPadding
            y: (toggle.height - height) / 2
            radius: height / 2
            color: toggle.checked ? root.host.accent : toggle.hovered ? root.host.hoverSurface : root.host.surface
            border.width: toggle.visualFocus ? 2 : 1
            border.color: toggle.visualFocus ? root.host.ink : toggle.checked ? root.host.accent : root.host.rule

            Rectangle {
                width: 14
                height: 14
                radius: 7
                y: 3
                x: toggle.checked ? parent.width - width - 3 : 3
                color: toggle.checked ? root.onAccent : root.host.quietInk
            }
        }

        contentItem: Label {
            text: toggle.text
            font: toggle.font
            color: root.host.ink
            opacity: toggle.enabled ? 1 : 0.55
            verticalAlignment: Text.AlignVCenter
            wrapMode: Text.Wrap
            textFormat: Text.PlainText
            leftPadding: toggle.mirrored ? 0 : toggle.indicator.width + toggle.spacing
            rightPadding: toggle.mirrored ? toggle.indicator.width + toggle.spacing : 0
        }
    }

    component Entry: ColumnLayout {
        id: entry
        property string label
        property string error: ""
        property alias text: input.text
        property alias placeholder: input.placeholderText
        signal edited(string value)
        Layout.fillWidth: true
        Layout.minimumWidth: 0
        spacing: 4

        Copy { text: entry.label }
        Basic.TextField {
            id: input
            Layout.fillWidth: true
            Layout.minimumWidth: 0
            implicitHeight: 36
            leftPadding: 10
            rightPadding: 10
            color: root.host.ink
            placeholderTextColor: root.host.quietInk
            selectionColor: root.host.accent
            selectedTextColor: root.onAccent
            selectByMouse: true
            font.pixelSize: 14
            inputMethodHints: Qt.ImhNoPredictiveText
            Accessible.name: entry.label
            Accessible.description: entry.error
            onTextEdited: entry.edited(text)
            onAccepted: root.request()

            background: Rectangle {
                radius: root.host.corner
                color: root.host.surface
                border.width: input.activeFocus ? 2 : 1
                border.color: entry.error !== "" ? root.danger : input.activeFocus ? root.host.accent : root.host.rule
            }
        }
        Copy {
            visible: entry.error !== ""
            text: entry.error
            color: root.danger
            font.pixelSize: 12
        }
    }

    component Pick: ColumnLayout {
        id: pick
        property string label
        property alias model: combo.model
        property int value: 0
        signal picked(int index)
        Layout.fillWidth: true
        Layout.minimumWidth: 0
        spacing: 4

        Binding { target: combo; property: "currentIndex"; value: pick.value }

        Copy { text: pick.label }
        Styled.ComboBox {
            id: combo
            Layout.fillWidth: true
            Layout.minimumWidth: 0
            implicitHeight: 36
            Accessible.name: pick.label
            onActivated: index => pick.picked(index)
        }
    }

    ListView {
        id: list
        anchors.fill: parent
        clip: true
        spacing: 4
        boundsBehavior: Flickable.StopAtBounds
        model: root.available ? root.shown : []
        reuseItems: true

        ScrollBar.vertical: ScrollBar {}

        header: Item {
            width: list.width
            height: head.implicitHeight + 8

            function focusControl() {
                if (filterButton.visible)
                    filterButton.forceActiveFocus()
                else
                    networkButton.forceActiveFocus()
            }

            ColumnLayout {
                id: head
                width: Math.max(0, parent.width - 10)
                spacing: 8

                Muted {
                    text: !root.available
                        ? qsTr("Listening history is kept for local players. Connect them in Network to see it here.")
                        : qsTr("HiPhi DJ saves listening time and feedback on this device. It also shows history from your players.")
                }
                Btn {
                    id: networkButton
                    visible: !root.available
                    text: qsTr("Open Network")
                    onClicked: root.host.openPanel("network")
                }
                Copy {
                    visible: root.failure !== ""
                    text: root.failure
                    color: root.danger
                    Accessible.role: Accessible.AlertMessage
                }
                Copy {
                    visible: root.result !== "" && root.failure === ""
                    text: root.result
                    Accessible.role: Accessible.StatusBar
                }
                Btn {
                    visible: root.failure !== "" && root.available
                    text: qsTr("Try again")
                    enabled: !root.busy
                    onClicked: root.request()
                }

                Flow {
                    visible: root.available
                    Layout.fillWidth: true
                    spacing: 8

                    Btn {
                        text: qsTr("Refresh")
                        enabled: !root.busy
                        onClicked: root.reload()
                    }
                    Btn {
                        id: filterButton
                        text: root.filtersOpen ? qsTr("Hide filters") : qsTr("Filter listening")
                        Accessible.description: root.appliedFilters ? qsTr("Filters are active") : ""
                        onClicked: root.filtersOpen = !root.filtersOpen
                    }
                    Btn {
                        visible: root.appliedFilters || root.filtering
                        text: qsTr("Clear filters")
                        onClicked: root.clearFilters()
                    }
                }

                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 6
                    visible: root.available && root.filtersOpen

                    Toggle {
                        visible: root.room !== ""
                        text: root.roomName(root.room) !== ""
                            ? qsTr("Only %1").arg(root.roomName(root.room)) : qsTr("Pinned room only")
                        checked: root.pinnedOnly
                        onToggled: root.pinnedOnly = checked
                    }
                    Toggle {
                        text: qsTr("Choose a date")
                        checked: root.byDay
                        onToggled: {
                            root.byDay = checked
                            if (checked && root.day === "")
                                root.day = root.today()
                        }
                    }
                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 8
                        visible: root.byDay
                        Entry {
                            label: qsTr("Date (YYYY-MM-DD)")
                            text: root.day
                            placeholder: root.today()
                            error: root.dayProblem
                            onEdited: value => root.day = value
                        }
                        Btn {
                            Layout.alignment: Qt.AlignTop
                            Layout.topMargin: 22
                            text: qsTr("Today")
                            onClicked: root.day = root.today()
                        }
                    }

                    GridLayout {
                        Layout.fillWidth: true
                        columns: root.host.narrow ? 1 : 2
                        columnSpacing: 8
                        rowSpacing: 6

                        Pick {
                            label: qsTr("Weekday")
                            model: {
                                const names = [qsTr("Any")]
                                for (let iso = 1; iso <= 7; ++iso)
                                    names.push(Qt.formatDate(new Date(2024, 0, iso), "dddd"))
                                return names
                            }
                            value: root.weekday
                            onPicked: index => root.weekday = index
                        }
                        Pick {
                            label: qsTr("Feedback")
                            model: [qsTr("Any"), qsTr("Any feedback"), qsTr("Liked"), qsTr("Disliked"), qsTr("Skipped")]
                            value: ["", "any", "like", "dislike", "skip"].indexOf(root.feedbackFilter)
                            onPicked: index => root.feedbackFilter = ["", "any", "like", "dislike", "skip"][index]
                        }
                        Entry {
                            label: qsTr("From")
                            placeholder: "00:00"
                            text: root.fromTime
                            error: root.fromProblem
                            onEdited: value => root.fromTime = value
                        }
                        Entry {
                            label: qsTr("Until")
                            placeholder: "24:00"
                            text: root.untilTime
                            error: root.untilProblem
                            onEdited: value => root.untilTime = value
                        }
                    }
                    Muted {
                        visible: root.overnight
                        text: qsTr("The start is after the end, so this covers overnight listening.")
                    }

                    Entry {
                        label: qsTr("Search")
                        text: root.query
                        onEdited: value => root.query = value
                    }
                    Entry {
                        label: qsTr("Artist")
                        text: root.artist
                        onEdited: value => root.artist = value
                    }
                    Entry {
                        label: qsTr("Album")
                        text: root.album
                        onEdited: value => root.album = value
                    }
                    Entry {
                        label: qsTr("Genre")
                        text: root.genre
                        onEdited: value => root.genre = value
                    }
                    Btn {
                        text: qsTr("Apply filters")
                        primary: true
                        enabled: root.valid && !root.busy
                        onClicked: {
                            root.request()
                            root.filtersOpen = false
                            filterButton.forceActiveFocus()
                        }
                    }
                }

                Muted {
                    visible: root.available && root.rows.length > 0
                    text: qsTr("%1 tracks · %2 liked · %3 disliked · %4 skipped")
                        .arg(root.shown.length).arg(root.counts.like).arg(root.counts.dislike).arg(root.counts.skip)
                    Accessible.role: Accessible.StatusBar
                }
                Muted {
                    visible: root.available && (root.phase === "load" || root.pendingLoad) && root.rows.length === 0
                    text: qsTr("Loading history…")
                    Accessible.role: Accessible.StatusBar
                }
                Copy {
                    visible: root.available && root.loaded && root.shown.length === 0 && root.failure === ""
                    text: root.appliedFilters ? qsTr("No tracks match these filters.")
                        : qsTr("Play music with HiPhi DJ open to see your history here.")
                }
            }
        }

        delegate: Basic.ItemDelegate {
            id: row
            required property var modelData
            property bool open: false
            readonly property string player: root.roomName(String(modelData.roomID ?? "")) || String(modelData.roomID ?? "")
            readonly property string stamp: root.when(modelData)
            readonly property string byline: [String(modelData.artist ?? ""), String(modelData.album ?? "")]
                .filter(s => s !== "").join(" · ")
            width: ListView.view.width - 10
            hoverEnabled: true
            padding: 10
            Accessible.name: String(modelData.title ?? "")
            Accessible.description: [byline, player, stamp, root.detail(modelData)].filter(s => s !== "").join(", ")
            Accessible.role: Accessible.Button
            onClicked: open = !open
            ListView.onReused: open = false

            background: Rectangle {
                radius: root.host.corner
                color: row.down || row.hovered ? root.host.hoverSurface : root.host.surface
                border.width: row.visualFocus ? 2 : 0
                border.color: root.host.accent
            }

            contentItem: ColumnLayout {
                spacing: 2

                Copy {
                    text: String(row.modelData.title ?? "")
                    font.weight: Font.DemiBold
                    maximumLineCount: row.open ? 4 : 1
                    elide: Text.ElideRight
                }
                Muted {
                    visible: row.byline !== ""
                    text: row.byline
                    maximumLineCount: row.open ? 4 : 1
                    elide: Text.ElideRight
                }
                Muted {
                    text: [row.stamp, root.detail(row.modelData)].filter(s => s !== "").join(" · ")
                    color: row.modelData.feedback ? root.host.ink : root.host.quietInk
                }
                ColumnLayout {
                    visible: row.open
                    Layout.fillWidth: true
                    spacing: 2
                    Muted {
                        visible: row.player !== ""
                        text: qsTr("Room: %1").arg(row.player)
                    }
                    Muted {
                        visible: String(row.modelData.genre ?? "") !== ""
                        text: qsTr("Genre: %1").arg(String(row.modelData.genre))
                    }
                    Muted {
                        visible: Number(row.modelData.observedSeconds ?? 0) > 0
                        text: qsTr("Observed playing for %1").arg(root.span(row.modelData.observedSeconds))
                    }
                    Muted {
                        text: row.modelData.source === "local" ? qsTr("Saved on this device")
                            : row.modelData.source === "aggregator" ? qsTr("Seen live on your players") : ""
                        visible: text !== ""
                    }
                }
            }
        }

        footer: Item {
            width: list.width
            height: tail.implicitHeight + 8

            ColumnLayout {
                id: tail
                width: Math.max(0, parent.width - 10)
                spacing: 6
                visible: root.available && (root.rows.length > 0 || root.loaded)

                Rectangle {
                    Layout.fillWidth: true
                    Layout.topMargin: 6
                    Layout.preferredHeight: 1
                    color: root.host.rule
                    Accessible.ignored: true
                }
                Btn {
                    visible: !root.confirmingClear
                    text: qsTr("Clear history and feedback")
                    destructive: true
                    enabled: !root.busy
                    onClicked: {
                        root.confirmingClear = true
                        Qt.callLater(() => cancelClear.forceActiveFocus())
                    }
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 6
                    visible: root.confirmingClear

                    Heading { text: qsTr("Clear this device's history and feedback?") }
                    Copy {
                        text: qsTr("This removes every listening entry and every like, dislike and skip saved on this device, not only the entries shown. Your players keep their history. It can reappear when you reconnect.")
                    }
                    Flow {
                        Layout.fillWidth: true
                        spacing: 8
                        Btn {
                            text: qsTr("Clear")
                            destructive: true
                            enabled: !root.busy
                            onClicked: root.clearAll()
                        }
                        Btn {
                            id: cancelClear
                            text: qsTr("Cancel")
                            onClicked: root.confirmingClear = false
                        }
                    }
                }
            }
        }
    }
}
