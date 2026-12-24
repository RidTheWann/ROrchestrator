// The limits of each account on the quota page, a few accounts at a time.
RO.on(".quota-grid", (grid) => {
  "use strict";
  const { $, $$, el, api, icon, t, toast } = RO;
  const lang = document.documentElement.lang || "en";
  const number = (n) => new Intl.NumberFormat(lang, { maximumFractionDigits: 2, notation: n >= 1e6 ? "compact" : "standard" }).format(n);
  const relative = new Intl.RelativeTimeFormat(lang, { numeric: "auto" });
  const address = (card, more = "") => `/api/usage/${encodeURIComponent(card.dataset.quota)}${more}`;

  const isMoney = (unit) => unit === "$" || /^[A-Z]{3}$/.test(unit || "");
  function amount(n, unit) {
    if (isMoney(unit)) return new Intl.NumberFormat(lang, { style: "currency", currency: unit === "$" ? "USD" : unit }).format(n);
    return unit ? `${number(n)} ${t(unit)}` : number(n);
  }
  function until(time, word = "Resets") {
    const minutes = Math.round((new Date(time) - Date.now()) / 60000);
    if (!Number.isFinite(minutes)) return null;
    const [value, unit] = Math.abs(minutes) < 60 ? [minutes, "minute"] : Math.abs(minutes) < 2880 ? [Math.round(minutes / 60), "hour"] : [Math.round(minutes / 1440), "day"];
    return el("time", { datetime: time, title: new Date(time).toLocaleString(lang) }, `${t(word)} ${relative.format(value, unit)}`);
  }
  const date = (time) => time && !Number.isNaN(Date.parse(time)) ? new Date(time).toLocaleString(lang, { dateStyle: "medium", timeStyle: "short" }) : "—";

  // The answers of the providers as rows. The name of a row is also the key under which it is
  // hidden in the settings (`quotaVisibility`), so names that are there must not change.
  const WINDOWS = {
    session: "5h", weekly: "Weekly", spark_session: "Spark (5h)", spark_weekly: "Spark (Weekly)",
    review_session: "Review (5h)", review_weekly: "Review (Weekly)",
  };
  const CREDITS = { user: "Personal", organization: "Organization", addOn: "Add-on" };
  function rows(provider, quotas) {
    const all = Object.entries(quotas || {}).filter(([, q]) => q && typeof q === "object");
    if (provider === "antigravity") return families(Object.fromEntries(all));
    const qoder = provider === "qoder" || provider === "qoder-cn";
    const names = provider === "codex" ? WINDOWS : qoder ? CREDITS : {};
    // Qoder names every kind of credit, also those the account does not have.
    return all.filter(([, q]) => !qoder || +q.total > 0).map(([key, q]) => {
      const ours = Object.hasOwn(names, key), name = ours ? names[key] : q.name || key;
      return { ...q, name, key: name, ours };
    });
  }
  // Antigravity tells the rest of every model. The models of a family share one allowance, so
  // the family is one row: its window if there is one, else its tightest model.
  function families(all) {
    const out = [], rest = (q) => q.remainingPercentage ?? 100;
    const add = (q, key, name = q?.displayName || key) => { if (q) out.push({ ...q, key, name }); };
    const same = (a, b) => a && a.resetAt === b.resetAt && rest(a) === rest(b);
    const is = {
      gemini: (id) => id.startsWith("gemini-") && !/image|argon/.test(id),
      gemini_argon: (id) => id.startsWith("gemini-") && id.includes("argon"),
      claude: (id) => id.startsWith("claude-"),
    };
    for (const [family, pool, name] of [["gemini", "gemini", "Gemini (Flash / Pro)"], ["gemini_argon", "gemini_argon", "Gemini 4 Argon"], ["claude", "claude_gpt", "Claude (Sonnet / Opus)"]]) {
      const session = all[`${pool}_session`], weekly = all[`${pool}_weekly`];
      const models = Object.keys(all).filter(is[family]).map((id) => all[id]);
      if (session) add(session, `${pool}_session`);
      else if (models.length) {
        const q = models.reduce((a, b) => (rest(b) < rest(a) ? b : a));
        // Not when it only repeats the week, or for Argon the allowance of Gemini.
        const told = family === "gemini_argon" ? weekly || same(all.gemini_session, q) || same(all.gemini_weekly, q)
          : weekly && weekly.resetAt === q.resetAt && !q.remainingPercentage;
        if (!told) add(q, family, name);
      }
      add(weekly, `${pool}_weekly`);
    }
    // GPT models belong to the allowance of Claude, where that is told.
    const claude = all.claude_gpt_session || all.claude_gpt_weekly;
    for (const [id, q] of Object.entries(all)) {
      const other = !/^(gemini|claude)-/.test(id) && !/_(session|weekly)$/.test(id);
      if (id.includes("image") || (other && !claude)) add(q, id);
    }
    return out;
  }

  // Names that we give are translated, those of a provider are not.
  const skip = (q) => (q.ours ? {} : { "data-i18n-skip": true });
  const left = (q) => q.remainingPercentage != null && Number.isFinite(+q.remainingPercentage) ? +q.remainingPercentage : +q.total > 0 ? (1 - (+q.used || 0) / +q.total) * 100 : 100;
  const measured = (q) => !q.unlimited && +q.total > 0;
  function limit(card, q) {
    const total = +q.total || 0, used = +q.used || 0, rest = left(q), unit = q.currency || q.unit;
    const balance = q.isCreditBalance || /^Balance \(/.test(q.key), open = !measured(q), note = q.emptyMessage || q.message;
    const level = rest <= 10 ? "low" : rest <= 30 ? "mid" : "ok";
    const end = q.neverExpires ? "Never expires" : q.resetAt ? until(q.resetAt, q.recurring === false ? "Expires" : "Resets")
      : /^https:\/\//.test(q.detailUrl || "") ? el("a", { href: q.detailUrl, target: "_blank", rel: "noopener noreferrer" }, "See details") : null;
    const value = q.message ? null : balance ? amount(total, unit) : open ? `${amount(used, unit)} ${t("used")}` : `${Math.round(rest)}% ${t("left")}`;
    return el("div", { class: "limit" },
      el("div", {}, el("span", skip(q), q.name),
        el("button", { type: "button", class: "icon", title: "Hide", "aria-label": `${t("Hide")} ${q.name}`, onclick: () => hide(card, q.key, true) }, icon("visibility_off")), el("b", {}, value)),
      open || balance ? null : el("progress", { class: level, max: "100", value: String(Math.max(0, Math.min(100, rest))), "aria-label": q.name }),
      el("small", {}, note || (open || balance ? "" : `${isMoney(unit) ? amount(used, unit) : number(used)} / ${amount(total, unit)}`), end));
  }

  // Rows are hidden for all accounts of a provider: {codex: {hidden: ["Weekly"]}}.
  let hidden = JSON.parse(grid.dataset.hidden || "null") || {}, saving = Promise.resolve();
  const keysOf = (all, provider) => (Array.isArray(all[provider]?.hidden) ? all[provider].hidden : []);
  const isHidden = (card, key) => keysOf(hidden, card.dataset.provider).includes(key);
  function hide(card, key, on) {
    const provider = card.dataset.provider;
    saving = saving.then(async () => {
      // Read again: another window may have changed it.
      const all = (await api("/api/settings")).quotaVisibility || {}, keys = new Set(keysOf(all, provider));
      keys[on ? "add" : "delete"](key);
      const next = { ...all, [provider]: { ...all[provider], hidden: [...keys] } };
      await api("/api/settings", { method: "PATCH", body: { quotaVisibility: next } });
      hidden = next;
      for (const other of cards) if (other.dataset.provider === provider && other.data) draw(other);
      arrange();
    }).catch((e) => toast(e.message, false));
  }

  // Spends one reset of a Codex or Claude account, after a question: it cannot be taken back.
  function resets(card, credits) {
    const claude = card.dataset.provider === "claude", count = +credits?.availableCount || 0;
    if (!credits || (claude ? !credits.grants?.length : card.dataset.provider !== "codex")) return null;
    const button = el("button", { type: "button", onclick: async () => {
      const message = `${t("Refills the limits of this account now.")} ${t("This cannot be undone.")}`;
      if (!await RO.ask({ title: "Reset limit", message, confirm: "Reset now" })) return;
      button.disabled = true;
      try {
        if (claude) await api(address(card, "/claude-reset"), { method: "POST", body: { grantId: credits.nextGrantId } });
        else await api(address(card, "/codex-reset-credits"), { method: "POST" });
        await load(card, true);
      } catch (e) {
        button.disabled = false;
        button.after(el("p", { class: "warn", role: "alert" }, e.message));
      }
    } }, "Reset limit");
    return el("div", { class: "resets" },
      el("small", {}, `${t("Resets left:")} ${count}`, credits.expiresAt ? ` · ${t("Use by")} ${new Date(credits.expiresAt).toLocaleDateString(lang)}` : ""),
      el("span", {}, el("button", { type: "button", onclick: () => list(card, credits) }, "Show all"), count ? button : null));
  }

  const REFILLS = { five_hour: "5-hour limit", seven_day: "Weekly limit", seven_day_overage_included: "Weekly limit", seven_day_opus: "Weekly limit of Opus", seven_day_sonnet: "Weekly limit of Sonnet" };
  const past = (time) => time && Date.parse(time) <= Date.now();
  function grantStatus(g) {
    if (!(g.resetsLeft > 0)) return "Used";
    if (g.paused) return "Paused";
    if (past(g.endsAt)) return "Expired";
    if (g.usableNow) return "Ready to use";
    if (g.startsAt && !past(g.startsAt)) return "Not started yet";
    return g.useRequiresLimit ? "Only when a limit is reached" : "Not available";
  }
  const CREDIT = { available: "Ready to use", redeemed: "Used", consumed: "Used", used: "Used", expired: "Expired" };
  /** Every reset of an account, with its state and its last day. */
  async function list(card, credits) {
    const claude = card.dataset.provider === "claude", body = el("div", { class: "reset-list" }, el("p", {}, "Loading…"));
    const dialog = el("dialog", { class: "picker lg-surface", "aria-label": "Resets" },
      el("header", {}, el("h3", {}, "Resets"), el("button", { type: "button", class: "icon", "data-close": true, "aria-label": "Close" }, icon("close"))), body);
    dialog.addEventListener("close", () => dialog.remove());
    document.body.append(dialog);
    dialog.showModal();
    try {
      const found = claude ? credits.grants : (await api(address(card, "/codex-reset-credits"))).credits || [];
      const last = (x) => Date.parse((claude ? x.endsAt : x.expiresAt) || "") || Infinity;
      const lines = [...found].sort((a, b) => (last(a) > last(b)) - (last(a) < last(b))).map((x) => claude
        ? [grantStatus(x), `${x.resetsLeft} / ${x.resetsTotal}`, [...new Set((x.clears || []).map((c) => t(REFILLS[c])).filter(Boolean))].join(", ") || "—", date(x.endsAt)]
        : [past(x.expiresAt) && x.status === "available" ? "Expired" : CREDIT[x.status] || x.status, date(x.grantedAt), date(x.expiresAt)]);
      const heads = claude ? ["Status", "Left", "Refills", "Use by"] : ["Status", "Received", "Use by"];
      body.replaceChildren(lines.length ? el("table", {}, el("thead", {}, el("tr", {}, heads.map((h) => el("th", {}, h)))),
        el("tbody", {}, lines.map((line) => el("tr", {}, line.map((cell) => el("td", {}, cell))))))
        : el("p", {}, "This account has no resets."));
    } catch (e) { body.replaceChildren(el("p", { class: "warn", role: "alert" }, e.message)); }
  }

  /** Draws what the provider has answered. */
  function draw(card) {
    const { data } = card, box = $("[data-limits]", card), plan = $("[data-plan]", card);
    plan.hidden = !data.plan;
    plan.textContent = data.plan || "";
    const all = rows(card.dataset.provider, data.quotas), shown = all.filter((q) => !isHidden(card, q.key)), away = all.filter((q) => isHidden(card, q.key));
    // For the order, the filter and the two buttons: the tightest limit and the next reset.
    const rest = shown.filter(measured).map(left);
    card.left = rest.length ? Math.min(...rest) : 101;
    card.next = Math.min(Infinity, ...shown.map((q) => Date.parse(q.resetAt)).filter(Number.isFinite));
    card.state = data.message ? "error" : card.left <= 10 ? "low" : "ok";
    box.replaceChildren(...[...shown.map((q) => limit(card, q)),
      away.length ? el("div", { class: "away" }, el("small", {}, "Hidden:"), away.map((q) => el("button", { type: "button", title: t("Show this again"), ...skip(q), onclick: () => hide(card, q.key, false) }, q.name))) : null,
      resets(card, data.resetCredits),
      data.message || !all.length ? el("p", {}, data.message || "This provider reports no limits.") : null].filter(Boolean));
  }

  /** `force` passes over an answer that the server has kept. */
  async function load(card, force) {
    const box = $("[data-limits]", card);
    box.ariaBusy = "true";
    if (!box.querySelector(".limit")) box.replaceChildren(el("div", { class: "skeleton" }), el("div", { class: "skeleton" }));
    try {
      card.data = await api(address(card, force ? "?force=1" : ""));
      draw(card);
    } catch (e) {
      Object.assign(card, { data: null, state: "error", left: 101, next: Infinity });
      box.replaceChildren(el("p", { class: "warn", role: "alert" }, e.message),
        el("button", { type: "button", onclick: () => load(card, true) }, "Try again"));
    } finally {
      box.ariaBusy = "false";
      arrange();
    }
  }

  const bar = $(".quota-bar");
  const [search, provider, status, sort, auto] = ["[type=search]", "[data-quota-provider]", "[data-quota-status]", "[data-quota-sort]", "[data-quota-auto]"].map((s) => $(s, bar));
  const cards = $$("[data-quota]", grid);
  for (const card of cards) $("header", card).append(el("button", { type: "button", class: "icon", title: "Refresh", "aria-label": "Refresh", onclick: () => load(card, true) }, icon("refresh")));
  const pages = $("[data-quota-pages]"), size = $("[data-quota-size]", pages);
  const [back, next, where] = ["[data-quota-back]", "[data-quota-next]", "[data-quota-page]"].map((s) => $(s, pages));
  let page = 0;
  const isOn = (card) => card.dataset.on === "true";
  const fitsStatus = (card) => !status.value || (status.value === "off" ? !isOn(card)
    : isOn(card) && (card.state === status.value || (status.value === "ok" && card.state === "low")));
  /** The cards that fit the search and the filters, in order. */
  function chosen() {
    const text = search.value.trim().toLowerCase();
    const words = (card) => ($("header", card).textContent + $("[data-limits]", card).textContent).toLowerCase();
    const fits = cards.filter((card) => words(card).includes(text) && (!provider.value || card.dataset.provider === provider.value) && fitsStatus(card));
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
    for (const [button, label, found] of [[stop, "Turn off empty", empty()], [start, "Turn on available", available()]]) {
      button.hidden = !found.length;
      button.lastChild.textContent = `${t(label)} (${found.length})`;
    }
    return shown;
  }

  // Both buttons mean the accounts that are on the page now.
  const [stop, start] = ["[data-quota-stop]", "[data-quota-start]"].map((s) => $(s, bar)), EMPTY = 5;
  const known = (card) => !card.hidden && card.state && card.state !== "error" && card.left <= 100;
  const empty = () => cards.filter((card) => known(card) && isOn(card) && card.left <= EMPTY);
  const available = () => cards.filter((card) => known(card) && !isOn(card) && card.left > EMPTY);
  async function turn(list, on) {
    stop.disabled = start.disabled = true;
    try {
      for (const card of list) {
        await api(`/api/providers/${encodeURIComponent(card.dataset.quota)}`, { method: "PUT", body: { isActive: on } });
        card.dataset.on = String(on);
        $("[data-off]", card).hidden = on;
      }
      toast(on ? "The accounts are on again" : "The accounts are turned off");
    } catch (e) { toast(e.message, false); }
    stop.disabled = start.disabled = false;
    arrange();
  }
  stop.addEventListener("click", async () => {
    const list = empty(), names = list.map((card) => `• ${$("header strong", card).textContent} · ${$("header small", card).textContent}`);
    const message = `${t("A limit of these accounts is used up. They get no requests until you turn them on again.")}\n\n${names.join("\n")}`;
    if (await RO.ask({ title: "Turn off empty accounts?", message, confirm: "Turn off" })) turn(list, false);
  });
  start.addEventListener("click", () => turn(available(), true));

  const unasked = (card) => !card.state && $("[data-limits]", card).ariaBusy !== "true";
  // A page that is turned to has not been asked for yet.
  const leaf = (by) => { page = Math.max(0, page + by); some(arrange().filter(unasked)); };
  back.addEventListener("click", () => leaf(-1));
  next.addEventListener("click", () => leaf(1));
  const kept = localStorage.getItem("quota:size");
  if ([...size.options].some((o) => o.value === kept)) size.value = kept;
  size.addEventListener("change", () => { localStorage.setItem("quota:size", size.value); page = 0; leaf(0); });
  for (const [name, field] of Object.entries({ provider, status, sort })) {
    field.value = localStorage.getItem(`quota:${name}`) || "";
    if (field.selectedIndex < 0) field.value = "";
    field.addEventListener("change", () => { localStorage.setItem(`quota:${name}`, field.value); page = 0; all(true); });
  }
  search.addEventListener("input", () => leaf(-page));
  auto.checked = localStorage.getItem("quota:auto") !== "off";
  auto.addEventListener("change", () => localStorage.setItem("quota:auto", auto.checked ? "on" : "off"));
  async function some(queue, force) {
    await Promise.all([1, 2, 3, 4].map(async () => { for (let card; (card = queue.shift());) await load(card, force); }));
  }
  /** Asks for this page; an order or a filter by the limits needs those of every account. */
  async function all(missing, force) {
    const wanted = (status.value && status.value !== "off") || sort.value ? [...cards] : arrange();
    await some(missing ? wanted.filter(unasked) : wanted, force);
    arrange();
  }
  const refresh = $("[data-quota-refresh]");
  let last = 0;
  async function again(force) {
    refresh.disabled = true;
    await all(false, force);
    refresh.disabled = false;
    last = Date.now();
    $("[data-quota-time]", bar).textContent = `${t("Updated")} ${new Date().toLocaleTimeString(lang, { hour: "2-digit", minute: "2-digit" })}`;
  }
  refresh.addEventListener("click", () => again(true));
  // Every minute while somebody looks at the page.
  const timer = setInterval(() => {
    if (!grid.isConnected) clearInterval(timer);
    else if (auto.checked && !document.hidden && !refresh.disabled && Date.now() - last > 60000) again();
  }, 5000);
  again();
});
