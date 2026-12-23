// Signs in on a web site in a window of the user's browser.
RO.on("[data-web-login]", (box) => {
  "use strict";
  const { $, api, t } = RO;
  const provider = box.dataset.webLogin, address = `/api/providers/web-login?provider=${encodeURIComponent(provider)}`;
  const profile = $("select", box), start = $("[data-start]", box), cancel = $("[data-cancel]", box), note = $("[role=status]", box);
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));
  const busy = (on) => { start.disabled = profile.disabled = on; cancel.hidden = !on; };
  const key = `weblogin:profile:${provider}`, saved = localStorage.getItem(key);
  if ([...profile.options].some((o) => o.value === saved)) profile.value = saved;
  profile.addEventListener("change", () => localStorage.setItem(key, profile.value));
  $("[data-new]", box).addEventListener("click", () => {
    const name = (prompt(t("New browser profile name (e.g. work, personal):")) || "").trim().replace(/[^a-zA-Z0-9_-]/g, "-").slice(0, 40);
    if (!name) return;
    if (![...profile.options].some((o) => o.value === name)) profile.append(new Option(name));
    profile.value = name;
    localStorage.setItem(key, name);
  });
  cancel.addEventListener("click", () => api(address, { method: "DELETE" }).catch(() => {}));
  start.addEventListener("click", async () => {
    busy(true);
    try {
      await api("/api/providers/web-login", { method: "POST", body: { provider, profile: profile.value } });
      note.textContent = t("A browser window has opened — log in there, this page updates itself.");
      for (;;) {
        await wait(2000);
        const now = await api(address).catch(() => null);
        if (!now || now.status === "running") continue;
        if (now.status !== "success") throw new Error(now.error || t(now.status === "cancelled" ? "Cancelled" : "Login failed"));
        note.textContent = t("Connected");
        await wait(1200);
        return void location.reload();
      }
    } catch (e) {
      note.textContent = e.message;
    }
    busy(false);
  });
});
