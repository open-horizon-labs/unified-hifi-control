import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Basic as Basic
import QtQuick.Controls.Material as Styled
import QtQuick.Layouts
import QtQuick.Window

// Roon library: Favorites, Listen Later and catalog search, scoped to one
// listener profile. Item ids are opaque "room|profile|kind|token" values from
// the local engine; they are only passed back, never rebuilt.
Item {
    id: root

    required property var host
    readonly property var c: backend.companion
    readonly property string status: c.libraryStatus
    readonly property bool blocked: reason !== ""
    property bool initialized: false
    property bool profilesNeeded: false
    property bool browseNeeded: false
    property bool needsRefresh: false
    property string followUp: ""
    property string favoriteError: ""
    property string browseKey: ""
    readonly property bool readOnly: status === "readOnly"
    readonly property var current: backend.track
    readonly property string room: backend.zoneId
    readonly property bool roonRoom: room.startsWith("roon:") && backend.zones.some(zone => zone.id === room)
    readonly property bool hasProfile: profileIndex >= 0
    readonly property int profileIndex: c.profiles.findIndex(profile => profile.id === c.profile)
    readonly property string profileName: hasProfile ? (c.profiles[profileIndex].name || c.profile) : ""
    readonly property string reason: {
        if (!c.local)
            return qsTr("Favorites and Listen Later need the local Roon library. Set up local playback in network settings.")
        if (!c.running)
            return qsTr("Local players are stopped. Reconnect in network settings.")
        switch (status) {
        case "disabled": return qsTr("Turn on Roon library in the local network settings for Favorites and Listen Later.")
        case "pairing": return qsTr("In Roon, open Settings → Extensions and enable %1.")
                .arg(c.connection.extensionName || "HiPhi DJ")
        case "connecting": return qsTr("Connecting to the Roon library…")
        case "unavailable": return qsTr("Can’t reach the Roon library. Check Roon Server and your network, then refresh.")
        case "readOnly":
        case "ready": return roonRoom ? "" : qsTr("Choose a Roon room to browse its library.")
        default: return qsTr("The Roon library isn’t available yet.")
        }
    }

    // "favorites" | "listenLater" | "catalog"; played is a filter of listenLater.
    property string shelf: "favorites"
    property bool played: false
    property string query: ""
    property bool tracksFirst: false
    readonly property bool pending: c.busy
    property var selected: null
    property string returnTo: ""

    readonly property string activeShelf: shelf === "listenLater" && played ? "played" : shelf
    readonly property string scope: room + "|" + c.profile
    readonly property string listKey: JSON.stringify([scope, activeShelf, shelf === "catalog" ? query : ""])
    readonly property bool showingList: browseKey === listKey && !browseNeeded
    readonly property var rows: {
        if (!showingList)
            return []
        const items = c.albums
        if (!tracksFirst || shelf !== "catalog")
            return items
        return items.filter(r => r.kind === "track").concat(items.filter(r => r.kind !== "track"))
    }
    readonly property bool selectionCurrent: selected !== null && selected.id.startsWith(scope + "|")
    readonly property bool ready: !blocked && hasProfile && !pending && !browseNeeded && followUp === ""
    readonly property string emptyText: shelf === "favorites" ? qsTr("No favorite albums yet. Use Search to add one.")
        : played ? qsTr("No albums marked as played.")
        : shelf === "listenLater" ? qsTr("No albums waiting. Use Search to add one.")
        : qsTr("No matches for “%1”. Try another title or artist.").arg(query)

    implicitHeight: Math.min(390, column.implicitHeight)

    function load(more) {
        if (blocked || pending || !hasProfile)
            return
        if (shelf === "catalog" && query === "") {
            browseNeeded = false
            return
        }
        if (more && (!showingList || !c.hasMore))
            return
        browseNeeded = false
        browseKey = listKey
        c.browse(activeShelf, shelf === "catalog" ? query : "", more)
    }

    // The continuation runs after the finishing command's busy/changed signals.
    // Busy events only drain pending work, never schedule fresh requests by themselves.
    function advance() {
        if (!initialized || blocked || pending)
            return
        if (followUp !== "") {
            const id = followUp
            followUp = ""
            if (selectionCurrent && selected.id === id) {
                favoriteError = c.marks.error || ""
                c.mark(id, "listenLater", "status")
                return
            }
        }
        if (profilesNeeded) {
            profilesNeeded = false
            if (c.profiles.length === 0) {
                c.loadProfiles()
                return
            }
        }
        if (browseNeeded && hasProfile)
            load(false)
    }

    function reload() {
        selected = null
        followUp = ""
        needsRefresh = false
        browseNeeded = true
        profilesNeeded = true
        Qt.callLater(advance)
    }

    function search(text, tracks) {
        const term = String(text || "").trim()
        if (!ready || term === "")
            return
        shelf = "catalog"
        query = term
        tracksFirst = tracks === true
        field.text = term
        browseNeeded = true
        Qt.callLater(advance)
    }

    function pick(row) {
        if (!ready || !row.id.startsWith(scope + "|"))
            return
        if (selected === null)
            returnTo = row.id
        selected = row
        followUp = row.kind === "album" ? row.id : ""
        favoriteError = ""
        scroll.contentY = 0
        backButton.forceActiveFocus()
        c.mark(row.id, "favorites", "status")
    }

    function mark(shelf, action) {
        needsRefresh = needsRefresh || shelf === activeShelf || shelf === "listenLater" && activeShelf === "played"
        if (shelf === "favorites")
            favoriteError = ""
        c.mark(selected.id, shelf, action)
    }

    function restoreListFocus() {
        if (selected !== null)
            return
        const index = rows.findIndex(row => row.id === returnTo)
        const row = index >= 0 ? list.itemAt(index) : null
        if (row)
            row.forceActiveFocus()
        else
            focusFirst()
    }

    function closeDetail() {
        if (selected === null)
            return
        selected = null
        followUp = ""
        if (needsRefresh) {
            needsRefresh = false
            browseNeeded = true
            Qt.callLater(advance)
        }
        Qt.callLater(restoreListFocus)
    }

    function focusFirst() {
        if (profiles.visible)
            profiles.forceActiveFocus()
        else if (favorites.visible)
            favorites.forceActiveFocus()
        else if (settings.visible)
            settings.forceActiveFocus()
        else
            scroll.forceActiveFocus()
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

    Component.onCompleted: {
        initialized = true
        reload()
    }
    onBlockedChanged: reload()
    onRoonRoomChanged: reload()
    onScopeChanged: reload()
    onHasProfileChanged: if (hasProfile) Qt.callLater(advance)
    onListKeyChanged: {
        browseNeeded = shelf !== "catalog" || query !== ""
        Qt.callLater(advance)
    }
    Connections {
        target: root.c
        function onBusyChanged() {
            if (!root.c.busy)
                Qt.callLater(root.advance)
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
            font: button.font
            color: button.primary && button.enabled ? root.host.color : root.host.ink
            opacity: button.enabled ? 1 : 0.55
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
            elide: Text.ElideRight
        }
    }
    component Chip: Btn {
        primary: checked
        Accessible.checkable: true
        Accessible.checked: checked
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

        // Library not usable: explain and offer the real recovery steps.
        ColumnLayout {
            visible: root.blocked
            Layout.fillWidth: true
            spacing: 8
            Copy {
                text: root.reason
                Accessible.role: Accessible.StaticText
            }
            Flow {
                Layout.fillWidth: true
                spacing: 8
                Btn {
                    id: settings
                    text: qsTr("Local network settings")
                    onClicked: root.host.openPanel("network")
                }
                Btn {
                    visible: root.status !== "disabled"
                    text: qsTr("Refresh connection")
                    enabled: !root.c.busy
                    onClicked: root.c.refresh()
                }
            }
        }

        // Profile picker; each listener has separate Favorites and Listen Later.
        ColumnLayout {
            visible: !root.blocked
            Layout.fillWidth: true
            spacing: 6
            RowLayout {
                Layout.fillWidth: true
                spacing: 8
                Copy {
                    Layout.fillWidth: root.c.profiles.length === 0
                    text: qsTr("Roon profile")
                    font.weight: Font.DemiBold
                }
                Styled.ComboBox {
                    id: profiles
                    visible: root.c.profiles.length > 0
                    enabled: !root.pending
                    Layout.fillWidth: true
                    Layout.minimumWidth: 0
                    model: root.c.profiles
                    textRole: "name"
                    displayText: root.hasProfile ? root.profileName : qsTr("Choose a profile")
                    currentIndex: root.profileIndex
                    Accessible.name: qsTr("Roon profile")
                    onActivated: index => root.c.selectProfile(root.c.profiles[index].id)
                }
                Btn {
                    visible: root.c.profiles.length === 0 && !root.c.busy
                    text: qsTr("Load profiles")
                    onClicked: root.c.loadProfiles()
                }
            }
            Muted {
                visible: !root.hasProfile && root.c.profiles.length > 1
                text: qsTr("Each profile has its own Favorites and Listen Later.")
            }
            Copy {
                visible: root.c.profiles.length === 0 && !root.pending && root.c.notice !== ""
                text: root.c.notice
            }
            Muted {
                visible: root.readOnly
                text: qsTr("Read-only. Reconnect to play or edit your Roon library.")
            }
        }

        // Shelf switcher.
        Flow {
            visible: !root.blocked && root.hasProfile && root.selected === null
            Layout.fillWidth: true
            spacing: 6
            Chip {
                id: favorites
                text: qsTr("Favorites")
                checked: root.shelf === "favorites"
                onClicked: root.shelf = "favorites"
            }
            Chip {
                text: qsTr("Listen Later")
                checked: root.shelf === "listenLater"
                onClicked: root.shelf = "listenLater"
            }
            Chip {
                text: qsTr("Search")
                checked: root.shelf === "catalog"
                onClicked: { root.shelf = "catalog"; field.forceActiveFocus() }
            }
        }
        Chip {
            visible: !root.blocked && root.hasProfile && root.selected === null && root.shelf === "listenLater"
            text: qsTr("Played albums only")
            checkable: true
            checked: root.played
            onToggled: root.played = checked
        }

        Flow {
            visible: !root.blocked && root.hasProfile && root.selected === null
                && root.current && (root.current.album || root.current.title)
            Layout.fillWidth: true
            spacing: 6
            Btn {
                visible: !!(root.current && root.current.album)
                text: qsTr("Find current album")
                enabled: root.ready
                Accessible.description: root.current?.album || ""
                onClicked: root.search(root.current.album, false)
            }
            Btn {
                visible: !!(root.current && root.current.title)
                text: qsTr("Find current track")
                enabled: root.ready
                Accessible.description: root.current?.title || ""
                onClicked: root.search(root.current.title, true)
            }
        }

        RowLayout {
            visible: !root.blocked && root.hasProfile && root.selected === null && root.shelf === "catalog"
            Layout.fillWidth: true
            spacing: 6
            Basic.TextField {
                id: field
                Layout.fillWidth: true
                Layout.minimumWidth: 0
                implicitHeight: 36
                leftPadding: 10
                color: root.host.ink
                placeholderText: qsTr("Album, artist or track")
                placeholderTextColor: root.host.quietInk
                selectionColor: root.host.accent
                selectedTextColor: root.host.color
                selectByMouse: true
                font.pixelSize: 14
                Accessible.name: qsTr("Search Roon")
                background: Rectangle {
                    radius: root.host.corner
                    color: root.host.surface
                    border.color: field.activeFocus ? root.host.accent : root.host.rule
                }
                onAccepted: root.search(text, false)
                Keys.onDownPressed: if (list.count > 0) list.itemAt(0).forceActiveFocus()
            }
            Btn {
                text: qsTr("Search Roon")
                primary: true
                enabled: field.text.trim() !== "" && root.ready
                onClicked: root.search(field.text, false)
            }
        }

        // Results.
        ColumnLayout {
            id: results
            visible: !root.blocked && root.hasProfile && root.selected === null
                && (root.shelf !== "catalog" || root.query !== "")
            Layout.fillWidth: true
            spacing: 2

            Muted {
                visible: root.pending || root.browseNeeded
                text: qsTr("Reading Roon…")
                Accessible.role: Accessible.StaticText
            }
            Repeater {
                id: list
                model: root.rows
                delegate: Basic.ItemDelegate {
                    id: row
                    required property var modelData
                    required property int index
                    Layout.fillWidth: true
                    Layout.minimumWidth: 0
                    enabled: root.ready
                    hoverEnabled: true
                    leftPadding: 10
                    rightPadding: 10
                    topPadding: 6
                    bottomPadding: 6
                    readonly property string detail: [modelData.kind === "track" ? qsTr("Track") : qsTr("Album"),
                        modelData.album, modelData.version].filter(Boolean).join(" · ")
                    Accessible.role: Accessible.Button
                    Accessible.name: modelData.title
                    Accessible.description: [modelData.artist, detail].filter(Boolean).join(", ")
                    onClicked: root.pick(modelData)
                    Keys.onReturnPressed: clicked()
                    Keys.onEnterPressed: clicked()
                    Keys.onDownPressed: if (index + 1 < list.count) list.itemAt(index + 1).forceActiveFocus()
                    Keys.onUpPressed: {
                        if (index > 0)
                            list.itemAt(index - 1).forceActiveFocus()
                        else if (field.visible)
                            field.forceActiveFocus()
                    }
                    background: Rectangle {
                        radius: root.host.smallCorner
                        color: row.hovered || row.down ? root.host.hoverSurface : "transparent"
                        border.color: row.visualFocus ? root.host.accent : "transparent"
                        border.width: 2
                    }
                    contentItem: ColumnLayout {
                        spacing: 1
                        Basic.Label {
                            Layout.fillWidth: true
                            text: row.modelData.title
                            textFormat: Text.PlainText
                            color: root.host.ink
                            font.pixelSize: 14
                            font.weight: Font.DemiBold
                            elide: Text.ElideRight
                            Accessible.ignored: true
                        }
                        Basic.Label {
                            visible: text !== ""
                            Layout.fillWidth: true
                            text: row.modelData.artist || ""
                            textFormat: Text.PlainText
                            color: root.host.ink
                            font.pixelSize: 12
                            elide: Text.ElideRight
                            Accessible.ignored: true
                        }
                        Basic.Label {
                            Layout.fillWidth: true
                            text: row.detail
                            textFormat: Text.PlainText
                            color: root.host.quietInk
                            font.pixelSize: 11
                            elide: Text.ElideRight
                            Accessible.ignored: true
                        }
                    }
                }
            }
            Muted {
                visible: root.showingList && !root.pending && root.rows.length === 0 && root.c.notice === ""
                text: root.emptyText
                Accessible.role: Accessible.StaticText
            }
            Muted {
                visible: root.showingList && !root.pending && root.c.notice !== ""
                text: root.c.notice
                color: root.host.ink
                Accessible.role: Accessible.StaticText
                Accessible.name: text
            }
            Flow {
                Layout.fillWidth: true
                visible: root.showingList && (root.c.hasMore || !root.pending && root.rows.length === 0 && root.c.notice !== "")
                spacing: 8
                Btn {
                    visible: root.c.hasMore
                    text: qsTr("Load more")
                    enabled: !root.c.busy
                    onClicked: root.load(true)
                }
                Btn {
                    visible: !root.c.hasMore
                    text: qsTr("Try again")
                    enabled: !root.c.busy
                    onClicked: root.load(false)
                }
            }
        }
        Muted {
            visible: !root.blocked && root.hasProfile && root.selected === null
                && root.shelf === "catalog" && root.query === ""
            text: qsTr("Search by album, artist or track title.")
        }
        Muted {
            visible: !root.blocked && !root.hasProfile && root.c.profiles.length === 0 && root.c.busy
            text: qsTr("Loading Roon profiles…")
        }

        // One item: exact playback and library edits.
        ColumnLayout {
            id: detail
            visible: root.selected !== null && !root.blocked
            Layout.fillWidth: true
            spacing: 8
            readonly property var marks: root.c.marks
            readonly property bool mine: root.selected !== null && marks.id === root.selected.id
            readonly property bool writing: root.pending || root.followUp !== "" || (mine && marks.busy === true)
            readonly property bool writable: root.selectionCurrent && !root.readOnly && !writing
            readonly property var favorite: mine ? marks.favorite : null
            readonly property string later: mine && marks.later ? marks.later : ""

            Btn {
                id: backButton
                text: qsTr("Back to list")
                enabled: !detail.writing
                onClicked: root.closeDetail()
            }
            Copy {
                text: root.selected ? root.selected.title : ""
                font.pixelSize: 17
                font.weight: Font.DemiBold
                Accessible.role: Accessible.Heading
            }
            Copy { visible: !!(root.selected && root.selected.artist); text: root.selected ? root.selected.artist || "" : "" }
            Muted {
                text: root.selected ? [root.selected.kind === "track" ? qsTr("Track") : qsTr("Album"),
                    root.selected.album, root.selected.version].filter(Boolean).join(" · ") : ""
            }
            Muted { text: qsTr("Roon profile: %1").arg(root.profileName) }
            Copy {
                visible: !root.selectionCurrent
                text: qsTr("The room or profile changed. Reopen this item in Library.")
            }
            Muted {
                visible: root.readOnly
                text: qsTr("Reconnect to play music or edit this library.")
            }
            Muted {
                visible: detail.writing
                text: qsTr("Waiting for Roon…")
                Accessible.role: Accessible.StaticText
            }
            Copy {
                visible: !detail.writing && root.c.notice !== "" && (!detail.mine || !detail.marks.error)
                text: root.c.notice
                Accessible.role: Accessible.StaticText
                Accessible.name: text
            }
            Copy {
                visible: !detail.writing && root.favoriteError !== ""
                text: root.favoriteError
                Accessible.role: Accessible.StaticText
            }
            Copy {
                visible: !detail.writing && detail.mine && !!detail.marks.error && detail.marks.error !== root.favoriteError
                text: detail.mine ? detail.marks.error || "" : ""
                Accessible.role: Accessible.StaticText
            }

            Flow {
                Layout.fillWidth: true
                visible: root.selectionCurrent && !root.readOnly
                spacing: 8
                Btn {
                    id: playNow
                    text: qsTr("Play now")
                    primary: true
                    enabled: detail.writable
                    onClicked: root.c.playCatalog(root.selected.id, false)
                }
                Btn {
                    text: qsTr("Add to queue")
                    enabled: detail.writable
                    onClicked: root.c.playCatalog(root.selected.id, true)
                }
            }

            // Favorites.
            ColumnLayout {
                visible: root.selectionCurrent && detail.favorite !== null && detail.favorite !== undefined
                Layout.fillWidth: true
                spacing: 4
                Copy { text: qsTr("Roon Favorites"); font.weight: Font.DemiBold; Accessible.role: Accessible.Heading }
                Muted {
                    visible: detail.mine && detail.marks.banned === true
                    text: qsTr("Banned in Roon. Changing its Favorites status can lift the ban.")
                }
                Muted {
                    visible: root.readOnly
                    text: detail.favorite ? qsTr("In Favorites") : qsTr("Not in Favorites")
                }
                Btn {
                    visible: !root.readOnly
                    text: detail.favorite ? qsTr("Remove from Favorites") : qsTr("Add to Favorites")
                    enabled: detail.writable
                    onClicked: root.mark("favorites", detail.favorite ? "remove" : "add")
                }
            }

            // Listen Later exists only for albums in Roon.
            ColumnLayout {
                visible: root.selectionCurrent && root.selected !== null && root.selected.kind === "album" && detail.later !== ""
                Layout.fillWidth: true
                spacing: 4
                Copy { text: qsTr("Listen Later"); font.weight: Font.DemiBold; Accessible.role: Accessible.Heading }
                Muted {
                    visible: root.readOnly
                    text: detail.later === "played" ? qsTr("Played")
                        : detail.later === "pending" ? qsTr("Pending") : qsTr("Not in Listen Later")
                }
                Flow {
                    Layout.fillWidth: true
                    visible: !root.readOnly
                    spacing: 8
                    Btn {
                        visible: detail.later === "removed"
                        text: qsTr("Add to Listen Later")
                        enabled: detail.writable
                        onClicked: root.mark("listenLater", "add")
                    }
                    Btn {
                        visible: detail.later === "pending"
                        text: qsTr("Mark played")
                        enabled: detail.writable
                        onClicked: root.mark("listenLater", "played")
                    }
                    Btn {
                        visible: detail.later === "played"
                        text: qsTr("Mark unplayed")
                        enabled: detail.writable
                        onClicked: root.mark("listenLater", "add")
                    }
                    Btn {
                        visible: detail.later !== "removed"
                        text: qsTr("Remove from Listen Later")
                        enabled: detail.writable
                        onClicked: root.mark("listenLater", "remove")
                    }
                }
            }
            Btn {
                visible: root.selectionCurrent && !root.blocked
                text: qsTr("Refresh from Roon")
                enabled: !detail.writing
                onClicked: root.pick(root.selected)
            }
        }
    }
}
