// Counts, copying, format detection while typing and the live answer of the translator.
RO.on("#translator", (form) => {
  "use strict";
  const { $, $$, api, toast, t } = RO;
  const steps = $$("[data-step]", form);
  const area = (n) => form.elements[`step-${n}`];
  const count = (n) => { $("[data-count]", steps[n - 1]).textContent = area(n).value ? `(${area(n).value.length} chars)` : ""; };
  const note = () => { form.elements.open.value = steps.filter((s) => s.open).map((s) => s.dataset.step).join(","); };
  for (const step of steps) step.addEventListener("toggle", note);
  note();

  let wait;
  async function detect() {
    let result = {};
    try {
      result = (await api("/api/translator/translate", { method: "POST", body: { step: 1, body: JSON.parse(area(1).value) } })).result;
    } catch { /* not a request yet */ }
    for (const field of $$("[data-meta]", form)) {
      field.textContent = result[field.dataset.meta] || "";
      field.parentElement.hidden = !field.textContent;
    }
  }
  form.addEventListener("input", (event) => {
    const n = +event.target.name?.slice(5);
    if (!n) return;
    count(n);
    if (n === 1) { clearTimeout(wait); wait = setTimeout(detect, 600); }
  });

  form.addEventListener("click", async (event) => {
    const copy = event.target.closest("[data-copy-step]");
    if (!copy) return;
    const text = area(copy.dataset.copyStep).value;
    if (!text) return;
    try { await navigator.clipboard.writeText(text); toast("Copied"); } catch { toast("Cannot reach the clipboard", false); }
  });

  // Shows the answer as it arrives. Without scripts it appears when it is complete.
  form.addEventListener("submit", async (event) => {
    if (event.submitter?.id !== "translator-send") return;
    event.preventDefault();
    const button = event.submitter, out = area(5);
    button.disabled = true;
    try {
      const target = JSON.parse(area(4).value);
      const provider = target.provider || $("[data-meta=provider]", form).textContent;
      const model = target.model || $("[data-meta=model]", form).textContent;
      if (!provider || !model) throw new Error("Missing provider or model. Please run step 1 first to detect them.");
      const save = (file, content) => api("/api/translator/save", { method: "POST", body: { file, content } });
      await save("4_req_target.json", area(4).value);
      const res = await fetch("/api/translator/send", {
        method: "POST", credentials: "same-origin", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider, model, body: target.body || target }),
      });
      if (!res.ok) throw new Error((await res.json().catch(() => ({}))).error || "Send failed");
      out.value = "";
      for (const step of steps) step.open = step.dataset.step === "5";
      const reader = res.body.pipeThrough(new TextDecoderStream()).getReader();
      for (let part; !(part = await reader.read()).done;) {
        out.value += part.value;
        out.scrollTop = out.scrollHeight;
        count(5);
      }
      await save("5_res_provider.txt", out.value);
    } catch (error) {
      toast(t(error.message), false);
    } finally {
      button.disabled = false;
    }
  });
});
