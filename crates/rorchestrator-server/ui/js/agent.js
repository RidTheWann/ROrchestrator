// Agent Chat: the conversation as it happens, and the composer.
RO.on(".agent-app", (app) => {
  "use strict";
  const { $, $$, el, icon, t, api, toast } = RO;
  const { button } = AgentPanels;
  const config = JSON.parse(app.dataset.config);
  const skip = { "data-i18n-skip": true };
  const store = {
    get: (k) => { try { return localStorage.getItem(`agent-${k}`); } catch { return null; } },
    set: (k, v) => { try { if (v) localStorage.setItem(`agent-${k}`, v); else localStorage.removeItem(`agent-${k}`); } catch { /* not remembered */ } },
  };
  app.classList.add("live");

  // ---- sidebar ----
  const narrow = matchMedia("(max-width:860px)"), toggle = $("#agent-toggle", app);
  const sync = () => toggle.setAttribute("aria-expanded", String(narrow.matches ? app.classList.contains("open") : !app.classList.contains("closed")));
  const flip = () => {
    if (narrow.matches) {
      if (app.classList.toggle("open")) $(".agent-new", app).focus();
      else toggle.focus();
    } else store.set("sidebar", app.classList.toggle("closed") ? "closed" : "open");
    sync();
  };
  app.classList.toggle("closed", store.get("sidebar") === "closed");
  sync();
  narrow.addEventListener("change", () => { app.classList.remove("open"); sync(); });
  toggle.addEventListener("click", (e) => { e.preventDefault(); flip(); });
  $(".agent-scrim", app).addEventListener("click", (e) => { e.preventDefault(); flip(); });

  // ---- state ----
  const form = $("#composer", app), prompt = $("[name=prompt]", form), model = $("[name=model]", form), mode = $("[name=mode]", form), key = $("[name=key_id]", form);
  const options = $(".agent-options", form), send = $(".agent-send", form), turns = $(".agent-turns", app), title = $("h1", app);
  const base = `/api/agent/threads/${config.thread}`;
  let folder = config.folder ?? (config.saved ? "" : store.get("folder") || ""), saved = config.saved, busy = false, started = 0;
  let items = [], source, installed;
  const files = [], images = [];
  model.value ||= store.get("model") || "";
  if (mode) { mode.hidden = false; mode.value = config.saved ? config.mode : store.get("mode") || "ask"; }

  const list = el("div", { class: "ag-list" });
  const live = el("div", { class: "ag-live", hidden: true }, el("span", { class: "busy" }), el("span", {}, "Working"), el("time", skip), el("small", {}, "Esc to stop"));
  const dock = el("div", { class: "agent-dock" });
  const queue = el("div", { class: "ag-queue", hidden: true });
  const jump = button("Latest", { class: "ag-btn ag-jump", hidden: true, onclick: () => bottom() }, "arrow_downward");
  form.before(dock);
  dock.append(jump, queue);

  // ---- conversation ----
  const near = () => turns.scrollHeight - turns.scrollTop - turns.clientHeight < 80;
  let stick = true, last = 0;
  const bottom = () => { turns.scrollTop = turns.scrollHeight; stick = true; jump.hidden = true; };
  // Only going up is the user's doing; more text below also makes a scroll event.
  turns.addEventListener("scroll", () => {
    if (near()) stick = true;
    else if (turns.scrollTop < last - 2) stick = false;
    last = turns.scrollTop;
    jumper();
  }, { passive: true });
  const jumper = () => {
    const waits = items.some((i) => i.state === "waiting");
    jump.hidden = stick;
    jump.classList.toggle("main", waits);
    jump.lastChild.textContent = t(waits ? "Needs your OK" : "Latest");
  };
  new ResizeObserver(() => { if (stick) turns.scrollTop = turns.scrollHeight; }).observe(list);

  const nodes = [];
  /** What the user opened or closed stays that way when the step is drawn again. */
  const opened = new Map();
  const act = (item) => async (decision, text = "", more = {}) => {
    try { await api(`${base}/answer`, { method: "POST", body: { call: item.id, decision, text, ...more } }); } catch (e) { toast(e.message, false); }
  };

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
    node.dataset.turn = i;
    return node;
  }

  function draw(i) {
    const item = items[i];
    let node;
    switch (item.type) {
      case "user": node = human(item, i); break;
      case "text": node = el("article", { class: "ag-text" }, ...AgentText.render(item.text)); break;
      case "think":
        node = el("details", { class: "ag-think" }, el("summary", {}, icon(item.state === "running" ? "progress_activity" : "psychology", item.state === "running" ? "spin" : ""), item.state === "running" ? "Thinking" : "Thought", item.ms > 1000 ? el("small", skip, ` ${Math.round(item.ms / 1000)}s`) : null),
          el("div", { class: "ag-text" }, ...AgentText.render(item.text)));
        node.open = opened.get(i) ?? false;
        break;
      case "tool": node = AgentPanels.tool(item, act(item), opened.get(i)); break;
      case "plan": node = AgentPanels.plan(item); break;
      case "error":
        node = el("div", { class: "ag-error", role: "alert" }, icon("error"), el("p", {}, item.text), i === items.length - 1 && !busy ? button("Try again", { onclick: retry }, "refresh") : null);
        break;
      default: node = el("p", { class: "ag-note-line" }, item.state === "running" ? icon("progress_activity", "spin") : null, item.text);
    }
    node.addEventListener("toggle", () => opened.set(i, node.open));
    if (nodes[i]?.isConnected) {
      const term = $(".ag-term", nodes[i]), at = term && term.scrollHeight - term.scrollTop - term.clientHeight < 30;
      nodes[i].replaceWith(node);
      const next = $(".ag-term", node);
      if (next && (at || !term) && item.state === "running") next.scrollTop = next.scrollHeight;
    } else {
      if (item.type === "user" || !list.lastElementChild) list.append(el("section", { class: "ag-turn" }));
      list.lastElementChild.append(node);
    }
    nodes[i] = node;
    // An answer to give must not be missed.
    if (item.state === "waiting") jumper();
    if (item.state === "waiting" && !document.hasFocus()) mark(t(item.name === "ask_user" ? "Needs your answer" : "Needs your OK"));
  }

  /** What a request changed, with undo; and the answer to copy. */
  function footers() {
    $$(".ag-foot", list).forEach((n) => n.remove());
    $$(".ag-turn", list).forEach((section, n, all) => {
      if (busy && n === all.length - 1) return;
      const first = $(".agent-human", section), from = first ? +first.dataset.turn : 0;
      let to = from + 1;
      while (to < items.length && items[to].type !== "user") to++;
      const mine = items.slice(from, to), changed = new Map();
      for (const i of mine) if (i.diff && i.state === "done") {
        const sum = changed.get(i.args.path) || { add: 0, del: 0 };
        changed.set(i.args.path, { add: sum.add + i.diff.add, del: sum.del + i.diff.del });
      }
      const answer = mine.findLast((i) => i.type === "text")?.text;
      const foot = el("footer", { class: "ag-foot" });
      if (changed.size) {
        const sum = [...changed.values()].reduce((a, b) => ({ add: a.add + b.add, del: a.del + b.del }));
        foot.append(el("details", { class: "ag-changes" }, el("summary", {}, icon("edit"), el("b", skip, String(changed.size)), changed.size === 1 ? "file changed" : "files changed", AgentPanels.stats(sum)),
          el("ul", {}, [...changed].map(([path, d]) => el("li", skip, el("code", {}, path), AgentPanels.stats(d))))));
        if (items[from]?.undone) foot.append(el("small", {}, "Undone"));
        else foot.append(button("Undo", { onclick: () => undo(from) }, "undo"));
      }
      if (answer) foot.append(el("button", { type: "button", class: "ag-btn quiet", "data-copy": answer, title: "Copy the answer", "aria-label": "Copy the answer" }, icon("content_copy")));
      if (foot.childNodes.length) section.append(foot);
    });
  }

  const late = new Set();
  let frame;
  const later = (i) => {
    late.add(i);
    frame ??= requestAnimationFrame(() => { frame = undefined; for (const n of late) draw(n); late.clear(); });
  };

  function head(data) {
    const was = busy;
    busy = data.busy;
    started = data.started;
    const c = data.chat;
    if (c.title) title.textContent = c.title;
    if (c.title) document.title = `${c.title} | ROrchestrator`;
    if (mode && c.mode && document.activeElement !== mode) mode.value = c.mode;
    if (saved && c.folder !== undefined && busy) { folder = c.folder || ""; chip(); }
    live.hidden = !busy;
    send.classList.toggle("stop", busy && !prompt.value.trim());
    buttons();
    meter(c.tokens);
    queue.hidden = !data.queue.length;
    queue.replaceChildren(...data.queue.map((q) => el("p", {}, icon("schedule"), el("span", skip, q), el("small", {}, "Read at the next step"))));
    if (was !== busy) { RO.tell("work", busy); if (was) RO.tell("done", true); footers(); chats(); if (was && !document.hasFocus()) mark(t("Done")); }
  }

  function connect() {
    source?.close();
    source = new EventSource(`${base}/events`);
    source.onmessage = (e) => {
      const m = JSON.parse(e.data);
      if (m.t === "all") {
        items = m.chat.items;
        nodes.length = 0;
        list.replaceChildren();
        turns.replaceChildren(list, live);
        turns.setAttribute("role", "log");
        head(m);
        items.forEach((_, i) => draw(i));
        footers();
        if (stick) requestAnimationFrame(bottom);
      } else if (m.t === "item") {
        items[m.i] = m.item;
        late.delete(m.i);
        draw(m.i);
      } else if (m.t === "more") {
        items[m.i][m.f] = (items[m.i][m.f] || "") + m.text;
        later(m.i);
      } else if (m.t === "head") head(m);
    };
    source.onerror = () => { if (source.readyState === EventSource.CLOSED) setTimeout(connect, 3000); };
  }
  addEventListener("pagehide", () => source?.close());
  addEventListener("pageshow", (e) => { if (e.persisted) location.reload(); });

  setInterval(() => {
    if (!busy) return;
    const s = Math.max(0, Math.round((Date.now() - started) / 1000));
    $("time", live).textContent = s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${s % 60}s`;
  }, 1000);

  let plainTitle;
  function mark(text) {
    plainTitle ??= document.title;
    document.title = `● ${text} | ROrchestrator`;
  }
  addEventListener("focus", () => { if (plainTitle) { document.title = plainTitle; plainTitle = undefined; } });

  /** The sidebar, when something in it has changed. */
  async function chats() {
    try {
      const { threads } = await api("/api/agent/threads");
      const day = 864e5, groups = new Map();
      for (const c of threads) {
        const age = Date.now() - c.updated, group = age < day ? "Today" : age < 7 * day ? "Last 7 days" : "Older";
        groups.set(group, [...(groups.get(group) || []), c]);
      }
      $(".agent-recent", app).replaceChildren(...[...groups].flatMap(([group, all]) => [el("h2", {}, group), ...all.map((c) => el("div", { class: "agent-row" }, el("a",
        { href: `/dashboard/agent?thread=${c.id}`, title: c.title, "aria-current": c.id === config.thread ? "page" : null, ...skip },
        el("span", skip, c.title), el("small", skip, (c.folder || "").split(/[\\/]/).pop()), c.busy ? el("i", { class: "busy" }) : null),
      el("button", { type: "button", class: "agent-icon", "data-remove": c.id, "aria-label": "Delete chat", title: "Delete chat" }, icon("delete"))))]));
      if (!threads.length) $(".agent-recent", app).append(el("p", {}, "Your conversations will appear here."));
      const filter = $(".agent-search", app);
      if (filter.value) filter.dispatchEvent(new Event("input"));
    } catch { /* the old list stays */ }
  }

  $(".agent-recent", app).addEventListener("click", async (e) => {
    const button = e.target.closest("[data-remove]");
    if (!button) return;
    const id = button.dataset.remove, name = $("a", button.parentNode).title;
    if (!await RO.ask({ title: "Delete chat", message: `${name}\n\n${t("The chat is deleted for good. Files that the agent changed stay as they are.")}`, confirm: "Delete" })) return;
    try {
      await api(`/api/agent/threads/${id}`, { method: "DELETE" });
      if (id === config.thread) location.href = "/dashboard/agent";
      else { await chats(); toast("Chat deleted"); }
    } catch (err) { toast(err.message, false); }
  });

  // ---- header ----
  const tools = $(".agent-tools", app), used = el("span", { class: "ag-meter", hidden: true });
  function meter(n) {
    if (!n?.context) return;
    const part = Math.min(1, n.context / n.window), short = (x) => (x >= 1e6 ? `${(x / 1e6).toFixed(1)}M` : x >= 1000 ? `${Math.round(x / 1000)}k` : String(x));
    used.hidden = false;
    used.title = `${t("Context")}: ${short(n.context)} / ${short(n.window)}`;
    used.style.setProperty("--part", `${part * 100}%`);
    used.replaceChildren(el("i"), el("span", skip, `${Math.round(part * 100)}%`));
  }
  tools.append(used);
  if (config.local) tools.append(button("Extensions", { title: t("Skills, MCP servers and plugins"), onclick: () => AgentPanels.extensions(folder, () => { installed = undefined; }) }, "extension"));

  // ---- composer ----
  const attach = el("input", { type: "file", multiple: true, hidden: true });
  const place = el("button", { type: "button", class: "ag-chip" });
  const enhance = el("button", { type: "button", class: "ag-enhance", title: `${t("Enhance prompt")} (Ctrl+Shift+E)`, onclick: () => (improving ? improving.abort() : improve()) }, icon("sparkles"), el("span", {}, "Enhance"));
  const clip = el("button", { type: "button", class: "agent-icon", title: "Attach files or pictures", "aria-label": "Attach files or pictures", onclick: () => attach.click() }, icon("attach_file"));
  const added = el("div", { class: "ag-added", hidden: true });
  options.prepend(clip, ...(config.local ? [place] : []));
  send.before(enhance);
  prompt.before(added);
  form.append(attach);
  prompt.required = false;
  if (config.local) options.insertBefore(mode, $(".agent-model", options));

  function chip() {
    place.classList.toggle("on", Boolean(folder));
    place.title = folder || t("Choose a folder so that the agent can read and change files");
    place.replaceChildren(icon("folder_open"), el("span", folder ? skip : {}, folder ? folder.split(/[\\/]/).filter(Boolean).pop() : "Choose folder"));
  }
  async function choose() {
    if (busy) return toast("Wait until the agent has finished", false);
    const picked = await AgentPanels.pickFolder(folder);
    if (picked === null) return;
    folder = picked;
    store.set("folder", folder);
    installed = undefined;
    chip();
    welcome();
    prompt.focus();
  }
  place.addEventListener("click", choose);
  chip();

  mode?.addEventListener("change", async () => {
    if (mode.value === "auto" && !store.get("auto-ok")) {
      const yes = await RO.ask({ title: "Full access", message: "The agent will change files and run commands without asking. It still asks before steps that are hard to undo. Use this only in a folder whose contents you trust, and keep it under version control.", confirm: "Turn on" });
      if (!yes) { mode.value = "ask"; return; }
      store.set("auto-ok", "1");
    }
    store.set("mode", mode.value);
    if (saved) api(base, { method: "POST", body: { mode: mode.value } }).catch((e) => toast(e.message, false));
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
  const kept = `draft-${config.saved ? config.thread : "new"}`;
  prompt.addEventListener("input", () => { grow(); buttons(); menu(); store.set(kept, prompt.value.slice(0, 20000)); });
  if (!prompt.value && store.get(kept)) prompt.value = store.get(kept);
  grow();

  function shown() {
    added.hidden = !files.length && !images.length;
    added.replaceChildren(...images.map((src, i) => el("span", { class: "ag-file" }, el("img", { src, alt: "" }), el("button", { type: "button", "aria-label": "Remove", onclick: () => { images.splice(i, 1); shown(); } }, icon("close")))),
      ...files.map((f, i) => el("span", { class: "ag-file" }, icon("article"), el("span", skip, f.name), el("button", { type: "button", "aria-label": "Remove", onclick: () => { files.splice(i, 1); shown(); } }, icon("close")))));
    buttons();
  }
  async function take(all) {
    for (const file of all) {
      if (/^image\/(png|jpeg|webp|gif)$/.test(file.type)) {
        if (file.size > 5 << 20 || images.length >= 6) { toast("Attach up to 6 pictures of at most 5 MB each", false); continue; }
        images.push(await new Promise((done, fail) => { const r = new FileReader(); r.onload = () => done(r.result); r.onerror = fail; r.readAsDataURL(file); }));
      } else {
        const text = file.size > 200_000 ? null : await file.text();
        if (text === null || text.includes("\0") || files.length >= 10) { toast(`${file.name}: ${t("Only text files up to 200 KB can be attached")}`, false); continue; }
        files.push({ name: file.name, text });
      }
    }
    shown();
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
  const OWN = [["enhance", "Rewrite your draft into a clear prompt"], ["review", "Review the uncommitted changes"], ["init", "Write an AGENTS.md for this project"], ["compact", "Summarize the conversation to make room"], ["new", "Start a new chat"]];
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
    if (config.local && !installed) installed = await api(`/api/agent/extensions?folder=${encodeURIComponent(folder)}`).catch(() => null);
    if (turn !== asked) return;
    const run = { enhance: () => improve(), new: () => { location.href = "/dashboard/agent"; }, compact };
    const all = [
      ...OWN.filter(([n]) => config.local || !["review", "init"].includes(n)).map(([name, about]) => ({ icon: "bolt", label: `/${name}`, about, own: true, insert: `/${name}`, run: run[name] })),
      ...(installed?.commands || []).map((c) => ({ icon: "terminal", label: `/${c.name}`, about: c.description || c.source, insert: `/${c.name}` })),
      ...(installed?.skills || []).filter((s) => s.on).map((s) => ({ icon: "sparkles", label: `/${s.name}`, about: s.description, insert: `/${s.name}` })),
    ];
    const hits = all.filter((c) => c.label.toLowerCase().includes(text));
    hits.sort((a, b) => b.label.toLowerCase().startsWith(`/${text}`) - a.label.toLowerCase().startsWith(`/${text}`));
    offer(hits.slice(0, 60));
  }
  prompt.addEventListener("blur", close);
  prompt.addEventListener("click", menu);

  async function compact() {
    if (!saved) return;
    try { await api(`${base}/compact`, { method: "POST", body: {} }); } catch (e) { toast(e.message, false); }
  }
  async function undo(turn) {
    if (!await RO.ask({ title: "Undo file changes", message: "This puts back the files as they were before this request. Effects of commands stay.", confirm: "Undo" })) return;
    try { await api(`${base}/undo`, { method: "POST", body: { turn } }); footers(); } catch (e) { toast(e.message, false); }
  }
  async function retry() {
    try { await api(`${base}/retry`, { method: "POST", body: { model: model.value.trim() } }); } catch (e) { toast(e.message, false); }
  }
  const stop = () => api(`${base}/stop`, { method: "POST", body: {} }).catch((e) => toast(e.message, false));

  // ---- prompt enhancement ----
  let improving, better;
  const panel = el("section", { class: "ag-better", hidden: true, "aria-live": "polite" });
  dock.append(panel);
  const KINDS = { build: "Build", fix: "Fix", change: "Change", design: "Design", explain: "Question", review: "Review", image: "Picture" };

  async function improve(answers) {
    const text = prompt.value.trim();
    if (improving) return;
    if (!text) return prompt.focus();
    if (!model.value.trim() && !store.get("enhancer")) { toast("Choose a model first", false); return $("button", $(".agent-model", form))?.click(); }
    improving = new AbortController();
    form.classList.add("improving");
    prompt.readOnly = true;
    enhance.replaceChildren(icon("progress_activity", "spin"), el("span", {}, "Cancel"));
    buttons();
    // Answers belong to the draft of the first round.
    const original = answers ? better.draft : "";
    try {
      const got = await api("/api/agent/enhance", { method: "POST", signal: improving.signal, body: { text, original, answers, model: store.get("enhancer") || model.value.trim(), keyId: key?.value || "", folder, thread: config.thread } });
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
  async function submit() {
    const text = prompt.value.trim();
    if (improving) return;
    if (!text && !files.length && !images.length) return busy ? stop() : prompt.focus();
    if (/^\/(new|compact|enhance)$/.test(text)) { write(""); return text === "/new" ? (location.href = "/dashboard/agent") : text === "/compact" ? compact() : undefined; }
    if (!model.value.trim()) { toast("Choose a model first", false); return $(".agent-model button", form)?.click(); }
    if (key?.required && !key.value) { toast("Select an active API key", false); return key.focus(); }
    const body = { text, draft: better && better.draft !== text ? better.draft : "", images: [...images], files: [...files], model: model.value.trim(), keyId: key?.value || "", mode: mode?.value || "ask", folder };
    send.disabled = true;
    try {
      await api(`${base}/send`, { method: "POST", body });
      store.set("model", body.model);
      store.set(kept, "");
      files.length = images.length = 0;
      shown();
      write("");
      dismiss();
      if (!saved) {
        saved = true;
        history.replaceState({}, "", `/dashboard/agent?thread=${config.thread}`);
      }
      bottom();
      if (!source) connect();
    } catch (e) {
      toast(e.message, false);
    } finally { buttons(); }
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
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); submit(); }
  });
  document.addEventListener("keydown", (e) => {
    const ctrl = (e.ctrlKey || e.metaKey) && !e.altKey, k = e.key.toLowerCase();
    if (ctrl && !e.shiftKey && k === "b") { e.preventDefault(); flip(); }
    else if (ctrl && e.shiftKey && k === "e") { e.preventDefault(); improve(); }
    else if (e.key === "Escape" && !$("dialog[open]")) {
      if (app.classList.contains("open")) flip();
      else if (improving) improving.abort();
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
    box.append(el("div", { class: "ag-start" },
      config.local && !folder ? el("p", {}, button("Choose folder", { class: "ag-btn main", onclick: choose }, "folder_open"), el("small", {}, "so that the agent can read and change files and run commands")) : null,
      el("div", { class: "ag-cards" }, starters.map(([symbol, label, text]) => el("button", { type: "button", onclick: () => { write(t(text)); prompt.dispatchEvent(new Event("input")); } }, icon(symbol), el("span", {}, label)))),
      el("p", { class: "ag-tip" }, icon("sparkles"), "Write it as it comes to mind. Enhance turns it into a prompt that the agent can carry out, and shows you what it assumed.")));
  }

  if (saved) connect(); else welcome();
  buttons();
});
