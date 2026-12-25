// The bar of the small browser. It draws what the window tells it and sends orders back.
"use strict";

const $ = (s) => document.querySelector(s);
const order = (name, value) => window.__TAURI_INTERNALS__?.invoke("browser", { order: name, value: value == null ? null : String(value) });
const icon = (name) => {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg"), use = document.createElementNS("http://www.w3.org/2000/svg", "use");
  use.setAttribute("href", "#" + name);
  svg.append(use);
  return svg;
};
const button = (label, inside, act) => {
  const b = document.createElement("button");
  b.type = "button";
  b.title = label;
  b.setAttribute("aria-label", label);
  b.append(inside);
  b.onclick = act;
  return b;
};

const PLACES = [
  ["YouTube Music", "music.youtube.com", "#b3261e"], ["YouTube", "www.youtube.com", "#c4302b"], ["Spotify", "open.spotify.com", "#177a3e"],
  ["Instagram", "www.instagram.com", "#a8327a"], ["TikTok", "www.tiktok.com", "#33333a"], ["Facebook", "www.facebook.com", "#2b62c9"],
  ["X", "x.com", "#33333a"], ["WhatsApp", "web.whatsapp.com", "#177a3e"], ["Telegram", "web.telegram.org", "#22719f"],
  ["Discord", "discord.com/app", "#4a55c8"], ["Reddit", "www.reddit.com", "#b8400f"], ["Google", "www.google.com", "#2b62c9"],
];

let words = {}, state = { tabs: [], front: 0 }, hide;
const t = (text) => words[text] || text;
const tab = () => state.tabs.find((x) => x.id === state.front) || {};
const host = (url) => { try { return new URL(url).host.replace(/^www\./, ""); } catch { return ""; } };

function place([name, address, tint]) {
  const letter = document.createElement("b"), text = document.createElement("span");
  letter.textContent = name[0];
  letter.style.setProperty("--tint", tint);
  text.textContent = name;
  const b = button(name, letter, () => order("go", address));
  b.append(text);
  return b;
}

function draw(next) {
  const before = tab();
  state = next;
  words = next.look.words || {};
  document.documentElement.lang = next.look.lang || "en";
  document.documentElement.classList.toggle("dark", !!next.look.dark);
  document.documentElement.classList.toggle("still", !!next.look.still);
  const now = tab(), had = document.activeElement?.closest(".tab") && document.activeElement.getAttribute("role") === "tab";

  $("#tabs").replaceChildren(...next.tabs.map((x) => {
    const name = x.title || host(x.url) || t("New tab"), box = document.createElement("div"), text = document.createElement("span");
    const pick = button(x.awake || !x.url ? name : `${name} (${t("asleep, opens again when you choose it")})`, text, () => order("tab", x.id));
    text.textContent = name;
    if (x.url && !x.awake) pick.prepend(icon("moon"));
    pick.setAttribute("role", "tab");
    pick.setAttribute("aria-selected", x.id === next.front);
    box.className = "tab" + (x.id === next.front ? " on" : "") + (x.loading ? " loading" : "");
    box.append(pick);
    if (x.url || next.tabs.length > 1) {
      const end = button(t("Close tab"), icon("x"), () => order("close", x.id));
      end.classList.add("end");
      box.append(end);
    }
    return box;
  }));
  if (next.tabs.length < next.most) {
    const add = button(t("New tab"), icon("plus"), () => order("new"));
    add.id = "new";
    $("#tabs").append(add);
  }
  if (had) $("[aria-selected=true]")?.focus();

  const address = $("#address");
  if (document.activeElement !== address || before.id !== now.id) address.value = now.url || "";
  address.placeholder = t("Search or enter an address");
  address.setAttribute("aria-label", address.placeholder);
  const label = (s, text) => { const b = $(s); b.title = text; b.setAttribute("aria-label", text); return b; };
  label("[data-order=back]", t("Back")).disabled = !next.back;
  label("[data-order=forward]", t("Forward")).disabled = !next.forward;
  const phone = label("[data-order=phone]", t("Page for phones: lighter, and it fits a narrow window"));
  phone.disabled = !now.awake;
  phone.setAttribute("aria-pressed", !!now.phone);
  label("[data-order=outside]", t("Open in your own browser")).disabled = !now.url;
  label("[data-order=float]", t("Keep above other windows")).setAttribute("aria-pressed", next.floats);
  const again = label("#again", now.loading ? t("Stop") : t("Reload"));
  again.disabled = !now.awake;
  again.querySelector("use").setAttribute("href", now.loading ? "#x" : "#reload");

  const main = $("main"), was = main.hidden;
  main.hidden = !!now.url;
  $("h1").textContent = t("What would you like to open?");
  $("main p").textContent = t("Two tabs at most, so that it stays light. A tab that is silent and out of view goes to sleep after three minutes.");
  $("#shield").hidden = next.shield == null;
  $("#shield input").checked = !!next.shield;
  $("#shield span").textContent = t("Block trackers and many ads. Pages full of ads get much lighter, but a button like Continue with Facebook may do nothing.");
  if (!main.hidden && (was || before.id !== now.id)) address.focus();

  if (next.said) {
    const [what, ...file] = next.said.split(" "), out = $("output");
    out.textContent = what === "saved" ? `${t("Saved in Downloads:")} ${file.join(" ")}` : t("The download failed");
    out.hidden = false;
    clearTimeout(hide);
    hide = setTimeout(() => { out.hidden = true; }, 4000);
  }
}
window.draw = draw;

$("#places").append(...PLACES.map(place));
for (const b of document.querySelectorAll("[data-order]")) b.onclick = () => order(b.dataset.order);
$("#shield input").onchange = () => order("shield");
$("#again").onclick = () => order(tab().loading ? "stop" : "reload");
$("#way").onsubmit = (e) => {
  e.preventDefault();
  const address = $("#address");
  if (address.value.trim()) {
    address.blur();
    order("go", address.value);
  }
};
$("#address").onfocus = (e) => setTimeout(() => e.target.select());
document.onkeydown = (e) => {
  const key = e.key.toLowerCase(), ctrl = e.ctrlKey || e.metaKey;
  if (key === "escape" && e.target.id === "address") {
    e.target.value = tab().url || "";
    order("page");
  } else if (ctrl && key === "l") $("#address").focus();
  else if (ctrl && key === "t") order("new");
  else if (ctrl && key === "w") order("close", state.front);
  else if (key === "f5" || (ctrl && key === "r")) order("reload");
  else return;
  e.preventDefault();
};
document.oncontextmenu = (e) => { if (e.target.id !== "address") e.preventDefault(); };
order("ready");
