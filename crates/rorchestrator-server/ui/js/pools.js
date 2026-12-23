// Selection, bulk actions and the health check of proxy pools.
RO.on("#pool-tools", (tools) => {
  "use strict";
  const { $, $$, el, t, api, toast } = RO;
  const rows = $$("[data-pool]", tools.parentElement);
  if (!rows.length) return;
  const boxes = rows.map((row) => $(".pool-check", row));
  let anchor = -1, busy = "";

  const url = (row) => `/api/proxy-pools/${encodeURIComponent(row.dataset.pool)}`;
  const chosen = () => rows.filter((_, n) => boxes[n].checked);
  const setActive = (row, isActive) => api(url(row), { method: "PUT", body: { isActive } });

  // Runs `work` for each row, a few at a time, and returns the rows that failed.
  async function each(list, label, work, limit = 1) {
    const queue = [...list], failed = [];
    let done = 0;
    busy = `${t(label)} 0/${list.length}`;
    draw();
    const worker = async () => {
      for (let row; (row = queue.shift());) {
        try { await work(row); } catch (error) { failed.push([row, error]); }
        busy = `${t(label)} ${++done}/${list.length}`;
        draw();
      }
    };
    await Promise.all(Array.from({ length: Math.min(limit, list.length) }, worker));
    busy = "";
    return failed;
  }

  async function health() {
    const list = chosen().length ? chosen() : rows;
    const dead = (await each(list, "Checking", async (row) => {
      if (!(await api(`${url(row)}/test`, { method: "POST" })).ok) throw new Error("dead");
    }, 10)).map(([row]) => row);
    const result = `Alive: ${list.length - dead.length}, Dead: ${dead.length}`;
    if (!dead.length) toast(`${t("Health check done.")} ${result}`);
    else if (await RO.ask({ title: "Disable Dead Proxies", message: `${result}.\n\nDisable ${dead.length} dead proxies?`, confirm: "Disable" })) {
      const failed = await each(dead, "Disabling", (row) => setActive(row, false));
      toast(`Disabled ${dead.length - failed.length} dead proxies`, !failed.length);
    }
    await RO.refresh();
  }
  async function activate(on) {
    const list = chosen();
    const failed = await each(list, "Updating", (row) => setActive(row, on));
    toast(`${on ? "Activated" : "Deactivated"} ${list.length - failed.length}${failed.length ? `, failed ${failed.length}` : ""}`, !failed.length);
    await RO.refresh();
  }
  async function drop() {
    const list = chosen();
    if (!await RO.ask({ title: "Delete Proxy Pools", message: `Delete ${list.length} proxy pool(s)?`, confirm: "Delete" })) return;
    const failed = await each(list, "Deleting", (row) => api(url(row), { method: "DELETE" }));
    const bound = failed.filter(([, error]) => /in use/.test(error.message)).length;
    toast(`Deleted ${list.length - failed.length}${bound ? `, ${bound} bound` : ""}${failed.length > bound ? `, ${failed.length - bound} failed` : ""}`, !failed.length);
    await RO.refresh();
  }

  const button = (icon, label, onclick, variant = "secondary") => el("button", {
    type: "button", onclick, disabled: Boolean(busy),
    class: `lg-btn inline-flex items-center gap-1.5 h-7 px-3 text-xs font-semibold cursor-pointer disabled:opacity-50 ${variant === "primary" ? "bg-[#e56a4a] text-white" : "border border-border text-text-main"}`,
  }, RO.icon(icon, "text-[16px]"), label);

  function draw() {
    const n = chosen().length;
    const all = el("input", { type: "checkbox", class: "size-4", disabled: Boolean(busy), onchange: (e) => { for (const box of boxes) box.checked = e.target.checked; anchor = -1; draw(); } });
    all.checked = n === rows.length;
    all.indeterminate = n > 0 && n < rows.length;
    for (const box of boxes) box.disabled = Boolean(busy);
    tools.className = `mb-4 flex flex-wrap items-center gap-2 rounded-lg px-3 py-2 border ${n || busy ? "border-brand-500/30 bg-brand-500/5" : "border-border"}`;
    tools.replaceChildren(
      el("label", { class: "flex items-center gap-1.5 text-xs text-text-muted cursor-pointer", title: "Shift+click to select a range" }, all, n === rows.length ? "Unselect visible" : "Select all visible"),
      el("span", { class: "text-xs font-medium text-primary", role: "status" }, busy || (n ? `${n} ${t("selected")}` : "")),
      el("div", { class: "ml-auto flex flex-wrap items-center gap-2" },
        button("health_and_safety", n ? "Health Check" : "Test All", health, "primary"),
        n ? [button("toggle_on", "Activate", () => activate(true)), button("toggle_off", "Deactivate", () => activate(false)), button("delete", "Delete", drop)] : null));
  }

  boxes.forEach((box, n) => {
    box.hidden = false;
    box.addEventListener("click", (event) => {
      if (event.shiftKey && anchor >= 0)
        for (let i = Math.min(anchor, n); i <= Math.max(anchor, n); i++) boxes[i].checked = box.checked;
      anchor = n;
      draw();
    });
  });
  draw();
});
RO.on("#relay-menu", (menu) => {
  // The dialogs are inside the menu; it goes away with them.
  menu.addEventListener("toggle", (e) => {
    if (e.newState === "closed") for (const open of RO.$$("details[open]", menu)) open.open = false;
  });
});
RO.on("time[data-local]", (time) => {
  const at = new Date(time.dateTime);
  if (!Number.isNaN(at.getTime())) time.textContent = at.toLocaleString(document.documentElement.lang);
});
