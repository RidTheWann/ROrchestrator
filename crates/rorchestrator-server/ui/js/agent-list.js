// Agent Chat: the chats at the side, and what the others of them want. The list of the server says
// only whether a chat works. What it does, what it waits for and how it ended is in the chat itself,
// which is read once, one after the other, and only when it has changed.
const AgentList = (() => {
  "use strict";
  const { $, $$, el, icon, t, count, api, toast } = RO;
  const skip = { "data-i18n-skip": true }, lang = document.documentElement.lang || "en";
  /** Away for this long, and there may be something to tell. */
  const LONG = 5 * 60e3;
  const MINUTE = 60e3, STEPS = [[60, "minute", 1], [1440, "hour", 60], [10080, "day", 1440], [Infinity, "week", 10080]];

  /** The ring of the logo, as it says how a chat is doing. Each state has a shape of its own. */
  const SIGNS = { ask: ["ring_ask", "Needs you"], work: ["ring", "Working"], new: ["ring_new", "New since you last looked"], failed: ["error", "Ended with an error"], rest: ["ring", ""] };
  function ring(state) {
    const [name, label] = SIGNS[state];
    return el("span", { class: "ag-ring", "data-state": state, ...(label ? { role: "img", "aria-label": label, title: label } : { "aria-hidden": "true" }) }, icon(name));
  }

  function age(ms) {
    const minutes = Math.floor((Date.now() - ms) / MINUTE);
    if (minutes < 1) return t("now");
    const [, unit, size] = STEPS.find(([end]) => minutes < end);
    return new Intl.NumberFormat(lang, { style: "unit", unit, unitDisplay: "narrow" }).format(Math.floor(minutes / size));
  }

  const parts = (path) => (path || "").split(/[\\/]/).filter(Boolean);
  /** The last part of a path, and the one before it if another folder has the same name. */
  function short(path, all) {
    const mine = parts(path), same = all.some((other) => other !== path && parts(other).at(-1) === mine.at(-1));
    return mine.slice(same ? -2 : -1).join("/");
  }

  /** A chat as it is now, without staying connected to it. */
  async function peek(id, far) {
    const enough = new AbortController();
    try {
      if (far) {
        const { events: [all] } = await api(`/api/agent/threads/${id}/next`);
        // It comes over the air, so it is read less often.
        return { ...all, size: JSON.stringify(all).length * 5 };
      }
      const res = await fetch(`/api/agent/threads/${id}/events`, { credentials: "same-origin", signal: enough.signal });
      if (!res.ok) return null;
      const reader = res.body.getReader(), decoder = new TextDecoder(), pieces = [];
      for (;;) {
        const { done, value } = await reader.read();
        if (done) return null;
        const text = decoder.decode(value, { stream: true });
        pieces.push(text);
        // The data is one line, so the first empty line ends it.
        if (text.includes("\n")) {
          const all = pieces.join(""), end = all.indexOf("\n");
          return { ...JSON.parse(all.slice(all.indexOf("{"), end)), size: end };
        }
      }
    } catch { return null; } finally { enough.abort(); }
  }

  /** What the list and the cards need to know of a chat. */
  function judge({ busy, chat, size }, updated) {
    const items = chat.items.map((i, at) => (i.state === "waiting" ? { ...i, at } : i)), last = items.slice(items.findLastIndex((i) => i.type === "user") + 1), end = last.at(-1);
    return {
      busy, updated, at: Date.now(),
      // Large chats are read less often.
      rest: Math.min(MINUTE, size / 100),
      waiting: busy ? items.filter((i) => i.state === "waiting") : [],
      // A turn that ended well ends with words. Otherwise it was stopped, or the program was closed.
      end: end?.type === "error" ? "failed" : end?.type === "text" || (end?.type === "note" && end.text !== "Stopped") ? "done" : "stopped",
      doing: busy ? AgentPanels.doing(last) : "",
      did: AgentPanels.words(last),
    };
  }

  /**
   * @param now () => ({id, busy, waiting}) of the chat that is open
   * @param go (id or null, folder) opens a chat, or a new one
   * @param call (text) for somebody who looks elsewhere
   */
  function open({ app, dock, local, far, store, now, go, call, renamed, deleted }) {
    const nav = $(".agent-recent", app), search = $(".agent-search", app);
    const read = (key, other) => { try { return JSON.parse(store.get(key)) ?? other; } catch { return other; } };
    const folds = read("folds", []), closed = new Set(Array.isArray(folds) ? folds : []);
    const known = new Map(), ranks = new Map(), stamps = new Map(), working = new Set(), names = new Map();
    // The button that hides and shows the list says how the chats are doing while they are hidden.
    const toggle = $("#agent-toggle", app), badge = el("span", { class: "agent-sign", "aria-hidden": "true" });
    toggle.append(badge);
    let threads = [], drawn = "", timer, running, again = false;

    // ---- what is new since the user looked
    let seen, before;
    const unread = (c) => c.updated > (seen?.at[c.id] ?? seen?.since ?? Infinity);
    function look() {
      const newest = Math.max(0, ...threads.map((c) => c.updated)), own = now().id;
      // Nothing counts as new for somebody who comes for the first time.
      seen = read("seen", null);
      if (!Number.isFinite(seen?.since) || !seen.at) seen = { since: newest, at: {} };
      // Also the one that was open until now.
      if (!document.hidden) for (const c of threads) if (c.id === own || c.id === before) seen.at[c.id] = c.updated;
      before = own;
      if (threads.some(unread)) seen.at = Object.fromEntries(threads.filter((c) => seen.at[c.id] > seen.since).map((c) => [c.id, seen.at[c.id]]));
      else seen = { since: newest, at: {} };
      store.set("seen", JSON.stringify(seen));
    }

    function state(c) {
      const own = now(), k = known.get(c.id);
      if (c.id === own.id) return own.waiting ? "ask" : own.busy ? "work" : "rest";
      if (c.busy) return k?.waiting.length ? "ask" : "work";
      return !unread(c) ? "rest" : k?.end === "failed" ? "failed" : "new";
    }

    // ---- the list
    function row(c, sign, names) {
      const k = known.get(c.id), folder = short(c.folder, names), name = c.title || t("Untitled");
      const waits = sign === "ask" && (c.id === now().id ? now().waiting : k.waiting[0]);
      const note = waits ? AgentPanels.asked(waits) : sign === "work" ? k?.doing || "" : sign === "new" && k ? k.end === "stopped" ? t("Stopped") : k.did : "";
      return el("div", { class: "agent-row", "data-id": c.id, ...skip },
        el("a", { href: `/dashboard/agent?thread=${c.id}`, title: name, "aria-current": c.id === now().id ? "page" : null, ...skip },
          ring(sign), el("span", skip, name), el("time", { datetime: new Date(c.updated).toISOString(), ...skip }, age(c.updated)),
          el("small", { hidden: !note, ...skip }, waits && folder ? el("b", skip, folder) : null, waits && folder ? " " : null, note || folder)),
        el("button", { type: "button", class: "agent-icon", "data-more": true, "aria-haspopup": "menu", "aria-label": "Rename or delete", title: "Rename or delete" }, icon("more_horiz")));
    }

    function draw() {
      // Until the server has told what there is, the list that came with the page is right.
      if (!seen) return;
      // The open chat goes on without being read here, so nothing is known of it when it is left.
      known.delete(now().id);
      const names = [...new Set(threads.map((c) => c.folder || ""))], needs = [], groups = new Map(names.map((f) => [f, []]));
      for (const c of threads) (state(c) === "ask" ? needs : groups.get(c.folder || "")).push(c);
      logo();
      ask();
      tell();
      // Only what shows counts: a list that is drawn again would lose a hover or an open menu.
      const view = JSON.stringify([needs.length, threads.map((c) => [c.id, c.title, c.folder, state(c), known.get(c.id)?.doing, known.get(c.id)?.did]), now().id]);
      if (view === drawn) return ages();
      drawn = view;
      const here = nav.contains(document.activeElement) ? spot(document.activeElement) : null;
      const top = nav.scrollTop, before = new Map($$(".agent-row", nav).map((n) => [n.dataset.id, n.offsetTop]));
      const block = (folder) => {
        const all = groups.get(folder), name = short(folder, names), signs = all.map(state), sign = ["work", "failed", "new"].find((s) => signs.includes(s));
        const add = el("button", { type: "button", class: "agent-icon", "data-add": true, title: "New chat in this folder", "aria-label": "New chat in this folder", onclick: () => go(null, folder) }, icon("add"));
        return el("section", { class: `agent-group ${all.length > 6 ? "many" : ""}`, "data-folder": folder }, local || !folder ? add : null,
          el("details", { open: !closed.has(folder) }, el("summary", { title: folder }, icon("chevron_right"), icon(folder ? "folder_open" : "chat"), folder ? el("span", skip, name) : el("span", {}, "No folder"), sign ? ring(sign) : null, el("small", skip, String(all.length))),
            all.map((c) => row(c, state(c), names)),
            all.length > 6 ? el("button", { type: "button", class: "agent-more", "data-all": true }, "Show all") : null));
      };
      const full = names.filter((f) => groups.get(f).length), open = new Set($$(".agent-group.all", nav).map((n) => n.dataset.folder));
      nav.replaceChildren(...(needs.length ? [el("section", { class: "agent-needs" }, el("h2", {}, el("span", {}, "Needs you"), el("small", skip, String(needs.length))), needs.map((c) => row(c, "ask", names)))] : []),
        // Plain talk without a folder comes last.
        ...full.filter(Boolean).map(block), ...full.filter((f) => !f).map(block),
        threads.length ? el("p", { class: "agent-none" }, "Nothing found") : el("p", {}, "Your conversations will appear here."));
      for (const n of $$(".agent-group", nav)) n.classList.toggle("all", open.has(n.dataset.folder));
      if (search.value) find();
      nav.scrollTop = top;
      if (here) at(here)?.focus({ preventScroll: true });
      // A chat that moves up is seen to move.
      if (before.size && RO.moves()) for (const n of $$(".agent-row", nav)) {
        const far = before.get(n.dataset.id) - n.offsetTop;
        if (far && Math.abs(far) < 1200) n.animate([{ translate: `0 ${far}px` }, { translate: "0 0" }], { duration: 260, easing: "cubic-bezier(.2,.8,.3,1)" });
      }
    }
    /** Where the keyboard is in the list, so that it is there again when the list was drawn. */
    const KINDS = ["[data-more]", "a", "summary", "[data-add]", "[data-all]"];
    function spot(n) {
      const row = n.closest(".agent-row"), kind = KINDS.find((k) => n.closest(k));
      return row ? { row: row.dataset.id, kind } : { folder: n.closest(".agent-group")?.dataset.folder, kind };
    }
    const at = ({ row, folder, kind }) => {
      const box = $$(row ? ".agent-row" : ".agent-group", nav).find((n) => (row ? n.dataset.id === row : n.dataset.folder === folder));
      return kind && box ? $(kind, box) : null;
    };
    function ages() { for (const n of $$("time", nav)) n.textContent = age(Date.parse(n.dateTime)); }

    /** The logo says how all chats together are doing. */
    function logo() {
      const all = threads.map(state), many = (s) => all.filter((x) => x === s).length;
      const asks = many("ask"), works = many("work") + (now().busy && !threads.some((c) => c.id === now().id) ? 1 : 0), bad = many("failed"), news = many("new");
      const [sign, text] = asks ? ["ask", count("1 chat needs you", "# chats need you", asks)] : works ? ["work", count("1 chat is working", "# chats are working", works)]
        : bad ? ["failed", count("1 chat ended with an error", "# chats ended with an error", bad)] : news ? ["new", count("1 chat has something new", "# chats have something new", news)] : ["rest", "ROrchestrator"];
      // At rest the logo says the version, as the server wrote it.
      const mark = $(".agent-brand .mark", app);
      mark.dataset.name ||= mark.title;
      mark.title = sign === "rest" ? mark.dataset.name : text;
      if (mark.dataset.state !== sign) {
        mark.dataset.state = sign;
        $(".ag-ring", mark)?.remove();
        if (sign !== "rest") mark.append(ring(sign));
      }
      const label = t("Toggle sidebar"), say = sign === "rest" ? label : `${text}. ${label}`;
      if (toggle.getAttribute("aria-label") === say) return;
      badge.replaceChildren(...(sign === "rest" ? [] : [ring(sign)]));
      toggle.setAttribute("aria-label", say);
      toggle.title = `${say} (Ctrl+B)`;
    }

    // ---- reading
    async function peeks(want) {
      for (const c of want) {
        if (document.hidden) return;
        const data = await peek(c.id, far);
        // One that cannot be read is not asked again until it changes.
        known.set(c.id, data ? judge(data, c.updated) : { busy: false, updated: c.updated, at: Date.now(), rest: MINUTE, waiting: [], end: "done", doing: "", did: "" });
      }
      if (want.length) draw();
    }
    const others = () => threads.filter((c) => c.id !== now().id);
    function due(c) {
      const k = known.get(c.id), old = k ? Date.now() - k.at : Infinity;
      // How it ended is read once.
      if (!c.busy) return k ? k.busy || k.updated !== c.updated : unread(c);
      if (!k) return true;
      // One that waits may have been answered in another window.
      return old >= k.rest && (!k.busy || k.updated !== c.updated || (k.waiting.length > 0 && old > 12e3));
    }
    async function refresh() {
      clearTimeout(timer);
      if (running) { again = true; return running; }
      running = (async () => {
        let got;
        try { got = (await api("/api/agent/threads")).threads; } catch { return; /* the old list stays */ }
        threads = got;
        // A chat moves up when it begins to work. While it works it stays where it is: with every step
        // the time changes, and what moves all the time cannot be clicked.
        for (const c of threads) {
          c.folder ||= "";
          // The list of the server gets a new name only when the chat has ended.
          if (names.has(c.id)) { if (!c.busy || c.title === names.get(c.id)) names.delete(c.id); else c.title = names.get(c.id); }
          const moved = !c.busy && !working.has(c.id) && c.updated > (stamps.get(c.id) ?? Infinity);
          if (!ranks.has(c.id) || moved || (c.busy && !working.has(c.id))) ranks.set(c.id, c.updated);
          stamps.set(c.id, c.updated);
          working[c.busy ? "add" : "delete"](c.id);
        }
        threads.sort((a, b) => ranks.get(b.id) - ranks.get(a.id));
        look();
        draw();
        // Those that work first. Of the others a few at a time.
        if (local) await peeks([...others().filter((c) => c.busy && due(c)), ...others().filter((c) => !c.busy && due(c)).slice(0, 4)]);
      })();
      try { await running; } finally { running = undefined; }
      if (again) { again = false; return refresh(); }
      // Nobody is asked while everything rests, or while nobody looks.
      if (!document.hidden && others().some((c) => c.busy || (local && due(c)))) timer = setTimeout(refresh, 4000);
    }

    // ---- questions of other chats
    const box = el("section", { class: "ag-ask", hidden: true, "aria-live": "polite" });
    let shown = "", drawnKey = "", wait, refocus = false;
    /** Questions that somebody put aside. They stay at the top of the list. */
    const aside = new Set(), low = matchMedia("(max-height:560px)");
    /** Questions of which some part would be out of sight here. */
    const cut = new Set();
    new ResizeObserver(() => {
      const hides = (n) => n.scrollHeight > n.clientHeight + 1 || n.scrollWidth > n.clientWidth + 1;
      if (box.hidden || cut.has(shown) || ![box, ...$$(".ag-term,.ag-tool>summary>code", box)].some(hides)) return;
      cut.add(shown);
      drawnKey = "";
      ask();
    }).observe(box);
    function ask() {
      const all = others().filter((c) => state(c) === "ask").sort((a, b) => a.updated - b.updated).flatMap((c) => known.get(c.id).waiting.map((item) => ({ c, item, key: JSON.stringify([c.id, item.at, item.id, item.name, item.tool, item.args]) }))).filter((q) => !aside.has(q.key));
      const next = all.find((q) => q.key === shown) || all[0];
      box.hidden = !next;
      if (!next) { shown = drawnKey = ""; return box.replaceChildren(); }
      const more = all.length - 1;
      // While the open chat waits for an answer too, only its own question can be answered: with two
      // of them on the screen, it is easy to say yes to the wrong one. A low window has no room for it.
      const own = now().waiting || low.matches, key = `${own ? "line " : ""}${next.key}`, fresh = next.key !== shown;
      const rest = more ? count("1 more waits", "# more wait", more) : own ? t("waits for your answer") : "";
      if (key === drawnKey) { $(".rest", box).textContent = rest; return; }
      shown = next.key;
      drawnKey = key;
      const { c, item } = next, visit = (e) => { e.preventDefault(); go(c.id); };
      const answer = async (decision, text = "") => {
        const had = box.contains(document.activeElement);
        box.inert = true;
        try {
          await api(`/api/agent/threads/${c.id}/answer`, { method: "POST", body: { call: item.id, item: item.at, decision, text } });
          // Whoever has opened that chat meanwhile sees it there.
          const k = known.get(c.id);
          if (k) {
            k.waiting = k.waiting.filter((i) => i.at !== item.at || i.id !== item.id);
            k.at = Date.now();
          }
        } catch (e) { toast(e.message, false); known.delete(c.id); }
        box.inert = false;
        draw();
        if (had) goOn();
        refresh();
      };
      // What does not fit in here has to be seen whole before somebody says yes to it.
      const large = cut.has(next.key) || item.diff || item.images?.length || JSON.stringify(item.args || {}).length > 400;
      box.replaceChildren(
        el("header", {}, ring("ask"), el("a", { href: `/dashboard/agent?thread=${c.id}`, title: c.title, onclick: visit, ...skip }, c.title || t("Untitled")), el("small", skip, short(c.folder, threads.map((x) => x.folder))), el("small", { class: "rest", ...skip }, rest),
          el("button", { type: "button", class: "agent-icon", title: "Not now. It stays in the list.", "aria-label": "Not now. It stays in the list.", onclick: () => { aside.add(next.key); ask(); goOn(); } }, icon("close"))),
        own ? "" : large ? el("div", { class: "ag-say" }, el("p", skip, AgentPanels.asked(item)), AgentPanels.button("Open the chat to answer", { class: "ag-btn main", onclick: () => go(c.id) }))
          // A yes here is for this one step only.
          : AgentPanels.tool({ ...item, always: false }, answer, true));
      // It comes up where somebody may be about to click.
      box.inert = true;
      clearTimeout(wait);
      wait = setTimeout(() => {
        box.inert = false;
        if (refocus && document.activeElement === document.body) $("header a", box).focus();
        refocus = false;
      }, 700);
      if (fresh && !document.hasFocus()) call(t(item.name === "ask_user" ? "Needs your answer" : "Needs your OK"));
    }

    /** The keyboard was in a card that is gone: it goes on to the next one, or to the composer. */
    function goOn() {
      if (box.hidden) $("[name=prompt]", app).focus();
      else if (box.inert) refocus = true;
      else $("header a", box).focus();
    }

    // ---- while the user was away
    const card = el("section", { class: "ag-away", hidden: true });
    async function back() {
      const left = +store.get("left");
      store.set("left", "");
      await refresh();
      if (!left || Date.now() - left < LONG) return;
      const order = ["ask", "failed", "new", "work"];
      // What had ended before they left was no news then either.
      told = others().filter((c) => ["ask", "work"].includes(state(c)) || (state(c) !== "rest" && c.updated > left)).sort((a, b) => order.indexOf(state(a)) - order.indexOf(state(b))).map((c) => c.id);
      if (local) await peeks(told.slice(0, 4).map(chat).filter((c) => c && !known.has(c.id)));
      tell();
    }
    let told = [], said = "";
    /** It says how things are now, also after something was answered below it. */
    function tell() {
      const all = told.map(chat).filter(Boolean);
      card.hidden = !all.length;
      const view2 = JSON.stringify(all.map((c) => [c.id, c.title, state(c), known.get(c.id)?.end, known.get(c.id)?.did, c.id === now().id]));
      if (view2 === said) return;
      said = view2;
      const on = card.contains(document.activeElement) && document.activeElement.getAttribute("href");
      if (!all.length) return card.replaceChildren();
      const line = (c) => {
        const k = known.get(c.id), sign = state(c);
        const words = sign === "ask" ? t("waits for your answer") : sign === "work" ? t("is still working") : c.id === now().id ? t("is open") : !k ? t("has something new")
          : k.end === "failed" ? t("ended with an error") : k.end === "stopped" ? t("was stopped") : t("has finished") + (k.did ? `: ${k.did}` : "");
        return el("li", skip, ring(sign), el("p", skip, el("a", { href: `/dashboard/agent?thread=${c.id}`, onclick: (e) => { e.preventDefault(); go(c.id); }, ...skip }, c.title || t("Untitled")), ` ${words}`));
      };
      card.replaceChildren(el("header", {}, el("strong", {}, "While you were away"), el("button", { type: "button", class: "agent-icon", title: "Close", "aria-label": "Close", onclick: gone }, icon("close"))),
        el("ul", {}, all.slice(0, 4).map(line)), all.length > 4 ? el("small", skip, count("and 1 more", "and # more", all.length - 4)) : "");
      if (on) ($$("a", card).find((n) => n.getAttribute("href") === on) || $("button", card)).focus();
    }
    const gone = () => { told = []; said = ""; card.hidden = true; card.replaceChildren(); };
    const leave = () => store.set("left", String(Date.now()));
    addEventListener("pagehide", leave);
    document.addEventListener("visibilitychange", () => { if (document.hidden) leave(); else back(); });
    addEventListener("focus", () => refresh());
    dock.append(card, box);

    // ---- search
    function find() {
      const text = search.value.trim().toLowerCase();
      nav.classList.toggle("finding", Boolean(text));
      let any = false;
      for (const section of $$("section", nav)) {
        // What the list shows: names and notes, and neither the time nor the rest of a path.
        const has = (n) => n.textContent.toLowerCase().includes(text), folder = $("summary>span:not(.ag-ring)", section);
        let hits = 0;
        for (const n of $$(".agent-row", section)) {
          n.hidden = Boolean(text) && !(folder && has(folder)) && !$$("a>span:not(.ag-ring),a>small:not([hidden])", n).some(has);
          if (!n.hidden) hits++;
        }
        section.hidden = !hits;
        any ||= hits > 0;
        const fold = $("details", section);
        if (fold) fold.open = Boolean(text) || !closed.has(section.dataset.folder);
      }
      nav.classList.toggle("empty", !any);
    }
    const links = () => $$("summary, .agent-row a", nav).filter((n) => n.offsetParent);
    search.addEventListener("input", find);
    search.addEventListener("keydown", (e) => {
      const first = $$(".agent-row a", nav).find((n) => n.offsetParent);
      if (e.key === "Enter" && !e.isComposing) { e.preventDefault(); if (search.value.trim() && first) first.click(); }
      else if (e.key === "ArrowDown" && first) { e.preventDefault(); first.focus(); }
      else if (e.key === "Escape" && search.value) { e.preventDefault(); e.stopPropagation(); search.value = ""; find(); }
    });

    // ---- a chat in the list
    nav.addEventListener("click", (e) => {
      const more = e.target.closest("[data-more]"), link = e.target.closest(".agent-row a"), summary = e.target.closest("summary"), all = e.target.closest("[data-all]");
      if (more) return menu(more, more.closest(".agent-row").dataset.id);
      if (all) {
        const group = all.closest(".agent-group"), first = $$(".agent-row", group).find((n) => !n.offsetParent);
        group.classList.add("all");
        return void $("a", first)?.focus();
      }
      if (summary && !search.value) {
        const folder = summary.closest(".agent-group").dataset.folder;
        // It is still as it was before the click.
        if (summary.parentNode.open) closed.add(folder); else closed.delete(folder);
        store.set("folds", closed.size ? JSON.stringify([...closed].slice(-200)) : "");
      }
      if (!link || e.button || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
      e.preventDefault();
      go(link.closest(".agent-row").dataset.id);
    });
    nav.addEventListener("dblclick", (e) => { const r = e.target.closest(".agent-row"); if (r && !e.target.closest("button")) rename(r.dataset.id); });
    nav.addEventListener("contextmenu", (e) => {
      const r = e.target.closest(".agent-row");
      // In a browser the menu of the browser opens a chat in a new tab.
      if (!r || document.documentElement.dataset.frame !== "window") return;
      e.preventDefault();
      menu($("[data-more]", r), r.dataset.id, e);
    });
    nav.addEventListener("keydown", (e) => {
      const all = links(), at = all.indexOf(document.activeElement), id = document.activeElement?.closest?.(".agent-row")?.dataset.id;
      if (at < 0) return;
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        const to = at + (e.key === "ArrowDown" ? 1 : -1);
        (to < 0 ? search : all[Math.min(to, all.length - 1)]).focus();
      } else if (id && e.key === "F2") { e.preventDefault(); rename(id); }
      else if (id && e.key === "Delete" && !far) { e.preventDefault(); remove(id); }
    });

    const chat = (id) => threads.find((c) => c.id === id);
    let menued;
    /** @param at the pointer, if the menu was asked for with it */
    function menu(button, id, at) {
      menued?.remove();
      const entry = (symbol, label, run, className = "") => el("button", { type: "button", role: "menuitem", class: className, onclick: () => { box.hidePopover(); run(); } }, icon(symbol), el("span", {}, label));
      const box = menued = el("div", { class: "ag-menu", role: "menu", popover: "auto", "aria-label": "Rename or delete" },
        entry("edit", "Rename", () => rename(id)), far ? "" : entry("delete", "Delete chat", () => remove(id), "bad"));
      document.body.append(box);
      box.showPopover();
      const place = button.getBoundingClientRect(), x = at?.clientX || place.right - box.offsetWidth, y = at?.clientY || place.bottom + 4;
      box.style.left = `${Math.max(8, Math.min(x, innerWidth - box.offsetWidth - 8))}px`;
      box.style.top = `${y + box.offsetHeight > innerHeight - 8 ? Math.max(8, place.top - box.offsetHeight - 4) : y}px`;
      const entries = [...box.children];
      entries[0].focus();
      box.addEventListener("keydown", (e) => {
        const n = entries.length, i = entries.indexOf(document.activeElement), to = { ArrowDown: (i + 1) % n, ArrowUp: (i - 1 + n) % n, Home: 0, End: n - 1 }[e.key];
        if (to !== undefined) { e.preventDefault(); entries[to].focus(); }
        if (e.key === "Tab") box.hidePopover();
        // Not also a stop for the agent.
        if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); box.hidePopover(); button.focus(); }
      });
    }

    function rename(id) {
      const old = chat(id)?.title || "", input = el("input", { type: "text", maxlength: "120", value: old, "aria-label": "Name of the chat", ...skip });
      input.setAttribute("aria-label", t("Name of the chat"));
      const save = async () => {
        const title = input.value.trim();
        close();
        if (!title || title === old) return;
        try {
          await api(`/api/agent/threads/${id}`, { method: "POST", body: { title } });
          names.set(id, title);
          renamed(id, title);
          await refresh();
        } catch (e) { toast(e.message, false); }
      };
      const [, close] = AgentPanels.dialog("Rename chat", "small", input, el("footer", {}, AgentPanels.button("Cancel", { onclick: () => close() }), AgentPanels.button("Save", { class: "ag-btn main", onclick: save })));
      input.addEventListener("keydown", (e) => { if (e.key === "Enter" && !e.isComposing) { e.preventDefault(); save(); } });
      input.focus();
      input.select();
    }

    async function remove(id) {
      if (!await RO.ask({ title: "Delete chat", message: `${chat(id)?.title || t("Untitled")}\n\n${t("The chat is deleted for good. Files that the agent changed stay as they are.")}`, confirm: "Delete" })) return;
      try {
        await api(`/api/agent/threads/${id}`, { method: "DELETE" });
        toast("Chat deleted");
        const rows = $$(".agent-row", nav).map((n) => n.dataset.id), i = rows.indexOf(id);
        deleted(id);
        await refresh();
        if (document.activeElement === document.body) (at({ row: rows[i + 1] || rows[i - 1], kind: "a" }) || search).focus();
      } catch (e) { toast(e.message, false); }
    }

    /** The chat above or below the open one. */
    function step(by) {
      // Also while the whole list is hidden, but not to rows that would be hidden in it.
      const all = $$(".agent-row", nav).filter((n) => getComputedStyle(n).display !== "none" && !n.closest("section[hidden],details:not([open])")), at = all.findIndex((n) => n.dataset.id === now().id);
      const next = all[at < 0 ? 0 : at + by];
      if (next) go(next.dataset.id);
    }

    // The list of the server is there already: only what this browser knows is added.
    for (const n of $$(".agent-group", nav)) $("details", n).open = !closed.has(n.dataset.folder);
    ages();
    nav.scrollTop = +sessionStorage.getItem("agent-scroll") || 0;
    addEventListener("pagehide", () => sessionStorage.setItem("agent-scroll", String(Math.round(nav.scrollTop))));
    const ready = back();

    return { ready, refresh, draw, step, rename, remove, menu, gone, find: () => search.focus(), folders: () => [...new Set(threads.map((c) => c.folder).filter(Boolean))] };
  }

  return { open, ring, short };
})();
