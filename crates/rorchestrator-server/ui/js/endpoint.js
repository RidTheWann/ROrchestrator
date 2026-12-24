// Keys: the page holds only a part of each. The whole key comes from the server on a click.
RO.on("[data-key]", (row) => {
  const { $, el, t, api, toast, icon } = RO;
  const code = $("code", row), masked = code.textContent;
  const show = $("[name=action][value=show-key]", row).form, label = $("button", show);
  const read = async () => (await api(`/api/keys/${encodeURIComponent(row.dataset.key)}`)).key.key;
  let shown = false;
  const draw = (key) => {
    shown = key !== undefined;
    code.textContent = shown ? key : masked;
    label.textContent = t(shown ? "Hide" : "Show");
  };
  show.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (shown) return draw();
    try { draw(await read()); } catch (error) { toast(error.message, false); }
  });
  code.after(" ", el("button", {
    type: "button", class: "icon", "aria-label": "Copy key", title: "Copy key",
    onclick: async () => {
      try {
        const key = await read();
        try { await navigator.clipboard.writeText(key); }
        catch { draw(key); throw new Error(t("Cannot reach the clipboard. Copy the key from the row.")); }
        toast("Copied");
      } catch (error) { toast(error.message, false); }
    },
  }, icon("content_copy")));
});

// A tunnel takes a while to open. The button says so until there is an answer.
RO.on(".endpoint form", (form) => {
  const button = RO.$("button", form), label = button.textContent;
  form.addEventListener("submit", () => {
    button.textContent = RO.t("This can take a minute…");
    const end = (event) => {
      if (event.detail) return;
      button.textContent = label;
      document.removeEventListener("ro:work", end);
    };
    document.addEventListener("ro:work", end);
  });
});

// The steps of Tailscale on its own site: looks whether they are done, then goes on.
RO.on("[data-tailscale]", async (box) => {
  const { $, t, api, toast, refresh } = RO;
  const note = $("[role=status]", box), again = $("form", box);
  const enable = "/api/tunnel/tailscale-enable";
  note.textContent = t("This page goes on by itself when you are done there.");
  // About ten minutes.
  for (let tries = 0; tries < 200; tries++) {
    await new Promise((done) => setTimeout(done, 3000));
    if (!box.isConnected) return;
    if (again.ariaBusy === "true") continue;
    try {
      if (box.dataset.tailscale === "login") {
        // The next page may be the other step.
        if ((await api("/api/tunnel/tailscale-check")).loggedIn) return again.requestSubmit();
        continue;
      }
      const result = await api(enable, { method: "POST" });
      if (!box.isConnected) return;
      if (result.funnelNotEnabled) continue;
      if (!result.success) return again.requestSubmit();
      await refresh();
      return toast("Tailscale is on. Your address is ready.");
    } catch (error) {
      if (box.isConnected && again.ariaBusy !== "true") note.textContent = t(error.message);
    }
  }
  note.textContent = t("Press “Check again” when you are done.");
});

// The installation reports each step.
RO.on("[data-tailscale-install]", (box) => {
  const { $, el, t } = RO;
  const form = $("form", box), button = $("button", form), note = $("[role=status]", box), log = $("pre", box);
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (button.disabled) return;
    const password = form.elements.sudoPassword;
    button.disabled = true;
    note.textContent = t("Installing. This can take a few minutes.");
    log.textContent = "";
    log.hidden = false;
    try {
      const res = await fetch("/api/tunnel/tailscale-install", {
        method: "POST", credentials: "same-origin", headers: { "Content-Type": "application/json" },
        body: JSON.stringify(password?.value ? { sudoPassword: password.value } : {}),
      });
      if (password) password.value = "";
      if (!res.ok) throw new Error((await res.json().catch(() => ({}))).error || `HTTP ${res.status}`);
      const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
      let rest = "", ended = false;
      for (let part; !(part = await reader.read()).done;) {
        const events = (rest + part.value).split("\n\n");
        rest = events.pop();
        for (const event of events) {
          const [, name, data] = event.match(/^event: (\w+)\ndata: (.*)$/s) || [];
          const { message, error } = JSON.parse(data || "{}");
          if (name === "error") throw new Error(error);
          if (name === "done") ended = true;
          else if (message) { log.append(`${t(message)}\n`); log.scrollTop = log.scrollHeight; }
        }
      }
      if (!ended) throw new Error("Tailscale could not be installed");
      note.textContent = t("Installed. Connecting…");
      const next = el("form", { method: "post", hidden: true },
        el("input", { name: "action", value: "tunnel" }), el("input", { name: "id", value: "tailscale-enable" }));
      box.append(next);
      next.requestSubmit();
    } catch (error) {
      note.textContent = t(error.message);
      button.disabled = false;
    }
  });
});
