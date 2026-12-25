// The pet at the bottom of the window. It strolls now and then, notices what happens on the page and falls
// asleep when nobody is there. Between two gestures nothing runs: no animation and no timer but the next one.
(() => {
  "use strict";
  const { $, el } = RO, root = document.documentElement;
  const still = matchMedia("(prefers-reduced-motion: reduce)");
  const quiet = () => still.matches || root.dataset.effects === "off" || document.hidden || !document.hasFocus();
  let pet, next, seen = Date.now(), at = Number(sessionStorage.getItem("pet-x")) || 150, working = 0;
  /** Where it may stand: beside the menu or the list of chats, or above the menu on a phone. */
  const range = () => {
    const side = $(".agent-app") ? $(".agent-side")?.getBoundingClientRect() : null;
    // In Agent Chat there is no menu at the bottom of a phone. There it walks on top of the composer.
    const box = innerWidth <= 860 && $(".agent-input");
    pet.style.bottom = box ? `${Math.round(innerHeight - box.getBoundingClientRect().top)}px` : "";
    return [innerWidth > 860 && side ? side.right + 8 : innerWidth > 680 && !side ? 116 : 10, innerWidth - pet.offsetWidth - 14];
  };

  function feel(mood, time) {
    if (!pet) return;
    clearTimeout(next);
    pet.dataset.mood = mood;
    next = setTimeout(live, time);
  }
  function live() {
    if (!pet?.isConnected) return;
    if (working) return feel("work", 2500);
    if (quiet()) return feel(Date.now() - seen > 60000 ? "sleep" : "rest", 5000);
    if (Date.now() - seen > 60000) return feel("sleep", 5000);
    if (pet.dataset.mood !== "rest") return feel("rest", 4000 + Math.random() * 7000);
    if (Math.random() < 0.35) return walk();
    feel("blink", 950);
  }
  function walk() {
    const [from, end] = range(), far = Math.min(260, end - from);
    const to = Math.min(end, Math.max(from, at + (Math.random() * 2 - 1) * far)), time = Math.abs(to - at) / 42;
    if (time < 0.8) return feel("rest", 4000);
    pet.style.setProperty("--face", to < at ? -1 : 1);
    pet.style.setProperty("--walk", `${time.toFixed(2)}s`);
    pet.style.setProperty("--pet-x", `${to.toFixed(0)}px`);
    at = to;
    sessionStorage.setItem("pet-x", String(Math.round(at)));
    feel("walk", time * 1000);
  }
  /** The composer grows with what is written, and the pet stands on top of it. */
  const stand = () => { if (pet?.isConnected) range(); };
  RO.on(".agent-input", (box) => new ResizeObserver(stand).observe(box));
  addEventListener("resize", stand);
  RO.on(".pet", (node) => {
    pet = node;
    const [from, end] = range();
    at = Math.max(from, Math.min(at, end));
    pet.style.setProperty("--pet-x", `${at}px`);
    pet.addEventListener("click", () => feel("happy", 1100));
    feel("rest", 3500);
  });
  for (const kind of ["pointermove", "keydown", "scroll"]) addEventListener(kind, () => {
    const woke = Date.now() - seen > 60000;
    seen = Date.now();
    if (woke && pet?.dataset.mood === "sleep") feel("rest", 2500);
  }, { passive: true });
  document.addEventListener("ro:done", (e) => feel(e.detail ? "happy" : "sad", e.detail ? 1100 : 3500));
  document.addEventListener("ro:work", (e) => { working = Math.max(0, working + (e.detail ? 1 : -1)); feel(working ? "work" : "rest", 1500); });

  /** Another pet, or none. */
  RO.adopt = async (name) => {
    clearTimeout(next);
    $(".pet")?.remove();
    pet = undefined;
    if (name === "none") return;
    const res = await fetch(`/ui/pets/${name}.svg`), box = el("div", { class: "pet", "data-pet": name, "aria-hidden": "true" });
    box.append(new DOMParser().parseFromString(await res.text(), "image/svg+xml").documentElement);
    document.body.append(box);
    RO.start(box);
    feel("happy", 1100);
  };
})();
