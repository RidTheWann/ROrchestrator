// Before the first paint: the brightness of the system, and how much this computer should draw.
(() => {
  const root = document.documentElement, dark = matchMedia("(prefers-color-scheme: dark)");
  if (root.dataset.theme === "system") {
    const apply = () => { if (root.dataset.theme === "system") root.classList.toggle("dark", dark.matches); };
    apply();
    dark.addEventListener("change", apply);
  }
  const weak = (navigator.deviceMemory || 8) <= 4 || (navigator.hardwareConcurrency || 8) <= 4;
  const plain = weak || matchMedia("(prefers-reduced-transparency: reduce)").matches;
  // Also called by ui/js/look.js, when somebody chooses.
  window.fitEffects = () => {
    const chosen = root.dataset.effects;
    root.classList.toggle("lite", chosen === "light" || chosen === "off" || (chosen === "auto" && plain));
  };
  window.fitEffects();
})();
