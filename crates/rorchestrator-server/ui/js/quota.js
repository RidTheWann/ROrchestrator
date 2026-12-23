// The limits of each account on the quota page, a few accounts at a time.
RO.on(".quota-grid", (grid) => {
  "use strict";
  const { $, $$, el, api, t } = RO;
  const lang = document.documentElement.lang || "en";
  const number = (n) => new Intl.NumberFormat(lang, { maximumFractionDigits: 2, notation: n >= 1e6 ? "compact" : "standard" }).format(n);
  const relative = new Intl.RelativeTimeFormat(lang, { numeric: "auto" });

  function until(time) {
    const minutes = Math.round((new Date(time) - Date.now()) / 60000);
    if (!Number.isFinite(minutes)) return null;
    const [value, unit] = Math.abs(minutes) < 60 ? [minutes, "minute"] : Math.abs(minutes) < 2880 ? [Math.round(minutes / 60), "hour"] : [Math.round(minutes / 1440), "day"];
    return el("time", { datetime: time, title: new Date(time).toLocaleString(lang) }, `${t("Resets")} ${relative.format(value, unit)}`);
  }

  function limit(name, q) {
    const total = +q.total || 0, used = +q.used || 0;
    const left = Number.isFinite(+q.remainingPercentage) && q.remainingPercentage != null ? +q.remainingPercentage : total > 0 ? (1 - used / total) * 100 : 100;
    const open = q.unlimited || total <= 0;
    const level = left <= 10 ? "low" : left <= 30 ? "mid" : "ok";
    return el("div", { class: "limit" },
      el("div", {}, el("span", { "data-i18n-skip": true }, q.name || q.displayName || name),
        el("b", {}, open ? `${number(used)} ${t("used")}` : `${Math.round(left)}% ${t("left")}`)),
      open ? null : el("progress", { class: level, max: "100", value: String(Math.max(0, Math.min(100, left))), "aria-label": q.name || name }),
      el("small", {}, open ? "" : `${number(used)} / ${number(total)}`, q.resetAt ? until(q.resetAt) : null));
  }

  // Spends one reset of a Codex or Claude account, after a question: it cannot be taken back.
  function reset(card, credits) {
    const claude = card.dataset.provider === "claude", count = +credits?.availableCount || 0;
    if (!count || !(claude || card.dataset.provider === "codex")) return null;
    const button = el("button", { type: "button", onclick: async () => {
      const message = `${t("Refills the limits of this account now.")} ${t("This cannot be undone.")}`;
      if (!await RO.ask({ title: "Reset limit", message, confirm: "Reset now" })) return;
      button.disabled = true;
      try {
        const id = encodeURIComponent(card.dataset.quota);
        if (claude) await api(`/api/usage/${id}/claude-reset`, { method: "POST", body: { grantId: credits.nextGrantId } });
        else await api(`/api/usage/${id}/codex-reset-credits`, { method: "POST" });
        await load(card);
      } catch (e) {
        button.disabled = false;
        button.after(el("p", { class: "warn", role: "alert" }, e.message));
      }
    } }, "Reset limit");
    return el("div", { class: "resets" },
      el("small", {}, `${t("Resets left:")} ${count}`, credits.expiresAt ? ` · ${t("Use by")} ${new Date(credits.expiresAt).toLocaleDateString(lang)}` : ""),
      button);
  }

  async function load(card) {
    const box = $("[data-limits]", card), plan = $("[data-plan]", card);
    box.ariaBusy = "true";
    if (!box.querySelector(".limit")) box.replaceChildren(el("div", { class: "skeleton" }), el("div", { class: "skeleton" }));
    try {
      const data = await api(`/api/usage/${encodeURIComponent(card.dataset.quota)}`);
      plan.hidden = !data.plan;
      plan.textContent = data.plan || "";
      card.state = data.message ? "error" : "ok";
      const limits = Object.entries(data.quotas || {}).filter(([, q]) => q && typeof q === "object");
      box.replaceChildren(...limits.map(([name, q]) => limit(name, q)));
      // For the order and the filter: the tightest limit and the next reset.
      const left = limits.filter(([, q]) => !q.unlimited && +q.total > 0).map(([, q]) => q.remainingPercentage != null ? +q.remainingPercentage : (1 - (+q.used || 0) / +q.total) * 100);
      card.left = left.length ? Math.min(...left) : 101;
      card.next = Math.min(Infinity, ...limits.map(([, q]) => Date.parse(q.resetAt)).filter(Number.isFinite));
      if (card.state === "ok" && card.left <= 10) card.state = "low";
      const resets = reset(card, data.resetCredits);
      if (resets) box.append(resets);
      if (data.message || !limits.length) box.append(el("p", {}, data.message || "This provider reports no limits."));
    } catch (e) {
      card.state = "error";
      box.replaceChildren(el("p", { class: "warn", role: "alert" }, e.message),
        el("button", { type: "button", onclick: () => load(card) }, "Try again"));
    } finally {
      box.ariaBusy = "false";
      arrange();
    }
  }

  const bar = $(".quota-bar");
  const [search, provider, status, sort, auto] = ["[type=search]", "[data-quota-provider]", "[data-quota-status]", "[data-quota-sort]", "[data-quota-auto]"].map((s) => $(s, bar));
  const cards = $$("[data-quota]", grid);
  const pages = $("[data-quota-pages]"), size = $("[data-quota-size]", pages);
  const [back, next, where] = ["[data-quota-back]", "[data-quota-next]", "[data-quota-page]"].map((s) => $(s, pages));
  let page = 0;
  /** The cards that fit the search and the filters, in order. */
  function chosen() {
    const text = search.value.trim().toLowerCase();
    const words = (card) => ($("header", card).textContent + $("[data-limits]", card).textContent).toLowerCase();
    const fits = cards.filter((card) => words(card).includes(text) && (!provider.value || card.dataset.provider === provider.value)
      && (!status.value || card.state === status.value || (status.value === "ok" && card.state === "low")));
    const by = { left: (c) => c.left ?? 102, reset: (c) => c.next ?? Infinity }[sort.value];
    return by ? fits.sort((a, b) => by(a) - by(b) || 0) : fits;
  }
  function arrange() {
    const all = chosen(), count = Math.max(1, Math.ceil(all.length / +size.value));
    page = Math.min(page, count - 1);
    const shown = all.slice(page * +size.value, (page + 1) * +size.value);
    for (const card of cards) card.hidden = !shown.includes(card);
    const order = [...shown, ...cards.filter((c) => c.hidden)];
    if (order.some((c, i) => grid.children[i] !== c)) grid.append(...order);
    pages.hidden = cards.length <= +size.options[0].value;
    where.textContent = `${t("Page")} ${page + 1} / ${count}`;
    back.disabled = page === 0;
    next.disabled = page >= count - 1;
    return shown;
  }
  const unasked = (card) => !card.state && $("[data-limits]", card).ariaBusy !== "true";
  // A page that is turned to has not been asked for yet.
  const turn = (by) => { page = Math.max(0, page + by); some(arrange().filter(unasked)); };
  back.addEventListener("click", () => turn(-1));
  next.addEventListener("click", () => turn(1));
  const kept = localStorage.getItem("quota:size");
  if ([...size.options].some((o) => o.value === kept)) size.value = kept;
  size.addEventListener("change", () => { localStorage.setItem("quota:size", size.value); page = 0; turn(0); });
  for (const [name, field] of Object.entries({ provider, status, sort })) {
    field.value = localStorage.getItem(`quota:${name}`) || "";
    if (field.selectedIndex < 0) field.value = "";
    field.addEventListener("change", () => { localStorage.setItem(`quota:${name}`, field.value); page = 0; all(true); });
  }
  search.addEventListener("input", () => turn(-page));
  auto.checked = localStorage.getItem("quota:auto") !== "off";
  auto.addEventListener("change", () => localStorage.setItem("quota:auto", auto.checked ? "on" : "off"));
  async function some(queue) {
    await Promise.all([1, 2, 3, 4].map(async () => { for (let card; (card = queue.shift());) await load(card); }));
  }
  /** Asks for this page; an order or a filter by the limits needs those of every account. */
  async function all(missing) {
    const wanted = status.value || sort.value ? [...cards] : arrange();
    await some(missing ? wanted.filter(unasked) : wanted);
    arrange();
  }
  const refresh = $("[data-quota-refresh]");
  let last = 0;
  async function again() {
    refresh.disabled = true;
    await all();
    refresh.disabled = false;
    last = Date.now();
    $("[data-quota-time]", bar).textContent = `${t("Updated")} ${new Date().toLocaleTimeString(lang, { hour: "2-digit", minute: "2-digit" })}`;
  }
  refresh.addEventListener("click", again);
  // Every minute while somebody looks at the page.
  const timer = setInterval(() => {
    if (!grid.isConnected) clearInterval(timer);
    else if (auto.checked && !document.hidden && !refresh.disabled && Date.now() - last > 60000) again();
  }, 5000);
  again();
});
