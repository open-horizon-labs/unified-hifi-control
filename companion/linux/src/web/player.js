const el = (id) => document.getElementById(id);
const panel = el("panel"),
  options = el("options"),
  thread = el("thread"),
  asking = el("asking"),
  input = el("prompt"),
  profile = el("profile"),
  volumeInput = el("volume"),
  volumeDown = el("volumeDown"),
  volumeUp = el("volumeUp"),
  volumeError = el("volumeError"),
  like = el("like"),
  queuePanel = el("queue"),
  queueItems = el("queueItems"),
  trackForm = el("trackQuestion"),
  trackPrompt = el("trackPrompt");
let state,
  pending = "",
  online = false,
  generation = 0,
  saved = "",
  detailKey,
  questionTrack,
  queueRefresh = false,
  displayedQueue;
const editing = () => panel.open && !el("editor").hidden;
const dirty = () => editing() && profile.value !== saved;
const pinned = (s) => s.zones.some((z) => z.id === s.zoneId);
const ready = (s) => s.signedIn && pinned(s);
const trackKey = (s) =>
  JSON.stringify([s.zoneId, s.track.title, s.track.artist, s.track.album]);
const sameTrack = (track, current) =>
  track?.zoneId === current?.zoneId &&
  track?.trackRevision === current?.trackRevision;
const describeTrack = ({ title, artist }) =>
  artist ? `${title} — ${artist}` : title;
const showText = (node, text) => {
  if (node.textContent !== text) node.textContent = text;
};

let capture = null;
let volumeDraft, volumeSending, volumeDrag;
let volumeTimer = 0;

const sameVolumeContext = (edit) =>
  !!edit &&
  edit.zoneId === state?.zoneId &&
  edit.revision === state?.volume?.revision;

function renderVolume() {
  const v = state.volume,
    available = Number.isFinite(v?.value),
    fixed = available && !(v.max > v.min && v.step > 0),
    hasRoom = pinned(state),
    enabled = available && !fixed && online && pending !== "zone" && hasRoom;

  if (!enabled || !sameVolumeContext(volumeDraft)) {
    volumeDraft = null;
    clearTimeout(volumeTimer);
    volumeTimer = 0;
  }
  if (volumeDrag && (!enabled || !sameVolumeContext(volumeDrag)))
    volumeDrag.stale = true;
  el("roomVolume").hidden = !hasRoom;
  el("volumeControls").hidden = !available;
  volumeInput.disabled = volumeDown.disabled = volumeUp.disabled = !enabled;
  if (!available) {
    el("volumeValue").textContent = "Unavailable";
    return;
  }

  const sending = sameVolumeContext(volumeSending),
    value =
      (!volumeDrag?.stale ? volumeDrag?.value : undefined) ??
      volumeDraft?.value ??
      (sending ? volumeSending.value : v.value);
  if (volumeInput.min !== String(v.min)) volumeInput.min = v.min;
  if (volumeInput.max !== String(v.max)) volumeInput.max = v.max;
  const step = v.step > 0 ? String(v.step) : "any";
  if (volumeInput.step !== step) volumeInput.step = step;
  if (volumeInput.valueAsNumber !== value) volumeInput.value = value;
  const level =
    value +
    (v.scale === "decibel" ? " dB" : v.scale === "percentage" ? "%" : "");
  volumeInput.setAttribute(
    "aria-valuetext",
    (v.is_muted ? "Muted, " : "") +
      level +
      (v.scale === "steps" ? " steps" : ""),
  );
  el("volumeValue").textContent =
    (fixed ? "Fixed · " : "") +
    (v.is_muted ? "Muted · " : "") +
    level +
    (volumeDraft || sending || v.pending ? " · Setting…" : "");
}

function resumeVolume() {
  if (
    volumeDraft &&
    !volumeTimer &&
    !pending &&
    (!volumeDrag || volumeDrag.stale)
  )
    volumeTimer = setTimeout(flushVolume);
}

async function flushVolume() {
  volumeTimer = 0;
  if (!volumeDraft || pending || (volumeDrag && !volumeDrag.stale)) return;
  const draft = volumeDraft;
  volumeDraft = null;
  if (
    !volumeInput.disabled &&
    sameVolumeContext(draft) &&
    draft.value !== state.volume.value
  ) {
    volumeSending = draft;
    await request("volume", draft.value);
    volumeSending = null;
  }
  renderVolume();
}

function queueVolume(value, absolute = false) {
  if (volumeInput.disabled) return;
  volumeError.textContent = "";
  if (!volumeDraft)
    volumeDraft = { zoneId: state.zoneId, revision: state.volume.revision };
  volumeDraft.value = value;
  volumeDraft.absolute ||= absolute;
  clearTimeout(volumeTimer);
  volumeTimer = setTimeout(flushVolume, 150);
  renderVolume();
}

