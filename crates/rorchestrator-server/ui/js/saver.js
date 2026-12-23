// The token saver page: the state of Headroom, its extras, and the pairs of a prompt preset.
RO.on("[data-headroom-check]", (check) => {
  "use strict";
  const { $, $$, el, api, t } = RO;
  const EXTRAS = {
    code: ["headroomCodeAware", "tree-sitter AST compression for code responses"],
    ml: ["headroomKompress", "Kompress-v2 HF model for prose/agentic traces (~+1GB)"],
  };
  const box = $("[data-headroom-extras]");
  const active = { code: box.dataset.code === "true", ml: box.dataset.ml === "true" };
  let running = false, busy = false;

  async function status() {
    let now;
    try { now = await api("/api/headroom/status"); } catch { now = { installed: false, localUrl: false }; }
    running = !!now.running;
    const local = now.localUrl !== false;
    const label = running ? "Running" : !local ? "External" : now.installed ? "Stopped" : "Not installed";
    for (const chip of $$("[data-headroom-state]")) {
      chip.textContent = t(label);
      for (const [name, on] of [["bg-success/15", running], ["text-success", running], ["bg-warning/15", !running], ["text-warning", !running]]) chip.classList.toggle(name, on);
    }
    const show = { start: !running && !!now.canStart, stop: running && local && !!now.managedPid, external: !running && !local, python: !running && local && !now.python, install: !running && local && !!now.python && !now.canStart };
    for (const part of $$("[data-when]")) part.hidden = !show[part.dataset.when];
    if (now.installed) extras();
  }

  async function extras() {
    const have = await api("/api/headroom/extras").catch(() => null);
    if (!have) return;
    const note = el("p", { class: "text-xs text-error mt-1", role: "alert" });
    const log = el("pre", { class: "mt-2 max-h-32 overflow-auto rounded bg-surface-2 p-2 text-[10px] leading-tight text-text-muted whitespace-pre-wrap", hidden: true });
    const list = have.available.map((name) => {
      const [setting, title] = EXTRAS[name] || ["", ""], installed = !!have.extras?.[name];
      if (!installed) return el("button", { type: "button", class: "extra", title, onclick: () => change(name, "POST") }, `${t("Install")} [${name}]`);
      const toggle = el("input", { type: "checkbox", checked: active[name], "aria-label": `[${name}]` });
      toggle.addEventListener("change", () => run(async () => {
        active[name] = toggle.checked;
        await api("/api/settings", { method: "PATCH", body: { [setting]: toggle.checked } });
        if (running) await api("/api/headroom/restart", { method: "POST" });
      }));
      return el("span", { class: "extra", title }, toggle, `[${name}]`, el("button", { type: "button", class: "underline", onclick: () => change(name, "DELETE") }, "Uninstall"));
    });
    async function run(work) {
      if (busy) return;
      busy = true;
      note.textContent = "";
      box.ariaBusy = "true";
      try { await work(); } catch (e) { note.textContent = e.message; }
      busy = false;
      box.ariaBusy = "false";
    }
    async function change(name, method) {
      const add = method === "POST";
      const message = add ? (name === "ml" ? "[ml] downloads ~1 GB (torch + huggingface-hub). Continue?" : "[code] installs a Python package. Continue?") : `${t("Remove")} [${name}] ${t("and its packages?")}`;
      if (!await RO.ask({ title: `${t(add ? "Install" : "Remove")} [${name}]`, message, confirm: add ? "Install" : "Remove", danger: !add })) return;
      await run(async () => {
        log.hidden = false;
        const poll = setInterval(async () => { const now = await api("/api/headroom/extras?log=1").catch(() => null); if (now) log.textContent = now.log || ""; }, 1500);
        try { await api("/api/headroom/extras", { method, body: { extras: [name] } }); } finally { clearInterval(poll); }
        await extras();
      });
    }
    box.replaceChildren(el("div", { class: "flex items-center gap-2 flex-wrap" }, el("span", { class: "text-xs text-text-muted" }, `${t("Compression extras")}${have.version ? ` · v${have.version}` : ""}:`), ...list), note, log,
      el("p", { class: "text-xs text-text-muted mt-1" }, "Installing adds the package; the switch activates it and restarts the proxy. [code] enables AST compression, [ml] a local model for prose."));
    box.hidden = false;
  }
  check.addEventListener("click", status);
  status();
});

RO.on("[data-pairs]", (box) => {
  "use strict";
  const { $, el } = RO;
  const field = $("[name=pairs]", box), pairs = JSON.parse(field.value || "[]");
  const list = el("div", { class: "flex flex-col gap-3" });
  const save = () => { field.value = JSON.stringify(pairs); };
  const tool = (icon, label, off, act) => el("button", { type: "button", class: "icon", "aria-label": label, title: label, disabled: off, onclick: () => { act(); save(); draw(); } }, RO.icon(icon));
  function draw() {
    list.replaceChildren(...pairs.map((pair, i) => el("fieldset", { class: "min-w-0 rounded-lg border border-border px-3 pb-3" },
      el("div", { class: "flex items-center justify-between py-1.5" }, el("span", { class: "text-xs font-medium text-text-muted" }, `${RO.t("Pair")} ${i + 1}`),
        el("span", { class: "flex gap-1" },
          tool("arrow_upward", "Move up", i === 0, () => pairs.splice(i - 1, 0, ...pairs.splice(i, 1))),
          tool("arrow_downward", "Move down", i === pairs.length - 1, () => pairs.splice(i + 1, 0, ...pairs.splice(i, 1))),
          tool("close", "Remove pair", false, () => pairs.splice(i, 1)))),
      el("div", { class: "grid grid-cols-1 md:grid-cols-2 gap-3" }, ...[["user", "User"], ["assistant", "Assistant"]].map(([key, label]) => {
        const text = el("textarea", { class: "lg-inset w-full rounded-[14px] py-2 px-3 text-sm font-normal", rows: "3", required: true, "aria-label": label });
        text.value = pair[key];
        text.addEventListener("input", () => { pair[key] = text.value; save(); });
        return el("label", { class: "flex flex-col gap-1 text-sm font-medium" }, el("span", {}, label), text);
      })))));
  }
  box.append(list, el("button", { type: "button", class: "action self-start", onclick: () => { pairs.push({ user: "", assistant: "" }); save(); draw(); } }, "Add pair"));
  draw();
});
