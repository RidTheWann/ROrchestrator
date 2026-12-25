// The menu and the dialog for appearance. A choice shows at once and is saved behind it.
(() => {
  "use strict";
  const { $, $$, el, t, toast } = RO, root = document.documentElement;
  const dark = matchMedia("(prefers-color-scheme: dark)"), still = matchMedia("(prefers-reduced-motion: reduce)");

  async function save(fields) {
    const res = await fetch("/dashboard/profile", { method: "POST", redirect: "manual", credentials: "same-origin", body: new URLSearchParams({ action: "look", ...fields }) });
    if (!res.ok && res.type !== "opaqueredirect") throw new Error(t("This choice could not be saved."));
  }
  /** Changes the page in one soft step where the browser can do that. */
  function change(work) {
    if (document.startViewTransition && !still.matches && root.dataset.effects !== "off") document.startViewTransition(work);
    else work();
  }
  function mode(name) {
    root.dataset.theme = name;
    root.classList.toggle("dark", name === "dark" || (name === "system" && dark.matches));
    syncToggle();
    for (const input of $$("[data-look-form] [name=mode]")) input.checked = input.value === name;
  }
  function syncToggle() {
    const toggle = $("#theme-toggle");
    if (!toggle) return;
    const next = root.classList.contains("dark") ? "light" : "dark";
    toggle.dataset.next = next;
    toggle.title = t(`Switch to ${next} mode`);
    toggle.setAttribute("aria-label", toggle.title);
    $(".material-symbols-outlined", toggle).replaceWith(RO.icon(`${next}_mode`));
  }
  // Agent Chat goes from its first page to a conversation, or back, without loading a page.
  document.addEventListener("ro:front", () => { const form = $("[data-look-form]"); if (form && $("body > .photo")) scene(form); });
  RO.on("#theme-toggle", (toggle) => {
    syncToggle();
    dark.addEventListener("change", () => setTimeout(syncToggle));
    toggle.addEventListener("click", (event) => {
      event.preventDefault();
      const next = toggle.dataset.next;
      change(() => mode(next));
      save({ mode: next }).catch((e) => toast(e.message, false));
    });
  });

  // ---- wallpaper
  /** The picture stays sharp on pages to look at; elsewhere a small soft copy is enough. */
  function scene(form) {
    const wall = $("[name=wallpaper]:checked", form).value;
    $("body > .scene")?.remove();
    $(".look-check", form).hidden = wall !== "own";
    if (wall === "none") return;
    const box = el("div", { class: "scene", "aria-hidden": "true" });
    if (wall === "glow") box.classList.add("glow");
    else if (wall === "own") {
      const front = !!$(".agent-welcome") || $("[name=sharp]", form).checked;
      box.classList.add("photo", ...(front ? [] : ["soft"]));
      box.append(el("img", { alt: "", src: `/api/wallpaper?${front ? "" : "part=soft&"}v=${form.dataset.version || Date.now()}` }));
    } else box.append($(".wall-scene svg", form).cloneNode(true));
    document.body.prepend(box);
  }
  const blob = (canvas, type, quality) => new Promise((done) => canvas.toBlob(done, type, quality));
  function draw(source, longest) {
    const scale = Math.min(1, longest / Math.max(source.width, source.height));
    const canvas = Object.assign(document.createElement("canvas"), { width: Math.max(1, Math.round(source.width * scale)), height: Math.max(1, Math.round(source.height * scale)) });
    const pen = canvas.getContext("2d");
    pen.imageSmoothingQuality = "high";
    pen.drawImage(source, 0, 0, canvas.width, canvas.height);
    return canvas;
  }
  async function pack(canvas, quality) {
    const webp = await blob(canvas, "image/webp", quality);
    return webp?.type === "image/webp" ? webp : blob(canvas, "image/jpeg", quality);
  }
  async function upload(file, form) {
    let image;
    try { image = await createImageBitmap(file); } catch { throw new Error(t("This file is not a picture that can be shown here.")); }
    const sharp = draw(image, 2048);
    // Down to a few pixels and up again: a blur that is worked out once, here.
    const tiny = draw(sharp, 36), soft = document.createElement("canvas");
    Object.assign(soft, { width: tiny.width * 6, height: tiny.height * 6 });
    const pen = soft.getContext("2d");
    pen.imageSmoothingQuality = "high";
    pen.drawImage(tiny, 0, 0, soft.width, soft.height);
    image.close();
    for (const [part, data] of [["?part=soft", await pack(soft, 0.8)], ["", await pack(sharp, 0.82)]]) {
      const res = await fetch(`/api/wallpaper${part}`, { method: "PUT", body: data, credentials: "same-origin" });
      const answer = await res.json().catch(() => ({}));
      if (!res.ok) throw new Error(t(answer.error || "The picture could not be saved."));
      form.dataset.version = answer.version || Date.now();
    }
    const own = $("[value=own]", form);
    own.closest("label").hidden = false;
    own.checked = true;
    $(".mini", own.closest("label")).replaceChildren(el("img", { alt: "", src: soft.toDataURL("image/jpeg", 0.8) }));
  }

  RO.on("[data-look-form]", (form) => {
    const picker = $("[data-upload]", form), file = $("input", picker), label = $("span", picker);
    picker.hidden = false;
    form.addEventListener("submit", (event) => event.preventDefault());
    form.addEventListener("change", async ({ target }) => {
      try {
        if (target === file) {
          if (!file.files[0]) return;
          label.textContent = t("Preparing the picture…");
          try { await upload(file.files[0], form); } finally { label.textContent = t("Choose a picture"); file.value = ""; }
          delete form.dataset.follows;
          change(() => { scene(form); lens(); });
          return void await save({ wallpaper: "own", ...($("[name=sharp]", form).checked ? { sharp: "on" } : {}) });
        }
        const { name, value } = target;
        if (name === "mode") change(() => mode(value));
        if (name === "theme") change(() => {
          root.dataset.look = value;
          // Nobody chose a wallpaper yet: a theme brings its drawing, without one it is soft light.
          if (!("follows" in form.dataset)) return;
          $(`[name=wallpaper][value=${value === "plain" ? "glow" : "scene"}]`, form).checked = true;
          scene(form);
          lens();
        });
        if (name === "effects") { root.dataset.effects = value; window.fitEffects(); lens(); }
        if (name === "pet") await RO.adopt(value);
        if (name === "wallpaper" || name === "sharp") {
          delete form.dataset.follows;
          change(() => { scene(form); lens(); });
          const sharp = $("[name=sharp]", form).checked ? { sharp: "on" } : {};
          return void await save({ wallpaper: $("[name=wallpaper]:checked", form).value, ...sharp });
        }
        await save({ [name]: value });
      } catch (e) { toast(e.message, false); }
    });
  });

  // ---- the menu
  RO.on(".dock", (dock) => {
    const links = $$("a", dock), here = links.find((a) => a.hasAttribute("aria-current"));
    const lead = (link) => {
      const [x, y, w, t] = link ? [link.offsetLeft, link.offsetTop, link.offsetWidth, link.offsetHeight] : [0, 0, 0, 0];
      for (const [name, value] of Object.entries({ x, y, w, t })) dock.style.setProperty(`--${name}`, `${value}px`);
    };
    lead(here);
    void dock.offsetWidth;
    dock.classList.add("ready");
    for (const link of links) {
      link.addEventListener("pointerenter", () => lead(link));
      link.addEventListener("focus", () => lead(link));
    }
    dock.addEventListener("pointerleave", () => lead(here));
    dock.addEventListener("focusout", () => lead(here));
    new ResizeObserver(() => { lead(here); lens(); }).observe(dock);
  });

  // Over a wallpaper the rim of the menu bends what is behind it. The map for that is drawn once for a size;
  // after that the graphics card does the rest, on a strip of the window. Only Chromium,
  // which is also the webview of Windows, can do it; elsewhere the glass is plain.
  const NS = "http://www.w3.org/2000/svg";
  let size = "";
  function lens() {
    const dock = $(".dock");
    if (!dock || !window.chrome) return;
    const width = dock.offsetWidth, height = dock.offsetHeight;
    if (root.classList.contains("lite") || !width || innerWidth <= 680 || !$("body > .scene:not(.glow)")) { dock.style.backdropFilter = ""; size = ""; return; }
    if (size === `${width}x${height}`) return;
    size = `${width}x${height}`;
    const canvas = Object.assign(document.createElement("canvas"), { width, height }), pen = canvas.getContext("2d");
    const map = pen.createImageData(width, height), radius = Math.min(28, height / 2, width / 2), rim = 15;
    for (let y = 0; y < height; y++) for (let x = 0; x < width; x++) {
      const px = x + 0.5 - width / 2, py = y + 0.5 - height / 2;
      const qx = Math.abs(px) - width / 2 + radius, qy = Math.abs(py) - height / 2 + radius;
      const ox = Math.max(qx, 0), oy = Math.max(qy, 0), far = Math.hypot(ox, oy);
      const inside = radius - far - Math.min(Math.max(qx, qy), 0);
      const bend = Math.max(0, 1 - inside / rim) ** 2;
      const nx = far ? ox / far : qx > qy ? 1 : 0, ny = far ? oy / far : qx > qy ? 0 : 1, at = (y * width + x) * 4;
      map.data[at] = 128 - Math.sign(px) * nx * bend * 127;
      map.data[at + 1] = 128 - Math.sign(py) * ny * bend * 127;
      map.data[at + 2] = 128;
      map.data[at + 3] = 255;
    }
    pen.putImageData(map, 0, 0);
    const part = (name, attributes, ...children) => {
      const node = document.createElementNS(NS, name);
      for (const [key, value] of Object.entries(attributes)) node.setAttribute(key, value);
      node.append(...children);
      return node;
    };
    $("#lens-holder")?.remove();
    document.body.append(part("svg", { id: "lens-holder", width: 0, height: 0, "aria-hidden": "true", style: "position:absolute" },
      part("filter", { id: "lens", x: 0, y: 0, width: "100%", height: "100%", "color-interpolation-filters": "sRGB" },
        part("feImage", { href: canvas.toDataURL(), x: 0, y: 0, width, height, result: "map", preserveAspectRatio: "none" }),
        part("feDisplacementMap", { in: "SourceGraphic", in2: "map", scale: 44, xChannelSelector: "R", yChannelSelector: "G" }))));
    dock.style.backdropFilter = "blur(7px) url(#lens) saturate(1.7)";
  }
})();
