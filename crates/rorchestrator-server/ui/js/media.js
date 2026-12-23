RO.on(".media-preview", (box) => {
  const link = RO.$("a[download]", box);
  if (!link) return;
  link.href = box.firstElementChild.src;
  link.hidden = false;
});

RO.on("[data-voices]", (button) => {
  const { el, api, toast } = RO;
  const form = button.form;
  const voice = form.elements.voice;
  button.hidden = false;
  button.onclick = async () => {
    button.disabled = true;
    try {
      const result = await api(button.dataset.voices);
      const groups = Object.values(result.byLang || {});
      const voices = result.voices?.length ? result.voices : groups.flatMap(group => group.voices || []);
      if (!voices.length) throw new Error("No voices available");
      const lang = el("select", {class:"lg-inset"}, el("option", {value:""}, "All languages"));
      const picker = el("select", {class:"lg-inset"});
      const languages = new Map(voices.filter(v => v.lang).map(v => [v.lang, v.langName || v.lang]));
      for (const [code,label] of [...languages].sort((a,b) => a[1].localeCompare(b[1]))) {
        lang.append(el("option", {value:code}, label));
      }
      function draw() {
        picker.replaceChildren(el("option", {value:""}, "Choose voice"));
        for (const v of voices) {
          if (!v.id || (lang.value && lang.value !== v.lang)) continue;
          const title = [v.name || v.id, v.locale || v.lang, v.gender].filter(Boolean).join(" · ");
          picker.append(el("option", {value:v.id, "data-i18n-skip":true}, title));
        }
        picker.value = voice.value;
      }
      picker.onchange = () => {
        voice.value = picker.value;
        voice.dispatchEvent(new Event("input", {bubbles:true}));
      };
      lang.onchange = draw;
      draw();
      button.replaceWith(el("label", {}, "Filter voices", lang), el("label", {}, "Voice", picker));
    } catch (error) { toast(error.message, false); button.disabled = false; }
  };
});

// Generate a shell example locally, without resolving the selected API key.
RO.on("form[data-media]", (form) => {
  const { el, toast } = RO;
  const kind = form.dataset.media;
  const code = el("pre");
  const copy = el("button", {type:"button", class:"action"}, "Copy cURL");
  const box = el("details", {class:"media-command"}, el("summary", {}, "cURL"), code, copy);
  form.after(box);
  const quote = value => "'" + value.replaceAll("'", "'\"'\"'") + "'";
  function update() {
    if (!box.open) return;
    const fields = Object.fromEntries(new FormData(form));
    let url = location.origin + form.dataset.endpoint;
    if (kind === "tts" && fields.response_format === "json") url += "?response_format=json";
    const args = ["curl " + quote(url), '-H "Authorization: Bearer $API_KEY"'];
    if (fields.connection) args.push("-H " + quote("x-connection-id: " + fields.connection));
    try {
      const body = JSON.parse(fields.extra?.trim() || "{}");
      if (!body || Array.isArray(body) || typeof body !== "object") throw Error();
      const omit = ["action", "id", "keyId", "connection", "extra", "voice", "file", "question", "shape"];
      for (const [k, raw] of Object.entries(fields)) {
        if (omit.includes(k) || !raw.trim()) continue;
        if (kind === "tts" && k === "response_format" && ["mp3","json"].includes(raw)) continue;
        const val = raw.trim();
        body[k] = ["dimensions","max_characters","max_results","n"].includes(k) ? Number(val) : val;
      }
      if (kind === "tts" && fields.voice.trim()) body.model = body.model.replace(/\/+$/, "") + "/" + fields.voice.trim();
      if (kind === "systemone") {
        const instructions = fields.question.trim();
        if (fields.shape === "fields") body.fields = {summary:{type:"text",instructions:instructions || "Extract the key request summary."}};
        else body.questions = {is_urgent:{type:"noul",instructions:instructions || "Does this request require urgent attention?"}};
      }
      if (kind === "stt") {
        args.push("-F 'file=@audio.wav'");
        for (const [k,v] of Object.entries(body)) args.push("--form-string " + quote(k + "=" + v));
      } else {
        args.push("-H 'Content-Type: application/json'", "--data-raw " + quote(JSON.stringify(body,null,2)));
      }
      if (kind === "tts" && fields.response_format !== "json") args.push("-o speech." + fields.response_format);
      code.textContent = args.join(" " + String.fromCharCode(92) + "\n  ");
      copy.disabled = false;
    } catch {
      code.textContent = RO.t("Check the request fields and JSON object.");
      copy.disabled = true;
    }
  }
  box.ontoggle = update;
  form.addEventListener("input", update);
  form.addEventListener("change", update);
  copy.onclick = async () => {
    try { await navigator.clipboard.writeText(code.textContent); toast("Copied"); }
    catch { toast("Select the command to copy it.", false); }
  };
});
