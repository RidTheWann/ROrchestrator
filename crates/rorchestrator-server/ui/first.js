// Before the first paint: the brightness of the system, and how much this computer should draw.
(() => {
  const root = document.documentElement, dark = matchMedia("(prefers-color-scheme: dark)");
  if (root.dataset.theme === "system") {
    const apply = () => { if (root.dataset.theme === "system") root.classList.toggle("dark", dark.matches); };
    apply();
    dark.addEventListener("change", apply);
  }
  // The sidebar of Agent Chat, if somebody has hidden it: it would come up for a moment otherwise.
  try { if (localStorage.getItem("agent-sidebar") === "closed") root.dataset.side = "closed"; } catch { /* not remembered */ }
  // The desktop program marks its own window (desktop/src/main.rs). The mark picks the frame around
  // the pages and nothing else: anybody can set it, so it must never decide what somebody may do.
  const program = window.roWindow === true;
  if (program) {
    root.dataset.frame = "window";
    // A sign-in leads to where the program starts, and not to where the browser does. After a sign-in
    // through another site the way back is always the first page, so that is remembered for one page.
    const here = location.pathname, was = sessionStorage.getItem("ro-signed-out");
    if (here === "/login") {
      sessionStorage.setItem("ro-signed-out", "1");
      if (!location.search) history.replaceState(null, "", "/login?next=/dashboard/agent");
    } else if (was) {
      sessionStorage.removeItem("ro-signed-out");
      if (here === "/dashboard/usage" && !location.search) location.replace("/dashboard/agent");
    }
  }
  // On Windows that window is drawn without the graphics card, unless somebody chose Full glass.
  const weak = (navigator.deviceMemory || 8) <= 4 || (navigator.hardwareConcurrency || 8) <= 4 || (program && navigator.userAgent.includes("Windows"));
  const plain = weak || matchMedia("(prefers-reduced-transparency: reduce)").matches;
  // Also called by ui/js/look.js, when somebody chooses.
  window.fitEffects = () => {
    const chosen = root.dataset.effects;
    root.classList.toggle("lite", chosen === "light" || chosen === "off" || (chosen === "auto" && plain));
  };
  window.fitEffects();
})();
