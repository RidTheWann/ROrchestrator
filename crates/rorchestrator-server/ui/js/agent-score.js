// Agent Chat: all steps of a chat on one line, like the notes of a score. Every kind of step has a
// line of its own, and a step that failed has another shape, so nothing depends on colour.
const AgentScore = (() => {
  "use strict";
  const { $, el, t } = RO;
  const skip = { "data-i18n-skip": true }, NS = "http://www.w3.org/2000/svg";
  const LINES = ["You", "Looked", "Changed", "Ran", "Other"];
  const KIND = { read_file: 1, find_files: 1, search: 1, edit_file: 2, write_file: 2, run_command: 3 };
  /** So many steps are worth a picture. */
  const ENOUGH = 10;

  const line = (item) => (item.type === "user" ? 0 : item.type === "tool" ? KIND[item.name] ?? 4 : -1);
  /** A long step is a longer note, though not in proportion. A step that nobody timed is a short one. */
  const width = (item) => (item.ms > 1000 ? 1 + Math.min(6, Math.log2(item.ms / 1000)) : 1);
  const bad = (item) => ["failed", "denied"].includes(item.state);

  /** @param jump (index of an item) shows it in the conversation */
  function make(jump) {
    const svg = document.createElementNS(NS, "svg");
    svg.setAttribute("preserveAspectRatio", "none");
    svg.setAttribute("aria-hidden", "true");
    const head = el("i", { class: "head" }), tip = el("span", { class: "tip", hidden: true, ...skip });
    const field = el("div", { class: "notes", role: "slider", tabindex: "0", "aria-label": "Steps of this chat", "aria-valuemin": "1" }, svg, head, tip);
    const box = el("section", { class: "ag-score", hidden: true }, el("div", { class: "names", "aria-hidden": "true" }, LINES.map((name) => el("span", {}, name))), field);
    let notes = [], total = 1, at = -1, items = [];

    const words = (n) => {
      const item = items[n.i];
      if (item.type === "user") return `${t("You")}: ${item.text.slice(0, 80)}`;
      const [, verb, target] = AgentPanels.headline(item);
      return [t(verb), target].filter(Boolean).join(" ").slice(0, 120) + (bad(item) ? ` (${t(item.state === "failed" ? "failed" : "not run")})` : "");
    };

    function draw(all) {
      items = all;
      notes = [];
      let x = 0.6;
      all.forEach((item, i) => {
        const y = line(item);
        if (y < 0) return;
        const w = width(item);
        notes.push({ i, x, w, y, bad: bad(item) });
        x += w + 0.7;
      });
      total = Math.max(x, 24);
      svg.setAttribute("viewBox", `0 0 ${total} 5`);
      const paths = new Map(LINES.map((_, y) => [`l${y}`, `M0 ${y + 0.5}H${total}`]));
      for (const n of notes) {
        const key = `${n.bad ? "x" : "n"}${n.y}`, from = n.x + 0.25, to = n.x + Math.max(0.27, n.w - 0.25);
        paths.set(key, `${paths.get(key) || ""}M${from.toFixed(2)} ${n.y + 0.5}H${to.toFixed(2)}`);
        // A step that failed is crossed by a bar.
        if (n.bad) paths.set("bar", `${paths.get("bar") || ""}M${((from + to) / 2).toFixed(2)} ${n.y + 0.06}v.88`);
      }
      svg.replaceChildren(...[...paths].map(([key, d]) => {
        const path = document.createElementNS(NS, "path");
        path.setAttribute("class", key);
        path.setAttribute("d", d);
        return path;
      }));
      field.setAttribute("aria-valuemax", String(Math.max(1, notes.length)));
      put(Math.min(at < 0 ? notes.length - 1 : at, notes.length - 1));
      return notes.length >= ENOUGH;
    }

    function put(n) {
      at = n;
      const note = notes[n];
      head.hidden = !note;
      if (!note) return;
      head.style.left = `${((note.x + note.w / 2) / total) * 100}%`;
      field.setAttribute("aria-valuenow", String(n + 1));
      field.setAttribute("aria-valuetext", words(note));
    }
    /** The last note that begins before `test` says no. */
    function last(test) {
      let low = 0, high = notes.length;
      while (low < high) { const mid = (low + high) >> 1; if (test(notes[mid])) low = mid + 1; else high = mid; }
      return Math.max(0, low - 1);
    }
    const under = (e) => {
      const r = field.getBoundingClientRect(), x = ((e.clientX - r.left) / r.width) * total;
      return last((n) => n.x - 0.35 <= x);
    };
    const show = (n) => {
      if (!notes[n]) return;
      tip.hidden = false;
      tip.textContent = words(notes[n]);
      const part = (notes[n].x + notes[n].w / 2) / total;
      tip.style.left = `${part * 100}%`;
      tip.style.translate = `${-part * 100}% 0`;
    };
    const to = (n) => { if (n !== at && notes[n]) { put(n); jump(notes[n].i); } };

    field.addEventListener("pointerdown", (e) => {
      if (e.button || !notes.length) return;
      field.setPointerCapture(e.pointerId);
      at = -1;
      to(under(e));
    });
    field.addEventListener("pointermove", (e) => {
      if (!notes.length) return;
      const n = under(e);
      show(n);
      if (field.hasPointerCapture(e.pointerId)) to(n);
    });
    field.addEventListener("pointerleave", () => { tip.hidden = true; });
    field.addEventListener("blur", () => { tip.hidden = true; });
    field.addEventListener("keydown", (e) => {
      const n = { ArrowRight: at + 1, ArrowUp: at + 1, ArrowLeft: at - 1, ArrowDown: at - 1, PageUp: at + 10, PageDown: at - 10, Home: 0, End: notes.length - 1 }[e.key];
      if (n === undefined || !notes.length) return;
      e.preventDefault();
      const next = Math.max(0, Math.min(notes.length - 1, n));
      to(next);
      show(next);
    });

    return {
      box, draw,
      /** @param i the item that is at the top of what shows */
      follow: (i) => { if (notes.length && !box.hidden) put(last((n) => n.i <= i)); },
    };
  }

  return { make };
})();