function stepVolume(direction) {
  const before = volumeInput.valueAsNumber;
  if (direction < 0) volumeInput.stepDown();
  else volumeInput.stepUp();
  if (volumeInput.valueAsNumber !== before)
    queueVolume(volumeInput.valueAsNumber);
}
volumeDown.onclick = () => stepVolume(-1);
volumeUp.onclick = () => stepVolume(1);
volumeInput.onpointerdown = (event) => {
  if (volumeInput.disabled || !event.isPrimary || event.button !== 0) return;
  volumeDrag = {
    pointerId: event.pointerId,
    zoneId: state.zoneId,
    revision: state.volume.revision,
  };
};
volumeInput.onkeydown = () => {
  if (volumeDrag?.stale) volumeDrag = null;
};
volumeInput.oninput = () => {
  if (!volumeDrag) {
    queueVolume(volumeInput.valueAsNumber, true);
    return;
  }
  if (!volumeDrag.stale) volumeDrag.value = volumeInput.valueAsNumber;
  renderVolume();
};

function finishVolumeDrag(event) {
  const drag = volumeDrag;
  if (!drag || drag.pointerId !== event.pointerId) return;
  const finish = () => {
    if (volumeDrag !== drag) return;
    volumeDrag = null;
    if (
      event.type === "pointerup" &&
      !drag.stale &&
      sameVolumeContext(drag) &&
      drag.value !== undefined
    )
      queueVolume(drag.value, true);
    else {
      renderVolume();
      resumeVolume();
    }
  };
  // The native range can deliver its final input after pointerup.
  if (event.type === "pointerup") setTimeout(finish);
  else finish();
}
window.addEventListener("pointerup", finishVolumeDrag, true);
window.addEventListener("pointercancel", finishVolumeDrag, true);

