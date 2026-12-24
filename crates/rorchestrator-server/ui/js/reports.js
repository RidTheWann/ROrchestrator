// Activity is global. Period totals in the page must not be overwritten by
// the all-time aggregates sent on the same connection.
RO.on(".usage-live", (root) => {
  if (!window.EventSource) return;
  const { $, $$, el, t } = RO;
  const nodes = $$("[data-usage-provider]", root);
  const list = $(".usage-recent", root);
  const heading = $("h3", list);
  const map = $(".usage-map", root);
  const router = $(".router-node", map);
  const counter = el("span", {class:"active-count", hidden:true});
  router.append(counter);
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("aria-hidden", "true");
  map.prepend(svg);
  const links = nodes.map(() => svg.appendChild(document.createElementNS(svg.namespaceURI, "path")));
  function layout() {
    const width = map.clientWidth, height = map.clientHeight;
    const compact = width < 510;
    const chipWidth = nodes.length <= 2 ? Math.min(width - 24, 184) : compact ? 96 : Math.min(168, width * .26);
    const cx = width / 2, cy = (height - 20) / 2;
    const rx = cx - chipWidth / 2 - 10, ry = cy - 36;
    const points = nodes.map((node,i) => {
      const angle = 2 * Math.PI * i / nodes.length;
      return [cx + rx * Math.sin(angle), cy - ry * Math.cos(angle)];
    });
    // Keep the scrollable list on small screens with many accounts.
    const collides = (x,y,a,b,w) => Math.abs(x-a) < w && Math.abs(y-b) < 48;
    const crowded = points.some(([x,y],i) =>
      collides(x,y,cx,cy,chipWidth/2 + (compact ? 32 : 90)) ||
      points.slice(0,i).some(([a,b]) => collides(x,y,a,b,chipWidth+5)));
    map.classList.toggle("radial", !crowded);
    map.classList.toggle("narrow-map", compact);
    if (crowded) return;
    map.style.setProperty("--node-width", chipWidth + "px");
    router.style.top = cy + "px";
    points.forEach(([x,y],i) => {
      const node = nodes[i];
      node.style.left = x + "px";
      node.style.top = y + "px";
      const mid = (cy+y)/2;
      links[i].setAttribute("d", "M "+cx+" "+cy+" C "+cx+" "+mid+" "+x+" "+mid+" "+x+" "+y);
    });
  }
  const resize = new ResizeObserver(layout);
  resize.observe(map);
  const visible = new Map();
  let timer, stream, error, previous;
  function activity(active) {
    clearTimeout(timer);
    const now = performance.now();
    let next = Infinity;
    for (const key of active) if (!visible.has(key)) visible.set(key, now + 800);
    for (const [key, until] of visible) {
      if (active.has(key)) continue;
      if (until <= now) visible.delete(key);
      else next = Math.min(next, until);
    }
    let count = 0;
    nodes.forEach((node,i) => {
      const key = node.dataset.usageProvider;
      const state = visible.has(key) ? "Active" : error === key ? "Error" : "Idle";
      if (state === "Active") count++;
      node.className = "node-" + state;
      links[i].setAttribute("class", node.className);
      node.title = t(state);
    });
    counter.hidden = !count;
    counter.textContent = String(count);
    if (next < Infinity) timer = setTimeout(() => activity(active), next - now);
  }
  let active = new Set();
  function connect() {
    if (stream || !root.isConnected || document.hidden) return;
    stream = new EventSource("/api/usage/stream");
    stream.addEventListener("activity", (event) => {
      const providers = JSON.parse(event.data);
      if (!Array.isArray(providers)) return;
      active = new Set(providers);
      activity(active);
    });
    stream.onmessage = (event) => {
      const data = JSON.parse(event.data);
      error = data.errorProvider;
      activity(active);
      const rows = data.recentRequests;
      if (!Array.isArray(rows) || JSON.stringify(rows) === previous) return;
      previous = JSON.stringify(rows);
      const literal = {"data-i18n-skip": true};
      const entries = rows.map(r => el("div", {class: "usage-item", ...literal},
        el("strong", literal, r.model), " ", r.provider,
        el("small", literal, r.timestamp ? RO.time(r.timestamp) : "—", ["", "↑" + (r.promptTokens || 0) + " ↓" + (r.completionTokens || 0), r.status].join(" · "))));
      list.replaceChildren(heading, ...(entries.length ? entries : [el("p", {}, "No requests yet.")]));
    };
  }
  function close() {
    clearTimeout(timer);
    stream?.close();
    stream = null;
  }
  const sync = () => document.hidden ? close() : connect();
  const observer = new MutationObserver(() => {
    if (root.isConnected) return;
    observer.disconnect();
    resize.disconnect();
    close();
    document.removeEventListener("visibilitychange", sync);
    window.removeEventListener("pagehide", close);
    window.removeEventListener("pageshow", connect);
  });
  observer.observe(document.body, {childList: true, subtree: true});
  document.addEventListener("visibilitychange", sync);
  window.addEventListener("pagehide", close);
  window.addEventListener("pageshow", connect);
  connect();
});

RO.on("[data-request-log]", (root) => {
  const { $, el, api } = RO;
  const toggle = el("input", {type:"checkbox", checked:true});
  const output = $("pre", root);
  let busy = false;
  async function load() {
    if (busy) return;
    busy = true;
    try {
      const lines = await api("/api/usage/request-logs");
      output.textContent = lines.join("\n") || RO.t("No requests yet.");
    } catch { toggle.checked = false; }
    finally { busy = false; }
  }
  root.prepend(el("div", {class:"line"}, el("label", {}, toggle, "Auto refresh"),
    el("button", {type:"button", class:"action", onclick:load}, "Refresh")));
  const timer = setInterval(() => {
    if (!root.isConnected) clearInterval(timer);
    else if (!document.hidden && toggle.checked) load();
  }, 5000);
});
