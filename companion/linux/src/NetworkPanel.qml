import QtQuick
import QtQuick.Controls
import QtQuick.Controls.Basic as Basic
import QtQuick.Layouts
import QtQuick.Window

// Local players, Roon discovery, approval and amplifier linking.
//
// The panel edits a draft of `backend.companion.settings` and sends the whole
// configuration through `connectLocal`. Credentials are write-only: the engine never
// returns them. Send a secret only on completion, and only for the endpoint it belongs to.
Item {
    id: root

    required property var host
    readonly property var c: backend.companion
    readonly property var hqp: backend.hqp
    readonly property var applied: c.settings ?? ({})
    readonly property var link: c.connection ?? ({})
    readonly property bool busy: c.busy
    readonly property string room: backend.zoneId
    readonly property bool amplifiers: c.local && c.running && applied.devices === true
    readonly property bool hqpSetup: c.local && c.running && applied.hqplayer === true
    property bool devicesNeeded: false
    readonly property string zoneName: {
        const zones = backend.zones ?? []
        for (let i = 0; i < zones.length; ++i) {
            if (zones[i].id === backend.zoneId)
                return String(zones[i].name ?? "")
        }
        return ""
    }
    readonly property string extensionName: String(link.extensionName ?? link.extension ?? "") || "HiPhi DJ"
    readonly property string serverName: String(link.serverName ?? link.server ?? "")
    readonly property string direct: link.state === "authorizing" && link.directID ? link.direct ?? "" : ""
    readonly property color onAccent: luminance(host.accent) > 0.45 ? "#06141f" : "#ffffff"
    readonly property color danger: host.color.hslLightness < 0.5 ? "#ff9a8f" : "#b3261e"

    // Draft state. `base` is what the engine reports; `draft` is what the form shows.
    property var base: defaults({})
    property var draft: defaults({})
    property bool attempted: false
    property bool clearLmsPassword: false
    property bool clearHqpPassword: false
    property bool clearMaToken: false
    property string editingGroup: ""
    property bool savePending: false
    property string retryAction: ""
    property bool selectingServer: false

    // Set before dispatch; busyChanged delivers the completion for this operation.
    property string phase: ""
    property string failure: ""
    property string result: ""
    property var choices: []
    property bool confirmingDisconnect: false
    property var pendingDevice: null
    property var chosenServer: null
    property string chosenBroker: ""
    property string linkRoom: ""

    readonly property bool dirty: JSON.stringify(draft) !== JSON.stringify(base)
        || lmsPassword.text !== "" || maToken.text !== "" || hqpPassword.text !== ""
        || clearLmsPassword || clearMaToken || clearHqpPassword || chosenServer !== null
    readonly property var issues: problems(draft)

    implicitHeight: Math.min(390, form.implicitHeight)

    function luminance(color) {
        return 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b
    }

    function str(value, fallback) {
        return value === undefined || value === null ? (fallback ?? "") : String(value)
    }

    function defaults(s) {
        const core = str(s.roonCoreID)
        return {
            roon: Boolean(s.roon),
            manual: str(s.roonHost) !== "",
            roonHost: str(s.roonHost),
            roonPort: str(s.roonPort, "9330"),
            roonServerID: str(s.roonServerID) || (!str(s.roonHost) ? core : ""),
            roonCoreID: core,
            roonBrokerID: str(s.roonBrokerID),
            roonLibrary: s.roonLibrary !== undefined ? Boolean(s.roonLibrary) : core !== "" || !s.roon,
            lms: Boolean(s.lms),
            lmsHost: str(s.lmsHost),
            lmsPort: str(s.lmsPort, "9000"),
            lmsUser: str(s.lmsUser),
            musicAssistant: Boolean(s.musicAssistant),
            maHost: str(s.maHost),
            maPort: str(s.maPort, "8095"),
            maTLS: s.maTLS !== undefined ? Boolean(s.maTLS) : true,
            openhome: Boolean(s.openhome),
            upnp: Boolean(s.upnp),
            hqplayer: Boolean(s.hqplayer),
            hqpHost: str(s.hqpHost),
            hqpPort: str(s.hqpPort, "4321"),
            hqpWebPort: str(s.hqpWebPort, "8088"),
            hqpUsername: str(s.hqpUsername),
            devices: Boolean(s.devices)
        }
    }

    function set(key, value) {
        const next = Object.assign({}, draft)
        next[key] = value
        if (key === "manual" || key === "roon") {
            choices = []
            chosenServer = null
            if (key === "manual") {
                next.roonHost = value && base.manual ? base.roonHost : ""
                next.roonServerID = value ? "" : base.roonServerID || base.roonCoreID
                next.roonCoreID = value && base.manual ? base.roonCoreID : ""
                next.roonBrokerID = !value || base.manual ? base.roonBrokerID : ""
            }
        }
        draft = next
        if (key === "lmsHost" || key === "lmsPort" || key === "lmsUser") {
            clearLmsPassword = false
            lmsPassword.clear()
        }
        if (key === "maHost" || key === "maPort" || key === "maTLS") {
            clearMaToken = false
            maToken.clear()
        }
        if (["hqplayer", "hqpHost", "hqpPort", "hqpWebPort", "hqpUsername"].includes(key)) {
            clearHqpPassword = false
            hqpPassword.clear()
        }
    }

    function noteEdit() {
        failure = ""
        result = ""
        retryAction = ""
    }

    function toggle(key, value) {
        set(key, value)
        noteEdit()
        editingGroup = ""
        queueSave()
    }

    function finishField(group, completed) {
        // Tab between fields for one endpoint without restarting in the middle of
        // entering its address and credentials. Enter explicitly completes it.
        if (editingGroup !== group
            || (!completed && root.Window.window?.activeFocusItem?.settingsGroup === group))
            return
        finishEdits()
    }

    function leavePanel() {
        confirmingDisconnect = false
        finishEdits()
    }

    function finishEdits() {
        if (editingGroup === "" && !savePending)
            return
        editingGroup = ""
        queueSave()
    }

    function queueSave() {
        savePending = true
        Qt.callLater(flushSave)
    }

    function validPort(value) {
        return /^\d{1,5}$/.test(value) && Number(value) >= 1 && Number(value) <= 65535
    }

    function validIp(value) {
        const v4 = /^((25[0-5]|2[0-4]\d|1\d{2}|[1-9]?\d)\.){3}(25[0-5]|2[0-4]\d|1\d{2}|[1-9]?\d)$/
        if (v4.test(value))
            return true
        const groups = value.replace(/[^:]+$/, tail => v4.test(tail) ? "0:0" : tail).split("::")
        if (groups.length > 2)
            return false
        let count = 0
        for (const group of groups) {
            if (group === "" && groups.length === 2)
                continue
            for (const word of group.split(":")) {
                if (!/^[0-9a-fA-F]{1,4}$/.test(word))
                    return false
                ++count
            }
        }
        return groups.length === 2 ? count < 8 : count === 8
    }

    function validName(value) {
        if (/^[0-9.]+$/.test(value))
            return validIp(value)
        return /^[A-Za-z0-9_](?:[A-Za-z0-9_-]*[A-Za-z0-9_])?(?:\.[A-Za-z0-9_](?:[A-Za-z0-9_-]*[A-Za-z0-9_])?)*\.?$/.test(value)
            || (value.startsWith("[") && value.endsWith("]") && value.includes(":")
                && validIp(value.slice(1, -1)))
    }

    function validCore(value) {
        return /^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$/.test(value)
    }

    function problems(d) {
        const p = {}
        const portText = qsTr("Enter a port between 1 and 65535.")
        const hostText = qsTr("Enter a host name or IP address, without http:// or a port.")
        if (d.roon && d.manual) {
            const host = d.roonHost.trim()
            if (host === "")
                p.roonHost = qsTr("Enter the Roon Server's IP address.")
            else if (!validIp(host))
                p.roonHost = qsTr("Enter an IP address such as 192.168.1.20, without http:// or a port.")
            if (!validPort(d.roonPort.trim()))
                p.roonPort = portText
            const core = d.roonCoreID.trim()
            if (d.roonLibrary) {
                if (core === "")
                    p.roonCoreID = qsTr("Enter the paired Core ID.")
                else if (!validCore(core) && !/^[0-9A-Fa-f]{32}$/.test(d.roonBrokerID.trim()))
                    p.roonBrokerID = qsTr("Enter the 32-digit hexadecimal broker ID.")
            }
        }
        if (d.roon && !d.manual && d.roonLibrary) {
            const id = chosenServer?.id || d.roonServerID
            const broker = chosenServer ? chosenBroker : d.roonBrokerID
            if (id !== "" && !validCore(id) && !/^[0-9A-Fa-f]{32}$/.test(broker.trim()))
                p.roonBrokerID = qsTr("Enter the 32-digit hexadecimal broker ID.")
        }
        for (const [on, host, port, hostKey, portKey] of [
                [d.lms, d.lmsHost, d.lmsPort, "lmsHost", "lmsPort"],
                [d.musicAssistant, d.maHost, d.maPort, "maHost", "maPort"],
                [d.hqplayer, d.hqpHost, d.hqpPort, "hqpHost", "hqpPort"]]) {
            if (!on)
                continue
            if (!validName(host.trim()))
                p[hostKey] = hostText
            if (!validPort(port.trim()))
                p[portKey] = portText
        }
        if (d.hqplayer && d.hqpWebPort.trim() !== "" && !validPort(d.hqpWebPort.trim()))
            p.hqpWebPort = portText
        if (d.hqplayer && hqpPassword.text !== "" && d.hqpUsername.trim() === "")
            p.hqpUsername = qsTr("Enter the username for this password.")
        if (d.lms && applied.lmsPasswordSaved === true && lmsMoved() && lmsPassword.text === "")
            p.lmsPassword = qsTr("Enter the password for this server, or restore the saved address and account.")
        if (d.musicAssistant && applied.maTokenSaved === true && maMoved() && maToken.text === "")
            p.maToken = qsTr("Enter the token for this server, or restore the saved connection settings.")
        if (d.hqplayer && applied.hqpPasswordSaved === true && hqpMoved() && hqpPassword.text === "")
            p.hqpPassword = qsTr("Enter the web password for this server, or restore the saved connection settings.")
        if (!d.roon && !d.lms && !d.musicAssistant && !d.openhome && !d.upnp && !d.hqplayer && !d.devices)
            p.providers = c.local ? qsTr("Use Disconnect local players to turn off the last player.")
                : qsTr("Turn on at least one player.")
        return p
    }

    // A saved secret belongs to the endpoint it was saved for. Never forward it to another one.
    function lmsMoved() {
        return base.lmsHost.trim() !== draft.lmsHost.trim() || Number(base.lmsPort) !== Number(draft.lmsPort)
            || base.lmsUser !== draft.lmsUser
    }

    function maMoved() {
        return base.maHost.trim() !== draft.maHost.trim() || Number(base.maPort) !== Number(draft.maPort)
            || base.maTLS !== draft.maTLS
    }

    function hqpMoved() {
        return base.hqpHost.trim() !== draft.hqpHost.trim() || Number(base.hqpPort) !== Number(draft.hqpPort)
            || Number(base.hqpWebPort || "8088") !== Number(draft.hqpWebPort || "8088")
            || base.hqpUsername !== draft.hqpUsername.trim()
    }

    function configuration(server) {
        const d = draft
        const config = {
            roon: d.roon, lms: d.lms, musicAssistant: d.musicAssistant, openhome: d.openhome,
            upnp: d.upnp, hqplayer: d.hqplayer, devices: d.devices, maTLS: d.maTLS,
            roonServerID: "", roonCoreID: "", roonBrokerID: "", roonLibrary: false,
            roonHost: "", lmsHost: "", lmsUser: "", maHost: "", hqpHost: ""
        }
        if (d.roon) {
            config.roonLibrary = d.roonLibrary
            if (!d.manual) {
                // Persist identity only. The address and advertised port come from discovery.
                config.roonServerID = server ? server.id : d.roonServerID
                if (d.roonLibrary) {
                    config.roonCoreID = config.roonServerID
                    config.roonBrokerID = validCore(config.roonCoreID) ? ""
                        : (server ? chosenBroker : d.roonBrokerID).trim()
                }
            } else {
                config.roonHost = d.roonHost.trim()
                config.roonPort = Number(d.roonPort)
                if (d.roonLibrary) {
                    config.roonCoreID = d.roonCoreID.trim()
                    config.roonBrokerID = validCore(config.roonCoreID) ? "" : d.roonBrokerID.trim()
                }
            }
        }
        if (d.lms) {
            config.lmsHost = d.lmsHost.trim()
            config.lmsPort = Number(d.lmsPort)
            config.lmsUser = d.lmsUser
            // Blank keeps the saved password for the same endpoint and user; a moved endpoint forgets it.
            if (clearLmsPassword)
                config.clearLmsPassword = true
            else if (lmsPassword.text !== "")
                config.lmsPassword = lmsPassword.text
        }
        if (d.musicAssistant) {
            config.maHost = d.maHost.trim()
            config.maPort = Number(d.maPort)
            if (clearMaToken)
                config.clearMaToken = true
            else if (maToken.text !== "")
                config.maToken = maToken.text
        }
        if (d.hqplayer) {
            config.hqpHost = d.hqpHost.trim()
            config.hqpPort = Number(d.hqpPort)
            if (d.hqpWebPort.trim() !== "")
                config.hqpWebPort = Number(d.hqpWebPort)
            config.hqpUsername = d.hqpUsername.trim()
            if (clearHqpPassword)
                config.clearHqpPassword = true
            else if (hqpPassword.text !== "")
                config.hqpPassword = hqpPassword.text
        }
        return config
    }

    function reveal(item) {
        if (!item)
            return
        for (let p = item; p; p = p.parent) {
            if (p === flick.contentItem) {
                const top = flick.contentItem.mapFromItem(item, 0, 0).y
                const bottom = top + item.height
                if (top < flick.contentY)
                    flick.contentY = Math.max(0, top - 8)
                else if (bottom > flick.contentY + flick.height)
                    flick.contentY = Math.min(Math.max(0, flick.contentHeight - flick.height), bottom - flick.height + 8)
                return
            }
        }
    }

    function begin(kind) {
        phase = kind
        failure = ""
        result = ""
        retryAction = ""
    }

    function discoverServers(select) {
        if (busy || !draft.roon || draft.manual)
            return
        choices = []
        chosenServer = null
        selectingServer = select
        begin("discover")
        c.discover()
    }

    function flushSave() {
        if (!savePending || busy || editingGroup !== "" || confirmingDisconnect)
            return
        savePending = false
        if ((!dirty && retryAction !== "save") || (choices.length > 0 && chosenServer === null))
            return
        attempted = true
        if (Object.keys(issues).length > 0) {
            if (issues.roonBrokerID && chosenServer && root.visible)
                discoveredBroker.inputField.forceActiveFocus()
            return
        }
        if (draft.roon && !draft.manual && chosenServer === null
            && (!base.roon || base.manual || draft.roonServerID === "")) {
            discoverServers(false)
            return
        }
        begin("save")
        c.connectLocal(configuration(chosenServer))
    }

    function retry() {
        if (retryAction === "discover")
            discoverServers(selectingServer)
        else if (retryAction === "save") {
            editingGroup = ""
            queueSave()
        } else {
            begin("refresh")
            c.refresh()
        }
    }

    function chooseServer(server) {
        if (server.id !== chosenServer?.id)
            chosenBroker = server.id === draft.roonServerID ? draft.roonBrokerID : ""
        chosenServer = server
        editingGroup = ""
        queueSave()
    }

    function cancelDiscovery() {
        choices = []
        chosenServer = null
        failure = ""
        retryAction = ""
        findServer.forceActiveFocus()
    }

    function focusDiscoveredServers() {
        const first = serverButtons.itemAt(0)
        if (first)
            first.forceActiveFocus()
    }

    function stopLocal() {
        if (!c.local || busy)
            return
        confirmingDisconnect = false
        savePending = false
        editingGroup = ""
        begin("disconnect")
        c.disconnectLocal()
    }

    function chooseDevice(device) {
        if (!amplifiers || zoneName === "" || busy)
            return
        if (device && !(c.devices.devices ?? []).some(item => item.device_id === device.device_id))
            return
        pendingDevice = null
        linkRoom = room
        begin(device ? "link" : "unlink")
        c.link(device ? device.device_id : "")
    }

    function loadDevices() {
        if (devicesNeeded && amplifiers && !busy) {
            devicesNeeded = false
            phase = "devices"
            c.loadDevices()
        }
    }

    function settle() {
        const kind = phase
        phase = ""
        const notice = c.notice
        if (kind === "discover") {
            const servers = c.servers
            if (servers.length === 0) {
                failure = notice !== "" ? notice
                    : qsTr("No Roon Server found. Check your network, or enter the server's IP address.")
                retryAction = "discover"
                flick.contentY = 0
            } else {
                choices = servers
                if (!selectingServer && servers.length === 1
                    && (draft.roonServerID === "" || draft.roonServerID === servers[0].id))
                    chooseServer(servers[0])
                else if (root.visible)
                    Qt.callLater(focusDiscoveredServers)
            }
        } else if (kind === "save") {
            failure = notice
            if (notice === "" && c.local && c.running) {
                result = qsTr("Local player settings saved.")
                resetDraft()
                devicesNeeded = amplifiers
            } else {
                retryAction = "save"
                flick.contentY = 0
            }
        } else if (kind === "disconnect") {
            flick.contentY = 0
            failure = notice
            if (!c.local) {
                if (notice === "")
                    result = qsTr("Local players disconnected.")
                resetDraft()
                pendingDevice = null
            }
        } else if (kind === "refresh" || (kind === "devices" && notice !== "")) {
            failure = notice
        } else if ((kind === "link" || kind === "unlink") && linkRoom === backend.zoneId) {
            if (notice !== "") {
                failure = notice
            } else {
                result = kind === "link" ? qsTr("Amplifier linked.") : qsTr("Amplifier unlinked.")
                devicesNeeded = true
            }
        }
    }

    function resetDraft() {
        base = defaults(applied)
        draft = base
        attempted = false
        savePending = false
        editingGroup = ""
        choices = []
        chosenServer = null
        clearLmsPassword = false
        clearMaToken = false
        clearHqpPassword = false
        lmsPassword.clear()
        maToken.clear()
        hqpPassword.clear()
    }

    function libraryText(status) {
        switch (status) {
        case "pairing":
            return link.state === "authorizing" ? ""
                : qsTr("In Roon, open Settings → Extensions on this server and enable %1.").arg(extensionName)
        case "connecting":
            return qsTr("Connecting to the Roon library…")
        case "unavailable":
            return qsTr("Can't reach the Roon library. Check your network and Roon Server, then refresh.")
        case "readOnly":
            return qsTr("Roon library connected. Favorites and Listen Later are read only.")
        case "ready":
            return qsTr("Roon library connected.")
        default:
            return ""
        }
    }

    function providers() {
        const names = []
        if (applied.roon) names.push("Roon")
        if (applied.lms) names.push("Lyrion")
        if (applied.musicAssistant) names.push("Music Assistant")
        if (applied.hqplayer) names.push("HQPlayer")
        if (applied.openhome) names.push("OpenHome")
        if (applied.upnp) names.push("UPnP")
        if (applied.devices) names.push(qsTr("Amplifiers"))
        return names.join(", ")
    }

    function linkedDevice() {
        const links = c.devices?.links ?? []
        for (const item of links) {
            if (item.zone_id === backend.zoneId)
                return str(item.device_id)
        }
        return ""
    }

    function otherRooms(deviceId) {
        const names = []
        const zones = backend.zones ?? []
        for (const item of c.devices?.links ?? []) {
            if (item.device_id !== deviceId || item.zone_id === backend.zoneId)
                continue
            const zone = zones.find(z => z.id === item.zone_id)
            names.push(zone ? String(zone.name) : qsTr("another room"))
        }
        return names.join(", ")
    }

    onRoomChanged: pendingDevice = null
    onAmplifiersChanged: {
        devicesNeeded = amplifiers
        if (devicesNeeded)
            Qt.callLater(loadDevices)
        else
            pendingDevice = null
    }

    onAppliedChanged: {
        const next = defaults(applied)
        if (JSON.stringify(next) === JSON.stringify(base))
            return
        if (!c.local) {
            resetDraft()
            noteEdit()
        } else {
            const updateDraft = phase !== "save" && !dirty
            base = next
            if (updateDraft)
                draft = next
        }
    }

    function focusFirst() { flick.forceActiveFocus() }

    Component.onCompleted: {
        base = defaults(applied)
        draft = defaults(applied)
        if (amplifiers) {
            devicesNeeded = true
            Qt.callLater(loadDevices)
        }
    }

    Connections {
        target: root.c
        function onBusyChanged() {
            if (!root.c.busy) {
                root.settle()
                if (root.savePending)
                    Qt.callLater(root.flushSave)
                if (root.devicesNeeded)
                    Qt.callLater(root.loadDevices)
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

    component Rule: Rectangle {
        Layout.fillWidth: true
        Layout.preferredHeight: 1
        color: root.host.rule
        Accessible.ignored: true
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
            textFormat: Text.PlainText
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
        property string key
        property string group: key.startsWith("roon") ? "roon" : key.startsWith("lms") ? "lms"
            : key.startsWith("ma") ? "ma" : key.startsWith("hqp") ? "hqp" : ""
        property string label
        property string error: ""
        property string hint: ""
        property bool secret: false
        property alias text: input.text
        property alias placeholder: input.placeholderText
        property alias inputField: input
        signal edited(string value)
        function clear() { input.clear() }
        Layout.fillWidth: true
        Layout.minimumWidth: 0
        spacing: 4

        Copy { text: entry.label }
        Basic.TextField {
            id: input
            readonly property string settingsGroup: entry.group
            objectName: entry.key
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
            echoMode: entry.secret ? TextInput.Password : TextInput.Normal
            inputMethodHints: (entry.secret ? Qt.ImhSensitiveData : Qt.ImhUrlCharactersOnly) | Qt.ImhNoPredictiveText
                | Qt.ImhNoAutoUppercase
            Accessible.name: entry.label
            Accessible.description: entry.error !== "" ? entry.error : entry.hint
            Accessible.passwordEdit: entry.secret
            onTextEdited: {
                root.editingGroup = entry.group
                root.noteEdit()
                entry.edited(text)
            }
            onAccepted: root.finishField(entry.group, true)
            onEditingFinished: Qt.callLater(root.finishField, entry.group, false)
            onActiveFocusChanged: if (!activeFocus)
                Qt.callLater(root.finishField, entry.group, false)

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
        Muted {
            visible: entry.error === "" && entry.hint !== ""
            text: entry.hint
        }
    }

    Flickable {
        id: flick
        anchors.fill: parent
        contentWidth: width
        contentHeight: form.implicitHeight
        boundsBehavior: Flickable.StopAtBounds
        clip: true

        ScrollBar.vertical: ScrollBar {}

        ColumnLayout {
            id: form
            width: Math.max(0, flick.width - 12)
            spacing: 10

            Muted {
                text: root.c.local
                    ? qsTr("HiPhi DJ is using players on this network directly.")
                    : backend.url !== ""
                        ? qsTr("Connecting here switches HiPhi DJ from your bridge to players on this network. Use Settings to return to a bridge.")
                        : qsTr("HiPhi DJ connects to your players directly. No bridge or sign-in is needed.")
            }

            // Status
            ColumnLayout {
                Layout.fillWidth: true
                spacing: 6
                visible: root.c.local || root.busy || root.failure !== "" || root.result !== ""

                Copy {
                    visible: root.c.local
                    font.weight: Font.DemiBold
                    text: !root.c.running ? qsTr("Local players are stopped.")
                        : root.providers() !== "" ? qsTr("Local players enabled: %1").arg(root.providers())
                        : qsTr("Local players are running.")
                }
                Copy {
                    visible: root.busy
                    color: root.host.quietInk
                    text: root.phase === "discover" ? qsTr("Finding Roon Server…")
                        : root.phase === "disconnect" ? qsTr("Disconnecting…")
                        : root.phase === "link" || root.phase === "unlink" ? qsTr("Updating amplifier…")
                        : root.phase === "save" ? qsTr("Connecting…") : qsTr("Working…")
                    Accessible.role: Accessible.StatusBar
                }
                Copy {
                    visible: root.failure !== ""
                    text: root.failure
                    color: root.danger
                    Accessible.role: Accessible.AlertMessage
                }
                Btn {
                    visible: root.retryAction !== "" || (root.c.local && !root.c.running)
                    text: root.retryAction === "" ? qsTr("Reconnect") : qsTr("Try again")
                    enabled: !root.busy && !root.confirmingDisconnect
                    onClicked: root.retry()
                }
                Copy {
                    visible: root.result !== "" && root.failure === ""
                    text: root.result
                    Accessible.role: Accessible.StatusBar
                }

                // Roon state
                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 6
                    visible: root.c.local && root.applied.roon === true

                    Copy {
                        visible: root.link.state === "connecting"
                        text: qsTr("Connecting to Roon Server…")
                    }
                    ColumnLayout {
                        Layout.fillWidth: true
                        visible: root.link.state === "authorizing"
                        spacing: 6

                        Heading {
                            text: !root.direct ? qsTr("Authorize in Roon")
                                : root.direct === "ready" ? qsTr("Connected directly to %1").arg(root.serverName)
                                : root.direct === "connecting" ? qsTr("Connecting directly to %1…").arg(root.serverName)
                                : root.direct === "unavailable" ? qsTr("Direct connection unavailable for %1").arg(root.serverName)
                                : qsTr("Waiting for approval on %1").arg(root.serverName)
                        }
                        Copy {
                            visible: root.direct !== ""
                            text: qsTr("We recommend enabling %1 in Roon → Settings → Extensions. DJ will use the direct connection only for features the extension doesn’t support.").arg(root.extensionName)
                        }
                        Copy {
                            visible: !root.direct
                            text: root.serverName !== ""
                                ? qsTr("In Roon on %1, open Settings → Extensions and tap Enable next to %2.")
                                    .arg(root.serverName).arg(root.extensionName)
                                : qsTr("In Roon, open Settings → Extensions and tap Enable next to %1.").arg(root.extensionName)
                        }
                        Muted {
                            visible: !root.direct
                            text: qsTr("Keep HiPhi DJ open until your rooms appear. You can approve it from another device.")
                        }
                        Btn {
                            readonly property bool start: root.direct === "available"
                            property string pressedID: ""
                            property bool pressedStart: false
                            visible: root.direct !== ""
                            enabled: !root.busy && root.c.running && !root.confirmingDisconnect
                            text: start ? qsTr("Use direct while waiting for approval") : qsTr("Stop direct connection")
                            Accessible.description: root.serverName
                            onPressed: {
                                pressedID = root.link.directID
                                pressedStart = start
                            }
                            onCanceled: pressedID = ""
                            onClicked: {
                                // A new registration can arrive between press and release.
                                const stale = pressedID && (pressedID !== root.link.directID || pressedStart !== start)
                                pressedID = ""
                                if (stale || !visible || !enabled)
                                    return
                                root.begin("refresh")
                                root.c.useDirectRoon(root.link.directID, start)
                            }
                        }
                        Btn {
                            visible: !root.direct || root.direct === "available"
                            text: qsTr("Request approval again")
                            enabled: !root.busy && root.c.running
                            onClicked: {
                                root.begin("refresh")
                                root.c.retryApproval()
                            }
                        }
                    }
                    ColumnLayout {
                        Layout.fillWidth: true
                        visible: root.link.state === "connected"
                        spacing: 6

                        Copy {
                            text: root.serverName !== ""
                                ? qsTr("Roon is connected to %1.").arg(root.serverName)
                                : qsTr("Roon is connected.")
                        }
                        Muted {
                            visible: !(backend.zones ?? []).some(z => String(z.id).startsWith("roon:"))
                            text: qsTr("Roon is authorized. Enable a room in Roon under Settings → Audio.")
                        }
                        Btn {
                            text: qsTr("Refresh rooms")
                            enabled: !root.busy
                            onClicked: root.c.refresh()
                        }
                    }
                    Copy {
                        visible: root.link.state === "offline"
                        text: qsTr("Roon Server is offline. Check your network and Roon Server, then refresh.")
                    }
                    Btn {
                        visible: root.link.state === "offline" || root.c.libraryStatus === "unavailable"
                        text: qsTr("Refresh connection")
                        enabled: !root.busy && root.c.running
                        onClicked: {
                            root.begin("refresh")
                            root.c.refresh()
                        }
                    }
                    Copy {
                        visible: root.libraryText(String(root.c.libraryStatus)) !== "" && root.applied.roonLibrary === true
                        color: root.host.quietInk
                        text: root.libraryText(String(root.c.libraryStatus))
                    }
                }
            }

            Rule { visible: root.c.local }

            ColumnLayout {
                Layout.fillWidth: true
                spacing: 8
                visible: root.hqpSetup

                Heading { text: qsTr("HQPlayer DSP") }
                Muted {
                    text: root.hqp.canPair
                        ? qsTr("Pair this source with HQPlayer to expose its DSP controls. Pairing does not change playback or routing.")
                        : root.hqp.canUnpair ? qsTr("HQPlayer is paired with this source. Unpairing removes its DSP controls without changing playback or routing.")
                        : root.hqp.paired ? qsTr("This room controls HQPlayer directly.")
                        : root.room === "" ? qsTr("Choose a source room or HQPlayer from the room picker.")
                        : !root.hqp.instance ? qsTr("Waiting for HQPlayer. Check the server and control port below.")
                        : qsTr("HQPlayer cannot be paired with this room.")
                }
                Copy {
                    visible: root.hqp.error !== ""
                    text: root.hqp.error
                    color: root.danger
                    Accessible.role: Accessible.AlertMessage
                }
                Flow {
                    Layout.fillWidth: true
                    spacing: 8

                    Btn {
                        text: qsTr("Pair HQPlayer DSP")
                        primary: true
                        visible: root.hqp.canPair
                        enabled: !root.hqp.busy && !root.busy
                        onClicked: root.hqp.pair(root.hqp.revision)
                    }
                    Btn {
                        text: qsTr("Open HQPlayer")
                        visible: root.hqp.paired
                        onClicked: root.host.openPanel("hqp")
                    }
                    Btn {
                        text: qsTr("Unpair HQPlayer DSP")
                        destructive: true
                        visible: root.hqp.canUnpair
                        enabled: !root.hqp.busy && !root.busy
                        onClicked: root.hqp.unpair(root.hqp.revision)
                    }
                }
            }
            Rule { visible: root.hqpSetup }

            // Amplifier link for the pinned room
            ColumnLayout {
                Layout.fillWidth: true
                spacing: 8
                visible: root.amplifiers

                Heading { text: qsTr("Amplifier") }
                Copy {
                    visible: root.zoneName === ""
                    text: qsTr("Choose a room to link an amplifier.")
                }
                Muted {
                    visible: root.zoneName !== ""
                    text: qsTr("Link an amplifier to control its volume from %1. The input won't change. Amplifier support is experimental.")
                        .arg(root.zoneName)
                }
                Muted {
                    visible: root.zoneName !== "" && (root.c.devices?.devices ?? []).length === 0 && !root.busy
                    text: qsTr("No amplifiers found. Check that they are on and on this network, then refresh.")
                }

                Repeater {
                    model: root.zoneName !== "" ? (root.c.devices?.devices ?? []) : []
                    delegate: RowLayout {
                        id: deviceRow
                        required property var modelData
                        readonly property bool linked: String(modelData.device_id) === root.linkedDevice()
                        readonly property string elsewhere: root.otherRooms(String(modelData.device_id))
                        Layout.fillWidth: true
                        spacing: 8

                        ColumnLayout {
                            Layout.fillWidth: true
                            Layout.minimumWidth: 0
                            spacing: 1
                            Copy { text: String(deviceRow.modelData.name ?? "") }
                            Muted {
                                text: deviceRow.linked ? qsTr("%1 · Linked to this room").arg(String(deviceRow.modelData.model ?? ""))
                                    : deviceRow.elsewhere !== "" ? qsTr("%1 · Linked to %2").arg(String(deviceRow.modelData.model ?? "")).arg(deviceRow.elsewhere)
                                    : String(deviceRow.modelData.model ?? "")
                            }
                        }
                        Btn {
                            text: deviceRow.linked ? qsTr("Linked") : qsTr("Link")
                            enabled: !root.busy && !deviceRow.linked
                            Accessible.name: deviceRow.linked
                                ? qsTr("%1 is linked to this room").arg(String(deviceRow.modelData.name))
                                : qsTr("Link %1").arg(String(deviceRow.modelData.name))
                            onClicked: {
                                root.pendingDevice = deviceRow.modelData
                                Qt.callLater(() => linkCancel.forceActiveFocus())
                            }
                        }
                    }
                }

                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 6
                    visible: root.pendingDevice !== null

                    Heading { text: qsTr("Control amplifier volume from this room?") }
                    Copy {
                        text: root.pendingDevice
                            ? qsTr("Volume for %1 will use %2. The input won't change.")
                                .arg(root.zoneName).arg(String(root.pendingDevice.name)) : ""
                    }
                    Flow {
                        Layout.fillWidth: true
                        spacing: 8
                        Btn {
                            text: qsTr("Link amplifier")
                            primary: true
                            enabled: !root.busy
                            onClicked: root.chooseDevice(root.pendingDevice)
                        }
                        Btn {
                            id: linkCancel
                            text: qsTr("Cancel")
                            onClicked: root.pendingDevice = null
                        }
                    }
                }

                Flow {
                    Layout.fillWidth: true
                    spacing: 8
                    Btn {
                        text: qsTr("Refresh amplifiers")
                        enabled: !root.busy && root.c.running
                        onClicked: {
                            root.devicesNeeded = true
                            root.loadDevices()
                        }
                    }
                    Btn {
                        text: qsTr("Unlink amplifier")
                        destructive: true
                        visible: root.linkedDevice() !== ""
                        enabled: !root.busy
                        onClicked: root.chooseDevice(null)
                    }
                }
            }

            Rule { visible: root.amplifiers }

            // Discovered servers to choose from
            ColumnLayout {
                Layout.fillWidth: true
                spacing: 6
                visible: root.choices.length > 0

                Heading { text: qsTr("Choose a Roon Server") }
                Repeater {
                    id: serverButtons
                    model: root.choices
                    delegate: Btn {
                        required property var modelData
                        Layout.fillWidth: true
                        Layout.minimumWidth: 0
                        text: qsTr("%1 · %2").arg(String(modelData.name)).arg(String(modelData.host))
                        enabled: !root.busy
                        primary: modelData.id === root.chosenServer?.id
                        onClicked: root.chooseServer(modelData)
                    }
                }
                Entry {
                    id: discoveredBroker
                    group: "roon"
                    visible: root.chosenServer !== null && root.draft.roonLibrary
                        && !root.validCore(root.chosenServer?.id || "")
                    label: qsTr("Broker ID")
                    text: root.chosenBroker
                    error: root.attempted ? (root.issues.roonBrokerID ?? "") : ""
                    onEdited: value => root.chosenBroker = value
                }
                Flow {
                    Layout.fillWidth: true
                    spacing: 8
                    Btn {
                        text: qsTr("Cancel")
                        enabled: !root.busy
                        onClicked: root.cancelDiscovery()
                    }
                }
            }

            Heading { text: qsTr("Local network") }
            Copy {
                visible: root.attempted && root.issues.providers !== undefined
                text: root.issues.providers ?? ""
                color: root.danger
            }

            ColumnLayout {
                Layout.fillWidth: true
                spacing: 6
                enabled: !root.busy && !root.confirmingDisconnect

                // Roon
                Toggle {
                    text: qsTr("Roon")
                    checked: root.draft.roon
                    onToggled: root.toggle("roon", checked)
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    Layout.leftMargin: 12
                    spacing: 6
                    visible: root.draft.roon

                    Toggle {
                        text: qsTr("Enter address manually")
                        checked: root.draft.manual
                        onToggled: root.toggle("manual", checked)
                    }
                    Muted {
                        visible: !root.draft.manual
                        text: qsTr("HiPhi DJ finds Roon Server on your network. Choose the server you want to connect to.")
                    }
                    Btn {
                        id: findServer
                        visible: !root.draft.manual
                        text: qsTr("Find Roon Server")
                        onClicked: root.discoverServers(true)
                    }
                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 8
                        visible: root.draft.manual
                        Entry {
                            key: "roonHost"
                            label: qsTr("Roon Server IP address")
                            text: root.draft.roonHost
                            placeholder: "192.168.1.20"
                            error: root.attempted || text !== "" ? (root.issues.roonHost ?? "") : ""
                            onEdited: value => root.set("roonHost", value)
                        }
                        Entry {
                            key: "roonPort"
                            label: qsTr("Port")
                            Layout.maximumWidth: 96
                            Layout.preferredWidth: 96
                            text: root.draft.roonPort
                            error: root.attempted || text !== "" ? (root.issues.roonPort ?? "") : ""
                            onEdited: value => root.set("roonPort", value)
                        }
                    }
                    Toggle {
                        text: qsTr("Roon library")
                        checked: root.draft.roonLibrary
                        onToggled: root.toggle("roonLibrary", checked)
                    }
                    Muted {
                        visible: root.draft.roonLibrary
                        text: qsTr("Roon library adds track details and lyrics when available, and lets you edit Favorites and Listen Later. It is optional; playback works without it.")
                    }
                    Entry {
                        visible: root.draft.roonLibrary && root.draft.manual
                        key: "roonCoreID"
                        label: qsTr("Paired Core ID")
                        text: root.draft.roonCoreID
                        error: root.attempted ? (root.issues.roonCoreID ?? "") : ""
                        onEdited: value => root.set("roonCoreID", value)
                    }
                    Entry {
                        visible: root.draft.roonLibrary && root.chosenServer === null
                            && (root.draft.manual
                                ? root.draft.roonCoreID.trim() !== "" && !root.validCore(root.draft.roonCoreID.trim())
                                : root.draft.roonServerID !== "" && !root.validCore(root.draft.roonServerID))
                        key: "roonBrokerID"
                        label: qsTr("Broker ID")
                        text: root.draft.roonBrokerID
                        error: root.attempted ? (root.issues.roonBrokerID ?? "") : ""
                        onEdited: value => root.set("roonBrokerID", value)
                    }
                    Muted {
                        text: qsTr("In Roon, go to Settings → Extensions and enable %1.").arg(root.extensionName)
                    }
                }

                Rule {}

                // Lyrion
                Toggle {
                    text: qsTr("Lyrion Music Server (LMS)")
                    checked: root.draft.lms
                    onToggled: root.toggle("lms", checked)
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    Layout.leftMargin: 12
                    spacing: 6
                    visible: root.draft.lms

                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 8
                        Entry {
                            key: "lmsHost"
                            label: qsTr("Server")
                            text: root.draft.lmsHost
                            placeholder: qsTr("Host or IP address")
                            error: root.attempted || text !== "" ? (root.issues.lmsHost ?? "") : ""
                            onEdited: value => root.set("lmsHost", value)
                        }
                        Entry {
                            key: "lmsPort"
                            label: qsTr("Port")
                            Layout.maximumWidth: 96
                            Layout.preferredWidth: 96
                            text: root.draft.lmsPort
                            error: root.attempted || text !== "" ? (root.issues.lmsPort ?? "") : ""
                            onEdited: value => root.set("lmsPort", value)
                        }
                    }
                    Entry {
                        group: "lms"
                        label: qsTr("Username")
                        text: root.draft.lmsUser
                        onEdited: value => root.set("lmsUser", value)
                    }
                    Entry {
                        id: lmsPassword
                        key: "lmsPassword"
                        error: root.attempted ? (root.issues.lmsPassword ?? "") : ""
                        label: qsTr("Password")
                        secret: true
                        enabled: !root.clearLmsPassword
                        hint: root.applied.lmsPasswordSaved !== true ? ""
                            : root.lmsMoved() ? qsTr("Enter the password again. Saved passwords stay with the server they were saved for.")
                            : qsTr("A password is saved. Leave blank to keep it.")
                    }
                    Toggle {
                        visible: root.applied.lmsPasswordSaved === true && !root.lmsMoved()
                        text: qsTr("Remove saved password")
                        checked: root.clearLmsPassword
                        onToggled: {
                            root.clearLmsPassword = checked
                            root.noteEdit()
                            if (checked)
                                lmsPassword.clear()
                            root.editingGroup = ""
                            root.queueSave()
                        }
                    }
                    Muted { text: qsTr("Lyrion sends credentials over HTTP. Only sign in on a trusted network.") }
                }

                Rule {}

                // Music Assistant
                Toggle {
                    text: qsTr("Music Assistant")
                    checked: root.draft.musicAssistant
                    onToggled: root.toggle("musicAssistant", checked)
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    Layout.leftMargin: 12
                    spacing: 6
                    visible: root.draft.musicAssistant

                    RowLayout {
                        Layout.fillWidth: true
                        spacing: 8
                        Entry {
                            key: "maHost"
                            label: qsTr("Server")
                            text: root.draft.maHost
                            placeholder: qsTr("Host or IP address")
                            error: root.attempted || text !== "" ? (root.issues.maHost ?? "") : ""
                            onEdited: value => root.set("maHost", value)
                        }
                        Entry {
                            key: "maPort"
                            label: qsTr("Port")
                            Layout.maximumWidth: 96
                            Layout.preferredWidth: 96
                            text: root.draft.maPort
                            error: root.attempted || text !== "" ? (root.issues.maPort ?? "") : ""
                            onEdited: value => root.set("maPort", value)
                        }
                    }
                    Toggle {
                        text: qsTr("Use TLS")
                        checked: root.draft.maTLS
                        onToggled: root.toggle("maTLS", checked)
                    }
                    Entry {
                        id: maToken
                        group: "ma"
                        error: root.attempted ? (root.issues.maToken ?? "") : ""
                        label: qsTr("Access token")
                        secret: true
                        enabled: !root.clearMaToken
                        hint: root.applied.maTokenSaved !== true ? qsTr("Paste the token from Music Assistant.")
                            : root.maMoved() ? qsTr("Enter the token again. Saved tokens stay with the server they were saved for.")
                            : qsTr("A token is saved. Leave blank to keep it.")
                    }
                    Toggle {
                        visible: root.applied.maTokenSaved === true && !root.maMoved()
                        text: qsTr("Remove saved token")
                        checked: root.clearMaToken
                        onToggled: {
                            root.clearMaToken = checked
                            root.noteEdit()
                            if (checked)
                                maToken.clear()
                            root.editingGroup = ""
                            root.queueSave()
                        }
                    }
                    Copy {
                        visible: !root.draft.maTLS
                        color: root.danger
                        font.pixelSize: 12
                        text: qsTr("With TLS off, anyone who can read your network traffic can see the token. Use a trusted network.")
                    }
                }

                Rule {}

                // Discovery-only providers
                Heading { text: qsTr("Network discovery") }
                Toggle {
                    text: qsTr("OpenHome")
                    checked: root.draft.openhome
                    onToggled: root.toggle("openhome", checked)
                }
                Toggle {
                    text: qsTr("UPnP")
                    checked: root.draft.upnp
                    onToggled: root.toggle("upnp", checked)
                }
                Toggle {
                    text: qsTr("Amplifiers")
                    checked: root.draft.devices
                    onToggled: root.toggle("devices", checked)
                }

                Rule {}

                // HQPlayer
                Toggle {
                    text: qsTr("HQPlayer")
                    checked: root.draft.hqplayer
                    onToggled: root.toggle("hqplayer", checked)
                }
                RowLayout {
                    Layout.fillWidth: true
                    Layout.leftMargin: 12
                    spacing: 8
                    visible: root.draft.hqplayer
                    Entry {
                        key: "hqpHost"
                        label: qsTr("Server")
                        text: root.draft.hqpHost
                        placeholder: qsTr("Host or IP address")
                        error: root.attempted || text !== "" ? (root.issues.hqpHost ?? "") : ""
                        onEdited: value => root.set("hqpHost", value)
                    }
                    Entry {
                        key: "hqpPort"
                        label: qsTr("Control port")
                        Layout.maximumWidth: 96
                        Layout.preferredWidth: 96
                        text: root.draft.hqpPort
                        error: root.attempted || text !== "" ? (root.issues.hqpPort ?? "") : ""
                        onEdited: value => root.set("hqpPort", value)
                    }
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    Layout.leftMargin: 12
                    spacing: 8
                    visible: root.draft.hqplayer

                    Muted { text: qsTr("Optional HQPlayer Embedded web login for saved profiles.") }
                    Entry {
                        key: "hqpWebPort"
                        label: qsTr("Web port")
                        text: root.draft.hqpWebPort
                        placeholder: "8088"
                        error: root.issues.hqpWebPort ?? ""
                        onEdited: value => root.set("hqpWebPort", value)
                    }
                    Entry {
                        key: "hqpUsername"
                        label: qsTr("Web username")
                        text: root.draft.hqpUsername
                        error: root.issues.hqpUsername ?? ""
                        onEdited: value => root.set("hqpUsername", value)
                    }
                    Entry {
                        id: hqpPassword
                        group: "hqp"
                        error: root.attempted ? (root.issues.hqpPassword ?? "") : ""
                        label: qsTr("Web password")
                        secret: true
                        enabled: !root.clearHqpPassword
                        hint: root.applied.hqpPasswordSaved === true && !root.hqpMoved()
                            ? qsTr("Leave blank to keep the saved password.") : ""
                    }
                    Toggle {
                        visible: root.applied.hqpPasswordSaved === true && !root.hqpMoved()
                        text: qsTr("Remove saved web password")
                        checked: root.clearHqpPassword
                        onToggled: {
                            root.clearHqpPassword = checked
                            root.noteEdit()
                            if (checked)
                                hqpPassword.clear()
                            root.editingGroup = ""
                            root.queueSave()
                        }
                    }
                }
            }

            Flow {
                Layout.fillWidth: true
                spacing: 8

                Btn {
                    text: qsTr("Revert edits")
                    visible: root.dirty
                    enabled: !root.busy
                    onClicked: {
                        root.resetDraft()
                        root.noteEdit()
                    }
                }
                Btn {
                    text: qsTr("Disconnect local players")
                    visible: root.c.local && !root.confirmingDisconnect
                    destructive: true
                    enabled: !root.busy
                    onClicked: {
                        root.confirmingDisconnect = true
                        Qt.callLater(() => disconnectCancel.forceActiveFocus())
                    }
                }
            }

            ColumnLayout {
                Layout.fillWidth: true
                spacing: 6
                visible: root.confirmingDisconnect

                Heading { text: qsTr("Disconnect all local players?") }
                Copy {
                    text: qsTr("HiPhi DJ stops controlling these players and forgets these settings, including any saved passwords and tokens. You can connect again at any time.")
                }
                Flow {
                    Layout.fillWidth: true
                    spacing: 8
                    Btn {
                        text: qsTr("Disconnect")
                        destructive: true
                        enabled: !root.busy
                        onClicked: root.stopLocal()
                    }
                    Btn {
                        id: disconnectCancel
                        text: qsTr("Cancel")
                        onClicked: root.leavePanel()
                    }
                }
            }

            Item { Layout.preferredHeight: 4 }
        }
    }
}