function queueDuration(seconds) {
  const total = Math.floor(seconds);
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}`;
}

function queueRow(item) {
  const row = document.createElement("li");
  const info = document.createElement("div");
  const title = document.createElement("div");
  title.className = "queueTitle";
  title.textContent = item.title || "Untitled track";
  info.append(title);
  const description = [item.artist, item.album].filter(Boolean).join(" · ");
  if (description) {
    const meta = document.createElement("div");
    meta.className = "queueMeta";
    meta.textContent = description;
    info.append(meta);
  }
  if (item.current) {
    row.setAttribute("aria-current", "true");
    const current = document.createElement("span");
    current.className = "queueCurrent";
    current.textContent = "Current track";
    info.prepend(current);
  }
  row.append(info);
  if (Number.isFinite(item.durationSeconds) && item.durationSeconds >= 0) {
    const duration = document.createElement("span");
    duration.className = "queueDuration";
    duration.textContent = queueDuration(item.durationSeconds);
    row.append(duration);
  }
  return row;
}

function renderQueue() {
  if (queuePanel.hidden) return;
  const s = state,
    queue = s.queue,
    busy = !!capture || s.interviewMode,
    waiting = queueRefresh || pending === "queue",
    failed = !!el("queueError").textContent;
  el("reloadQueue").disabled = !online || !pinned(s) || busy || !!pending;
  let message = "";
  let items;
  if (!pinned(s)) message = "Choose a room to see its queue.";
  else if (!online) message = "Reconnect to read the queue.";
  else if (waiting && busy && pending !== "queue")
    message = "Finish recording to refresh the queue.";
  else if (waiting || (!failed && queue?.status === "loading"))
    message = "Reading the queue…";
  else if (!failed) {
    if (queue?.status === "ready") {
      items = queue.items;
      if (queue.truncated) message = "Only part of the queue is shown.";
      else if (!items.length) message = "The queue is empty.";
    } else if (queue?.status === "idle") message = "Reload to read the queue.";
    else message = "Queue unavailable in this room. Try Reload.";
  }
  showText(el("queueStatus"), message);
  queueItems.hidden = !items?.length;
  if (
    items &&
    items !== displayedQueue &&
    (items.length !== displayedQueue?.length ||
      items.some((item, i) => {
        const old = displayedQueue[i];
        return (
          item.title !== old.title ||
          item.artist !== old.artist ||
          item.album !== old.album ||
          item.current !== old.current ||
          item.durationSeconds !== old.durationSeconds
        );
      }))
  ) {
    queueItems.replaceChildren(...items.map(queueRow));
  }
  if (items) displayedQueue = items;
}

function resumeQueue() {
  if (
    queuePanel.hidden ||
    !queueRefresh ||
    !online ||
    pending ||
    !pinned(state) ||
    state.interviewMode ||
    capture
  )
    return;
  queueRefresh = false;
  request("queue");
}

function reloadQueue() {
  queueRefresh = true;
  el("queueError").textContent = "";
  resumeQueue();
  renderQueue();
}

function setQueueOpen(open) {
  queuePanel.hidden = !open;
  el("toggleQueue").setAttribute("aria-expanded", String(open));
  if (open) {
    queuePanel.showModal();
    queueItems.scrollTop = 0;
    reloadQueue();
    el("queueHeading").focus();
  } else {
    queuePanel.close();
    queueRefresh = false;
    controls();
  }
}
el("toggleQueue").onclick = () => setQueueOpen(queuePanel.hidden);
el("closeQueue").onclick = () => setQueueOpen(false);
queuePanel.oncancel = (e) => {
  e.preventDefault();
  setQueueOpen(false);
};
el("reloadQueue").onclick = reloadQueue;

function renderTrackActions(s, busy) {
  const tracked = pinned(s) && !!s.trackRevision && !s.interviewMode,
    canAsk = tracked && ready(s);
  el("next").disabled = !online || !!pending || !tracked || !s.canNext;
  const target = s.likeProvider || "DJ only";
  like.disabled = !online || !!pending || !tracked || !s.canLike;
  like.setAttribute("aria-pressed", String(!!s.liked));
  like.setAttribute("aria-busy", String(!!s.likePending));
  like.title = s.likePending
    ? `Checking ${target}…`
    : s.likeError
      ? `${target} Favorites unavailable`
      : `${s.liked ? "Unlike" : "Like"} in ${target === "LMS" ? "shared LMS Favorites" : target}`;
  like.setAttribute("aria-label", like.title);
  showText(el("likeTarget"), tracked ? target : "");
  showText(
    el("likeError"),
    s.likeError === "Choose a Roon profile in Library."
      ? "Choose a Roon profile in Library on Linux."
      : s.likeError || "",
  );
  el("toggleQueue").disabled =
    queuePanel.hidden && (!online || !pinned(s) || s.interviewMode);
  trackForm.hidden = !questionTrack || !ready(s) || s.interviewMode;
  el("composer").hidden = !ready(s) || s.interviewMode;
  if (trackForm.hidden && asking.open) {
    questionTrack = null;
    asking.close();
  }
  el("askTrack").setAttribute("aria-expanded", String(!trackForm.hidden));
  const sending = pending === "ask";
  el("askTrack").hidden = !canAsk;
  el("askTrack").disabled = sending || (trackForm.hidden && (busy || !canAsk));
  if (questionTrack) {
    el("closeQuestion").disabled = sending;
    trackPrompt.readOnly = sending;
    showText(el("sendQuestion"), sending ? "Sending…" : "Send question");
    if (!sameTrack(questionTrack, s)) questionTrack.stale = true;
    const stale = questionTrack.stale;
    showText(
      el("questionStale"),
      stale
        ? "The track changed. To ask about what’s playing now, switch tracks here and review your question."
        : "",
    );
    el("retargetQuestion").hidden = !stale;
    el("retargetQuestion").disabled = busy || !canAsk;
    el("sendQuestion").disabled =
      busy || !canAsk || stale || !trackPrompt.value.trim();
  }
}

function targetQuestion() {
  questionTrack = { zoneId: state.zoneId, trackRevision: state.trackRevision };
  el("questionTrack").textContent = describeTrack(state.track);
  el("questionError").textContent = "";
  controls();
  if (!asking.open) asking.showModal();
  trackPrompt.focus();
}

function closeQuestion(sent = false) {
  questionTrack = null;
  controls();
  if (sent) openHistory();
}

el("askTrack").onclick = () => {
  if (questionTrack) {
    closeQuestion();
    return;
  }
  trackPrompt.value = "What should I listen for in this recording?";
  targetQuestion();
  trackPrompt.select();
};
el("closeQuestion").onclick = () => closeQuestion();
asking.oncancel = (e) => {
  e.preventDefault();
  if (pending !== "ask") closeQuestion();
};
el("retargetQuestion").onclick = targetQuestion;
trackPrompt.oninput = controls;
trackForm.onsubmit = async (event) => {
  event.preventDefault();
  if (trackForm.hidden || el("sendQuestion").disabled) return;
  const target = questionTrack;
  if (await request("ask", trackPrompt.value.trim(), "", target)) {
    if (questionTrack === target) closeQuestion(true);
  }
};
el("next").onclick = () => request("next");
let pressedLike;
function captureLike() {
  const { zoneId, trackRevision, likeRevision, liked } = state;
  pressedLike = { zoneId, trackRevision, likeRevision, liked };
}
like.onpointerdown = captureLike;
like.onpointercancel = () => (pressedLike = null);
like.onkeydown = (event) => {
  if (!event.repeat && (event.key === " " || event.key === "Enter"))
    captureLike();
};
like.onclick = () => {
  const track = pressedLike || state;
  pressedLike = null;
  request("like", !track.liked, "", track);
};

function controls() {
  if (!state) return;
  renderVolume();
  const s = state,
    blocked = !!pending || !online,
    busy = blocked || s.busy || !!capture;
  el("voice").disabled = blocked || s.busy || !ready(s) || !!capture?.sending;
  el("voice").setAttribute("aria-pressed", String(!!capture));
  el("voice").setAttribute(
    "aria-label",
    capture ? "Send recording" : "Voice request",
  );
  el("discard").hidden = !capture;
  el("set").hidden =
    !!capture || s.interviewMode || s.active || s.busy || !input.value.trim();
  el("history").disabled = !s.conversation || !!capture || s.interviewMode;
  el("respond").disabled = busy || !ready(s);
  el("chooseRoom").hidden = pinned(s) || !s.zones.length;
  el("chooseRoom").disabled = busy;
  el("menu").disabled = !!capture;
  el("history").hidden = !s.conversation;
  input.disabled = !!capture;
  el("rooms").disabled = busy || s.interviewMode || !s.zones.length;
  el("taste").disabled = blocked || !!capture || s.interviewMode;
  el("transport").disabled = blocked || !s.transportAction;
  renderTrackActions(s, busy);
  renderQueue();
  el("details").disabled =
    blocked || s.interviewMode || !pinned(s) || !s.track.title;
  el("refresh").disabled = busy;
  el("end").disabled = blocked || !!capture;
  el("cancel").disabled = blocked;
  el("offer").hidden =
    !ready(s) || s.interviewed || s.interviewMode || s.active || !!capture;
  for (const button of document.querySelectorAll(
    "#offer button, #guide button",
  ))
    button.disabled = busy;
  el("addChoice").disabled = busy || !el("choice").value.trim();
  el("send").disabled = busy || !ready(s) || !input.value.trim();
  el("set").disabled = busy || !ready(s);
  el("save").disabled = busy || !dirty() || saved !== s.profile;
  el("undo").disabled = busy || dirty() || !s.canUndo || saved !== s.profile;
  el("interview").disabled = busy || dirty() || s.active || s.interviewMode;
  if (editing() && s.active)
    el("feedback").textContent = "End the set to use guided setup.";
  if (editing() && saved !== s.profile)
    el("feedback").textContent =
      "Your profile changed elsewhere. Copy your draft and reopen Listening profile.";
}

function renderGuide(s, old) {
  el("guide").hidden = !s.interviewMode;
  if (!s.interviewMode) return;
  if (!old?.interviewMode) {
    if (queuePanel.open) setQueueOpen(false);
    for (const dialog of document.querySelectorAll("dialog[open]"))
      dialog.close();
  }
  const q = s.tasteStep;
  const changed = old?.tasteStep?.index !== q.index;
  const field = el("choice");
  el("question").textContent = q.title;
  el("hint").textContent = q.review
    ? "Nothing plays until you send a request."
    : q.hint;
  if (changed) {
    field.value = "";
    el("question").focus({ preventScroll: true });
  }
  const list = el("answers");
  if (JSON.stringify(old?.tasteStep?.choices) !== JSON.stringify(q.choices)) {
    list.replaceChildren(
      ...(q.choices || []).map((name) => {
        const button = document.createElement("button");
        button.textContent = name;
        button.onclick = () => request("taste", "pick", name);
        return button;
      }),
    );
  }
  for (const button of list.children) {
    button.setAttribute(
      "aria-pressed",
      String(q.selected.includes(button.textContent)),
    );
  }
  el("custom").hidden = !q.placeholder;
  field.placeholder = q.placeholder || "";
  field.setAttribute("aria-label", field.placeholder);
  el("preview").textContent = q.review
    ? q.preview ||
      "No preferences selected. You can add them later in your profile."
    : "";
  el("starter").textContent = q.starter ? "First request: " + q.starter : "";
  el("progress").textContent = q.review ? "" : `${q.index + 1} of ${q.total}`;
  el("prev").hidden = !q.index;
  updateGuideActions(q);
  el("draftSet").hidden = !q.starter || !!input.value || !ready(s);
  el("draftSet").textContent = q.modified ? "Save & draft set" : "Draft set";
}

function updateGuideActions(q) {
  const answered = q.answered || el("choice").value.trim();
  el("reviewNow").hidden = !answered || q.index + 1 >= q.total;
  if (q.review)
    el("advance").textContent = q.modified ? "Save profile" : "Done";
  else
    el("advance").textContent = !answered
      ? "Skip"
      : q.index + 1 === q.total
        ? "Review"
        : "Next";
}
el("choice").oninput = () => {
  controls();
  updateGuideActions(state.tasteStep);
};
el("choice").onkeydown = (e) => {
  if (e.key === "Enter" && !e.isComposing) el("addChoice").click();
};
el("addChoice").onclick = async () => {
  const field = el("choice");
  const draft = field.value;
  if (await request("taste", "add", draft)) {
    if (field.value === draft) field.value = "";
    field.focus();
    controls();
  }
};
el("discardTaste").onclick = () => request("taste", "discard");
el("prev").onclick = () => request("taste", "back");
el("reviewNow").onclick = () => request("taste", "review", el("choice").value);
el("advance").onclick = () =>
  request(
    "taste",
    state.tasteStep.review ? "save" : "next",
    el("choice").value,
  );
el("draftSet").onclick = async () => {
  const draft = state.tasteStep.starter;
  if (await request("taste", "save")) {
    if (!input.value) input.value = draft;
    input.focus();
    controls();
    fitPrompt();
  }
};

function render(s) {
  const old = state,
    t = s.track;
  if (s.zoneId !== old?.zoneId) volumeError.textContent = "";
  if (!sameTrack(old, s) || old?.likeRevision !== s.likeRevision)
    el("playerError").textContent = "";
  if (!queuePanel.hidden && !sameTrack(old, s)) {
    queueRefresh = true;
    el("queueError").textContent = "";
    queueItems.scrollTop = 0;
  }
  const nextVolume = s.volume,
    oldVolume = old?.volume;
  // Carry relative taps across acknowledgement of our own write, not across
  // an external level change or a different room/range. Never rebase a drag.
  if (
    sameVolumeContext(volumeDraft) &&
    !volumeDraft.absolute &&
    s.zoneId === old.zoneId &&
    nextVolume &&
    nextVolume.revision !== oldVolume.revision &&
    nextVolume.min === oldVolume.min &&
    nextVolume.max === oldVolume.max &&
    nextVolume.step === oldVolume.step &&
    nextVolume.scale === oldVolume.scale &&
    volumeSending &&
    nextVolume.value === volumeSending.value
  )
    volumeDraft.revision = nextVolume.revision;
  state = s;
  if (
    capture &&
    (!ready(s) ||
      s.busy ||
      s.zoneId !== capture.zone ||
      s.interviewMode !== capture.interview)
  )
    discardVoice("Session changed. Recording discarded.");
  if (JSON.stringify(old?.zones) !== JSON.stringify(s.zones)) {
    el("rooms").replaceChildren(
      new Option("Choose room", ""),
      ...s.zones.map((z) => new Option(z.name, z.id)),
    );
    el("rooms").options[0].disabled = true;
  }
  el("rooms").value = pinned(s) ? s.zoneId : "";
  showText(el("roomName"), el("rooms").selectedOptions[0]?.textContent || "");
  input.placeholder = s.active ? "Steer the set…" : "What should we play?";
  el("title").textContent =
    t.title || (pinned(s) ? "Nothing playing" : "Choose a room");
  el("artist").textContent = t.artist || "";
  el("album").textContent = t.album || "";
  el("state").textContent = t.state || "";
  if (t.art !== old?.track.art) {
    const cover = el("cover");
    cover.replaceChildren();
    if (t.art) {
      const image = new Image();
      image.alt = "Album cover";
      image.onerror = () => image.remove();
      image.src = t.art;
      cover.append(image);
    }
  }
  const transport = el("transport");
  transport.hidden = !s.transportAction;
  el("transportIcon").setAttribute(
    "d",
    s.transportAction === "pause"
      ? "M6 4h4v16H6z M14 4h4v16h-4z"
      : "M6 3.5 20 12 6 20.5Z",
  );
  transport.setAttribute(
    "aria-label",
    s.transportAction === "pause" ? "Pause" : "Play",
  );
  renderGuide(s, old);
  el("replyStatus").textContent = s.busy
    ? "Working…"
    : s.active
      ? "Set in progress"
      : "";
  if (thread.open && !s.conversation) thread.close();
  el("end").hidden = s.interviewMode || !(s.active || s.conversation);
  el("setup").hidden = ready(s) || s.interviewMode;
  el("setup").textContent = !s.zones.length
    ? "Open Settings in HiPhi DJ on Linux and connect your UHC bridge. Then refresh here."
    : !pinned(s)
      ? "Choose where to listen."
      : "For music requests, open HiPhi DJ on Linux → Settings → Sign in with ChatGPT. This page reconnects automatically. You can still control playback and view track details.";
  if (old?.conversation !== s.conversation) {
    if (thread.open) renderHistory(false);
    else {
      const freshReply =
        old &&
        old.zoneId === s.zoneId &&
        s.conversation
          .trim()
          .split(/\n\n(?=You   |DJ   )/)
          .at(-1)
          ?.startsWith("DJ   ");
      el("history").classList.toggle("hasReply", !!freshReply);
      el("history").setAttribute(
        "aria-label",
        freshReply ? "Conversation, new reply" : "Conversation",
      );
    }
  }
  el("notice").textContent =
    s.status && !s.conversation.includes(s.status) ? s.status : "";
  el("cancel").hidden = !s.busy;
  if (panel.open && !editing()) showRecording(s);
  controls();
}
function renderHistory(opening) {
  const chat = el("chat");
  const follow =
    opening || chat.scrollHeight - chat.clientHeight - chat.scrollTop < 40;
  chat.replaceChildren();
  for (const line of state.conversation
    .trim()
    .split(/\n\n(?=You   |DJ   )/)
    .filter(Boolean)) {
    const p = document.createElement("p");
    p.className = line.startsWith("You   ") ? "you" : "dj";
    p.textContent = line.replace(/^(You|DJ)   /, "").trim();
    chat.append(p);
  }
  if (follow) chat.scrollTop = chat.scrollHeight;
}
function openHistory() {
  el("history").classList.remove("hasReply");
  el("history").setAttribute("aria-label", "Conversation");
  thread.showModal();
  renderHistory(true);
}
el("history").onclick = openHistory;
el("closeHistory").onclick = () => thread.close();
el("respond").onclick = () => {
  thread.close();
  input.focus();
};
el("menu").onclick = el("chooseRoom").onclick = () => {
  el("optionsError").textContent = "";
  options.showModal();
};
el("closeOptions").onclick = () => options.close();
el("reload").onclick = () => {
  if (!input.value || confirm("Discard the draft and reload the app?"))
    location.reload();
};
function canUpdate() {
  return (
    !document.querySelector("dialog[open]") &&
    !state?.interviewMode &&
    !state?.busy &&
    !input.value &&
    !capture &&
    !volumeDrag &&
    !volumeDraft &&
    !volumeSending &&
    !state?.volume?.pending &&
    !pending &&
    document.activeElement !== input
  );
}

async function request(action, value = "", choice = "", track = state) {
  if (pending || (action && (!online || !state))) return false;
  const trackBound = action === "next" || action === "like" || action === "ask";
  const error = trackBound
    ? el(action === "ask" ? "questionError" : "playerError")
    : action === "queue"
      ? el("queueError")
      : null;
  if (trackBound && (!track.trackRevision || !sameTrack(track, state))) {
    error.textContent =
      "The track changed. Check what’s playing and try again.";
    return false;
  }
  if (action === "like" && track.likeRevision !== state.likeRevision) {
    error.textContent = "Favorites changed. Check the heart and try again.";
    return false;
  }
  if (error) error.textContent = "";
  const id = ++generation;
  pending = action || "";
  controls();
  try {
    const payload = { action, value, zoneId: state?.zoneId };
    // The heart has its own opaque guard: a listener or destination change
    // must not invalidate questions and transport on the same recording.
    if (trackBound)
      payload.trackRevision =
        action === "like" ? track.likeRevision : track.trackRevision;
    if (action === "volume") payload.volumeRevision = state.volume.revision;
    if (action === "taste") {
      payload.tasteRevision = state.tasteStep.revision;
      payload.choice = choice;
    }
    if (action === "profile" || action === "undo") payload.previous = saved;
    const response = await fetch(
      action ? "/action" : "/state?since=" + (online ? state.revision : ""),
      {
        signal: AbortSignal.timeout(8000),
        ...(action && {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(payload),
        }),
      },
    );
    if (!action && window.checkPlayerUpdate?.(response, canUpdate))
      return false;
    if (response.status === 204) return true;
    const data = await response.json().catch(() => null);
    if (id !== generation) return false;
    if (!response.ok && error) {
      error.textContent =
        data?.error || "The DJ couldn’t complete this action. Try again.";
      return false;
    }
    if (!response.ok && action && data?.error) {
      if (action === "volume") {
        volumeDraft = null;
        if (volumeDrag) volumeDrag.stale = true;
        volumeError.textContent = data.error;
      } else {
        el(
          options.open ? "optionsError" : panel.open ? "feedback" : "notice",
        ).textContent = data.error;
        el("rooms").value = state.zoneId;
      }
      return false;
    }
    if (!response.ok || !data) throw new Error();
    online = true;
    el("connection").textContent = "";
    if (action === "undo" || action === "profile")
      saved = profile.value = data.profile;
    render(data);
    return true;
  } catch {
    if (id === generation) {
      online = false;
      if (capture) discardVoice("Recording discarded.");
      const message =
        "DJ disconnected. Check Tailscale and the Linux app. Reconnecting…";
      el("connection").textContent = message;
      if (error)
        error.textContent =
          "Connection lost. Check the latest state before retrying.";
      if (panel.open) el("feedback").textContent = message;
      if (state) el("rooms").value = state.zoneId;
    }
    return false;
  } finally {
    if (id === generation) {
      pending = "";
      controls();
      resumeVolume();
      resumeQueue();
    }
  }
}
async function poll() {
  if (!document.hidden) await request();
  setTimeout(poll, 1500);
}
document.onvisibilitychange = () => {
  if (!document.hidden) request();
};
for (const button of document.querySelectorAll("[data-action]"))
  button.onclick = async () => {
    const action = button.dataset.action;
    if (
      action === "end" &&
      !confirm(
        "Stop DJ steering and clear the conversation? Music will keep its current playback state.",
      )
    )
      return;
    if (await request(action)) {
      if (options.open && action !== "skip") options.close();
      if (action === "interview") el("question").focus();
    }
  };
el("transport").onclick = () => request(state.transportAction);
el("rooms").onchange = async (e) => {
  if (
    (state.active || state.conversation) &&
    !confirm("Switch rooms and end the current conversation?")
  ) {
    e.target.value = state.zoneId;
    return;
  }
  if (await request("zone", e.target.value)) options.close();
};
function openPanel(taste) {
  el("feedback").textContent = "";
  el("heading").textContent = taste ? "Listening profile" : state.track.title;
  el("facts").hidden = taste;
  el("editor").hidden = !taste;
  panel.showModal();
  controls();
}
el("taste").onclick = () => {
  options.close();
  saved = profile.value = state.profile;
  openPanel(true);
};
let lyricClock;
function highlightLine() {
  clearTimeout(lyricClock?.timer);
  if (!lyricClock || !panel.open || !el("lyrics").open || document.hidden)
    return;
  const { lines, start, position, playing } = lyricClock;
  const at = position + (playing ? performance.now() - start : 0);
  let next = lines.findIndex((line) => line.ms > at);
  if (next < 0) next = lines.length;
  const active = el("verses").children[next - 1];
  lyricClock.current?.classList.remove("current");
  active?.classList.add("current");
  lyricClock.current = active;
  if (playing && next < lines.length)
    lyricClock.timer = setTimeout(
      highlightLine,
      Math.max(1, lines[next].ms - at),
    );
}
el("lyrics").ontoggle = highlightLine;
panel.addEventListener("close", () => {
  clearTimeout(lyricClock?.timer);
  lyricClock = null;
});
document.addEventListener("visibilitychange", highlightLine);

function showLyrics(lyrics, playing) {
  const section = el("lyrics");
  if (!lyrics?.text) {
    clearTimeout(lyricClock?.timer);
    lyricClock = null;
    section.open = false;
    section.hidden = true;
    el("verses").replaceChildren();
    return;
  }
  if (!section.hidden && lyricClock) {
    if (playing !== lyricClock.playing) {
      const now = performance.now();
      if (lyricClock.playing) lyricClock.position += now - lyricClock.start;
      Object.assign(lyricClock, { playing, start: now });
      highlightLine();
    }
    return;
  }
  section.hidden = false;
  el("songCredits").textContent = [lyrics.author, lyrics.publisher]
    .filter(Boolean)
    .join(" · ");
  const timed = lyrics.lines?.length && Number.isFinite(lyrics.positionMs);
  const lines = timed ? lyrics.lines : [];
  lyricClock = {
    lines,
    position: lyrics.positionMs,
    start: performance.now(),
    playing,
  };
  if (!timed) {
    el("verses").textContent = lyrics.text;
    return;
  }
  el("verses").replaceChildren(
    ...lines.map((line) => {
      const span = document.createElement("span");
      span.textContent = line.text;
      return span;
    }),
  );
  highlightLine();
}
function showRecording(s, opening = false) {
  const current = detailKey === trackKey(s);
  const loading = current && (opening || s.detailsLoading);
  const text = current && !opening ? s.detailsText : "";
  const sources = current && !opening ? s.detailSources : "";
  showLyrics(
    current && !opening ? s.lyrics : null,
    s.track.state === "playing",
  );
  el("notes").textContent = text;
  el("finding").textContent = !current
    ? "The track changed. Reopen details for the new song."
    : loading
      ? "Loading track details…"
      : "";
  el("credits").hidden = !sources;
  el("attribution").textContent = sources;
}
el("details").onclick = () => {
  detailKey = trackKey(state);
  el("performer").textContent = state.track.artist;
  el("release").textContent = state.track.album;
  el("credits").open = false;
  showRecording(state, true);
  el("facts").scrollTop = 0;
  openPanel(false);
  request("details");
};
panel.oncancel = (event) => {
  if (dirty() && !confirm("Discard unsaved taste changes?"))
    event.preventDefault();
};
el("close").onclick = () => panel.requestClose();
el("save").onclick = async () => {
  if (await request("profile", profile.value)) panel.close();
};
profile.oninput = controls;
function fitPrompt() {
  input.style.height = "auto";
  input.style.height = `${input.scrollHeight}px`;
}
input.oninput = () => {
  controls();
  fitPrompt();
};
async function ask(set) {
  const draft = input.value;
  const text =
    (set ? "Start an ongoing DJ set and keep it going. " : "") + draft.trim();
  if (text && (await request("send", text)) && input.value === draft) {
    input.value = "";
    fitPrompt();
    input.blur();
  }
  controls();
}
el("set").onclick = () => ask(true);
input.form.onsubmit = (e) => {
  e.preventDefault();
  if (!el("send").disabled) ask(false);
};
input.onkeydown = (e) => {
  if (
    e.key === "Enter" &&
    !e.shiftKey &&
    !e.isComposing &&
    (e.ctrlKey || e.metaKey || matchMedia("(pointer:fine)").matches)
  ) {
    e.preventDefault();
    input.form.requestSubmit();
  }
};
function discardVoice(message = "") {
  const recording = capture;
  capture = null;
  clearInterval(recording?.timer);
  recording?.stream?.getTracks().forEach((track) => track.stop());
  if (recording?.recorder?.state === "recording") recording.recorder.stop();
  el("voiceStatus").textContent = message;
  controls();
}

async function finishVoice(recording) {
  if (capture !== recording) return;
  try {
    const bytes = await new Blob(recording.parts).arrayBuffer();
    const decoder = new OfflineAudioContext(1, 1, 16000);
    const audio = await decoder.decodeAudioData(bytes);
    if (capture !== recording) return;
    const samples = audio.getChannelData(0);
    if (samples.length > 480000) throw new Error();
    const pcm = new DataView(new ArrayBuffer(samples.length * 2));
    for (let i = 0; i < samples.length; i++)
      pcm.setInt16(
        i * 2,
        Math.round(Math.max(-1, Math.min(1, samples[i])) * 32767),
        true,
      );
    const raw = new Uint8Array(pcm.buffer);
    let binary = "";
    for (let i = 0; i < raw.length; i += 8192)
      binary += String.fromCharCode(...raw.subarray(i, i + 8192));
    discardVoice();
    await request("voice", btoa(binary));
  } catch {
    if (capture === recording) discardVoice("No usable recording. Try again.");
  }
}

async function toggleVoice() {
  if (capture) {
    if (!capture.recorder) return discardVoice();
    if (capture.sending) return;
    capture.sending = true;
    clearInterval(capture.timer);
    capture.recorder.stop();
    capture.stream.getTracks().forEach((track) => track.stop());
    el("voiceStatus").textContent = "Preparing voice request…";
    controls();
    return;
  }
  if (
    !state ||
    !ready(state) ||
    !online ||
    pending ||
    state.busy ||
    state.interviewMode ||
    document.querySelector("dialog[open]") ||
    !trackForm.hidden
  )
    return;
  const recording = {
    zone: state.zoneId,
    interview: state.interviewMode,
    parts: [],
  };
  capture = recording;
  controls();
  el("voiceStatus").textContent = "Allow microphone access to speak.";
  try {
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: { channelCount: 1, echoCancellation: true },
    });
    if (capture !== recording)
      return stream.getTracks().forEach((track) => track.stop());
    recording.stream = stream;
    const recorder = (recording.recorder = new MediaRecorder(stream));
    recorder.ondataavailable = (e) => recording.parts.push(e.data);
    recorder.onerror = () => {
      if (capture === recording) discardVoice("Microphone error. Try again.");
    };
    recorder.onstop = () => {
      if (recording.sending) finishVoice(recording);
      else if (capture === recording)
        discardVoice("Microphone disconnected. Recording discarded.");
    };
    recorder.start();
    const start = performance.now();
    const tick = () => {
      const left = 30 - Math.floor((performance.now() - start) / 1000);
      if (left <= 0)
        return discardVoice("Time limit reached. Try a shorter request.");
      el("voiceStatus").textContent =
        `Recording · ${left}s left · Tap mic again to send to ChatGPT`;
    };
    tick();
    recording.timer = setInterval(tick, 250);
  } catch {
    if (capture === recording)
      discardVoice(
        "Microphone unavailable. Check this browser’s microphone permissions.",
      );
  }
}
el("voice").onclick = toggleVoice;
el("discard").onclick = () => discardVoice();
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && capture) discardVoice();
  if (event.key === "Escape" && state?.interviewMode && !panel.open)
    request("taste", state.tasteStep.index ? "back" : "discard");
  if (event.altKey && event.shiftKey && event.code === "KeyJ") {
    event.preventDefault();
    if (!event.repeat) toggleVoice();
  }
});
document.addEventListener("visibilitychange", () => {
  if (document.hidden && capture) discardVoice();
});
window.addEventListener("pagehide", () => {
  if (capture) discardVoice();
});
poll();
