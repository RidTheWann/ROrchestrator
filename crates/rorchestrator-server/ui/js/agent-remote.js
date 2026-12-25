// Remote control: the dialog on this computer, and what a phone does instead of an endless answer.
// The rules are in src/agent/remote.rs; nothing here gives a device a right.
const AgentRemote = (() => {
  "use strict";
  const { $, $$, el, icon, t, api, toast } = RO;
  const skip = { "data-i18n-skip": true }, HOME = "/api/agent/remote", MINUTE = 60e3;
  const post = (path, body = {}) => api(path, { method: "POST", body });
  const nap = (ms) => new Promise((done) => setTimeout(done, ms));

  // ---- on a phone ----
  /**
   * Asks for what is new in a chat, again and again. The server answers as soon as there is something.
   * @param hear (event) @param lost (seconds without the computer, 0 when it is back) @param gone (status)
   */
  function listen(at, client, { hear, lost, gone }) {
    const end = new AbortController();
    let after = 0, since = 0, asking, wake, hidden = 0;
    // A phone that was asleep has lost its connection, and would only notice after a long time.
    const again = () => { asking?.abort(); wake?.(); };
    addEventListener("online", again, { signal: end.signal });
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) hidden = Date.now();
      else if (since || Date.now() - hidden > 15e3) again();
    }, { signal: end.signal });
    (async () => {
      for (let wait = 500; !end.signal.aborted;) {
        asking = new AbortController();
        // Until the next piece arrives, so that a long chat has the time it needs on a slow line.
        let limit;
        const soon = () => { clearTimeout(limit); limit = setTimeout(() => asking.abort(), 45e3); };
        soon();
        try {
          const res = await fetch(`${at}/next?client=${client}&after=${after}${since ? "&now" : ""}`, { credentials: "same-origin", cache: "no-store", signal: asking.signal });
          if (end.signal.aborted) return;
          if (res.status === 401 || res.status === 404) return gone(res.status);
          if (!res.ok) throw new Error(res.status);
          const pieces = res.body.getReader(), letters = new TextDecoder();
          let text = "";
          for (let piece; !(piece = await pieces.read()).done;) { soon(); text += letters.decode(piece.value, { stream: true }); }
          if (end.signal.aborted) return;
          const { seq, events } = JSON.parse(text);
          wait = 500;
          if (since) lost(since = 0);
          // Without this number the next answer is the whole chat, if something does not fit.
          after = 0;
          events.forEach(hear);
          after = seq;
        } catch {
          if (end.signal.aborted) return;
          since ||= Date.now();
          // Once is nothing yet: it is asked again before anybody is told.
          if (wait > 500) lost((Date.now() - since) / 1000);
          await new Promise((done) => { wake = done; setTimeout(done, wait); });
          wake = undefined;
          wait = Math.min(wait * 2, 10e3);
        } finally { clearTimeout(limit); }
      }
    })();
    return { close: () => { end.abort(); asking?.abort(); } };
  }

  /** The folders that have chats already. Resolves to a path, "" for none, or null. */
  function pickFolder(current, folders) {
    return new Promise((resolve) => {
      const done = (path) => { close(); resolve(path); };
      const [box, close] = AgentPanels.dialog("Working folder", "small", el("p", { class: "ag-note" }, "Projects that you have opened on the computer. To add one, choose it there first."),
        el("div", { class: "ag-folders" }, folders.map((f) => el("button", { type: "button", title: f, "aria-pressed": String(f === current), onclick: () => done(f), ...skip }, icon("folder_open"), el("span", skip, AgentList.short(f, folders)))),
          el("button", { type: "button", onclick: () => done("") }, icon("chat"), el("span", {}, "No folder"))));
      box.addEventListener("cancel", () => resolve(null));
    });
  }

  async function leave() {
    if (!await RO.ask({ title: "Disconnect this device?", message: "To connect it again, scan a new code on the computer.", confirm: "Disconnect" })) return;
    try { await post("/api/remote/leave"); location.replace("/remote"); } catch (e) { toast(e.message, false); }
  }

  // ---- on this computer ----
  const point = (symbol, text) => el("li", {}, icon(symbol), el("span", {}, text));

  function drawing({ size, path }) {
    const NS = "http://www.w3.org/2000/svg", svg = document.createElementNS(NS, "svg"), dark = document.createElementNS(NS, "path");
    // Cameras need the light edge.
    svg.setAttribute("viewBox", `-3 -3 ${size + 6} ${size + 6}`);
    svg.setAttribute("role", "img");
    svg.setAttribute("aria-label", t("Code to scan with your phone"));
    dark.setAttribute("d", path);
    svg.append(dark);
    return svg;
  }

  /** How often a way in was opened from this page. */
  let opens = 0;
  /** @param thread the chat that a phone opens first, or "" @param changed (on) */
  async function open(thread, changed) {
    const body = el("div", { class: "ag-remote" });
    const [box, close] = AgentPanels.dialog("Remote control", "small", body);
    let state, code, step = "", trouble = "", adding = false, drawn = "", last = "", round = 0, off = false, tick;
    const { button } = AgentPanels;

    const wrong = (e) => { step = ""; trouble = e; draw(); };
    async function load() {
      const next = await api(HOME);
      // Somebody has just come in: the code is used up.
      if (state && next.devices.some((d) => !state.devices.some((o) => o.id === d.id))) { code = undefined; adding = false; toast("Your device is connected"); }
      state = next;
      changed(state.on);
      // The tunnel has started anew, or is closed: this code leads nowhere now.
      if (code && new URL(code.link).host !== state.address) {
        code = undefined;
        if (state.address && !step) return show().catch(wrong);
      }
      draw();
    }

    async function show() {
      const mine = ++round;
      trouble = "";
      adding = true;
      step = "Making the code…";
      draw();
      for (let tries = 0; ; tries++) {
        try {
          const made = await post(`${HOME}/code`, { thread });
          if (mine !== round) return;
          code = made;
          break;
        } catch (e) {
          if (mine !== round) return;
          // A new address needs a moment until everybody knows it.
          if (e.cause !== 503 || tries >= 14 || !box.isConnected) throw e;
          step = "Waiting for the address to answer…";
          draw();
          await nap(2000);
          if (mine !== round) return;
        }
      }
      step = "";
      draw();
      // Also says to somebody who cannot see it that the code is there.
      $(".ag-scan", body)?.focus();
    }

    async function start() {
      const was = state.on, mine = ++opens;
      let waiting = true;
      trouble = "";
      step = "Opening a way in…";
      draw();
      try {
        const open = !state.address;
        // First, so that the tunnel is closed with it even if somebody leaves this page meanwhile.
        state = await post(HOME, { on: true, opened: open });
        changed(true);
        if (open) {
          (async () => {
            while (waiting && box.isConnected) {
              const { download } = await api("/api/tunnel/status").catch(() => ({}));
              if (!waiting || mine !== opens) return;
              step = download?.downloading ? `${t("Downloading a helper program…")} ${Math.round(download.progress || 0)}%` : "Opening a way in…";
              draw();
              await nap(1000);
            }
          })();
          await post("/api/tunnel/enable").catch(async (e) => {
            if (!was && mine === opens) await post(HOME, { on: false }).catch(() => {});
            throw e.cause === 403 ? e : Object.assign(new Error("The way in could not be opened. This network may block it. Try another network, or use Tailscale."), { more: e.message });
          });
        }
        waiting = false;
        const now = await api(HOME);
        if (mine !== opens) return;
        state = now;
        if (box.isConnected) await show();
      } catch (e) {
        waiting = false;
        // Turned off meanwhile.
        if (mine !== opens) return;
        wrong(e);
        load().catch(() => {});
      }
    }

    async function stop() {
      round++;
      opens++;
      off = true;
      step = "Turning off…";
      draw();
      try {
        // Both at once, so that nothing stays open if this page is left now.
        await Promise.all([state.opened && post("/api/tunnel/disable"), post(HOME, { on: false })]);
        code = undefined;
        adding = false;
        step = trouble = "";
        await load();
      } catch (e) { wrong(e); }
      off = false;
      draw();
    }

    function device(d) {
      const now = Date.now() - d.seen < MINUTE;
      return el("li", skip, icon("devices"),
        el("div", skip, el("strong", skip, d.name), d.lost ? el("small", { class: "bad" }, "The address has changed. Scan a new code with it.") : now ? el("small", { class: "good" }, "Connected") : el("small", {}, el("span", {}, "Last seen"), " ", RO.time(new Date(d.seen).toISOString()))),
        el("button", { type: "button", class: "agent-icon", title: "Disconnect", "aria-label": `${t("Disconnect")}: ${d.name}`, "data-key": `x${d.id}`, onclick: async () => { try { state = await api(`${HOME}/devices/${d.id}`, { method: "DELETE" }); draw(); } catch (e) { toast(e.message, false); } } }, icon("link_off")));
    }

    function parts() {
      if (!state) return [el("div", { class: "skeleton" })];
      const bad = trouble ? el("p", { class: "ag-trouble", role: "alert" }, icon("error"), el("div", {}, el("span", {}, trouble.message), trouble.more ? el("details", {}, el("summary", {}, "Details"), el("span", skip, trouble.more)) : null)) : null;
      const unsafe = () => el("ul", {}, state.left.map((l) => el("li", {}, icon("radio_button_unchecked"), el("a", { href: l.link }, l.text))));
      const busy = step ? el("p", { class: "ag-note-line", role: "status" }, icon("progress_activity", "spin"), el("span", {}, step)) : null;
      if (!state.on) return [
        el("p", { class: "ag-note" }, "Continue the chats of this computer on your phone: follow the agent, answer its questions and give it new work. Everything still runs here."),
        state.left.length
          ? el("div", { class: "ag-first" }, el("strong", {}, "First make this computer safe to reach from outside:"), unsafe())
          : el("ul", { class: "ag-points" }, point("qr_code_scanner", "Your phone gets in with the code on this screen. It sees your chats and their projects, and nothing else of the dashboard."),
            point("shield", "In these chats it can do all that the agent can, also with Full and Ultra access. If it is lost, disconnect it here at once."),
            point("key", "The sign-in page and your API can then be reached from the internet too, behind your password and your API keys."), point("power", "This computer has to stay on and awake."),
            state.address ? null : point("cloud", "The way in is a tunnel of Cloudflare. The first time, a small helper program is downloaded for it.")),
        bad, busy, el("footer", {}, el("span"), state.left.length ? button("Check again", { "data-key": "on", onclick: () => { trouble = ""; load().catch(wrong); } }, "refresh") : button("Turn on", { class: "ag-btn main", disabled: Boolean(step), "data-key": "on", onclick: start }, "devices"))];
      const old = code && code.until < Date.now(), scan = adding || !state.devices.length;
      return [
        state.left.length ? el("div", { class: "ag-first", role: "alert" }, el("strong", {}, "This computer is not safe to reach from outside any more. Change this, or turn Remote control off:"), unsafe()) : null,
        scan && code ? el("div", { class: `ag-scan ${old ? "old" : ""}`, tabindex: "-1", "data-key": "scan" }, drawing(code.qr), old ? button("Show a new code", { class: "ag-btn main", "data-key": "new", onclick: () => show().catch(wrong) }, "refresh") : null) : null,
        scan && code && !old ? el("ol", {}, el("li", {}, "Scan this code with the camera of your phone."), el("li", {}, "Open the page and tap “Connect”.")) : null,
        scan && code && !old ? el("p", { class: "ag-note" }, el("span", {}, "The code works once, for five minutes. Show it to nobody else."), " ", el("span", {}, "It leads to"), " ", el("b", skip, state.address), ". ", el("button", { type: "button", class: "ag-more", "data-copy": code.link }, "Copy the link")) : null,
        !state.address && !step && !bad ? el("p", { class: "ag-trouble" }, icon("wifi_off"), el("span", {}, "The way in is closed, so no device can reach this computer.")) : null,
        bad, busy,
        state.devices.length ? el("ul", { class: "ag-devices", "aria-label": "Connected devices" }, state.devices.map(device)) : null,
        !step && !state.address ? button("Open it again", { class: "ag-btn main", "data-key": "on", onclick: start }, "refresh") : null,
        !step && state.address && !(scan && code) ? button(state.devices.length ? "Connect another device" : "Show the code", { class: `ag-btn ${state.devices.length ? "" : "main"}`, "data-key": "more", onclick: () => show().catch(wrong) }, "qr_code_scanner") : null,
        state.steady ? null : el("p", { class: "ag-note" }, "The address changes when the tunnel starts anew, for example after a restart. Then scan a new code. With Tailscale it stays the same: turn that on under Address and keys."),
        el("footer", {}, button("Turn off", { "data-key": "off", disabled: off, onclick: stop }, "power_off"), button("Done", { class: "ag-btn main", "data-key": "done", onclick: close }))];
    }
    /** Only what has changed is drawn again, so that nobody loses the button they are on. */
    function draw() {
      if (!box.isConnected) return;
      const seen = state?.devices.map((d) => Date.now() - d.seen < MINUTE);
      const key = JSON.stringify([state && { ...state, devices: state.devices.map((d) => ({ ...d, seen: 0 })) }, seen, code?.link, code && code.until < Date.now(), step, trouble?.message, adding, off]);
      if (key === drawn) return;
      drawn = key;
      const at = document.activeElement, ours = !at || at === document.body || body.contains(at);
      last = body.contains(at) && at.dataset.key || last;
      body.replaceChildren(...parts().filter(Boolean));
      if (ours && last) $(`[data-key="${last}"]`, body)?.focus();
    }

    draw();
    const look = async () => {
      if (!box.isConnected) return clearInterval(tick);
      if (!step && !document.hidden) await load().catch(() => {});
      else draw();
    };
    tick = setInterval(look, 2500);
    try {
      await load();
      if (state.on && state.address && state.devices.every((d) => d.lost)) await show();
    } catch (e) { wrong(e); }
  }

  // ---- the page that the code leads to ----
  RO.on("[data-remote]", (page) => {
    const [code, thread = ""] = location.hash.slice(1).split(".");
    // It is in no history and in no picture of the address bar.
    history.replaceState(null, "", "/remote");
    if (!code) return page.dataset.paired !== undefined && location.replace("/dashboard/agent");
    for (const n of $$("[data-none]", page)) n.hidden = true;
    for (const n of $$("[data-code]", page)) n.hidden = false;
    const form = $("form", page), name = $("input", form), alert = $("[role=alert]", form), agent = navigator.userAgent;
    name.value = /iPhone/.test(agent) ? "iPhone" : /iPad/.test(agent) ? "iPad" : /Android/.test(agent) ? "Android" : /Windows/.test(agent) ? "Windows" : /Mac/.test(agent) ? "Mac" : t("Phone");
    form.addEventListener("submit", async (e) => {
      e.preventDefault();
      const send = $("button", form);
      send.disabled = true;
      alert.hidden = true;
      try {
        await post("/api/remote/pair", { code, name: name.value });
        location.replace(`/dashboard/agent${/^[0-9a-f-]{36}$/.test(thread) ? `?thread=${thread}` : ""}`);
      } catch (error) {
        alert.textContent = t(error.message);
        alert.hidden = send.disabled = false;
      }
    });
  });

  return { listen, pickFolder, leave, open };
})();
