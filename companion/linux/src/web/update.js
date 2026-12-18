(() => {
  const build = document.querySelector('meta[name="player-build"]')?.content;
  const attemptKey = "player-update-attempt";
  const activePointers = new Set();
  let lastActivity = -Infinity;
  let reloading = false;
  const activity = () => {
    lastActivity = performance.now();
  };
  const capture = { capture: true, passive: true };

  for (const type of ["click", "keydown", "input", "change", "scroll", "wheel"])
    window.addEventListener(type, activity, capture);
  for (const type of [
    "pointerdown",
    "pointerup",
    "pointercancel",
    "pointermove",
  ])
    window.addEventListener(
      type,
      (event) => {
        const id = event.pointerId;
        if (type === "pointerdown") activePointers.add(id);
        else if (type !== "pointermove" || !event.buttons) {
          if (!activePointers.delete(id)) return;
        } else if (!activePointers.has(id)) return;
        activity();
      },
      capture,
    );
  window.addEventListener("blur", () => {
    activePointers.clear();
    activity();
  });

  window.checkPlayerUpdate = function checkPlayerUpdate(response, canReload) {
    if (reloading) return true;
    if (!build || build === "@BUILD@" || !response.ok) return false;
    const latest = response.headers.get("X-Player-Build");
    if (
      !latest ||
      latest === build ||
      document.visibilityState !== "visible" ||
      activePointers.size ||
      performance.now() - lastActivity < 3000
    )
      return false;

    const focused = document.activeElement;
    if (
      focused?.matches("input, textarea, select") ||
      focused?.isContentEditable ||
      document.querySelector(":is(dialog[open], :popover-open)") ||
      !canReload()
    )
      return false;

    // If navigation still gets an old page, don't reload the same release again.
    try {
      if (sessionStorage.getItem(attemptKey) === latest) return false;
      sessionStorage.setItem(attemptKey, latest);
    } catch {
      return false;
    }
    reloading = true;
    window.location.reload();
    return true;
  };
})();
