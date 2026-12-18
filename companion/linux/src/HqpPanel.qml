import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import QtQuick.Window

Item {
    id: root
    required property var host
    readonly property var hqp: backend.hqp
    readonly property var snapshot: hqp.snapshot ?? ({})
    readonly property var status: snapshot.status ?? ({})
    readonly property var player: snapshot.room ?? ({})
    readonly property string revision: hqp.revision
    readonly property var running: status.pipeline ?? ({})
    readonly property var options: status.options ?? ({})
    readonly property bool usable: hqp.available && !hqp.busy
    readonly property bool canAsk: backend.agentAvailable && backend.signedIn
    readonly property bool seekable: hqp.available && player.canSeek === true
        && Number(player.current?.duration) > 0 && typeof player.seekPosition === "number"
        && Boolean(snapshot.recordingRevision)
    readonly property bool hasVolume: hqp.available && typeof player.volume === "number"
        && typeof player.volumeMin === "number" && typeof player.volumeMax === "number"
        && player.volumeMax > player.volumeMin && Number(player.volumeStep) > 0
    readonly property var agentProposal: hqp.proposal ?? ({})
    readonly property real volume: Number(hqp.projectedVolume ?? player.volume)
    property ComboBox openChoice: null
    property bool mounted: false
    property var profileProposal: null
    property bool externalOpen: false
    property string externalRevision: ""
    property string externalIssue: ""
    property double now: Date.now()
    readonly property real duration: seekable ? player.current.duration : 0
    readonly property real position: seekable ? Math.max(0, Math.min(duration, player.seekPosition
        + (player.playing && snapshot.receivedAt > 0 ? Math.max(0, now - snapshot.receivedAt) / 1000 : 0))) : 0
    readonly property bool watching: mounted && visible && host.visible

    implicitHeight: form.implicitHeight
    onWatchingChanged: hqp.setWatching(watching)
    Component.onCompleted: mounted = true
    Component.onDestruction: if (watching) hqp.setWatching(false)

    function focusFirst() { flick.forceActiveFocus() }

    function timeLabel(seconds) {
        const whole = Math.floor(seconds)
        return qsTr("%1:%2").arg(Math.floor(whole / 60)).arg(String(whole % 60).padStart(2, "0"))
    }

    function submitQuestion(allowProposal) {
        if (hqp.ask(question.text.trim(), allowProposal))
            question.clear()
    }

    function reveal(item) {
        for (let p = item; p; p = p.parent) {
            if (p !== flick.contentItem)
                continue
            const top = flick.contentItem.mapFromItem(item, 0, 0).y
            if (top < flick.contentY)
                flick.contentY = Math.max(0, top - 8)
            else if (top + item.height > flick.contentY + flick.height)
                flick.contentY = Math.min(Math.max(0, flick.contentHeight - flick.height),
                    top + item.height - flick.height + 8)
            return
        }
    }

    onRevisionChanged: {
        profileProposal = null
        openChoice?.popup.close()
        question?.clear()
        externalOpen = false
        externalRevision = ""
        externalIssue = ""
        externalReply?.clear()
    }

    Connections {
        target: root.Window.window
        function onActiveFocusItemChanged() { root.reveal(root.Window.window.activeFocusItem) }
    }

    Timer {
        interval: 500
        repeat: true
        running: root.seekable && root.player.playing === true && root.watching
        onRunningChanged: if (running) root.now = Date.now()
        onTriggered: root.now = Date.now()
    }

    component Copy: Label {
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

    component Section: Copy {
        font.pixelSize: 15
        font.weight: Font.DemiBold
        Layout.topMargin: 8
        Accessible.role: Accessible.Heading
    }

    component Editor: ComboBox {
        id: editor
        property string label
        property string lease: ""
        Layout.fillWidth: true
        Layout.minimumWidth: 0
        Accessible.name: label
        contentItem: Label {
            text: editor.displayText
            textFormat: Text.PlainText
            color: root.host.ink
            verticalAlignment: Text.AlignVCenter
            elide: Text.ElideRight
        }
        onEnabledChanged: if (!enabled) popup.close()
        Connections {
            target: editor.popup
            function onAboutToShow() {
                editor.lease = root.revision
                root.openChoice = editor
            }
            function onClosed() { if (root.openChoice === editor) root.openChoice = null }
        }
        // Profile/filter names come from the player, not from trusted UI copy.
        delegate: ItemDelegate {
            id: row
            required property int index
            required property string modelData
            width: editor.width
            highlighted: editor.highlightedIndex === index
            Accessible.name: modelData
            contentItem: Label {
                text: row.modelData
                textFormat: Text.PlainText
                color: root.host.ink
                elide: Text.ElideRight
            }
        }
    }

    component Choice: ColumnLayout {
        id: choice
        required property string label
        required property string key
        property var selection: root.options[key]
        readonly property var values: selection?.choices ?? []
        visible: values.length > 0
        Layout.fillWidth: true
        spacing: 0
        Copy { text: choice.label }
        Editor {
            label: choice.label
            model: choice.values
            currentIndex: choice.values.indexOf(choice.selection?.current ?? "")
            displayText: choice.selection?.current || qsTr("Choose…")
            enabled: root.usable
            onActivated: index => {
                const revision = popup.visible ? lease : root.hqp.revision
                const value = choice.values[index]
                if (value === choice.selection.current)
                    return
                const proposal = root.hqp.proposePipeline(choice.key, value, revision)
                if (proposal.summary)
                    root.hqp.applyProposal(proposal)
            }
        }
    }

    component Toggle: Switch {
        required property string key
        visible: typeof root.options[key] === "boolean"
        enabled: root.usable
        checked: root.options[key] === true
        onToggled: {
            const proposal = root.hqp.proposePipeline(key, String(checked), root.hqp.revision)
            if (proposal.summary)
                root.hqp.applyProposal(proposal)
            // Keep displaying the configuration the player actually reports.
            checked = Qt.binding(() => root.options[key] === true)
        }
    }

    component Transport: Button {
        required property string command
        enabled: root.usable
        onClicked: root.hqp.control(command, root.revision)
    }

    component VolumeStep: Button {
        required property int direction
        property string scope: ""
        text: (direction > 0 ? qsTr("+%1 dB") : qsTr("−%1 dB")).arg(root.player.volumeStep)
        Accessible.name: (direction > 0 ? qsTr("Raise HQPlayer volume by %1 dB")
            : qsTr("Lower HQPlayer volume by %1 dB")).arg(root.player.volumeStep)
        enabled: root.hqp.volumeAdjustable
            && (direction > 0 ? root.volume < root.player.volumeMax : root.volume > root.player.volumeMin)
        autoRepeat: true
        onPressedChanged: if (pressed) scope = root.revision
        onClicked: if (scope === root.revision) root.hqp.adjustVolume(direction, scope)
    }

    component Scrubber: Slider {
        id: scrubber
        property string scope: ""
        property string recording: ""
        property real liveValue
        property bool trackBound: false
        property real pendingAmount: NaN
        readonly property string currentRecording: trackBound ? (root.snapshot.recordingRevision ?? "") : ""
        signal commit(real amount, string scope, string recording)
        Layout.fillWidth: true
        Layout.minimumWidth: 32
        Binding on value {
            value: scrubber.liveValue
            when: !scrubber.pressed
            restoreMode: Binding.RestoreNone
        }
        onMoved: if (pressed) pendingAmount = value
        Keys.onPressed: event => {
            const step = stepSize > 0 ? stepSize : 1
            let amount
            switch (event.key) {
            case Qt.Key_Left: amount = liveValue + (mirrored ? step : -step); break
            case Qt.Key_Right: amount = liveValue + (mirrored ? -step : step); break
            case Qt.Key_Down: amount = liveValue - step; break
            case Qt.Key_Up: amount = liveValue + step; break
            case Qt.Key_Home: amount = from; break
            case Qt.Key_End: amount = to; break
            default: return
            }
            event.accepted = true
            const bounded = Math.min(to, Math.max(from, amount))
            if (bounded !== liveValue)
                commit(bounded, root.revision, currentRecording)
        }
        onPressedChanged: {
            if (pressed) {
                scope = root.revision
                recording = currentRecording
                pendingAmount = NaN
            } else {
                if (Number.isFinite(pendingAmount) && enabled && scope === root.revision && recording === currentRecording)
                    commit(pendingAmount, scope, recording)
            }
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
            spacing: 8

            Flow {
                Layout.fillWidth: true
                spacing: 8
                Button {
                    text: qsTr("Refresh HQPlayer")
                    enabled: root.hqp.paired && !root.hqp.busy
                    onClicked: root.hqp.refresh()
                }
                Button {
                    text: qsTr("Players & network")
                    onClicked: root.host.openPanel("network")
                }
            }
            Muted {
                visible: root.hqp.busy
                text: root.hqp.available ? qsTr("Updating HQPlayer…") : qsTr("Connecting to HQPlayer…")
                Accessible.role: Accessible.StatusBar
            }
            Copy {
                visible: root.hqp.error !== ""
                text: root.hqp.error
                Accessible.role: Accessible.AlertMessage
            }
            Copy {
                visible: !root.hqp.available && !root.hqp.busy
                text: qsTr("HQPlayer is offline. Check the server and allow network control in HQPlayer, then refresh.")
            }

            ColumnLayout {
                Layout.fillWidth: true
                visible: root.hqp.available
                spacing: 8

                Section { text: qsTr("Active signal") }
                Copy {
                    text: [root.running.mode, root.running.rate > 0
                        ? qsTr("%L1 kHz").arg(root.running.rate / 1000) : "",
                        root.running.filter, root.running.shaper].filter(Boolean).join(" · ")
                    visible: text !== ""
                }
                Muted {
                    text: [root.status.host, root.running.state].filter(Boolean).join(" · ")
                    visible: text !== ""
                }
                Muted {
                    visible: !root.running.mode
                    text: qsTr("No active output format reported.")
                }

                ColumnLayout {
                    Layout.fillWidth: true
                    visible: root.canAsk
                    spacing: 6
                    Section { text: qsTr("HQPlayer assistant") }
                    TextField {
                        id: question
                        Layout.fillWidth: true
                        Layout.minimumWidth: 0
                        placeholderText: qsTr("Ask about HQPlayer")
                        Accessible.name: placeholderText
                        enabled: !root.hqp.assistantBusy
                        onAccepted: if (root.usable && text.trim()) root.submitQuestion(false)
                    }
                    Flow {
                        Layout.fillWidth: true
                        spacing: 8
                        Button {
                            text: qsTr("Ask")
                            enabled: root.usable && !root.hqp.assistantBusy && question.text.trim() !== ""
                            onClicked: root.submitQuestion(false)
                        }
                        Button {
                            text: qsTr("Suggest a change")
                            enabled: root.usable && !root.hqp.assistantBusy && question.text.trim() !== ""
                            onClicked: root.submitQuestion(true)
                        }
                    }
                    Muted {
                        visible: root.hqp.assistantBusy === true
                        text: qsTr("Checking HQPlayer…")
                        Accessible.role: Accessible.StatusBar
                    }
                }
                Button {
                    objectName: "hqpExternalAssistant"
                    text: root.externalOpen ? qsTr("Close external assistant") : qsTr("Ask in another app")
                    enabled: root.externalOpen || root.usable
                    onClicked: {
                        root.externalOpen = !root.externalOpen
                        root.externalRevision = ""
                        root.externalIssue = ""
                        externalReply.clear()
                        if (root.externalOpen)
                            Qt.callLater(() => copyPrompt.forceActiveFocus())
                    }
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    visible: root.externalOpen
                    spacing: 6

                    Muted {
                        text: qsTr("Copy the running signal, configured settings, controls and profile names. Room IDs and login details stay here.")
                    }
                    Button {
                        id: copyPrompt
                        objectName: "hqpCopyAssistantPrompt"
                        text: qsTr("Copy HQPlayer prompt")
                        enabled: root.usable
                        onClicked: {
                            root.externalRevision = ""
                            root.externalIssue = ""
                            externalReply.clear()
                            if (root.hqp.copyAssistantPrompt()) {
                                root.externalRevision = root.revision
                                Qt.callLater(() => externalReply.forceActiveFocus())
                            } else {
                                root.externalIssue = root.hqp.error || qsTr("Could not copy the HQPlayer prompt. Refresh HQPlayer and try again.")
                            }
                        }
                    }
                    Muted {
                        visible: root.externalRevision !== ""
                        text: qsTr("Prompt copied. Paste it into your assistant, then paste only its suggested JSON below. Nothing changes until you approve it.")
                        Accessible.role: Accessible.StatusBar
                    }
                    ScrollView {
                        Layout.fillWidth: true
                        Layout.minimumWidth: 0
                        Layout.preferredHeight: 88
                        visible: root.externalRevision !== ""
                        TextArea {
                            id: externalReply
                            objectName: "hqpExternalReply"
                            placeholderText: qsTr("Paste the suggested JSON")
                            Accessible.name: placeholderText
                            wrapMode: TextEdit.WrapAnywhere
                            textFormat: TextEdit.PlainText
                            selectByMouse: true
                        }
                    }
                    Button {
                        objectName: "hqpReviewExternalReply"
                        visible: root.externalRevision !== ""
                        text: qsTr("Review suggestion")
                        enabled: root.usable && root.externalRevision === root.revision && externalReply.text.trim() !== ""
                        onClicked: {
                            root.externalIssue = ""
                            if (root.hqp.reviewAssistantReply(externalReply.text.trim(), root.externalRevision)) {
                                externalReply.clear()
                                if (root.agentProposal.summary)
                                    Qt.callLater(() => rejectProposal.forceActiveFocus())
                            } else {
                                root.externalIssue = root.hqp.error || qsTr("Paste the JSON from this request, or copy a new prompt.")
                            }
                        }
                    }
                    Copy {
                        visible: root.externalIssue !== ""
                        text: root.externalIssue
                        Accessible.role: Accessible.AlertMessage
                    }
                }
                Copy {
                    visible: text !== ""
                    text: root.hqp.answer ?? ""
                    Accessible.role: Accessible.StatusBar
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    visible: Boolean(root.agentProposal.summary) && root.agentProposal.revision === root.hqp.revision
                    spacing: 4
                    Section { text: qsTr("Review suggested change") }
                    Copy { text: root.agentProposal.summary ?? "" }
                    Muted {
                        visible: root.agentProposal.restart === true
                        text: qsTr("Playback will stop while HQPlayer restarts.")
                    }
                    Flow {
                        Layout.fillWidth: true
                        spacing: 8
                        Button {
                            objectName: "hqpApproveProposal"
                            text: qsTr("Approve change")
                            enabled: root.usable && root.agentProposal.revision === root.hqp.revision
                            onClicked: root.hqp.applyProposal(root.agentProposal)
                        }
                        Button {
                            id: rejectProposal
                            objectName: "hqpRejectProposal"
                            text: qsTr("Reject change")
                            onClicked: {
                                root.hqp.dismissProposal()
                                if (root.externalOpen)
                                    externalReply.forceActiveFocus()
                                else
                                    question.forceActiveFocus()
                            }
                        }
                    }
                }

                Section { text: qsTr("Configured output pipeline") }
                Muted {
                    visible: !root.status.options
                    text: root.status.options_unavailable_reason || qsTr("No settings reported. Refresh HQPlayer to try again.")
                }
                Choice { key: "mode"; label: qsTr("Mode") }
                Choice { key: "samplerate"; label: qsTr("Sample rate") }
                Choice { key: "filter1x"; label: qsTr("1× filter") }
                Choice { key: "filterNx"; label: qsTr("N× filter") }
                Choice {
                    key: "shaper"
                    label: {
                        const mode = root.options.mode?.current || root.running.mode || ""
                        return mode.startsWith("SDM") || mode.startsWith("DSD") ? qsTr("Modulator")
                            : mode === "PCM" ? qsTr("Dither / noise shaper") : qsTr("Shaper / modulator")
                    }
                }
                Section { text: qsTr("Processing"); visible: Boolean(root.status.options) }
                Choice { key: "matrix_profile"; label: qsTr("Matrix profile") }
                Choice { key: "junk_filter"; label: qsTr("Junk filter") }
                Toggle { key: "convolution"; text: qsTr("Convolution") }
                Toggle { key: "adaptive_volume"; text: qsTr("Adaptive volume") }

                Section { text: qsTr("Saved profiles") }
                Copy {
                    visible: Boolean(root.status.active_profile)
                    text: qsTr("Active profile: %1").arg(root.status.active_profile ?? "")
                }
                Editor {
                    id: profilePicker
                    objectName: "hqpProfilePicker"
                    visible: root.hqp.profiles.length > 0
                    enabled: root.usable && !root.profileProposal
                    label: qsTr("Load profile")
                    model: root.hqp.profiles
                    displayText: label
                    onActivated: index => {
                        const revision = popup.visible ? lease : root.hqp.revision
                        const proposal = root.hqp.proposeProfile(root.hqp.profiles[index], revision)
                        if (proposal.summary) {
                            root.profileProposal = proposal
                            Qt.callLater(() => cancelProfile.forceActiveFocus())
                        }
                    }
                }
                Muted {
                    visible: !profilePicker.visible
                    text: root.hqp.profileIssue || (backend.companion.settings.hqpPasswordSaved
                        ? qsTr("No saved profiles reported.")
                        : qsTr("Add your HQPlayer Embedded web login in Players & network to load profiles."))
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    visible: Boolean(root.profileProposal) && root.profileProposal.revision === root.hqp.revision
                    spacing: 4
                    Copy { text: root.profileProposal?.summary ?? "" }
                    Muted { text: qsTr("Playback will stop while HQPlayer restarts.") }
                    Flow {
                        Layout.fillWidth: true
                        spacing: 8
                        Button {
                            id: cancelProfile
                            text: qsTr("Cancel")
                            onClicked: {
                                root.profileProposal = null
                                Qt.callLater(() => profilePicker.forceActiveFocus())
                            }
                        }
                        Button {
                            objectName: "hqpConfirmProfile"
                            text: qsTr("Load and restart")
                            enabled: root.usable
                            onClicked: {
                                const proposal = root.profileProposal
                                if (proposal && proposal.revision === root.hqp.revision && root.hqp.applyProposal(proposal)) {
                                    root.profileProposal = null
                                    root.focusFirst()
                                }
                            }
                        }
                    }
                }

                Section { text: qsTr("HQPlayer playback") }
                Muted {
                    visible: root.hqp.room !== root.hqp.target
                    text: qsTr("These controls go directly to HQPlayer. Use the main player to control the source.")
                }
                Flow {
                    Layout.fillWidth: true
                    spacing: 8
                    Transport { command: "previous"; text: qsTr("Previous"); visible: root.snapshot.canPrevious === true }
                    Transport { command: "play_pause"; text: root.player.playing ? qsTr("Pause") : qsTr("Play") }
                    Transport { command: "stop"; text: qsTr("Stop") }
                    Transport { command: "next"; text: qsTr("Next"); visible: root.snapshot.canNext === true }
                }
                RowLayout {
                    visible: root.seekable
                    Layout.fillWidth: true
                    Label { text: root.timeLabel(seek.pressed ? seek.value : root.position) }
                    Scrubber {
                        id: seek
                        enabled: root.usable && root.seekable
                        trackBound: true
                        to: root.duration
                        liveValue: root.position
                        Accessible.name: qsTr("HQPlayer position")
                        onCommit: (amount, scope, recording) => root.hqp.seek(Math.floor(amount), scope, recording)
                    }
                    Label { text: root.timeLabel(root.duration) }
                }
                Copy {
                    visible: root.hasVolume
                    text: qsTr("HQPlayer digital volume: %1 dB").arg(root.volume.toLocaleString(Qt.locale(), "f", 1))
                }
                Scrubber {
                    visible: root.hasVolume
                    enabled: root.hasVolume && root.usable
                    from: root.player.volumeMin ?? 0
                    to: root.player.volumeMax ?? 0
                    stepSize: root.player.volumeStep ?? 0
                    snapMode: Slider.SnapAlways
                    liveValue: root.hasVolume ? root.volume : 0
                    Accessible.name: qsTr("HQPlayer digital volume in dB")
                    onCommit: (amount, scope, recording) => root.hqp.controlValue("volume_set", amount, scope)
                }
                Flow {
                    Layout.fillWidth: true
                    visible: root.hasVolume
                    spacing: 8
                    VolumeStep { direction: -1 }
                    VolumeStep { direction: 1 }
                    Transport {
                        command: "mute"
                        text: qsTr("Mute")
                        visible: root.snapshot.muted === false
                        Accessible.description: qsTr("Set HQPlayer to its minimum volume")
                    }
                }
                Muted {
                    visible: root.snapshot.muted === true
                    text: qsTr("HQPlayer is at minimum volume. Raise its level to hear it again.")
                }
                Choice {
                    key: "repeat"
                    label: qsTr("Repeat")
                    selection: typeof root.options.repeat === "string"
                        ? {current: root.options.repeat, choices: ["off", "one", "all"]} : null
                }
                Toggle { key: "random"; text: qsTr("Shuffle") }
            }
        }
    }
}
