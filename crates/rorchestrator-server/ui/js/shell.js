// Navigation, app menu, change log and the notices of the shell.
(() => {
  "use strict";
  const { $, $$, el, t } = RO;

  RO.on("#navigation", (nav) => {
    const show = (open) => {
      nav.classList.toggle("open", open);
      $(".nav-toggle")?.setAttribute("aria-expanded", String(open));
      if (open) $("nav a[aria-current], nav a", nav)?.focus();
      else if (nav.contains(document.activeElement)) $(".nav-toggle")?.focus();
    };
    // Without these the links work through :target, with an entry in the history for each.
    $(".nav-toggle")?.addEventListener("click", (e) => { e.preventDefault(); show(true); });
    $(".nav-scrim", nav).addEventListener("click", (e) => { e.preventDefault(); show(false); });
    document.addEventListener("keydown", (e) => { if (e.key === "Escape" && nav.classList.contains("open")) show(false); });
    $("[aria-current]", nav)?.scrollIntoView({ block: "nearest" });
  });

  RO.on(".skip-link", (link) => link.addEventListener("click", (e) => {
    e.preventDefault();
    const main = $("#content");
    main.tabIndex = -1;
    main.focus();
  }));

  RO.on("#app-menu", (menu) => {
    const items = $$("[role=menuitem]", menu);
    menu.addEventListener("toggle", (e) => {
      const open = e.newState === "open";
      $("#app-menu-button").setAttribute("aria-expanded", String(open));
      if (open) items[0].focus();
    });
    menu.addEventListener("keydown", (e) => {
      const at = items.indexOf(document.activeElement), n = items.length;
      const next = { ArrowDown: (at + 1) % n, ArrowUp: (at - 1 + n) % n, Home: 0, End: n - 1 }[e.key];
      if (next !== undefined) { e.preventDefault(); items[next].focus(); }
      if (e.key === "Tab") menu.hidePopover();
    });
    for (const item of items) item.addEventListener("click", (e) => {
      e.preventDefault();
      menu.hidePopover();
      document.getElementById(item.getAttribute("popovertarget")).showPopover();
    });
  });
  RO.on(".shell-dialog", (dialog) => dialog.addEventListener("toggle", (e) => {
    if (e.newState === "open") $("[aria-pressed=true], form button", dialog)?.focus();
  }));

  // Headings, lists, bold, code and links are all that the change log uses.
  function inline(text) {
    return text.split(/(\*\*.+?\*\*|`[^`]+`|\[[^\]]+\]\(https:\/\/[^)\s]+\))/).filter(Boolean).map((part) => {
      if (part.startsWith("**")) return el("b", {}, ...inline(part.slice(2, -2)));
      if (part.startsWith("`")) return el("code", {}, part.slice(1, -1));
      const link = part.match(/^\[([^\]]+)\]\((.+)\)$/);
      return link ? el("a", { href: link[2], target: "_blank", rel: "noopener noreferrer" }, link[1]) : part;
    });
  }
  function markdown(text) {
    const out = [];
    for (const line of text.split("\n")) {
      const heading = line.match(/^(#+)\s+(.*)/), item = line.match(/^\s*[-*]\s+(.*)/);
      if (heading) out.push(el(heading[1].length === 1 ? "h1" : "h2", {}, ...inline(heading[2])));
      else if (item) {
        if (out.at(-1)?.tagName !== "UL") out.push(el("ul"));
        out.at(-1).append(el("li", {}, ...inline(item[1])));
      } else if (line.trim()) out.push(el("p", {}, ...inline(line)));
    }
    return out;
  }
  RO.on("[data-changelog]", (box) => {
    let loaded = false;
    box.closest("[popover]").addEventListener("toggle", async (e) => {
      if (e.newState !== "open" || loaded) return;
      loaded = true;
      try {
        const res = await fetch(box.dataset.changelog);
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        box.replaceChildren(...markdown(await res.text()));
      } catch (error) {
        loaded = false;
        box.prepend(el("p", { class: "text-red-500 py-4" }, `${t("Failed to load changelog")}: ${error.message}`));
      }
    });
  });

  // The button always leads to the other theme, also when the system chose this one.
  RO.on("#theme-toggle", (toggle) => {
    const sync = () => {
      const next = document.documentElement.classList.contains("dark") ? "light" : "dark";
      toggle.search = toggle.search.replace(/theme=\w+/, `theme=${next}`);
      toggle.title = t(`Switch to ${next} mode`);
      toggle.setAttribute("aria-label", toggle.title);
      $(".material-symbols-outlined", toggle).replaceWith(RO.icon(`${next}_mode`));
    };
    sync();
    if (document.documentElement.dataset.theme === "system")
      matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => setTimeout(sync));
  });

  // Shows the command; the server has to end before the file can be replaced.
  async function update(version) {
    const command = "rorchestrator update", program = document.documentElement.dataset.desktop !== undefined;
    if (program) return void open("https://github.com/RidTheWann/ROrchestrator/releases/latest", "_blank", "noopener");
    const note = el("p", { class: "text-xs text-text-muted" }, "Click the button below to copy the install command and shutdown.");
    const cancel = el("button", { type: "button", onclick: () => { dialog.close(); dialog.remove(); } }, "Cancel");
    const go = el("button", { type: "button", class: "primary", onclick: stop }, "Copy & Shutdown");
    const dialog = el("dialog", { class: "picker lg-surface update", "aria-label": "Update ROrchestrator" },
      el("header", {}, el("h3", {}, `${t("Update ROrchestrator to")} v${version}`)), note,
      el("p", {}, "Install command:"), el("code", { "data-i18n-skip": true }, command),
      el("ol", {}, el("li", {}, "Click Copy & Shutdown below."), el("li", {}, "Paste the command into your terminal and press Enter."), el("li", {}, "Run rorchestrator again after the install.")),
      el("div", { class: "flex items-center justify-end gap-3 mt-6" }, cancel, go));
    async function stop() {
      try { await navigator.clipboard.writeText(command); } catch { /* it can be typed */ }
      cancel.disabled = go.disabled = true;
      for (let left = 3; left > 0; left--) {
        go.textContent = `${t("Shutting down in")} ${left}s`;
        await new Promise((r) => setTimeout(r, 1000));
      }
      await RO.api("/api/version/shutdown", { method: "POST" }).catch(() => {});
      note.textContent = t("Server stopped. Paste the command into a terminal to install.");
      cancel.remove();
      go.replaceWith(el("button", { type: "button", onclick: () => location.reload() }, "Reload Page"));
    }
    document.body.append(dialog);
    dialog.showModal();
  }

  RO.on("#update-notice", (notice) => setTimeout(async () => {
    try {
      const { hasUpdate, latestVersion } = await RO.api("/api/version");
      if (!hasUpdate) return;
      $("span", notice).textContent = `↑ ${t("New version available:")} v${latestVersion}`;
      notice.hidden = false;
      $("[data-update]", notice).addEventListener("click", () => update(latestVersion));
    } catch { /* offline */ }
  }, 2500));

  RO.on("#signed-in", async (pill) => {
    try {
      const { displayName, loginMethod } = await RO.api("/api/auth/status");
      if (!displayName || !["OIDC", "SAML"].includes(loginMethod)) return;
      pill.title = $(".truncate", pill).textContent = displayName;
      $("b", pill).textContent = loginMethod;
      pill.hidden = false;
    } catch { /* the pill is only a hint */ }
  });

  // Fields that are saved as soon as they change.
  RO.on("[data-autosubmit]", (field) => field.addEventListener("change", () => field.form.requestSubmit()));

  // Resolves to true when confirmed.
  RO.ask = ({ title, message, confirm = "Confirm", danger = true }) => new Promise((resolve) => {
    const button = "h-9 px-4 text-sm font-semibold rounded-full cursor-pointer";
    const done = (answer) => { dialog.close(); dialog.remove(); resolve(answer); };
    const dialog = el("dialog", { class: "picker lg-surface", "aria-label": title },
      el("header", {}, el("h3", {}, title), el("button", { type: "button", class: "icon", "aria-label": "Close", onclick: () => done(false) }, RO.icon("close"))),
      el("p", { class: "text-text-muted whitespace-pre-line" }, message),
      el("div", { class: "flex items-center justify-end gap-3 mt-6" },
        el("button", { type: "button", class: `${button} text-text-muted`, onclick: () => done(false) }, "Cancel"),
        el("button", { type: "button", autofocus: true, class: `${button} text-white ${danger ? "bg-red-600" : "bg-[#e56a4a]"}`, onclick: () => done(true) }, confirm)));
    dialog.addEventListener("cancel", (e) => { e.preventDefault(); done(false); });
    document.body.append(dialog);
    dialog.showModal();
  });
})();
