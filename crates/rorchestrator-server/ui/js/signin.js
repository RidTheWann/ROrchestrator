// Sign-ins that finish somewhere else: asks the server until there is an answer.
RO.on("form[data-poll]", (form) => {
  "use strict";
  const { $, toast } = RO;
  const parse = (html) => new DOMParser().parseFromString(html, "text/html");
  let every = Math.max(2, +form.dataset.poll || 5) * 1000;
  $("[data-wait]", form).hidden = false;
  $("button", form).hidden = true;
  async function ask() {
    if (!form.isConnected) return;
    // The user is in another tab meanwhile, so this goes on in the background.
    const res = await fetch(location.href, { method: "POST", body: new URLSearchParams(new FormData(form)), credentials: "same-origin" }).catch(() => null);
    if (res?.redirected) { location.href = res.url; return; }
    const page = res && parse(await res.text()), notice = page && $("[data-notice]", page);
    if (notice) {
      toast($("p", notice)?.textContent || "The sign-in failed", false);
      $("[data-wait]", form).hidden = true;
      $("button", form).hidden = false;
      return;
    }
    every = Math.max(every, +(page && $("form[data-poll]", page)?.dataset.poll || 0) * 1000);
    setTimeout(ask, every);
  }
  setTimeout(ask, every);
});
