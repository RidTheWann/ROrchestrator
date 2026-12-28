// Talking in Agent Chat: dictation, reading out, and calls. The microphone is on only after a click
// and only while this shows it. What is said goes to the speech model that the user chose
// (src/agent/voice.rs); a yes to a step of the agent is never taken from it.
const AgentVoice = (() => {
  "use strict";
  const { el, icon, t, api, toast } = RO;
  const skip = { "data-i18n-skip": true };
  const store = {
    get: (k) => { try { return localStorage.getItem(`agent-${k}`) || ""; } catch { return ""; } },
    set: (k, v) => { try { localStorage.setItem(`agent-${k}`, v); } catch { /* not remembered */ } },
  };
  /** Samples in a second, and in one look at the loudness. */
  const RATE = 16000, FRAME = 480, SECOND = RATE / FRAME;
  /** Some services take no more than two minutes. */
  const LONGEST = 110, QUIET_CALL = 5 * 60 * 1000;

  // ---- the microphone ----
  /** Of the same version as this script (ui/listen.js). */
  const TAP = `/ui/listen.js${new URL(document.currentScript.src).search}`;

  /** Calls `take` with 30 ms of sound at a time. Resolves to a function that turns the microphone off. */
  async function listen(take, lost) {
    // macOS ends a program that asks without having announced it. If ours did, foreign pages in the
    // small browser could listen too, so there it stays with the browser of the user.
    const mac = window.roWindow && /Mac/.test(navigator.platform);
    if (mac || !navigator.mediaDevices?.getUserMedia || !window.AudioWorkletNode) throw new Error(t(window.roWindow ? "The microphone does not work in this window. Open the dashboard in your browser." : "The microphone only works on this computer or over HTTPS."));
    let stream;
    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true, channelCount: 1 } });
    } catch (e) {
      throw new Error(t(e.name === "NotFoundError" ? "No microphone was found." : "The microphone was not allowed. Allow it in the settings of the browser for this page."));
    }
    const sound = new AudioContext();
    const off = () => { stream.getTracks().forEach((track) => track.stop()); if (sound.state !== "closed") sound.close(); };
    try { await sound.audioWorklet.addModule(TAP); await sound.resume(); } catch (e) { off(); throw e; }
    const tap = new AudioWorkletNode(sound, "tap", { numberOfOutputs: 0 }), step = sound.sampleRate / RATE;
    // Each new sample is the mean of the old ones that it stands for.
    let sum = 0, n = 0, place = 0, frame = new Float32Array(FRAME), full = 0;
    tap.port.onmessage = ({ data }) => {
      for (const s of data) {
        sum += s; n++; place++;
        if (place < step) continue;
        place -= step;
        frame[full++] = sum / n;
        sum = n = 0;
        if (full === FRAME) { take(frame); frame = new Float32Array(FRAME); full = 0; }
      }
    };
    sound.createMediaStreamSource(stream).connect(tap);
    stream.getAudioTracks()[0].addEventListener("ended", () => lost());
    return off;
  }
  const loud = (frame) => Math.sqrt(frame.reduce((sum, s) => sum + s * s, 0) / frame.length);

  /** The frames as a WAV file, which every service reads. */
  function wav(frames) {
    const size = frames.length * FRAME * 2, view = new DataView(new ArrayBuffer(44 + size));
    const word = (at, text) => [...text].forEach((c, i) => view.setUint8(at + i, c.charCodeAt(0)));
    word(0, "RIFF"); view.setUint32(4, 36 + size, true); word(8, "WAVEfmt "); view.setUint32(16, 16, true); view.setUint16(20, 1, true); view.setUint16(22, 1, true);
    view.setUint32(24, RATE, true); view.setUint32(28, RATE * 2, true); view.setUint16(32, 2, true); view.setUint16(34, 16, true); word(36, "data"); view.setUint32(40, size, true);
    let at = 44;
    for (const frame of frames) for (const s of frame) { view.setInt16(at, Math.max(-1, Math.min(1, s)) * 32767, true); at += 2; }
    return new Blob([view], { type: "audio/wav" });
  }

  /** Finds where somebody speaks. `strict`: the computer speaks itself, so only what is clearly louder counts. */
  function ear({ strict, begins, says }) {
    let floor = 0.004, before = [], said = null, over = 0, under = 0;
    const take = (frame) => {
      const now = loud(frame), hard = strict(), needs = Math.max(hard ? 0.03 : 0.012, floor * (hard ? 5 : 3));
      if (!said) {
        before.push(frame);
        if (before.length > 12) before.shift();
        over = now > needs ? over + 1 : 0;
        if (!over) floor = floor * 0.95 + Math.min(now, 0.05) * 0.05;
        if (over >= (hard ? 9 : 4)) { said = before; before = []; under = 0; begins(); }
        return now;
      }
      said.push(frame);
      under = now > needs * 0.6 ? 0 : under + 1;
      if (under > 0.9 * SECOND || said.length > LONGEST * SECOND) { says(said); said = null; over = 0; }
      return now;
    };
    /** What was begun is not finished: the microphone was muted. */
    take.drop = () => { said = null; before = []; over = 0; };
    return take;
  }

  // ---- models ----
  let known;
  const models = () => (known ??= api(`/api/agent/voice?lang=${encodeURIComponent(document.documentElement.lang)}`).catch((e) => { known = undefined; throw e; }));
  /** The model for `what`: the chosen one, if it is still there, or the first. */
  async function model(what) {
    const all = (await models())[what], last = store.get(what);
    return (all.find((m) => m.id === last) || all[0])?.id;
  }
  async function hear(frames, keyId) {
    const which = await model("hear");
    const res = await fetch(`/api/agent/voice/hear?model=${encodeURIComponent(which)}&keyId=${encodeURIComponent(keyId)}`, { method: "POST", headers: { "Content-Type": "audio/wav" }, body: wav(frames) });
    const got = await res.json().catch(() => ({}));
    if (!res.ok) throw new Error(got.error?.message || got.error || `HTTP ${res.status}`);
    return got.text;
  }
  /** Whether there is a model that listens. Otherwise says how to get one. */
  async function able() {
    try { if (await model("hear")) return true; } catch (e) { toast(e.message, false); return false; }
    known = undefined;
    const [, close] = AgentPanels.dialog("Connect a service that listens", "small",
      el("p", { class: "ag-note" }, "To write down what you say, ROrchestrator needs an account of a service that understands speech, such as Groq, Gemini, OpenAI or Deepgram. Some of them have a free plan."),
      el("footer", {}, AgentPanels.button("Cancel", { onclick: () => close() }), el("a", { class: "ag-btn main", href: "/dashboard/media-providers/stt" }, "Show the services")));
    return false;
  }

  /** Which model listens, and which voice reads out. */
  async function choose(keyId) {
    let all;
    known = undefined;
    try { all = await models(); } catch (e) { return toast(e.message, false); }
    const field = (label, what, none) => {
      const list = el("select", { ...skip, onchange: () => store.set(what, list.value) }, all[what].map((m) => el("option", { value: m.id }, m.name)));
      const last = store.get(what);
      if (all[what].some((m) => m.id === last)) list.value = last;
      return el("label", { class: "ag-field" }, el("span", {}, label), all[what].length ? list : el("small", {}, none));
    };
    const voice = reader({ keyId, over: () => {} });
    const [box] = AgentPanels.dialog("Voice", "small",
      field("Writes down what you say", "hear", "No connected service understands speech yet."), field("Reads out answers", "speak", "No voice was found."),
      el("p", { class: "ag-note" }, "Recordings and the text that is read out go to the services chosen here and count towards their limits. The voices in your language at the top of the list are those of Microsoft Edge and need no account."),
      el("footer", {}, el("a", { class: "ag-btn", href: "/dashboard/media-providers/stt" }, "Show the services"), AgentPanels.button("Try the voice", { class: "ag-btn main", onclick: () => { voice.stop(); voice.say(t("Hello! This is how your answers sound.")); } }, "volume_up")));
    new MutationObserver((_, me) => { if (!box.isConnected) { voice.stop(); me.disconnect(); } }).observe(document.body, { childList: true });
  }

  // ---- reading out ----
  /** What can be said of an answer: no code, tables, addresses or signs. */
  const plain = (text) => text.replace(/```[\s\S]*?(```|$)/g, "\n").replace(/^\s*\|.*$/gm, "").replace(/!\[[^\]]*\]\([^)]*\)/g, "").replace(/\[([^\]]+)\]\([^)]*\)/g, "$1")
    .replace(/https?:\/\/\S+/g, "").replace(/^\s*(#+|[-*+>]|\d+[.)])\s+/gm, "").replace(/(\*\*|__|`|~~)/g, "").replace(/[ \t]+/g, " ").replace(/\s*\n\s*/g, "\n");
  /** The end of the last whole sentence. */
  const whole = (text) => { const all = [...text.matchAll(/[.!?…。！？]["')\]]*\s|\n/g)].at(-1); return all ? all.index + all[0].length : 0; };
  /** Short pieces: the first is heard soon, and the next is loaded meanwhile. */
  function pieces(text, most = 280) {
    const out = [];
    for (const part of text.match(/[^.!?…。！？\n]+[.!?…。！？\n]*["')\]]*\s*/g) || []) {
      for (let rest = part; rest; rest = rest.slice(1500)) {
        const s = rest.slice(0, 1500);
        if (out.length > 1 && out.at(-1).length + s.length < most) out[out.length - 1] += s; else out.push(s);
      }
    }
    return out.map((s) => s.trim()).filter((s) => /[\p{L}\p{N}]/u.test(s));
  }

  /** Says one text after the other. `over` is called when there is nothing left, with an error if one ended it. */
  function reader({ keyId, over }) {
    let queue = [], sound, turn = 0, runs = false, abort = new AbortController();
    const load = async (text, signal) => {
      const voice = await model("speak");
      if (!voice) throw new Error(t("No voice was found."));
      const res = await fetch("/api/agent/voice/speak", { method: "POST", signal, headers: { "Content-Type": "application/json" }, body: JSON.stringify({ text, voice, keyId }) });
      if (!res.ok) { const e = await res.json().catch(() => ({})); throw new Error(e.error?.message || e.error || `HTTP ${res.status}`); }
      return URL.createObjectURL(await res.blob());
    };
    const ahead = (one) => { if (one && !one.url) { one.url = load(one.text, abort.signal); one.url.catch(() => {}); } };
    const free = (one) => one.url?.then((url) => URL.revokeObjectURL(url), () => {});
    async function run() {
      if (runs) return;
      runs = true;
      const mine = turn;
      let error;
      while (mine === turn && queue.length) {
        const one = queue[0];
        ahead(one);
        try {
          const url = await one.url;
          if (mine !== turn) break;
          ahead(queue[1]);
          sound = new Audio(url);
          await new Promise((done, fail) => { sound.onended = sound.onpause = done; sound.onerror = () => fail(new Error(t("The voice could not be played."))); sound.play().catch(fail); });
        } catch (e) { if (mine === turn) { error = e; queue.forEach(free); queue = []; } break; }
        if (mine !== turn) break;
        free(queue.shift());
      }
      if (mine !== turn) return;
      runs = false;
      sound = undefined;
      over(error);
    }
    return {
      say(text) { queue.push(...pieces(text).map((p) => ({ text: p }))); ahead(queue[0]); ahead(queue[1]); if (queue.length) run(); return queue.length > 0; },
      stop() { turn++; runs = false; abort.abort(); abort = new AbortController(); queue.forEach(free); queue = []; const was = sound; sound = undefined; was?.pause(); },
      get speaks() { return runs; },
    };
  }

  /** The button below an answer. One is read at a time. */
  let reading;
  function readout(text, keyId) {
    const show = (on) => { button.replaceChildren(icon(on ? "stop" : "volume_up")); button.title = t(on ? "Stop reading" : "Read out"); button.setAttribute("aria-label", button.title); };
    const button = el("button", { type: "button", class: "ag-btn quiet", ...skip, onclick: () => {
      const mine = reading?.button === button;
      reading?.stop();
      if (mine) return;
      const voice = reader({ keyId: keyId(), over: (e) => { if (e) toast(e.message, false); if (reading?.button === button) reading.stop(); } });
      reading = { button, stop() { voice.stop(); show(false); reading = undefined; } };
      if (voice.say(plain(text))) show(true); else { reading = undefined; toast("There is nothing to read out", false); }
    } });
    show(false);
    return button;
  }

  // ---- the strip above the composer ----
  function strip(label, ...buttons) {
    const orb = el("i", { class: "ag-orb", "aria-hidden": "true" }), say = el("b", { role: "status" }, label), more = el("small", skip);
    const box = el("section", { class: "ag-voice", "aria-label": label }, orb, el("div", {}, say, more), ...buttons);
    let last;
    return {
      box,
      state(name, words) { if (last === name + words) return; last = name + words; box.dataset.state = name; say.textContent = t(words); },
      more(text) { more.textContent = text; },
      level(n) { if (RO.moves()) orb.style.scale = String(1 + Math.min(0.9, n * 7)); },
    };
  }
  const small = (label, symbol, onclick, className = "") => el("button", { type: "button", class: `agent-icon ${className}`, title: label, "aria-label": label, onclick }, icon(symbol));

  /**
   * @param room.dock where the strip stands
   * @param room.keyId, room.items, room.busy, room.waits what the chat is like now
   * @param room.write puts dictated text into the composer
   * @param room.send sends what was said in a call; room.answer answers a question of the agent
   * @param room.ready whether a message can be sent
   */
  function open(room) {
    let on;
    const stop = () => { const was = on; on = undefined; was?.end(); room.changed(""); };

    async function dictate() {
      if (on?.kind === "dictate") return on.finish();
      if (on || !await able() || on) return;
      const frames = [], started = Date.now();
      const line = strip("Listening…", small("Cancel", "close", stop), small("Voice", "tune", () => { stop(); choose(room.keyId()); }), AgentPanels.button("Done", { class: "ag-btn main", onclick: () => me.finish() }, "check"));
      let off, over = false;
      const me = on = { kind: "dictate", end() { over = true; off?.(); line.box.remove(); }, async finish() {
        if (over) return;
        over = true;
        off?.();
        line.state("think", "Writing down what you said…");
        for (const b of line.box.querySelectorAll("button")) b.disabled = true;
        try {
          const text = frames.some((f) => loud(f) > 0.008) ? await hear(frames, room.keyId()) : "";
          if (on !== me) return;
          if (text) room.write(text); else toast("Nothing was heard", false);
        } catch (e) { toast(e.message, false); }
        if (on === me) stop();
      } };
      reading?.stop();
      room.dock.append(line.box);
      room.changed("dictate");
      try {
        const close = await listen((frame) => {
          if (over) return;
          frames.push(frame);
          line.level(loud(frame));
          const s = Math.round((Date.now() - started) / 1000);
          line.more(`${Math.floor(s / 60)}:${String(s % 60).padStart(2, "0")}`);
          if (frames.length > LONGEST * SECOND) me.finish();
        }, () => me.finish());
        // It was cancelled while the browser still asked.
        if (over) close(); else off = close;
      } catch (e) { toast(e.message, false); if (on === me) stop(); }
    }

    async function call() {
      if (on?.kind === "call") return stop();
      if (on) stop();
      if (!await room.ready() || !await able() || on) return;
      let off, over = false, muted = false, hears = false, writes = 0, failed = 0, last = Date.now(), chain = Promise.resolve();
      /** Answers before this one are not read out, and how much of the others was. */
      let from = room.items().length, asked;
      const said = new Map();
      const voice = reader({ keyId: room.keyId(), over: (e) => { if (e) toast(e.message, false); show(); } });
      const mute = small("Mute", "mic", () => {
        muted = !muted;
        if (muted) { listens.drop(); hears = false; }
        mute.replaceChildren(icon(muted ? "mic_off" : "mic"));
        mute.title = t(muted ? "Unmute" : "Mute");
        mute.setAttribute("aria-label", mute.title);
        mute.setAttribute("aria-pressed", String(muted));
        line.level(0);
        show();
      });
      const line = strip("Connecting…", mute, small("Voice", "tune", () => choose(room.keyId())), AgentPanels.button("End call", { class: "ag-btn ag-hang", onclick: stop }, "call_end"));
      const show = () => {
        if (over || !off) return;
        const wait = room.waits();
        if (voice.speaks) line.state("speak", "Speaking. Just talk to interrupt.");
        else if (hears) line.state("hear", "Listening…");
        else if (writes) line.state("think", "Writing down what you said…");
        else if (wait) line.state("ask", wait.name === "ask_user" ? "Waiting for your answer" : "Needs your OK on the screen");
        else if (room.busy()) line.state("think", "Working…");
        else if (muted) line.state("mute", "Muted");
        else line.state("rest", "Go ahead, I am listening.");
      };
      const heard = async (frames) => {
        try {
          const text = await hear(frames, room.keyId());
          failed = 0;
          if (over || !/[\p{L}\p{N}]/u.test(text)) return;
          line.more(text);
          const wait = room.waits();
          if (wait?.name === "ask_user") await room.answer(wait, text); else await room.send(text);
        } catch (e) {
          if (over) return;
          toast(e.message, false);
          if (++failed >= 3) stop();
        }
      };
      const listens = ear({
        strict: () => voice.speaks,
        begins() {
          hears = true;
          last = Date.now();
          if (voice.speaks) { voice.stop(); from = room.items().length; }
          show();
        },
        says(frames) { hears = false; last = Date.now(); writes++; chain = chain.then(() => heard(frames)).finally(() => { writes--; show(); }); show(); },
      });
      const me = on = { kind: "call", end() { over = true; off?.(); voice.stop(); line.box.remove(); }, sync() {
        if (over) return;
        const items = room.items(), busy = room.busy(), wait = room.waits();
        if (items.length < from) { from = items.length; said.clear(); }
        for (let i = from; i < items.length; i++) {
          const item = items[i];
          if (item.type === "error" && !said.has(i)) { said.set(i, 1); voice.say(t("Something went wrong. Please look at the screen.")); }
          if (item.type !== "text" || item.old) continue;
          const text = plain(item.text), at = said.get(i) || 0, to = !busy || i < items.length - 1 ? text.length : whole(text);
          if (to > at) { said.set(i, to); voice.say(text.slice(at, to)); }
        }
        if (wait && asked !== wait.id) {
          asked = wait.id;
          voice.say(wait.name === "ask_user" ? plain(wait.args.question || "") : t("I need your OK on the screen."));
        }
        show();
      } };
      reading?.stop();
      room.dock.append(line.box);
      room.changed("call");
      try {
        const close = await listen((frame) => {
          if (over || muted) return;
          line.level(listens(frame));
          // Nobody is there any more, and the microphone must not stay on.
          if (Date.now() - last > QUIET_CALL && !room.busy() && !voice.speaks) { toast("The call ended because nobody spoke for five minutes."); stop(); }
        }, () => { if (on === me) { toast("The microphone is gone, so the call has ended.", false); stop(); } });
        if (over) return close();
        off = close;
        show();
      } catch (e) { toast(e.message, false); if (on === me) stop(); }
    }

    addEventListener("pagehide", stop);
    return { dictate, call, sync: () => { if (on?.sync) on.sync(); }, stop, get on() { return on?.kind || ""; } };
  }

  return { open, readout, choose, hush: () => reading?.stop() };
})();
