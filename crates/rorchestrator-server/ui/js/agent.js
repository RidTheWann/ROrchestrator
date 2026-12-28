// Agent Chat: the conversation as it happens, and the composer.
RO.on(".agent-app", (app) => {
  "use strict";
  const { $, $$, el, icon, t, count, api, toast } = RO;
  const { button } = AgentPanels;
  const config = JSON.parse(app.dataset.config);
  const skip = { "data-i18n-skip": true }, MAC = /Mac/.test(navigator.platform);
  const store = {
    get: (k) => { try { return localStorage.getItem(`agent-${k}`); } catch { return null; } },
    set: (k, v) => { try { if (v) localStorage.setItem(`agent-${k}`, v); else localStorage.removeItem(`agent-${k}`); } catch { /* not remembered */ } },
  };
  /** The chats and their folders are on this computer, or on one far away that this device was paired with. */
  const far = config.far, here = config.local && !far;
  app.classList.add("live");

  // ---- sidebar ----
  const narrow = matchMedia("(max-width:860px)"), toggle = $("#agent-toggle", app);
  const sync = () => toggle.setAttribute("aria-expanded", String(narrow.matches ? app.classList.contains("open") : !app.classList.contains("closed")));
  const flip = () => {
    if (narrow.matches) {
      if (app.classList.toggle("open")) $(".agent-new", app).focus();
      else toggle.focus();
    } else {
      const inside = $(".agent-side", app).contains(document.activeElement), shut = app.classList.toggle("closed");
      store.set("sidebar", shut ? "closed" : "open");
      if (shut && inside) prompt.focus();
    }
    sync();
  };
  // Somebody was faster than this script: then the link has opened the list, and only a link could close it.
  if (location.hash === "#agent-side") { app.classList.add("open"); location.replace("#"); }
  app.classList.toggle("closed", store.get("sidebar") === "closed");
  sync();
  narrow.addEventListener("change", () => { app.classList.remove("open"); sync(); });
  toggle.addEventListener("click", (e) => { e.preventDefault(); flip(); });
  $(".agent-scrim", app).addEventListener("click", (e) => { e.preventDefault(); flip(); });

  // ---- state ----
  const form = $("#composer", app), prompt = $("[name=prompt]", form), model = $("[name=model]", form), mode = $("[name=mode]", form), key = $("[name=key_id]", form);
  const options = $(".agent-options", form), send = $(".agent-send", form), turns = $(".agent-turns", app), title = $("h1", app);
  let thread = config.thread, saved = config.saved, busy = false, started = 0, heard = 0, fresh = false;
  const base = () => `/api/agent/threads/${thread}`;
  let folder = config.folder ?? (config.saved ? "" : store.get("folder") || "");
  let items = [], waits, source, installed;
  const files = [], images = [];
  model.value ||= store.get("model") || "";
  // A new chat begins in the mode that was chosen last. Ultra access is only taken over in the folder
  // for which somebody chose it: the next project may be one where a lot can be lost.
  const freed = () => { try { const all = JSON.parse(store.get("ultra-in")); return Array.isArray(all) ? all : []; } catch { return []; } };
  const usual = () => { const last = store.get("mode"); return last && last !== "ultra" ? last : "ask"; };
  const first = (path) => (freed().includes(path) ? "ultra" : usual());
  /** The mode that is agreed to, whatever the field shows while a question is open. */
  let accepted = "ask";
  const inMode = (value) => { accepted = value; if (mode) mode.value = value; };
  if (mode) mode.hidden = false;
  inMode(config.saved ? config.mode : first(folder));

  const list = el("div", { class: "ag-list" });
  const live = el("div", { class: "ag-live", hidden: true }, el("span", { class: "sign", ...skip }), el("span", { class: "say", ...skip }), el("time", { "aria-hidden": "true", ...skip }), el("small", {}, "Esc to stop"));
  const dock = el("div", { class: "agent-dock" });
  const queue = el("div", { class: "ag-queue", hidden: true });
  const jump = button("Latest", { class: "ag-btn ag-jump", hidden: true, onclick: () => bottom() }, "arrow_downward");
  const lost = el("p", { class: "ag-lost", role: "status", hidden: true }, icon("wifi_off"), el("span"));
  form.before(dock);
  dock.append(jump, queue, lost);

  // ---- conversation ----
  const near = () => turns.scrollHeight - turns.scrollTop - turns.clientHeight < 80;
  let stick = true, last = 0;
  const bottom = () => { turns.scrollTop = turns.scrollHeight; stick = true; jump.hidden = true; tidy(); };
  // Only going up is the user's doing; more text below also makes a scroll event.
  turns.addEventListener("scroll", () => {
    if (near()) { if (!stick) { stick = true; tidy(); } }
    else if (turns.scrollTop < last - 2) stick = false;
    last = turns.scrollTop;
    jumper();
    follow();
  }, { passive: true });
  const jumper = () => {
    jump.hidden = stick || !list.isConnected;
    jump.classList.toggle("main", Boolean(waits));
    jump.lastChild.textContent = t(waits ? "Needs your OK" : "Latest");
  };
  // The conversation grows, or a card above the composer takes some of its room.
  const room = new ResizeObserver(() => { if (stick && list.isConnected) turns.scrollTop = turns.scrollHeight; });
  room.observe(list);
  room.observe(turns);

  const nodes = [];
  /** What the user opened or closed stays that way when the step is drawn again. */
  const opened = new Map();
  const act = (item, i, at = base()) => async (decision, text = "", more = {}) => {
    try { await api(`${at}/answer`, { method: "POST", body: { call: item.id, item: i, decision, text, ...more } }); } catch (e) { toast(e.message, false); }
  };
  const span = (s) => (s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${s % 60}s`);

  function human(item, i) {
    const body = el("div", skip, item.text);
    const node = el("article", { class: "agent-human" }, el("div", { class: "ag-bubble" }, body,
      item.images?.length ? el("div", { class: "ag-shots" }, item.images.map((src) => el("img", { src, alt: "Attached picture" }))) : null,
      item.files?.length ? el("div", { class: "ag-tags" }, item.files.map((f) => el("span", { class: "tag", ...skip }, f))) : null));
    if (item.text.length > 1200) {
      node.classList.add("long");
      node.append(button("Show all", { class: "ag-link", onclick: (e) => { node.classList.toggle("long"); e.target.remove(); } }));
    }
    if (item.draft) {
      let first = false;
      node.append(button("Enhanced", { class: "ag-link", title: t("Show what you wrote"), onclick: (e) => {
        first = !first;
        body.textContent = first ? item.draft : item.text;
        e.currentTarget.lastChild.textContent = t(first ? "Your draft" : "Enhanced");
      } }, "sparkles"));
    }
    node.append(el("div", { class: "ag-own" },
      el("button", { type: "button", class: "agent-icon", title: "Edit and send again", "aria-label": "Edit and send again", onclick: () => edit(i) }, icon("edit")),
      el("button", { type: "button", class: "agent-icon", title: "Go back to before this message", "aria-label": "Go back to before this message", onclick: () => back(i) }, icon("undo"))));
    return node;
  }

  /** The last thought that is complete, so that the line changes with each sentence and not with each word. */
  const gist = (text) => (text.slice(-600).split(/(?<=[.!?:])\s+|\n+/).slice(0, -1).filter((s) => s.trim()).at(-1) || "").replace(/[*`#]/g, "").trim();

  function thought(item, i) {
    const now = item.state === "running", body = el("div", { class: "ag-text" }), label = el("span", {}, now ? "Thinking" : "Thought");
    const node = el("details", { class: `ag-think ${now ? "now" : ""}` }, el("summary", {}, icon(now ? "progress_activity" : "psychology", now ? "spin" : ""), label, item.ms > 1000 ? el("small", skip, span(Math.round(item.ms / 1000))) : null), body);
    // Nobody reads what is folded, so it is not made either.
    const read = () => {
      const said = now && gist(items[i]?.text || "");
      if (said) label.textContent = said;
      if (node.open && nodes[i] === node) AgentText.fill(body, items[i].text);
    };
    if (now) read();
    node.addEventListener("toggle", read);
    node.read = read;
    node.open = opened.get(i) ?? false;
    return node;
  }

  function draw(i) {
    const item = items[i], old = nodes[i];
    // More text of what is there already.
    if (old?.isConnected && item.type === "text" && old.matches(".ag-text")) { old.classList.toggle("was", Boolean(item.old)); return AgentText.fill(old, item.text); }
    if (old?.isConnected && item.type === "think" && item.state === "running" && old.matches(".ag-think.now")) return old.read();
    let node;
    switch (item.type) {
      case "user": node = human(item, i); break;
      case "text": node = el("article", { class: `ag-text ${item.old ? "was" : ""}` }); AgentText.fill(node, item.text); break;
      case "think": node = thought(item, i); break;
      case "tool": node = AgentPanels.tool(item, act(item, i), opened.get(i)); break;
      case "plan": node = AgentPanels.plan(item); break;
      case "error":
        node = el("div", { class: "ag-error", role: "alert" }, icon("error"), el("p", {}, item.text), i === items.length - 1 && !busy ? button("Try again", { onclick: retry }, "refresh") : null);
        break;
      // What an answer says, and what has really happened: src/agent/proof.rs.
      case item.list && "note":
        node = el("div", { class: "ag-proof" }, icon("checklist"), el("div", {}, el("p", {}, item.text), el("ul", {}, item.list.map((l) => el("li", {}, el("span", {}, l.text), l.names.map((n) => [" ", el("code", skip, n)]))))));
        break;
      default: node = el("p", { class: "ag-note-line" }, item.state === "running" ? icon("progress_activity", "spin") : null, item.text);
    }
    node.dataset.i = i;
    node.addEventListener("toggle", () => opened.set(i, node.open));
    nodes[i] = node;
    if (old?.isConnected) {
      const term = $(".ag-term", old), at = term && term.scrollHeight - term.scrollTop - term.clientHeight < 30;
      old.replaceWith(node);
      const next = $(".ag-term", node);
      if (next && (at || !term) && item.state === "running") next.scrollTop = next.scrollHeight;
    } else {
      if (item.type === "user" || !list.lastElementChild) list.append(el("section", { class: "ag-turn" }));
      list.lastElementChild.append(node);
    }
    node.read?.();
    // An answer to give must not be missed.
    if (item.state === "waiting") jumper();
    if (item.state === "waiting" && !document.hasFocus()) mark(t(item.name === "ask_user" ? "Needs your answer" : "Needs your OK"));
  }

  // ---- finished steps in one sentence ----
  const calm = (i) => (i.type === "think" ? i.state !== "running" : i.type === "tool" && !["running", "waiting"].includes(i.state) && i.name !== "ask_user" && !i.background && !i.images?.length);
  /** Folds steps that follow each other, once something else comes after them. Never what waits for somebody. */
  function fold(section, over, may = () => true) {
    let run = [];
    const parts = (n) => (n.matches(".ag-run") ? $$(":scope>[data-i]", n) : [n]);
    const wrap = () => {
      if (run.length > 1) {
        const nodes = run.flatMap(parts), first = +nodes[0].dataset.i, all = nodes.map((n) => items[n.dataset.i]), time = Math.round(all.reduce((sum, i) => sum + (i.ms || 0), 0) / 1000);
        const said = AgentPanels.words(all) || t("Thought"), bad = all.some((i) => i.state === "failed");
        const line = [icon("chevron_right"), el("span", skip, said[0].toLocaleUpperCase(document.documentElement.lang) + said.slice(1)), el("span", { class: "end" }, time > 2 ? el("small", skip, span(time)) : null, bad ? icon("error", "is-failed") : null)];
        const old = run[0].matches(".ag-run") ? run[0] : null, box = old || el("details", { class: "ag-run" }, el("summary"));
        $("summary", box).replaceChildren(...line);
        if (!old) {
          run[0].before(box);
          // What somebody opened to read stays open.
          box.open = opened.get(`run ${first}`) ?? nodes.some((n) => n.open && read.has(+n.dataset.i));
          box.addEventListener("toggle", (e) => { if (e.target === box) opened.set(`run ${first}`, box.open); });
        }
        box.append(...nodes.filter((n) => n.parentNode !== box));
        for (const n of run) if (n !== box && n.matches(".ag-run")) n.remove();
        if (old && !old.open && nodes.some((n) => n.open && read.has(+n.dataset.i) && !opened.has(`run ${first}`))) old.open = true;
      }
      run = [];
    };
    for (const n of [...section.children]) if (n.matches(".ag-run") || (n.dataset.i && calm(items[n.dataset.i]) && may(+n.dataset.i))) run.push(n); else wrap();
    if (over) wrap();
  }
  /** Steps that somebody opened with a click, and not because they open by themselves. */
  const read = new Set();
  list.addEventListener("click", (e) => {
    const node = e.target.closest("summary")?.parentNode;
    if (node?.dataset.i) read[node.open ? "delete" : "add"](+node.dataset.i);
  });
  /** From the item at `i` on the chat is another one, so nothing of what was opened there counts any more. */
  function forget(i) {
    for (const k of [...opened.keys()]) if ((typeof k === "number" ? k : +k.slice(4)) >= i) opened.delete(k);
    for (const k of [...read]) if (k >= i) read.delete(k);
  }
  /** Not while somebody reads further up: what they read would move. */
  function tidy() {
    if (stick) $$(".ag-turn", list).forEach((section, n, all) => fold(section, !busy || n < all.length - 1));
  }

  // ---- the score, and the way to a step ----
  const score = AgentScore.make((i) => reveal(i));
  let hold = 0, peeked, wide = false;
  /** @param i the index of an item */
  function reveal(i) {
    const node = nodes[i], run = node?.closest(".ag-run");
    if (!node) return;
    if (peeked && peeked !== run) peeked.open = false;
    peeked = run && (!run.open || run === peeked) ? run : undefined;
    if (run) run.open = true;
    stick = false;
    hold = Date.now() + 200;
    node.scrollIntoView({ block: node.offsetHeight > turns.clientHeight * 0.6 ? "start" : "center" });
    for (const n of $$(".here", list)) n.classList.remove("here");
    node.classList.add("here");
    jumper();
  }
  let following;
  function follow() {
    if (score.box.hidden || Date.now() < hold) return;
    following ??= requestAnimationFrame(() => {
      following = undefined;
      if (stick) return score.follow(items.length);
      const line = turns.getBoundingClientRect().top + turns.clientHeight / 3, all = nodes.filter((n) => n?.isConnected);
      let low = 0, high = all.length;
      while (low < high) {
        const mid = (low + high) >> 1, n = all[mid].closest(".ag-run:not([open])") || all[mid];
        if (n.getBoundingClientRect().top <= line) low = mid + 1; else high = mid;
      }
      score.follow(+(all[Math.max(0, low - 1)]?.dataset.i ?? 0));
    });
  }
  function notes() {
    wide = score.draw(items);
    steps.hidden = !wide;
    const on = wide && (store.get("score") || (narrow.matches ? "off" : "on")) === "on";
    score.box.hidden = !on;
    steps.setAttribute("aria-pressed", String(on));
    if (stick) score.follow(items.length);
  }
  const steps = button("Steps", { hidden: true, title: t("All steps of this chat on one line"), onclick: () => { store.set("score", score.box.hidden ? "on" : "off"); notes(); follow(); } }, "format_align_left");

  /** What a request changed, with undo; and the answer to copy. */
  function footers() {
    $$(".ag-foot", list).forEach((n) => n.remove());
    $$(".ag-turn", list).forEach((section, n, all) => {
      if (busy && n === all.length - 1) return;
      const first = $("[data-i]", section), from = first ? +first.dataset.i : 0;
      let to = from + 1;
      while (to < items.length && items[to].type !== "user") to++;
      const mine = items.slice(from, to), changed = new Map();
      mine.forEach((i, at) => {
        if (!i.diff || i.state !== "done" || i.undone) return;
        const sum = changed.get(i.args.path) || { add: 0, del: 0 };
        changed.set(i.args.path, { add: sum.add + i.diff.add, del: sum.del + i.diff.del, at: from + at });
      });
      const answer = mine.findLast((i) => i.type === "text")?.text;
      const foot = el("footer", { class: "ag-foot" });
      if (changed.size) {
        const sum = [...changed.values()].reduce((a, b) => ({ add: a.add + b.add, del: a.del + b.del }));
        const file = ([path, d], ...more) => el("button", { type: "button", class: "file", title: t("Show the change"), onclick: () => { reveal(d.at); if (nodes[d.at]) nodes[d.at].open = true; }, ...skip }, el("code", {}, path), ...more);
        const all = [...changed];
        foot.append(el("div", { class: "ag-changes" }, el("header", {}, icon("edit"), el("b", skip, count("1 file changed", "# files changed", all.length)), all.length === 1 ? file(all[0]) : null, AgentPanels.stats(sum),
          items[from]?.undone ? el("small", {}, "Undone") : button("Undo", { class: "ag-btn quiet", onclick: () => undo(from) }, "undo")),
        all.length > 1 ? el("ul", {}, all.map((one) => el("li", skip, file(one, AgentPanels.stats(one[1]))))) : null));
      }
      if (answer && voice) foot.append(AgentVoice.readout(answer, () => key?.value || ""));
      if (answer) foot.append(el("button", { type: "button", class: "ag-btn quiet", "data-copy": answer, title: "Copy the answer", "aria-label": "Copy the answer" }, icon("content_copy")));
      if (foot.childNodes.length) section.append(foot);
    });
  }

  const late = new Set();
  let frame;
  const later = (i) => {
    late.add(i);
    frame ??= requestAnimationFrame(() => { frame = undefined; for (const n of late) if (items[n]) draw(n); late.clear(); });
  };

  // ---- what happens now ----
  let sign;
  function say() {
    if (!busy) return;
    const now = Date.now(), quiet = Math.round((now - heard) / 1000), step = items.at(-1), running = items.some((i) => i.state === "running" && i.type === "tool");
    const next = waits ? "ask" : "work";
    if (sign !== next) { sign = next; $(".sign", live).replaceChildren(AgentList.ring(next)); }
    const words = !waits && !running && quiet > 25 ? `${t("Quiet for")} ${span(quiet - (quiet % 10))}` : AgentPanels.doing(items.slice(items.findLastIndex((i) => i.type === "user") + 1));
    if ($(".say", live).textContent !== words) $(".say", live).textContent = words;
    $("time", live).textContent = step ? span(Math.max(0, Math.round((now - started) / 1000))) : "";
  }
  /** After steps came, went on or ended. */
  function moved() {
    const was = waits;
    waits = busy ? items.findLast((i) => i.state === "waiting") : undefined;
    jumper();
    say();
    notes();
    if (was !== waits) side.draw();
  }

  function head(data) {
    const was = busy;
    busy = data.busy;
    started = data.started;
    const c = data.chat;
    if (c.title) name(c.title);
    if (mode && c.mode) { accepted = c.mode; if (document.activeElement !== mode) mode.value = c.mode; }
    if (saved && c.folder !== undefined && busy) { folder = c.folder || ""; chip(); }
    live.hidden = !busy;
    app.classList.toggle("works", busy);
    buttons();
    meter(c.tokens);
    queue.hidden = !data.queue.length;
    queue.replaceChildren(...data.queue.map((q) => el("p", {}, icon("schedule"), el("span", skip, q), el("small", {}, "Read at the next step"))));
    if (was !== busy) {
      RO.tell("work", busy);
      if (was) RO.tell("done", true);
      footers();
      tidy();
      moved();
      side.refresh();
      if (was && !document.hasFocus()) mark(t("Done"));
    }
  }

  /** The conversation is on the page, or the first page of a chat in which nothing is said. */
  function mount() {
    if (list.parentNode === turns) return;
    turns.replaceChildren(list, live);
    turns.setAttribute("role", "log");
    RO.tell("front");
  }
  function rest() {
    turns.removeAttribute("role");
    turns.replaceChildren($("#agent-start").content.cloneNode(true));
    RO.tell("front");
    welcome();
  }

  function connect() {
    source?.close();
    const hear = (m) => {
      heard = Date.now();
      if (m.t === "all") {
        // The whole chat comes again when a turn has ended. For somebody who reads further up,
        // everything has to stay as it was.
        const were = new Set($$(".ag-run>[data-i]", list).map((n) => +n.dataset.i));
        const old = items, same = (a, b) => a && b && a.type === b.type && a.id === b.id && a.at === b.at;
        items = m.chat.items;
        const other = old.findIndex((x, i) => !same(x, items[i]));
        if (other >= 0) forget(other);
        nodes.length = 0;
        late.clear();
        list.replaceChildren();
        if (items.length || m.busy) mount(); else rest();
        if (fresh) {
          fresh = false;
          folder = m.chat.folder || "";
          installed = undefined;
          if (m.chat.model) model.value = m.chat.model;
          // A phone that was just paired has chosen none yet.
          if (far && !store.get("model")) store.set("model", model.value);
          pickKey(m.chat.keyId);
          if (mode) mode.disabled = false;
          inMode(m.chat.mode || "ask");
          chip();
          if (RO.moves()) list.animate([{ opacity: 0, translate: "0 6px" }, { opacity: 1, translate: "0 0" }], { duration: 180, easing: "ease-out" });
        }
        head(m);
        items.forEach((_, i) => draw(i));
        footers();
        if (!stick) $$(".ag-turn", list).forEach((section) => fold(section, true, (i) => were.has(i)));
        tidy();
        moved();
        if (stick) requestAnimationFrame(bottom);
        resume();
      } else if (m.t === "item") {
        const more = m.i >= items.length;
        mount();
        items[m.i] = m.item;
        late.delete(m.i);
        draw(m.i);
        if (more) tidy();
        moved();
      } else if (m.t === "more") {
        items[m.i][m.f] = (items[m.i][m.f] || "") + m.text;
        later(m.i);
      } else if (m.t === "head") head(m);
      voice?.sync();
    };
    if (far) {
      source = AgentRemote.listen(base(), uuid(), {
        hear,
        lost: (seconds) => {
          lost.hidden = !seconds;
          lost.lastChild.textContent = t(seconds < 40 ? "No connection to the computer. Trying again…" : "The computer does not answer. It may be asleep or turned off. If its address has changed, scan a new code there.");
        },
        gone: (status) => { if (status === 401) return location.replace("/remote"); toast("This chat does not exist any more", false); go(null); },
      });
      return;
    }
    const mine = source = new EventSource(`${base()}/events`);
    mine.onmessage = (e) => hear(JSON.parse(e.data));
    mine.onerror = () => {
      if (mine !== source || mine.readyState !== EventSource.CLOSED) return;
      // The server says why a chat cannot be opened.
      if (fresh) location.reload();
      else setTimeout(() => { if (mine === source) connect(); }, 3000);
    };
  }
  addEventListener("pagehide", () => source?.close());
  addEventListener("pageshow", (e) => { if (e.persisted) location.reload(); });
  setInterval(() => { if (busy && !document.hidden) say(); }, 1000);

  let plainTitle;
  function mark(text) {
    plainTitle ??= document.title;
    document.title = `● ${text} | ROrchestrator`;
  }
  addEventListener("focus", () => { if (plainTitle) { document.title = plainTitle; plainTitle = undefined; } });
  function name(text) {
    title.textContent = text;
    title.title = text;
    if (plainTitle) plainTitle = `${text} | ROrchestrator`;
    else document.title = `${text} | ROrchestrator`;
  }

  /** With one key there is nothing to choose, and the field is not a list. A key that was deleted is not chosen. */
  function pickKey(id) {
    if (key?.tagName === "SELECT") key.value = [...key.options].some((o) => o.value === id) ? id : "";
  }

  // ---- from one chat to the other ----
  const bags = new Map();
  const uuid = () => "10000000-1000-4000-8000-100000000000".replace(/[018]/g, (c) => (+c ^ (crypto.getRandomValues(new Uint8Array(1))[0] & (15 >> (+c / 4)))).toString(16));
  const kept = () => `draft-${saved ? thread : "new"}`;
  /** Opens a chat, or a new one without `id`, and leaves the rest of the page as it is. */
  function go(id, place, back = false) {
    if (app.classList.contains("open")) flip();
    side.gone();
    if (id && id === thread) return;
    // A question that is still open is about the chat before.
    for (const box of $$("dialog[open]")) box.dispatchEvent(new Event("cancel"));
    if (!id && !saved && !back && !sending.has(thread)) {
      if (place !== undefined && !busy) settle(place);
      return prompt.focus();
    }
    improving?.abort();
    voice?.stop();
    AgentVoice.hush();
    // Pictures and files that were not sent wait for the way back.
    const left = [files.splice(0), images.splice(0)];
    if (!sending.has(thread)) bags.set(kept(), left);
    source?.close();
    source = undefined;
    [thread, saved, busy, waits, stick, last, sign, peeked] = [id || uuid(), Boolean(id), false, undefined, true, 0, undefined, undefined];
    fresh = saved;
    opened.clear();
    read.clear();
    dismiss();
    // Until the next chat is there, nothing of the one before can be clicked or sent along.
    items = [];
    nodes.length = 0;
    late.clear();
    asked++;
    list.replaceChildren();
    app.classList.remove("works");
    if (mode) mode.disabled = fresh;
    RO.tell("work", false);
    if (!back) history.pushState({}, "", id ? `/dashboard/agent?thread=${id}` : "/dashboard/agent");
    live.hidden = queue.hidden = used.hidden = lost.hidden = true;
    if (saved) {
      name($(`.agent-row[data-id="${id}"] a>span:not(.ag-ring)`, app)?.textContent || t("Chat"));
      connect();
    } else {
      name(t("New chat"));
      folder = place ?? (store.get("folder") || "");
      inMode(first(folder));
      model.value = store.get("model") || "";
      pickKey("");
      if (place) store.set("folder", place);
      installed = undefined;
      chip();
      rest();
      notes();
    }
    more.hidden = !saved;
    prompt.value = store.get(kept()) || "";
    const [a = [], b = []] = bags.get(kept()) || [];
    bags.delete(kept());
    files.push(...a);
    images.push(...b);
    shown();
    grow();
    close();
    side.draw();
    // Nobody looked after the chat before, as long as it was the open one.
    side.refresh();
    if (!matchMedia("(hover:none)").matches) prompt.focus();
  }
  addEventListener("popstate", () => go(new URLSearchParams(location.search).get("thread"), undefined, true));

  // ---- header ----
  const tools = $(".agent-tools", app), used = el("button", { type: "button", class: "ag-meter", hidden: true, "aria-haspopup": "dialog", onclick: () => AgentPanels.context(filled, busy ? null : compact) });
  let filled;
  function meter(n) {
    if (!n?.context) return;
    filled = n;
    const part = Math.min(1, n.context / n.window), short = AgentPanels.short;
    used.hidden = false;
    used.title = `${t("Context")}: ${short(n.context)} / ${short(n.window)}`;
    used.setAttribute("aria-label", used.title);
    used.style.setProperty("--part", `${part * 100}%`);
    used.replaceChildren(el("i"), el("span", skip, `${Math.round(part * 100)}%`));
  }
  const more = el("button", { type: "button", class: "agent-icon", hidden: !saved, "aria-haspopup": "menu", "aria-label": "Rename or delete", title: "Rename or delete", onclick: () => side.menu(more, thread) }, icon("more_horiz"));
  tools.append(used, steps, more);
  if (here) tools.append(button("Extensions", { title: t("Skills, MCP servers and plugins"), onclick: () => AgentPanels.extensions(folder, () => { installed = undefined; }) }, "extension"));
  if (typeof config.remote === "boolean") {
    const remote = button("Remote control", { "aria-haspopup": "dialog", onclick: () => AgentRemote.open(saved ? thread : "", signal) }, "devices");
    const signal = (on) => { remote.toggleAttribute("data-on", on); remote.title = `${t("Remote control")}: ${t(on ? "on" : "continue the chats on your phone")}`; };
    signal(config.remote);
    tools.append(remote);
  }
  $("#agent-leave", app)?.addEventListener("click", AgentRemote.leave);
  // A window of the desktop program (desktop/src/browser.rs). Its bar has no dictionary of its own.
  const BAR = ["New tab", "Close tab", "asleep, opens again when you choose it", "Search or enter an address", "Back", "Forward", "Open in your own browser", "Keep above other windows", "Page for phones: lighter, and it fits a narrow window", "Block trackers and many ads. Pages full of ads get much lighter, but a button like Continue with Facebook may do nothing.", "Stop", "Reload", "What would you like to open?",
    "Two tabs at most, so that it stays light. A tab that is silent and out of view goes to sleep after three minutes.", "Saved in Downloads:", "The download failed"];
  if (config.browser) tools.append(button("Browser", { title: t("A small window for music, social media and looking things up"), onclick: async () => {
    const root = document.documentElement;
    try { await api("/api/agent/browser", { method: "POST", body: { dark: root.classList.contains("dark"), still: root.dataset.effects === "off", lang: root.lang, words: Object.fromEntries(BAR.map((w) => [w, t(w)])) } }); } catch (e) { toast(e.message, false); }
  } }, "public"));
  $("header", $(".agent-main", app)).after(score.box);
  const phone = button("Call", { title: t("Talk with the agent"), "aria-pressed": "false", onclick: () => voice.call() }, "call");
  if (!far) tools.append(phone);
  title.addEventListener("dblclick", () => { if (saved) side.rename(thread); });

  // ---- composer ----
  const attach = el("input", { type: "file", multiple: true, hidden: true });
  const place = el("button", { type: "button", class: "ag-chip" });
  const enhance = el("button", { type: "button", class: "ag-enhance", title: `${t("Enhance prompt")} (Ctrl+Shift+E)`, onclick: () => (improving ? improving.abort() : improve()) }, icon("sparkles"), el("span", {}, "Enhance"));
  // A phone that is far away has no way to the speech models.
  const voice = far ? null : AgentVoice.open({
    dock, keyId: () => key?.value || "", items: () => items, busy: () => busy, waits: () => waits, ready,
    write: (text) => {
      const at = prompt.selectionStart, before = prompt.value.slice(0, at), after = prompt.value.slice(prompt.selectionEnd);
      const said = `${before}${/\S$/.test(before) ? " " : ""}${text}`;
      prompt.value = said + (/^\S/.test(after) ? " " : "") + after;
      prompt.focus();
      prompt.setSelectionRange(said.length, said.length);
      prompt.dispatchEvent(new Event("input"));
    },
    send: async (text) => {
      if (fresh) return;
      const mine = thread;
      await api(`${base()}/send`, { method: "POST", body: { ...how(), text, spoken: true, once: uuid() } });
      store.set("model", model.value.trim());
      if (thread === mine) arrived(); else side.refresh();
    },
    answer: (item, text) => act(item, items.indexOf(item))("answer", text),
    changed: (kind) => {
      for (const [b, name] of [[mic, "dictate"], [phone, "call"]]) b.setAttribute("aria-pressed", String(kind === name));
      buttons();
    },
  });
  const mic = el("button", { type: "button", class: "agent-icon ag-mic", title: "Dictate", "aria-label": "Dictate", "aria-pressed": "false", onclick: () => voice.dictate() }, icon("mic"));
  const clip = el("button", { type: "button", class: "agent-icon", title: "Attach files or pictures", "aria-label": "Attach files or pictures", onclick: () => attach.click() }, icon("attach_file"));
  const added = el("div", { class: "ag-added", hidden: true });
  options.prepend(clip, ...(voice ? [mic] : []), ...(config.local ? [place] : []));
  send.before(enhance);
  prompt.before(added);
  form.append(attach);
  prompt.required = false;
  // What is missing is said by `ready`, which also opens the list to choose from.
  form.noValidate = true;
  if (config.local) options.insertBefore(mode, $(".agent-model", options));

  // On a phone the button for the folder is only its sign, so its name stands below the title.
  const where = el("small", { class: "agent-where", ...skip });
  title.after(where);
  function chip() {
    where.textContent = folder ? folder.split(/[\\/]/).filter(Boolean).pop() : "";
    place.classList.toggle("on", Boolean(folder));
    place.title = folder || t("Choose a folder so that the agent can read and change files");
    place.replaceChildren(icon("folder_open"), el("span", folder ? skip : {}, folder ? folder.split(/[\\/]/).filter(Boolean).pop() : "Choose folder"));
  }
  async function choose() {
    if (busy) return toast("Wait until the agent has finished", false);
    const picked = await (far ? AgentRemote.pickFolder(folder, side.folders()) : AgentPanels.pickFolder(folder));
    if (picked === null) return;
    settle(picked);
    prompt.focus();
  }
  function settle(path) {
    const was = folder;
    folder = path;
    // Chosen before there was a folder, it is meant for this one. Otherwise it stays with the folder before.
    if (!saved && accepted === "ultra" && !freed().includes(path)) { if (was) inMode(usual()); else free(path, true); }
    store.set("folder", folder);
    installed = undefined;
    chip();
    welcome();
  }
  place.addEventListener("click", choose);
  chip();

  const FREE = {
    auto: ["Full access", "The agent will change files and run commands without asking. It still asks before steps that are hard to undo. Use this only in a folder whose contents you trust, and keep it under version control."],
    ultra: ["Ultra access", "The agent will never ask you for permission, whatever it does: deleting folders, git push, reading passwords in files such as .env, or changing settings of other programs. What is lost then cannot be brought back. Use this only where nothing can be lost, such as a copy or a virtual machine."],
  };
  /** Each of these is agreed to once in this browser. */
  async function agreed(to) {
    if (!FREE[to] || store.get(`${to}-ok`)) return true;
    const [title, message] = FREE[to];
    if (!await RO.ask({ title, message, confirm: "Turn on", careful: true })) return false;
    store.set(`${to}-ok`, "1");
    return true;
  }
  const free = (path, on) => { if (!path) return; const all = freed().filter((f) => f !== path); if (on) all.push(path); store.set("ultra-in", all.length ? JSON.stringify(all.slice(-50)) : ""); };
  mode?.addEventListener("change", async () => {
    const picked = mode.value, at = base(), here = saved;
    const yes = await agreed(picked);
    if (at !== base()) return;
    // While the question was open, the chat may have said its old mode again.
    inMode(yes ? picked : accepted);
    if (!yes) return;
    free(folder, picked === "ultra");
    if (picked !== "ultra") store.set("mode", picked);
    if (here) api(at, { method: "POST", body: { mode: picked } }).catch((e) => toast(e.message, false));
  });

  const buttons = () => {
    const text = prompt.value.trim() || files.length || images.length, stopping = busy && !text;
    send.classList.toggle("stop", stopping);
    const label = stopping ? "Stop" : "Send";
    if (send.dataset.label !== label) {
      send.dataset.label = label;
      send.title = t(label);
      send.setAttribute("aria-label", t(label));
      send.replaceChildren(icon(stopping ? "stop" : "arrow_upward"));
    }
    send.disabled = !text && !busy;
    enhance.disabled = !prompt.value.trim() && !improving;
  };
  const grow = () => { if (!CSS.supports("field-sizing", "content")) { prompt.style.height = "auto"; prompt.style.height = `${Math.min(prompt.scrollHeight, innerHeight * 0.4)}px`; } };
  const write = (text) => { prompt.value = text; grow(); buttons(); prompt.focus(); prompt.setSelectionRange(text.length, text.length); };
  prompt.addEventListener("input", () => { grow(); buttons(); menu(); store.set(kept(), prompt.value.slice(0, 20000)); });
  if (!prompt.value && store.get(kept())) prompt.value = store.get(kept());
  grow();

  function shown() {
    added.hidden = !files.length && !images.length;
    added.replaceChildren(...images.map((src, i) => el("span", { class: "ag-file" }, el("img", { src, alt: "" }), el("button", { type: "button", "aria-label": "Remove", onclick: () => { images.splice(i, 1); shown(); } }, icon("close")))),
      ...files.map((f, i) => el("span", { class: "ag-file" }, icon("article"), el("span", skip, f.name), el("button", { type: "button", "aria-label": "Remove", onclick: () => { files.splice(i, 1); shown(); } }, icon("close")))));
    buttons();
  }
  async function take(all) {
    // Reading takes a moment. What was meant for a chat that is not open any more waits there.
    const mine = thread, key = kept(), bag = () => {
      if (mine === thread) return [files, images];
      if (!bags.has(key)) bags.set(key, [[], []]);
      return bags.get(key);
    };
    for (const file of all) {
      if (/^image\/(png|jpeg|webp|gif)$/.test(file.type)) {
        if (file.size > 5 << 20 || bag()[1].length >= 6) { toast("Attach up to 6 pictures of at most 5 MB each", false); continue; }
        const data = await new Promise((done, fail) => { const r = new FileReader(); r.onload = () => done(r.result); r.onerror = fail; r.readAsDataURL(file); });
        bag()[1].push(data);
      } else {
        const text = file.size > 200_000 ? null : await file.text();
        if (text === null || text.includes("\0") || bag()[0].length >= 10) { toast(`${file.name}: ${t("Only text files up to 200 KB can be attached")}`, false); continue; }
        bag()[0].push({ name: file.name, text });
      }
    }
    if (mine === thread) shown();
  }
  attach.addEventListener("change", () => { take([...attach.files]); attach.value = ""; });
  prompt.addEventListener("paste", (e) => { const all = [...e.clipboardData.files]; if (all.length) { e.preventDefault(); take(all); } });
  app.addEventListener("dragover", (e) => { if (e.dataTransfer?.types.includes("Files")) { e.preventDefault(); form.classList.add("drop"); } });
  app.addEventListener("dragleave", (e) => { if (!app.contains(e.relatedTarget)) form.classList.remove("drop"); });
  app.addEventListener("drop", (e) => { form.classList.remove("drop"); if (e.dataTransfer?.files.length) { e.preventDefault(); take([...e.dataTransfer.files]); } });

  // ---- / and @ ----
  const pop = el("div", { class: "ag-pop", role: "listbox", hidden: true });
  form.append(pop);
  let choices = [], chosen = 0, asked = 0;
  const OWN = [["enhance", "Rewrite your draft into a clear prompt"], ["review", "Review the uncommitted changes"], ["init", "Write an AGENTS.md for this project"], ["compact", "Summarize the conversation to make room"], ["new", "Start a new chat"],
    ["model", "Choose the model or combo"], ["mode", "Choose what the agent may do without asking"], ["context", "See what fills the context"], ["voice", "Choose the voice and what writes down your speech"], ["call", "Talk with the agent"], ["help", "All commands and keys"]]
    .filter(([n]) => !far || !["voice", "call"].includes(n));
  const pickModel = () => $(".agent-model button", form)?.click();
  /** What the commands of this page do. The others go to the agent as text. */
  const run = {
    enhance: () => improve(), new: () => go(null), compact, model: pickModel, help: () => AgentPanels.shortcuts(OWN),
    mode: () => { mode.focus(); try { mode.showPicker(); } catch { /* it has the focus */ } },
    context: () => (filled ? used.click() : toast("The context is empty until the first message")),
    voice: () => AgentVoice.choose(key?.value || ""), call: () => voice.call(),
  };
  const close = () => { pop.hidden = true; choices = []; };
  function pick(i) {
    const c = choices[i];
    if (!c) return;
    const at = prompt.selectionStart, before = prompt.value.slice(0, at), after = prompt.value.slice(at);
    const start = before.search(/(^|\s)[/@][^\s]*$/) + (/^[/@]/.test(before.slice(before.search(/(^|\s)[/@][^\s]*$/))) ? 0 : 1);
    close();
    if (c.run) { write(before.slice(0, start) + after); return c.run(); }
    const text = `${before.slice(0, start)}${c.insert} `;
    prompt.value = text + after.replace(/^ /, "");
    prompt.setSelectionRange(text.length, text.length);
    prompt.focus();
    prompt.dispatchEvent(new Event("input"));
  }
  function offer(found) {
    choices = found;
    chosen = 0;
    pop.hidden = !found.length;
    pop.replaceChildren(...found.map((c, i) => el("button", { type: "button", role: "option", "aria-selected": String(i === 0), onmousedown: (e) => { e.preventDefault(); pick(i); } },
      icon(c.icon), el("b", skip, c.label), el("small", c.own ? {} : skip, c.about || ""))));
    pop.scrollTop = 0;
  }
  async function menu() {
    const before = prompt.value.slice(0, prompt.selectionStart), word = before.match(/(?:^|\s)([/@])([^\s]*)$/), turn = ++asked;
    if (!word || (word[1] === "/" && before.trim() !== word[0].trim())) return close();
    const text = word[2].toLowerCase();
    if (word[1] === "@") {
      if (!folder) return close();
      const { files: found } = await api(`/api/agent/files?folder=${encodeURIComponent(folder)}&q=${encodeURIComponent(text)}`).catch(() => ({ files: [] }));
      if (turn === asked) offer(found.map((f) => ({ icon: "article", label: f.split("/").pop(), about: f, insert: `@${f}` })));
      return;
    }
    if (here && !installed) installed = await api(`/api/agent/extensions?folder=${encodeURIComponent(folder)}`).catch(() => null);
    if (turn !== asked) return;
    const all = [
      ...OWN.filter(([n]) => config.local || !["review", "init"].includes(n)).map(([name, about]) => ({ icon: "bolt", label: `/${name}`, about, own: true, insert: `/${name}`, run: run[name] })),
      ...(installed?.commands || []).map((c) => ({ icon: "terminal", label: `/${c.name}`, about: c.description || c.source, insert: `/${c.name}` })),
      ...(installed?.skills || []).filter((s) => s.on).map((s) => ({ icon: "sparkles", label: `/${s.name}`, about: s.description, insert: `/${s.name}` })),
    ];
    const hits = all.filter((c) => c.label.toLowerCase().includes(text));
    hits.sort((a, b) => b.label.toLowerCase().startsWith(`/${text}`) - a.label.toLowerCase().startsWith(`/${text}`));
    offer(hits.slice(0, 60));
  }
  prompt.addEventListener("blur", () => { asked++; close(); });
  prompt.addEventListener("click", menu);

  async function compact() {
    if (!saved) return;
    try { await api(`${base()}/compact`, { method: "POST", body: {} }); side.refresh(); } catch (e) { toast(e.message, false); }
  }
  async function undo(turn) {
    const at = base();
    if (!await RO.ask({ title: "Undo file changes", message: "This puts back the files as they were before this request. Effects of commands stay.", confirm: "Undo" })) return;
    try { await api(`${at}/undo`, { method: "POST", body: { turn } }); if (at === base()) footers(); side.refresh(); } catch (e) { toast(e.message, false); }
  }

  // ---- a message that was sent already ----
  /** The files that the agent changed from the message at `i` on, without those that were put back. */
  function touched(i) {
    const all = new Set();
    let undone = false;
    for (const x of items.slice(i)) {
      if (x.type === "user") undone = x.undone;
      else if (x.diff && x.state === "done" && !undone && !x.undone) all.add(x.args.path);
    }
    return [...all];
  }
  /** Whether the files go back too. Only asked if there are any. */
  function also(i) {
    const all = touched(i);
    if (!config.local || !all.length) return [null, () => false];
    const box = el("input", { type: "checkbox", checked: true });
    return [el("label", { class: "ag-also" }, box, el("span", { title: all.join("\n"), ...skip }, count("Also put back 1 file that the agent changed since", "Also put back # files that the agent changed since", all.length))), () => box.checked];
  }
  const resting = () => { if (busy) toast("Wait until the agent has finished", false); return !busy && !fresh; };

  /** What was written into messages that are being changed, by chat and place: the list is drawn again now and then, and people look into other chats. */
  const edits = new Map();
  /** Goes on with it. If the message is gone, what was written goes to the composer. */
  function resume() {
    for (const [i, { item, text }] of [...edits.get(thread) || []]) {
      const now = items[i];
      if (now?.type === "user" && now.at === item.at && now.text === item.text) { edit(i, text); continue; }
      edits.get(thread).delete(i);
      if (text.trim() && text !== item.text) { write([text, prompt.value.trim()].filter(Boolean).join("\n\n")); prompt.dispatchEvent(new Event("input")); }
    }
  }

  /** The message becomes a field in its place. Nothing is changed until it is sent. */
  function edit(i, written) {
    const item = items[i], node = nodes[i], again = written !== undefined;
    if (!node || (!again && !resting())) return;
    if (!edits.has(thread)) edits.set(thread, new Map());
    const mine = edits.get(thread), keep = () => mine.set(i, { item, text: field.value });
    const field = el("textarea", { rows: "2", maxlength: "200000", "aria-label": "Message", ...skip }), [choice, back] = also(i);
    field.setAttribute("aria-label", t("Message"));
    field.value = written ?? item.text;
    keep();
    field.addEventListener("input", keep);
    const close = () => {
      mine.delete(i);
      if (nodes[i] === node && node.isConnected) draw(i);
      stick = near();
      jumper();
      prompt.focus();
    };
    const post = async () => {
      const text = field.value.trim();
      if (!text) return field.focus();
      if (!resting() || !await ready()) return;
      const at = base();
      form.inert = true;
      // The chat as it is then comes before the answer to this, and it is no message to go on with.
      mine.delete(i);
      try {
        await api(`${at}/send`, { method: "POST", body: { ...how(), text, instead: i, putBack: back() } });
        store.set("model", model.value.trim());
        if (at === base()) { stick = true; prompt.focus(); }
      } catch (e) {
        form.inert = false;
        keep();
        if (at === base() && !form.isConnected) resume();
        toast(e.message, false);
      }
    };
    const later = items.slice(i + 1).some((x) => x.type === "user");
    const form = el("form", { class: "ag-edit" }, field, choice,
      el("footer", {}, el("small", {}, later ? "The messages after it are taken out of the chat." : "The answer to it is taken out of the chat."), button("Cancel", { onclick: close }), button("Send", { type: "submit", class: "ag-btn main" }, "arrow_upward")));
    form.addEventListener("submit", (e) => { e.preventDefault(); post(); });
    field.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); if (!e.repeat) post(); }
      else if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); close(); }
    });
    node.replaceChildren(form);
    if (again) return;
    // The end of the chat does not pull it out of sight.
    stick = false;
    field.focus({ preventScroll: true });
    field.setSelectionRange(field.value.length, field.value.length);
    form.scrollIntoView({ block: "nearest" });
  }

  /** The chat as it was before the message, which goes back to the composer. */
  function back(i) {
    if (!resting()) return;
    const mine = thread, at = base(), draft = kept(), [choice, files2] = also(i);
    const go = button("Go back", { class: "ag-btn main", onclick: async () => {
      go.disabled = true;
      try {
        const old = await api(`${at}/rewind`, { method: "POST", body: { turn: i, files: files2() } });
        close();
        edits.delete(mine);
        if (at !== base()) {
          // It waits in its own chat.
          const [a = [], b = []] = bags.get(draft) || [];
          bags.set(draft, [[...old.files, ...a], [...old.images, ...b]]);
          return store.set(draft, [old.text, store.get(draft)].filter(Boolean).join("\n\n").slice(0, 20000));
        }
        // What is being written stays, below what comes back.
        write([old.text, prompt.value.trim()].filter(Boolean).join("\n\n"));
        prompt.dispatchEvent(new Event("input"));
        files.push(...old.files);
        images.push(...old.images);
        shown();
        buttons();
        side.refresh();
        if (old.missing.length) toast(`${t("Attach these again:")} ${old.missing.join(", ")}`, false);
        else if (old.restored) toast(count("1 file was put back", "# files were put back", old.restored));
      } catch (e) { go.disabled = false; toast(e.message, false); }
    } });
    const [, close] = AgentPanels.dialog("Go back to before this message", "small",
      el("p", { class: "ag-note" }, "This message and everything after it are taken out of the chat. The message goes back to the field where you write, so that you can change it. Effects of commands stay."), choice,
      el("footer", {}, button("Cancel", { onclick: () => close() }), go));
    go.focus();
  }
  async function retry() {
    stick = true;
    try { await api(`${base()}/retry`, { method: "POST", body: { model: model.value.trim() } }); } catch (e) { toast(e.message, false); }
  }
  const stop = () => api(`${base()}/stop`, { method: "POST", body: {} }).catch((e) => toast(e.message, false));

  // ---- prompt enhancement ----
  let improving, better;
  const panel = el("section", { class: "ag-better", hidden: true, "aria-live": "polite" });
  dock.append(panel);
  const KINDS = { build: "Build", fix: "Fix", change: "Change", design: "Design", explain: "Question", review: "Review", image: "Picture" };

  async function improve(answers) {
    const text = prompt.value.trim();
    if (improving) return;
    if (!text) return prompt.focus();
    if (!model.value.trim() && !store.get("enhancer")) { toast("Choose a model first", false); return pickModel(); }
    improving = new AbortController();
    form.classList.add("improving");
    prompt.readOnly = true;
    enhance.replaceChildren(icon("progress_activity", "spin"), el("span", {}, "Cancel"));
    buttons();
    // Answers belong to the draft of the first round.
    const original = answers ? better.draft : "";
    try {
      const got = await api("/api/agent/enhance", { method: "POST", signal: improving.signal, body: { text, original, answers, model: store.get("enhancer") || model.value.trim(), keyId: key?.value || "", folder, thread } });
      if (got.same && !answers) toast("Your prompt is clear already. Nothing was changed.");
      else {
        better = { ...got, draft: original || text };
        prompt.readOnly = false;
        write(got.prompt);
        review();
      }
    } catch (e) {
      if (e.name !== "AbortError") toast(e.message, false);
    } finally {
      improving = undefined;
      prompt.readOnly = false;
      form.classList.remove("improving");
      enhance.replaceChildren(icon("sparkles"), el("span", {}, "Enhance"));
      buttons();
      prompt.focus();
    }
  }

  /** What was chosen for the user, and what only they can say. */
  function review() {
    const b = better, inputs = [];
    const line = (symbol, label, all, className = "") => (all.length ? el("div", { class: `ag-found ${className}` }, el("h4", {}, icon(symbol), label), el("ul", {}, all.map((x) => el("li", skip, x)))) : null);
    const questions = b.questions.map((q) => {
      const input = el("input", { type: "text", placeholder: q.answer || t("Your answer"), "aria-label": q.question, ...skip });
      input.addEventListener("keydown", (e) => { if (e.key === "Enter" && !e.isComposing) { e.preventDefault(); apply(); } });
      inputs.push([q, input]);
      return el("label", skip, el("span", skip, q.question), input);
    });
    const apply = () => {
      const given = inputs.filter(([, i]) => i.value.trim()).map(([q, i]) => ({ question: q.question, answer: i.value.trim() }));
      if (given.length) improve(given);
      else inputs[0][1].focus();
    };
    const swap = button("Show my draft", { class: "ag-link", onclick: () => {
      const mine = prompt.value === b.draft;
      if (!mine) b.prompt = prompt.value;
      write(mine ? b.prompt : b.draft);
      swap.textContent = t(mine ? "Show my draft" : "Show the enhanced one");
    } });
    panel.replaceChildren(...[
      el("header", {}, icon("sparkles"), el("strong", {}, "Enhanced"), el("span", { class: "tag" }, KINDS[b.kind]), el("small", {}, "Read it, change what you like, then send."), swap,
        button("Undo", { class: "ag-link", onclick: () => { write(b.draft); dismiss(); } }),
        el("button", { type: "button", class: "agent-icon", "aria-label": "Close", title: "Close", onclick: () => { panel.hidden = true; } }, icon("close"))),
      line("warning", "Missing from your draft", b.lost, "warn"),
      line("warning", "Named but not in the project", b.unknown, "warn"),
      line("info", "Assumed for you", b.assumptions),
      questions.length ? el("div", { class: "ag-found" }, el("h4", {}, icon("help"), "Good to know"), ...questions, el("div", { class: "ag-say" }, button("Work in my answers", { onclick: apply }), el("small", {}, "Empty fields keep the suggestion."))) : null].filter(Boolean));
    panel.hidden = false;
  }
  function dismiss() { better = undefined; panel.hidden = true; panel.replaceChildren(); }

  // ---- sending ----
  const sending = new Set();
  let once;
  /** Whether there is all that a message needs: a model, a key, and a yes to the mode. */
  async function ready() {
    if (!model.value.trim()) { toast("Choose a model first", false); pickModel(); return false; }
    if (key?.required && !key.value) { toast("Select an active API key", false); key.focus(); return false; }
    return agreed(mode?.value);
  }
  const how = () => ({ model: model.value.trim(), keyId: key?.value || "", mode: mode?.value || "ask", folder });
  /** The server has the message. */
  function arrived() {
    if (!saved) {
      saved = true;
      more.hidden = false;
      history.replaceState({}, "", `/dashboard/agent?thread=${thread}`);
    }
    side.gone();
    bottom();
    if (!source) connect();
  }
  async function submit() {
    const text = prompt.value.trim();
    // A chat that is still loading does not have its own mode and folder yet.
    if (improving || fresh) return;
    if (!text && !files.length && !images.length) return busy ? stop() : prompt.focus();
    const own = text[0] === "/" && Object.hasOwn(run, text.slice(1)) && OWN.some(([n]) => n === text.slice(1)) ? run[text.slice(1)] : null;
    if (own) { write(""); return text === "/enhance" ? undefined : own(); }
    const here = thread;
    if (!await ready() || thread !== here) return;
    const body = { ...how(), text, draft: better && better.draft !== text ? better.draft : "", images: [...images], files: [...files] };
    // While this is on its way, somebody may open another chat. Then nothing of that one is touched.
    const mine = thread, draft = kept();
    if (sending.has(mine)) return;
    // If the answer to this gets lost, the same message is not taken twice.
    if (once?.of !== mine + text) once = { of: mine + text, id: uuid() };
    body.once = once.id;
    sending.add(mine);
    send.disabled = true;
    store.set(draft, "");
    try {
      await api(`${base()}/send`, { method: "POST", body });
      once = undefined;
      store.set("model", body.model);
      if (thread !== mine) return side.refresh();
      files.length = images.length = 0;
      shown();
      if (prompt.value.trim() === text) write("");
      dismiss();
      arrived();
    } catch (e) {
      toast(e.message, false);
      if (!store.get(draft)) store.set(draft, text);
    } finally { sending.delete(mine); buttons(); }
  }
  form.addEventListener("submit", (e) => { e.preventDefault(); submit(); });
  prompt.addEventListener("keydown", (e) => {
    if (!pop.hidden) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        chosen = (chosen + (e.key === "ArrowDown" ? 1 : choices.length - 1)) % choices.length;
        [...pop.children].forEach((n, i) => n.setAttribute("aria-selected", String(i === chosen)));
        return pop.children[chosen].scrollIntoView({ block: "nearest" });
      }
      if (e.key === "Enter" || e.key === "Tab") { e.preventDefault(); return pick(chosen); }
      if (e.key === "Escape") { e.preventDefault(); e.stopPropagation(); return close(); }
    }
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); if (!e.repeat) submit(); }
    // In an empty field: the last message once more.
    else if (e.key === "ArrowUp" && !prompt.value && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && !busy && !fresh) {
      const at = items.findLastIndex((i) => i.type === "user");
      if (at >= 0) { e.preventDefault(); edit(at); }
    }
  });
  document.addEventListener("keydown", (e) => {
    const ctrl = (e.ctrlKey || e.metaKey) && !e.altKey, k = e.key.toLowerCase();
    if ($("dialog[open]")) return;
    if (ctrl && !e.shiftKey && k === "b") { e.preventDefault(); flip(); }
    else if (ctrl && e.shiftKey && k === "e") { e.preventDefault(); improve(); }
    else if (ctrl && e.shiftKey && k === "o") { e.preventDefault(); go(null); }
    else if (ctrl && !e.shiftKey && k === "k") {
      e.preventDefault();
      if (narrow.matches ? !app.classList.contains("open") : app.classList.contains("closed")) flip();
      side.find();
    } else if (ctrl && k === "/") { e.preventDefault(); AgentPanels.shortcuts(); }
    // In a list these keys open it, and on a Mac they move the caret in a text.
    else if (e.altKey && !ctrl && !e.shiftKey && (e.key === "ArrowUp" || e.key === "ArrowDown") && !e.target.closest?.("select") && !(MAC && e.target.value)) { e.preventDefault(); side.step(e.key === "ArrowDown" ? 1 : -1); }
    else if (e.key === "F2" && saved) { e.preventDefault(); side.rename(thread); }
    else if (e.key === "Escape" && !$(":popover-open")) {
      if (app.classList.contains("open")) flip();
      // Somebody who leaves the list or a card does not mean the agent.
      else if (e.target.closest?.(".agent-side,.ag-ask,.ag-away")) prompt.focus();
      else if (improving) improving.abort();
      else if (voice?.on === "dictate") voice.stop();
      else if (busy) stop();
    }
  });

  // ---- a new chat ----
  function welcome() {
    const box = $(".agent-welcome", turns);
    if (!box) return;
    $(".ag-start", box)?.remove();
    const starters = folder ? [["search", "Explain this project", "Explain what this project does, how it is built up, and where I should start reading."], ["error", "Fix a problem", "Something does not work: "], ["add", "Add something", "Add "], ["check_circle", "Review my changes", "/review"]]
      : [["language", "Build a website", "Build a website for "], ["bolt", "Build a small app", "Build an app that "], ["psychology", "Explain something", "Explain "], ["edit", "Improve a text", "Improve this text: "]];
    const recent = side.folders().filter((f) => f !== folder).slice(0, 3);
    box.append(el("div", { class: "ag-start" },
      config.local && !folder ? el("p", {}, button("Choose folder", { class: "ag-btn main", onclick: choose }, "folder_open"), el("small", {}, "so that the agent can read and change files and run commands")) : null,
      config.local && recent.length ? el("p", { class: "ag-recent" }, el("small", {}, "Recent projects"), recent.map((f) => el("button", { type: "button", class: "ag-link", title: f, onclick: () => settle(f), ...skip }, icon("folder_open"), AgentList.short(f, recent)))) : null,
      el("div", { class: "ag-cards" }, starters.map(([symbol, label, text]) => el("button", { type: "button", onclick: () => { write(t(text)); prompt.dispatchEvent(new Event("input")); } }, icon(symbol), el("span", {}, label)))),
      el("p", { class: "ag-tip" }, icon("sparkles"), "Write it as it comes to mind. Enhance turns it into a prompt that the agent can carry out, and shows you what it assumed.")));
  }

  // ---- the chats at the side ----
  const side = AgentList.open({
    app, dock, store, go, far, local: config.local, call: mark,
    now: () => ({ id: saved ? thread : "", busy, waiting: waits }),
    renamed: (id, text) => { if (id === thread) name(text); },
    deleted: (id) => {
      store.set(`draft-${id}`, "");
      edits.delete(id);
      if (id !== thread) return;
      history.replaceState({}, "", "/dashboard/agent");
      go(null, undefined, true);
    },
  });
  for (const again of $$(".agent-new, .agent-again", app)) again.addEventListener("click", (e) => { if (e.ctrlKey || e.metaKey || e.shiftKey) return; e.preventDefault(); go(null); });
  $(".agent-own", app).append(el("button", { type: "button", class: "agent-icon ag-help", title: `${t("Keyboard shortcuts")} (Ctrl+/)`, "aria-label": "Keyboard shortcuts", onclick: AgentPanels.shortcuts }, icon("keyboard")));

  if (saved) connect(); else welcome();
  // The projects are known when the list is.
  side.ready.then(() => { if (!folder) welcome(); });
  buttons();
});
