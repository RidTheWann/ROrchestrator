// The console log: new lines come in at the end. The page follows them, unless somebody has
// scrolled up to read: then the text stays where it is.
RO.on("#log", (box) => {
  const pre = RO.$("pre", box), MOST = 200;
  const end = () => { pre.scrollTop = pre.scrollHeight; };
  function add(lines, anew) {
    const follows = pre.scrollHeight - pre.scrollTop - pre.clientHeight < 24;
    if (anew || !pre.firstElementChild) pre.replaceChildren();
    pre.append(...lines.map(({ line, level }) => RO.el("span", { "data-level": level, "data-i18n-skip": true }, line)));
    // Old lines go at the top.
    const height = pre.scrollHeight, top = pre.scrollTop;
    while (pre.childElementCount > MOST) pre.firstElementChild.remove();
    if (follows) end();
    else if (!anew) pre.scrollTop = top - (height - pre.scrollHeight);
  }
  end();
  const source = new EventSource("/api/translator/console-logs/stream");
  source.onmessage = (event) => {
    if (!box.isConnected) return source.close();
    const { type, logs, lines } = JSON.parse(event.data);
    if (type === "clear") pre.replaceChildren(RO.t("No logs yet."));
    else add(logs || lines, type === "init");
  };
  addEventListener("pagehide", () => source.close());
});
