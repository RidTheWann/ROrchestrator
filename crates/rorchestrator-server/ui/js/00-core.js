// Interaction for the server-rendered dashboard. Every page also works without it.
// Page scripts call RO.on(selector, element => ...): it runs for elements that are there
// at load and for those that a refresh brings in.
const RO = (() => {
  "use strict";
  const hooks = [];
  // The drawings of the same version as this script.
  const sprite = `/ui/icons.svg${new URL(document.currentScript.src).search}`;
  const NATIVE = new Set(["oauth", "kiro-idc", "kiro-social", "logout", "shutdown", "export", "agent-send", "delete-agent"]);
  const $ = (sel, root = document) => root.querySelector(sel);
  const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

  // The server translates what it sends. Text that scripts add is looked up here, by the
  // rules of src/i18n/runtime.js: give an element that shows data the attribute data-i18n-skip.
  let words = {};
  const lang = document.documentElement.lang;
  const translated = lang === "en" ? Promise.resolve() :
    fetch(`/ui/i18n/${lang}.json`).then((r) => r.json()).then((d) => { words = d; }).catch(() => {});
  const t = (text) => {
    const key = typeof text === "string" ? text.trim() : "";
    return key && Object.hasOwn(words, key) ? text.replace(key, () => words[key]) : text;
  };
  /** Words with a number in them: "1 file" or "# files". */
  const count = (one, many, n) => t(n === 1 ? one : many).replace("#", () => String(n));
  const LITERAL = new Set(["code", "pre", "textarea", "script", "style"]);

  function el(tag, attrs = {}, ...children) {
    const node = document.createElement(tag);
    if (!LITERAL.has(tag) && !("data-i18n-skip" in attrs) && !attrs.class?.includes("material-symbols-outlined")) {
      children = children.flat().map(t);
      attrs = { ...attrs };
      for (const k of ["placeholder", "title", "aria-label", "alt"]) if (k in attrs) attrs[k] = t(attrs[k]);
    }
    for (const [k, v] of Object.entries(attrs)) {
      if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
      else if (v === true) node.setAttribute(k, "");
      else if (v !== false && v != null) node.setAttribute(k, v);
    }
    node.append(...children.flat().filter((c) => c != null));
    return node;
  }
  // The same markup that the server writes: see `icons` in src/ui/mod.rs.
  function icon(name, more = "") {
    const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
    svg.setAttribute("class", `material-symbols-outlined ${more}`);
    svg.setAttribute("aria-hidden", "true");
    const use = document.createElementNS(svg.namespaceURI, "use");
    use.setAttribute("href", `${sprite}#${name}`);
    svg.append(use);
    return svg;
  }

  function apply(root) {
    for (const [sel, fn] of hooks) {
      const found = $$(sel, root);
      if (root.matches?.(sel)) found.unshift(root);
      for (const node of found) {
        const done = (node.roDone ??= new Set());
        if (done.has(fn)) continue;
        done.add(fn);
        fn(node);
      }
    }
  }
  function on(sel, fn) {
    hooks.push([sel, fn]);
    // Not before the dictionary is there: what a script adds would stay in English.
    if (document.readyState !== "loading") translated.then(() => apply(document.body));
  }

  /** Whether something may move: not for people who ask their system for less, and not with Effects: Off. */
  const still = matchMedia("(prefers-reduced-motion: reduce)");
  const moves = () => !still.matches && document.documentElement.dataset.effects !== "off";

  const tell = (name, detail) => document.dispatchEvent(new CustomEvent(`ro:${name}`, { detail }));
  function toast(message, ok = true) {
    tell("done", ok);
    let box = $("#toasts");
    if (!box) document.body.append((box = el("div", { id: "toasts" })));
    const item = el("div", { class: `toast ${ok ? "" : "bad"}`, role: ok ? "status" : "alert" },
      icon(ok ? "check_circle" : "error"), el("p", {}, message),
      el("button", { type: "button", "aria-label": "Close", onclick: () => item.remove() }, icon("close")));
    box.append(item);
    setTimeout(() => item.remove(), ok && message.length < 200 ? 4500 : 15000);
  }

  // A provider that refuses an account answers 401 as well. Only a missing session leads to
  // the sign-in page.
  async function signedOut() {
    try {
      const now = await (await fetch("/api/auth/status", { credentials: "same-origin" })).json();
      return now.requireLogin === true && now.authenticated !== true;
    } catch { return false; }
  }

  // JSON calls to the dashboard's own API, with its session cookie.
  async function api(path, { method = "GET", body, signal } = {}) {
    const cut = (e) => { throw e.name === "AbortError" || !$(".agent-app") ? e : new Error("No connection to the computer. Try again in a moment."); };
    const res = await fetch(path, {
      method, signal, credentials: "same-origin",
      headers: body === undefined ? {} : { "Content-Type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    }).catch(cut);
    if (res.status === 401 && await signedOut()) { location.href = $(".agent-app[data-far]") ? "/remote" : "/login"; throw new Error("Signed out"); }
    const text = await res.text().catch(cut);
    let data;
    try { data = JSON.parse(text); } catch { data = { error: text.slice(0, 500) }; }
    if (!res.ok) throw new Error(data?.error?.message || data?.error || data?.message || `HTTP ${res.status}`, { cause: res.status });
    return data;
  }

  const parse = (html) => new DOMParser().parseFromString(html, "text/html");

  function show(page) {
    const next = $(".stack", page), now = $(".stack");
    if (!next || !now) return false;
    const open = $$("details[id][open]", now).map((d) => d.id);
    now.replaceChildren(...next.childNodes);
    for (const id of open) document.getElementById(id)?.setAttribute("open", "");
    apply(now);
    return true;
  }
  async function refresh() {
    const res = await fetch(location.href, { credentials: "same-origin" });
    if (new URL(res.url).pathname === "/login") location.reload();
    else if (res.ok) show(parse(await res.text()));
  }

  document.addEventListener("submit", async (event) => {
    const form = event.target;
    if (event.defaultPrevented || form.method !== "post" || !location.pathname.startsWith("/dashboard")) return;
    if (form.closest("#connect-root") || form.closest("[data-connect-portal]")) return;
    const data = new URLSearchParams(new FormData(form, event.submitter));
    if (form.hasAttribute("data-native") || NATIVE.has(data.get("action"))) return;
    event.preventDefault();
    if (form.ariaBusy === "true") return;
    form.ariaBusy = "true";
    tell("work", true);
    try {
      const res = await fetch(location.href, { method: "POST", body: data, credentials: "same-origin" });
      const file = res.headers.get("content-disposition")?.match(/filename="?([^";]+)/);
      if (file) {
        const url = URL.createObjectURL(await res.blob());
        el("a", { href: url, download: file[1] }).click();
        setTimeout(() => URL.revokeObjectURL(url), 1000);
        return;
      }
      const target = new URL(res.url);
      if (target.pathname === "/login") { location.href = target.href; return; }
      const page = parse(await res.text());
      const notice = $("[data-notice]", page);
      if (notice) {
        toast($("p", notice)?.textContent || "Done", notice.dataset.notice === "ok");
        if ("renew" in notice.dataset) await refresh();
      } else if (show(page)) {
        if (target.href !== location.href) history.pushState({}, "", target.href);
        if (res.redirected) toast("Saved");
      } else if (res.ok) location.reload();
      else toast(`${t("The server refused this form.")} (HTTP ${res.status})`, false);
    } catch (e) {
      toast(e.message || "Request failed", false);
    } finally {
      tell("work", false);
      form.ariaBusy = "false";
    }
  });
  // Agent Chat changes from one chat to the other by itself.
  addEventListener("popstate", () => { if (!$(".agent-app")) location.reload(); });

  document.addEventListener("click", async (event) => {
    const button = event.target.closest("[data-copy]");
    if (button) {
      try {
        await navigator.clipboard.writeText(button.dataset.copy);
        const mark = $(".material-symbols-outlined", button);
        if (mark) { mark.replaceWith(icon("check")); setTimeout(() => $(".material-symbols-outlined", button)?.replaceWith(icon("content_copy")), 1500); }
      } catch { toast("Cannot reach the clipboard", false); }
      return;
    }
    if (event.target.closest("[data-close]") || event.target.classList.contains("modal-back"))
      event.target.closest("details.modal, dialog")?.[event.target.closest("dialog") ? "close" : "removeAttribute"]("open");
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape") $$("details.modal[open]").pop()?.removeAttribute("open");
  });
  document.addEventListener("toggle", (event) => {
    if (event.target.matches?.("details.modal[open]"))
      $("input:not([type=hidden]), select, textarea, button:not([data-close])", $(".modal-panel", event.target))?.focus();
  }, true);

  // <x id data-live="5000"> is fetched again and swapped while the page is visible.
  // data-stream="/api/..." does so when that event stream sends something.
  async function renew(id) {
    const now = document.getElementById(id);
    if (!now || document.hidden || now.contains(document.activeElement)) return;
    const res = await fetch(location.href, { credentials: "same-origin" });
    const next = res.ok && parse(await res.text()).getElementById(id);
    if (next && next.innerHTML !== now.innerHTML) { now.replaceChildren(...next.childNodes); apply(now); }
  }
  on("[id][data-live]", (node) => {
    const timer = setInterval(() => {
      if (!node.isConnected) clearInterval(timer);
      else renew(node.id).catch(() => {});
    }, Math.max(1000, +node.dataset.live || 5000));
  });
  on("[id][data-stream]", (node) => {
    const source = new EventSource(node.dataset.stream);
    let wait;
    source.onmessage = () => {
      if (!node.isConnected) return source.close();
      wait ??= setTimeout(() => { wait = undefined; renew(node.id).catch(() => {}); }, 800);
    };
    addEventListener("pagehide", () => source.close());
  });

  // <time datetime data-when>: the server writes UTC, here it is the time of the reader, and
  // "5m ago" while it is fresh. time(iso) makes one.
  const ago = new Intl.RelativeTimeFormat(lang || "en", { numeric: "auto", style: "narrow" });
  let clock;
  function when(node) {
    // A date alone is a day, not its first moment in UTC.
    const iso = node.dateTime, day = /^\d{4}-\d\d-\d\d$/.test(iso), at = new Date(day ? `${iso}T00:00` : iso);
    if (Number.isNaN(+at)) return;
    const minutes = Math.floor((Date.now() - at) / 60000);
    if (!day) node.title = at.toLocaleString(lang);
    node.textContent = day ? at.toLocaleDateString(lang, { dateStyle: "medium" })
      : minutes >= 1440 || minutes < -1 ? at.toLocaleString(lang, { dateStyle: "medium", timeStyle: "short" })
      : minutes < 1 ? ago.format(0, "second") : minutes < 60 ? ago.format(-minutes, "minute") : ago.format(-Math.floor(minutes / 60), "hour");
    clock ??= setInterval(() => { if (!document.hidden) $$("time[data-when]").forEach(when); }, 30000);
  }
  function time(iso) {
    const node = el("time", { datetime: iso, "data-when": true, "data-i18n-skip": true }, iso);
    when(node);
    return node;
  }
  on("time[data-when]", when);

  // data-filter="#rows > *" hides what does not contain the typed text.
  on("[data-filter]", (input) => input.addEventListener("input", () => {
    const text = input.value.trim().toLowerCase();
    for (const row of $$(input.dataset.filter)) row.hidden = !row.textContent.toLowerCase().includes(text);
  }));

  // Resolves to the picked model id, or null.
  function pickModel({ options = $$("#models option").map((o) => o.value), title = "Select model", current = "", group: plain = "Combos" } = {}) {
    return new Promise((resolve) => {
      const what = plain === "Combos" ? "Search models" : "Search";
      const search = el("input", { type: "search", class: "lg-inset", placeholder: what, "aria-label": what });
      const list = el("div", { class: "picker-list" });
      const done = (value) => { dialog.close(); dialog.remove(); resolve(value); };
      const draw = () => {
        const text = search.value.trim().toLowerCase();
        const groups = new Map();
        for (const id of options) {
          if (!id.toLowerCase().includes(text)) continue;
          const group = id.includes("/") ? id.split("/")[0] : plain;
          groups.set(group, [...(groups.get(group) || []), id]);
        }
        list.replaceChildren(...[...groups].map(([group, ids]) => el("section", {}, el("h4", {}, group),
          ids.map((id) => el("button", { type: "button", "data-i18n-skip": true, "aria-pressed": String(id === current), onclick: () => done(id) },
            group === plain ? id : id.slice(group.length + 1))))));
        const typed = search.value.trim();
        if (typed && !options.includes(typed)) list.prepend(el("button", { type: "button", onclick: () => done(typed) }, `Use "${typed}"`));
        else if (!groups.size) list.append(el("p", {}, "No models found"));
      };
      const dialog = el("dialog", { class: "picker lg-surface", "aria-label": title },
        el("header", {}, el("h3", {}, title), el("button", { type: "button", class: "icon", "aria-label": "Close", onclick: () => done(null) }, icon("close"))),
        search, list);
      dialog.addEventListener("cancel", (e) => { e.preventDefault(); done(null); });
      search.addEventListener("input", draw);
      search.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); $("button", list)?.click(); } });
      document.body.append(dialog);
      draw();
      dialog.showModal();
      search.focus();
    });
  }
  // What a picker offers: a list of the page, with a title and a group for names without a provider.
  const offer = (id) => {
    const list = document.getElementById(id || "models");
    return { options: [...(list?.options || [])].map((o) => o.value), title: list?.dataset.title, group: list?.dataset.group };
  };
  on("input[data-model]", (input) => input.after(el("button", {
    type: "button", class: "icon", title: "Select model", "aria-label": "Select model",
    onclick: async () => {
      const id = await pickModel({ ...offer(input.getAttribute("list")), current: input.value });
      if (id !== null) { input.value = id; input.dispatchEvent(new Event("change", { bubbles: true })); }
    },
  }, icon("expand_more"))));
  on("textarea[data-models]", (area) => {
    const box = el("div", { class: "model-list" });
    const read = () => area.value.split(/[\n,]/).map((s) => s.trim()).filter(Boolean);
    const write = (ids) => { area.value = ids.join("\n"); area.dispatchEvent(new Event("change", { bubbles: true })); draw(); };
    const move = (from, to) => { const ids = read(); ids.splice(to, 0, ...ids.splice(from, 1)); write(ids); };
    const draw = () => box.replaceChildren(...read().map((id, i, all) => el("div", {
      class: "model-item lg-inset", draggable: "true",
      ondragstart: (e) => e.dataTransfer.setData("text/plain", String(i)),
      ondragover: (e) => e.preventDefault(),
      ondrop: (e) => { e.preventDefault(); const from = +e.dataTransfer.getData("text/plain"); if (Number.isInteger(from)) move(from, i); },
    }, el("small", {}, String(i + 1)), el("code", {}, id),
    el("button", { type: "button", class: "icon", "aria-label": `Move ${id} up`, disabled: i === 0, onclick: () => move(i, i - 1) }, icon("arrow_upward")),
    el("button", { type: "button", class: "icon", "aria-label": `Move ${id} down`, disabled: i === all.length - 1, onclick: () => move(i, i + 1) }, icon("arrow_downward")),
    el("button", { type: "button", class: "icon", "aria-label": `Remove ${id}`, onclick: () => write(read().filter((_, n) => n !== i)) }, icon("close")))),
    el("button", { type: "button", class: "add-model", onclick: async () => { const id = await pickModel(offer(area.dataset.models)); if (id) write([...read(), id]); } }, icon("add"), area.dataset.add || "Add model"));
    area.hidden = true;
    area.after(box);
    draw();
  });

  document.addEventListener("DOMContentLoaded", () => translated.then(() => apply(document.body)));
  return { $, $$, el, t, count, icon, on, start: apply, moves, api, toast, tell, refresh, pickModel, time };
})();
