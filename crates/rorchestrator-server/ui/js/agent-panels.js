// The parts of Agent Chat besides the page itself: one card for each step of the agent,
// and the dialogs for the folder and for what is installed.
const AgentPanels = (() => {
  "use strict";
  const { $, $$, el, icon, t, count, api, toast } = RO;
  const skip = { "data-i18n-skip": true };
  const button = (label, attrs = {}, symbol) => el("button", { type: "button", class: "ag-btn", ...attrs }, symbol ? icon(symbol) : null, label);

  function diff(d) {
    const box = el("div", { class: "ag-diff", tabindex: "0", ...skip });
    for (const h of d.hunks || []) {
      let a = h.a, b = h.b;
      if (box.childElementCount) box.append(el("div", { class: "gap", ...skip }, "⋯"));
      for (const line of h.lines) {
        const mark = line[0];
        box.append(el("div", { class: mark === "+" ? "add" : mark === "-" ? "del" : "", ...skip },
          el("i", skip, mark === "+" ? "" : String(a)), el("i", skip, mark === "-" ? "" : String(b)), el("b", skip, mark), el("code", {}, line.slice(1) || " ")));
        if (mark !== "+") a++;
        if (mark !== "-") b++;
      }
    }
    if (d.cut) box.append(el("div", { class: "gap" }, "More changes are not shown"));
    return box;
  }

  const stats = (d) => el("span", { class: "ag-stats", ...skip }, el("ins", skip, `+${d.add}`), " ", el("del", skip, `−${d.del}`));

  /** Icon, what was done, and to what. */
  function headline(item) {
    const a = item.args || {}, now = item.state === "running" || item.state === "waiting";
    switch (item.name) {
      case "read_file": return ["article", now ? "Reading" : "Read", a.path + (a.offset ? `:${a.offset}` : "")];
      case "find_files": return ["folder_open", now ? "Listing files" : "Listed files", a.pattern || ""];
      case "search": return ["search", now ? "Searching" : "Searched", a.pattern];
      case "web_search": return ["travel_explore", now ? "Searching the web" : "Searched the web", a.query];
      case "read_page": return ["public", now ? "Reading a page" : "Read a page", a.url];
      case "edit_file": return ["edit", now ? "Editing" : "Edited", a.path];
      case "write_file": return ["edit", now ? "Writing" : (item.output || "").startsWith("Created") ? "Created" : "Wrote", a.path];
      case "run_command": return ["terminal", a.why || (now ? "Running" : "Ran"), a.command];
      case "command_output": return ["terminal", a.stop ? "Stopped a command" : "Checked a command", a.id];
      case "shell_guide": return ["terminal", now ? "Looking up commands" : "Looked up commands", a.topic];
      case "use_skill": return ["sparkles", now ? "Loading skill" : "Used skill", a.name];
      case "ask_user": return ["help", "Question", ""];
      case "delegate": return ["group", now ? "The team is working on" : "The team worked on", (item.team || []).map((p) => p.title).join(" · ")];
      default: return ["extension", item.server || "Tool", item.tool || item.name];
    }
  }

  /** Characters that show nothing, or turn the text around them, can make a command look like another one. */
  const plainly = (text) => String(text ?? "").replace(/[\u0000-\u0008\u000B-\u001F\u007F-\u009F\u00AD\u034F\u061C\u115F\u1160\u17B4\u17B5\u180B-\u180E\u200B-\u200F\u2028-\u202E\u2060-\u206F\u2800\u3164\uFE00-\uFE0F\uFEFF\uFFA0\uFFF9-\uFFFB]|\uDB40[\uDC00-\uDFFF]/g,
    (c) => `<U+${c.codePointAt(0).toString(16).toUpperCase().padStart(4, "0")}>`);

  /** What a step waits for: the tool, the command, the file or the question. The server says the same in `asked`. */
  const asked = (item) => plainly(item.tool || item.args?.command || item.args?.path || item.args?.url || item.args?.query || item.args?.question || item.name).slice(0, 200);

  const ended = (part) => part.state === "done" || part.state === "failed";

  /** What happens now, in a few words. */
  function doing(items) {
    const item = items.findLast((i) => i.state === "waiting") || items.findLast((i) => i.state === "running") || items.at(-1);
    if (item?.state === "waiting") return t(item.name === "ask_user" ? "Waiting for your answer" : "Waiting for your OK");
    if (item?.type === "note" && item.state === "running") return t(item.text);
    if (item?.type === "tool" && item.state === "running") {
      const [, verb, target] = headline(item), command = item.name === "run_command";
      if (command) return t("Running #").replace("#", () => target);
      if (item.team) return `${t("The team is working")} ${item.team.filter((p) => ended(p)).length}/${item.team.length}`;
      return `${item.server ? verb : t(verb)} ${item.server ? target : String(target).split(/[\\/]/).pop()}`.trim();
    }
    return t(item?.type === "text" ? "Writing" : "Thinking");
  }

  /** What was done, counted: "read 4 files, changed 1 file, 1 failed". */
  function words(items) {
    const read = new Set(), changed = new Set(), n = { searched: 0, ran: 0, began: 0, team: 0, used: 0, failed: 0, denied: 0 };
    for (const i of items) {
      if (i.type !== "tool" || i.state === "running" || i.state === "waiting") continue;
      if (i.state === "denied") { n.denied++; continue; }
      if (i.state === "failed") n.failed++;
      if (i.name === "read_file") read.add(i.args?.path);
      else if (i.name === "search" || i.name === "find_files") n.searched++;
      else if (i.name === "edit_file" || i.name === "write_file") { if (i.state === "done") changed.add(i.args?.path); }
      else if (i.name === "run_command") n[i.args?.background ? "began" : "ran"]++;
      else if (i.team) n.team += i.team.length;
      else if (!["command_output", "ask_user"].includes(i.name)) n.used++;
    }
    return [["read 1 file", "read # files", read.size], ["searched once", "searched # times", n.searched], ["changed 1 file", "changed # files", changed.size],
      ["ran 1 command", "ran # commands", n.ran], ["started 1 command in the background", "started # commands in the background", n.began],
      ["gave 1 part to the team", "gave # parts to the team", n.team], ["used 1 tool", "used # tools", n.used], ["1 failed", "# failed", n.failed], ["1 was not run", "# were not run", n.denied],
    ].filter((p) => p[2]).map((p) => count(...p)).join(", ");
  }

  const MARK = { done: "check", failed: "error", denied: "close", stopped: "stop" };

  const WANTS = { read_file: "Wants to read", edit_file: "Wants to edit", write_file: "Wants to write", run_command: "Wants to run a command", ask_user: "Question", web_search: "Wants to search the web", read_page: "Wants to read a web page" };

  /** @param act (decision, text, more) sends the answer of the user. */
  function tool(item, act, open) {
    let [symbol, verb, target] = headline(item);
    const waiting = item.state === "waiting", running = item.state === "running";
    // The command stands below, whole.
    if (waiting) [verb, target] = [WANTS[item.name] || "Wants to use a tool", item.name === "run_command" ? "" : item.server ? `${item.server}: ${item.tool}` : target];
    target = plainly(target);
    const body = el("div", { class: "ag-body" });
    if (item.name === "run_command") {
      // Why it asks is what the agent says, and not a promise.
      if (waiting && item.args.why) body.append(el("p", { class: "ag-note ag-says" }, "The agent says:", el("q", skip, plainly(item.args.why))));
      if (item.unfit) body.append(el("p", { class: "ag-note" }, "This command cannot work in the shell of this computer. The agent was told how to write it, and nothing was run."));
      body.append(el("pre", { class: "ag-term", tabindex: "0" }, el("span", { class: "cmd", ...skip }, plainly(item.args.command)), item.output ? `\n${item.output}` : ""));
    } else if (item.team) {
      body.append(team(item));
    } else if (item.name === "ask_user") {
      body.append(el("p", { class: "ag-question", ...skip }, item.args.question || ""));
      if (item.output) body.append(el("p", { class: "ag-answer", ...skip }, item.output));
    } else {
      if (item.server && Object.keys(item.args || {}).length) body.append(el("pre", { class: "ag-term", tabindex: "0", ...skip }, plainly(JSON.stringify(item.args, null, 2))));
      if (item.diff) body.append(diff(item.diff));
      const plain = item.output && !(item.diff && item.state === "done");
      if (plain) body.append(el("pre", { class: "ag-term", tabindex: "0", ...skip }, item.output));
    }
    for (const src of item.images || []) body.append(el("img", { src, alt: "Picture from a tool", class: "ag-shot" }));

    if (waiting && item.name === "ask_user") {
      const text = el("input", { type: "text", placeholder: "Your answer", "aria-label": "Your answer" });
      const send = () => text.value.trim() && act("answer", text.value.trim());
      text.addEventListener("keydown", (e) => { if (e.key === "Enter" && !e.isComposing) { e.preventDefault(); send(); } });
      body.append(el("div", { class: "ag-options" }, (item.args.options || []).slice(0, 4).map((o) => button(o, { ...skip, onclick: () => act("answer", o) }))),
        el("div", { class: "ag-say" }, text, button("Send", { class: "ag-btn main", onclick: send })));
    } else if (waiting) {
      const text = el("input", { type: "text", placeholder: "Or say what to do instead", "aria-label": "Or say what to do instead" });
      text.addEventListener("keydown", (e) => { if (e.key === "Enter" && !e.isComposing) { e.preventDefault(); act("deny", text.value.trim()); } });
      body.append(item.why ? el("p", { class: "ag-why" }, icon("warning"), item.why) : "",
        el("div", { class: "ag-say" },
          button("Allow", { class: "ag-btn main", onclick: () => act("once") }),
          item.always ? button(item.name.endsWith("_file") && item.name !== "read_file" ? "Allow all edits" : "Allow in this chat", { onclick: () => act("always") }) : null,
          button("Deny", { onclick: () => act("deny", text.value.trim()) }), text));
    }
    if (item.background) body.append(el("div", { class: "ag-say" }, el("span", { class: "busy" }), el("small", {}, "Runs in the background"), button("Stop", { onclick: () => act("end", "", { background: item.background }) }, "stop")));

    const state = running ? icon("progress_activity", "spin") : waiting ? el("em", {}, item.name === "ask_user" ? "Needs your answer" : "Needs your OK") : item.unfit ? el("small", {}, "Not run") : MARK[item.state] ? icon(MARK[item.state], `is-${item.state}`) : null;
    const time = took(item.ms);
    const node = el("details", { class: "ag-tool", "data-state": item.state, "data-name": item.name },
      el("summary", {}, icon(symbol), el("span", { class: "what", ...(!waiting && (item.server || (item.name === "run_command" && item.args.why)) ? skip : {}) }, verb), target ? el("code", { title: target }, target) : null, item.diff ? stats(item.diff) : null, el("span", { class: "end" }, time, state)),
      body);
    node.open = open ?? (waiting || Boolean(item.diff) || item.name === "ask_user" || Boolean(item.images?.length) || (running && (item.name === "run_command" || Boolean(item.team))));
    if (!body.childNodes.length) node.classList.add("bare");
    return node;
  }

  /** Parts whose details the user has opened. A step is drawn again whenever something happens. */
  const opened = new Set();

  /** Who does what: a line for each part, with what was asked and reported inside. */
  function team(item) {
    return el("ul", { class: "ag-team" }, item.team.map((part, n) => {
      // Nobody works any more when the step itself has ended.
      const state = ended(part) || item.state === "running" ? part.state : "stopped", key = `${item.id}:${n}`;
      const now = state === "running" && part.doing ? headline({ ...part.doing, state }) : null;
      const node = el("details", { "data-state": state },
        el("summary", {}, state === "running" ? icon("progress_activity", "spin") : icon({ waiting: "schedule", stopped: "stop" }[state] || MARK[state], `is-${state}`),
          el("b", skip, part.title), el("small", { class: "who", ...skip }, part.by || part.worker),
          el("span", { class: "end" }, now ? el("small", {}, el("span", {}, now[1]), " ", el("code", skip, String(now[2] ?? "").split(/[\\/]/).pop())) : el("small", {}, { waiting: "Waiting", stopped: "Stopped", failed: "Failed" }[state] || ""), took(part.ms))),
        el("h5", {}, "Task"), el("p", skip, part.task),
        part.report ? [el("h5", {}, state === "failed" ? "What went wrong" : "Report"), el("pre", { class: "ag-term", tabindex: "0", ...skip }, part.report)] : null);
      node.open = opened.has(key);
      node.addEventListener("toggle", () => { opened[node.open ? "add" : "delete"](key); });
      return el("li", {}, node);
    }));
  }

  function plan(item) {
    const done = item.steps.filter((s) => s.status === "done").length;
    return el("section", { class: "ag-plan" },
      el("header", {}, icon("checklist"), el("strong", {}, "Plan"), el("small", skip, `${done}/${item.steps.length}`)),
      el("ol", {}, item.steps.map((s) => el("li", { "data-status": s.status, ...skip }, s.status === "done" ? icon("check") : el("i"), el("span", skip, s.text)))));
  }

  // ---- dialogs ----

  function dialog(title, className, ...children) {
    const close = () => { box.close(); box.remove(); };
    const box = el("dialog", { class: `picker lg-surface ag-dialog ${className}`, "aria-label": title },
      el("header", {}, el("h3", {}, title), el("button", { type: "button", class: "icon", "aria-label": "Close", onclick: () => box.dispatchEvent(new Event("cancel")) }, icon("close"))), ...children);
    box.addEventListener("cancel", (e) => { e.preventDefault(); close(); });
    box.addEventListener("click", (e) => { if (e.target === box) box.dispatchEvent(new Event("cancel")); });
    document.body.append(box);
    box.showModal();
    return [box, close];
  }

  /** Resolves to a path, "" for none, or null. */
  function pickFolder(current) {
    return new Promise((resolve) => {
      const list = el("div", { class: "ag-folders" }), places = el("nav", { class: "ag-places", "aria-label": "Places" }), where = el("input", { type: "text", class: "ag-path", "aria-label": "Folder path", spellcheck: "false" });
      const use = button("Use this folder", { class: "ag-btn main" }), make = button("New folder", {}, "add"), none = button("No folder");
      let here = "";
      const [box, close] = dialog("Working folder", "wide", el("p", { class: "ag-note" }, "The agent reads and changes files only in this folder. Commands start here."),
        where, el("div", { class: "ag-split" }, places, list), el("footer", {}, make, current ? none : null, use));
      const done = (v) => { close(); resolve(v); };
      box.addEventListener("cancel", () => resolve(null));
      const row = (name, path, symbol, extra) => el("button", { type: "button", onclick: () => show(path) }, icon(symbol), el("span", skip, name), extra);
      async function show(path) {
        let data;
        try { data = await api(`/api/agent/folders?path=${encodeURIComponent(path)}`); } catch (e) { toast(e.message, false); return false; }
        here = data.path;
        where.value = here;
        use.disabled = !data.usable;
        use.title = data.usable ? "" : t("Choose a project folder, not a whole disk or your home folder");
        places.replaceChildren(...(data.recent.length ? [el("h4", {}, "Recent"), ...data.recent.map((p) => el("button", { type: "button", title: p, onclick: () => done(p), ...skip }, icon("history"), el("span", skip, p.split(/[\\/]/).pop())))] : []),
          el("h4", {}, "Places"), ...data.places.map((p) => row(p.name, p.path, "folder_open")));
        list.replaceChildren(...(data.parent ? [row("..", data.parent, "arrow_upward")] : []),
          ...data.folders.map((f) => row(f.name, f.path, "folder_open", f.git ? el("small", skip, "git") : null)));
        if (!data.folders.length) list.append(el("p", {}, "No folders in here"));
        list.scrollTop = 0;
        return data.usable;
      }
      // A path that was typed counts, not the folder that was open before.
      where.addEventListener("input", () => { use.disabled = !where.value.trim(); });
      where.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); show(where.value.trim()); } });
      use.addEventListener("click", async () => {
        const typed = where.value.trim();
        if (typed === here || await show(typed)) done(here);
      });
      none.addEventListener("click", () => done(""));
      make.addEventListener("click", () => {
        const name = el("input", { type: "text", placeholder: "Name of the new folder", "aria-label": "Name of the new folder" });
        const create = async () => {
          try { done((await api("/api/agent/folders", { method: "POST", body: { path: here, name: name.value } })).path); } catch (e) { toast(e.message, false); }
        };
        name.addEventListener("keydown", (e) => { if (e.key === "Enter") { e.preventDefault(); create(); } });
        make.replaceWith(el("div", { class: "ag-say" }, name, button("Create", { onclick: create })));
        name.focus();
      });
      show(current || "");
    });
  }

  const STATE = { off: "Off", starting: "Starting…", ready: "Connected", failed: "Failed" };

  /** Skills, MCP servers and plugins of all agents on this computer. */
  function extensions(folder, changed) {
    const search = el("input", { type: "search", class: "lg-inset", placeholder: "Search", "aria-label": "Search" });
    const tabs = el("div", { class: "ag-tabs", role: "tablist" }), list = el("div", { class: "ag-ext" }), note = el("p", { class: "ag-note" });
    const [box] = dialog("Skills, MCP servers and plugins", "wide", note, tabs, search, list);
    const TABS = [["skills", "Skills"], ["servers", "MCP servers"], ["plugins", "Plugins"]];
    const NOTES = {
      skills: "Found in the agents on this computer. The model picks a skill when it fits, or you call one with /.",
      servers: "A server that you switch on starts on this computer with your rights. Its tools ask before they run.",
      plugins: "A plugin brings skills, commands and MCP servers. Its hooks are not run here.",
    };
    let data, tab = "skills", timer;
    const load = async () => {
      data = await api(`/api/agent/extensions?folder=${encodeURIComponent(folder || "")}`);
      draw();
      clearTimeout(timer);
      if (box.isConnected && data.servers.some((s) => s.status.state === "starting")) timer = setTimeout(() => load().catch(() => {}), 1200);
    };
    const flip = async (kind, entry, on) => {
      if (kind === "servers" && on && !await RO.ask({ title: `${t("Start")} ${entry.name}?`, message: `${t("This runs on your computer or sends requests to:")}\n${entry.what}`, confirm: "Start", danger: false })) return draw();
      try {
        await api("/api/agent/extensions", { method: "POST", body: { kind, id: entry.id, on, folder } });
        await new Promise((r) => setTimeout(r, kind === "servers" && on ? 250 : 0));
      } catch (e) { toast(e.message, false); }
      await load().catch((e) => toast(e.message, false));
      changed();
    };
    function row(kind, e) {
      const about = [];
      if (e.description) about.push(el("p", skip, e.description));
      if (kind === "servers") {
        about.push(el("p", skip, el("code", {}, e.what)));
        const s = e.status;
        if (e.missing.length) about.push(el("p", { class: "bad" }, "Needs a value for", el("b", skip, ` ${e.missing.join(", ")}`)));
        if (s.state === "failed") about.push(el("p", { class: "bad", ...skip }, s.error));
        if (s.state === "ready") about.push(el("details", {}, el("summary", {}, el("span", skip, `${s.tools.length} `), "tools"), el("p", skip, s.tools.join(", "))));
      }
      if (kind === "plugins") about.push(el("p", skip, [[e.skills, "skills"], [e.commands, "commands"], [e.servers, "MCP servers"]].filter((x) => x[0]).map(([n, w]) => `${n} ${t(w)}`).join(" · ")));
      const on = el("button", { type: "button", role: "switch", "aria-checked": String(e.on), "aria-label": e.name, disabled: kind === "servers" && !e.usable, onclick: () => flip(kind, e, !e.on), ...skip });
      return el("article", {}, el("div", {}, el("h4", skip, e.name, e.version ? el("small", skip, ` ${e.version}`) : null),
        el("div", { class: "ag-tags" }, e.sources.map((s) => el("span", { class: "tag", ...skip }, s)), e.project ? el("span", { class: "tag" }, "This project") : null,
          e.plugin ? el("span", { class: "tag", ...skip }, e.plugin) : null, kind === "servers" && (e.on || e.status.state !== "off") ? el("span", { class: `tag s-${e.status.state}` }, STATE[e.status.state]) : null, kind === "skills" && !e.auto ? el("span", { class: "tag" }, "Only by name") : null),
        ...about), on);
    }
    function draw() {
      tabs.replaceChildren(...TABS.map(([key, label]) => el("button", { type: "button", role: "tab", "aria-selected": String(key === tab), onclick: () => { tab = key; draw(); } }, label, el("small", skip, ` ${data[key].length}`))));
      note.textContent = t(NOTES[tab]);
      const text = search.value.trim().toLowerCase();
      const found = data[tab].filter((e) => `${e.name} ${e.description || ""} ${e.sources.join(" ")} ${e.what || ""}`.toLowerCase().includes(text));
      const top = list.scrollTop;
      list.replaceChildren(...found.map((e) => row(tab, e)));
      if (!found.length) list.append(el("p", {}, data[tab].length ? "Nothing found" : "Nothing is installed. Add it in Claude Code, Codex, Gemini CLI, Cursor, OpenCode or another agent, and it appears here."));
      list.scrollTop = top;
    }
    search.addEventListener("input", draw);
    list.append(el("div", { class: "skeleton" }), el("div", { class: "skeleton" }));
    load().catch((e) => { list.replaceChildren(el("p", { class: "bad" }, e.message)); });
  }

  const took = (ms) => (ms > 2000 ? el("small", skip, ms > 60000 ? `${Math.floor(ms / 60000)}m ${Math.round(ms / 1000) % 60}s` : `${Math.round(ms / 1000)}s`) : null);

  /** Tokens in few characters. */
  const short = (x) => (x >= 1e6 ? `${(x / 1e6).toFixed(1).replace(".0", "")}M` : x >= 1000 ? `${Math.round(x / 1000)}k` : String(Math.round(x)));

  /** What fills the context of a chat. `summarize`: null while the agent works. */
  function context(n, summarize) {
    const kinds = [["chat", "Conversation"], ["results", "Results of tools"], ["instructions", "Instructions"], ["project", "Rules of the project"], ["tools", "Tools"]].filter(([k]) => n.parts?.[k]);
    const make = button("Summarize", { class: "ag-btn main", disabled: !summarize, onclick: () => { close(); summarize(); } }, "compress");
    const row = (kind, label, tokens) => [el("dt", kind ? { "data-kind": kind } : {}, label), el("dd", skip, short(tokens))];
    const [, close] = dialog("What fills the context", "small",
      el("p", { class: "ag-room" }, el("b", skip, short(n.context)), " ", el("span", skip, `/ ${short(n.window)} · ${Math.round(Math.min(1, n.context / n.window) * 100)}%`)),
      el("div", { class: "ag-fill", "aria-hidden": "true" }, kinds.map(([k]) => el("i", { "data-kind": k, style: `width:${n.parts[k] / n.window * 100}%` }))),
      el("dl", { class: "ag-keys ag-kinds" }, kinds.flatMap(([k, label]) => row(k, label, n.parts[k])), row("", "Still free", Math.max(0, n.window - n.context))),
      n.by && n.by !== n.model ? el("p", { class: "ag-note" }, el("span", {}, "Answered by"), " ", el("span", skip, n.by)) : null,
      el("p", { class: "ag-note" }, n.room ? el("span", skip, t("At # the oldest results are removed, and if that is not enough, the earlier conversation is summarized. The latest steps stay.").replace("#", short(n.room))) : null),
      el("footer", {}, el("span", { class: "ag-note" }, summarize ? "" : "Wait until the agent has finished"), make));
  }

  /** The keys, for people who like to stay on them. */
  function shortcuts(commands = []) {
    const mac = /Mac|iPhone|iPad/.test(navigator.platform), ctrl = mac ? "⌘" : "Ctrl", shift = mac ? "⇧" : "Shift", alt = mac ? "⌥" : "Alt";
    const all = [["New chat", ctrl, shift, "O"], ["Search chats", ctrl, "K"], ["Chat above or below", alt, "↑ ↓"], ["Rename a chat", "F2"], ["Show or hide the chats", ctrl, "B"], ["Enhance prompt", ctrl, shift, "E"],
      ["New line", shift, "Enter"], ["Edit your last message", "↑"], ["Commands and skills", "/"], ["Name a file", "@"], ["Stop the agent", "Esc"], ["Keyboard shortcuts", ctrl, "/"]];
    dialog(commands.length ? "Commands and keys" : "Keyboard shortcuts", "small",
      commands.length ? el("dl", { class: "ag-keys ag-commands" }, commands.flatMap(([name, about]) => [el("dt", {}, about), el("dd", skip, el("kbd", skip, `/${name}`))])) : null, el("dl", { class: "ag-keys" }, all.flatMap(([label, ...keys]) => [el("dt", {}, label), el("dd", skip, keys.map((k) => el("kbd", skip, k)))])));
  }

  return { headline, asked, doing, words, tool, plan, stats, button, pickFolder, extensions, dialog, context, short, shortcuts };
})();
