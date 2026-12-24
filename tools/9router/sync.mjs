// Brings what ROrchestrator takes from 9Router (https://github.com/decolua/9router, MIT) up to date:
// - the tables in `crates/rorchestrator-providers/assets`, without losing what was changed here,
// - the logos of services,
// - the copies of its code in `open-sse-bridge` and `connect-ui`, and the two bundles made of them.
//
//   npm ci --ignore-scripts && node sync.mjs [--source <clone>] [--to <commit>] [--summary <file>]
//
// The folders of both bundles need `npm ci --ignore-scripts` as well. It runs code of 9Router, so
// give it no secrets. Nothing is written when there is no new version.
import { execFileSync, spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "../..");
const TABLES = path.join(ROOT, "crates/rorchestrator-providers/assets");
const EXEC = path.join(ROOT, "crates/rorchestrator-exec");
const INFO = path.join(EXEC, "assets/9router/version.json");
const BRIDGE = path.join(EXEC, "open-sse-bridge");
const PAGES = path.join(ROOT, "crates/rorchestrator-server/connect-ui");
const LOGOS = path.join(ROOT, "crates/rorchestrator-server/ui/providers");
const URL_ = "https://github.com/decolua/9router";
/** The version that the Rust code was written after. */
const PORTED = "e6214d74";
/** Services whose requests the Rust code makes, and why. */
const OWN = JSON.parse(fs.readFileSync(path.join(EXEC, "assets/9router/own.json"), "utf8"));
const own = (id) => OWN[id] || (id.endsWith("-web") ? OWN["*-web"] : "");
/** Code that poses as another program or gets past checks. It is not brought up to date by itself. */
const BY_HAND = /^open-sse\/(executors|services|utils|lib)\/.*(claude(Cloaking|TlsClient|CliVersion)|executors\/antigravity|antigravity429Guard|executors\/opencode(-zen)?\.js|opencode(TlsClient|Fingerprint)|mimo-free|(chatgpt|deepseek|gemini|grok|muse|perplexity|uc)-web|chatgptWebTools|grokTlsClient|veoaifree|deepseek-pow|webIdentity|browserPool|browserExecutableCheck|obscura|virtualDisplay)/;

const option = (name) => { const i = process.argv.indexOf(name); return i < 0 ? "" : process.argv[i + 1]; };
const work = fs.mkdtempSync(path.join(os.tmpdir(), "9router-sync-"));
process.on("exit", () => fs.rmSync(work, { recursive: true, force: true }));
const json = (file) => JSON.parse(fs.readFileSync(file, "utf8"));
const run = (program, args, options = {}) => execFileSync(program, args, { encoding: "utf8", maxBuffer: 1 << 28, ...options }).trim();

// ---- the two versions ----

let clone = option("--source");
if (!clone) {
  clone = path.join(work, "clone");
  run("git", ["clone", "--quiet", "--filter=blob:none", "--no-checkout", URL_, clone]);
}
const git = (...args) => run("git", ["-C", clone, ...args]);
/** A version is a commit called `# v1.2.3`; what comes after it is unfinished. */
const newest = () => git("log", "-1", "--format=%H", "-E", "--grep=^#? ?v[0-9]+\\.[0-9]+\\.[0-9]+", "HEAD");
const before = fs.existsSync(INFO) ? json(INFO) : null;
const from = git("rev-parse", before?.commit || PORTED), ported = git("rev-parse", PORTED);
const to = git("rev-parse", option("--to") || newest());
if (before && from === to) {
  console.log(`9Router ${before.version} is the newest version.`);
  process.exit(0);
}
function tree(commit) {
  const dir = path.join(work, commit.slice(0, 12));
  if (!fs.existsSync(dir)) {
    fs.mkdirSync(dir);
    git("archive", "--format=tar", "-o", `${dir}.tar`, commit, "open-sse", "src", "public/providers", "package.json", "LICENSE");
    run("tar", ["-xf", path.basename(`${dir}.tar`), "-C", path.basename(dir)], { cwd: work });
  }
  return dir;
}
const old = tree(from), next = tree(to), version = json(path.join(next, "package.json")).version;

// ---- tables ----

const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const isMap = (v) => v !== null && typeof v === "object" && !Array.isArray(v);
/** A list whose entries have an id of their own. */
const isKeyed = (v) => Array.isArray(v) && v.every((x) => isMap(x) && typeof x.id === "string") && new Set(v.map((x) => x.id)).size === v.length;
const conflicts = [];
/** What 9Router changed since `base`, put into `ours`. Where both changed the same thing, ours stays. */
export function merge(base, ours, theirs, at = "") {
  if (same(base, theirs) || same(ours, theirs)) return ours;
  if (same(base, ours)) return theirs;
  if (isMap(ours) && isMap(theirs)) {
    const out = {};
    for (const key of new Set([...Object.keys(theirs), ...Object.keys(ours)])) {
      const value = merge(isMap(base) ? base[key] : undefined, ours[key], theirs[key], `${at}/${key}`);
      if (value !== undefined) out[key] = value;
    }
    return out;
  }
  if (isKeyed(ours) && isKeyed(theirs)) {
    const map = (list) => Object.fromEntries((isKeyed(list) ? list : []).map((x) => [x.id, x]));
    const [b, o, t] = [map(base), map(ours), map(theirs)];
    return [...new Set([...Object.keys(t), ...Object.keys(o)])].map((id) => merge(b[id], o[id], t[id], `${at}/${id}`)).filter((x) => x !== undefined);
  }
  conflicts.push(at);
  return ours;
}
function tables(dir) {
  const file = `${dir}.json`;
  if (!fs.existsSync(file)) run(process.execPath, [path.join(HERE, "tables.mjs"), dir, file], { env: { PATH: process.env.PATH, SystemRoot: process.env.SystemRoot || "" } });
  return json(file);
}
const [was, is] = [tables(old), tables(next)];
for (const [name, theirs] of Object.entries(is)) {
  const file = path.join(TABLES, name);
  const merged = merge(was[name], json(file), theirs, name);
  fs.writeFileSync(file, JSON.stringify(merged, null, 1) + "\n");
}

// ---- logos ----

let logos = 0;
const refused = [];
/** Pictures only: an SVG opened by itself could run a script on the address of the dashboard. */
const isPicture = (name, bytes) => /^[\w.-]+\.(png|webp|jpe?g|svg)$/.test(name) && bytes.length < 1 << 20 && !(name.endsWith(".svg") && /<script|<foreignObject|\son\w+\s*=|javascript:|<!ENTITY/i.test(bytes.toString("utf8")));
for (const name of fs.readdirSync(path.join(next, "public/providers"))) {
  const read = (dir) => { try { return fs.readFileSync(path.join(dir, name)); } catch { return null; } };
  const [base, ours, theirs] = [read(path.join(old, "public/providers")), read(LOGOS), read(path.join(next, "public/providers"))];
  const text = (b) => (name.endsWith(".svg") ? b.toString("utf8").replaceAll("\r\n", "\n") : b.toString("latin1"));
  if (!ours || (base && text(base) === text(ours) && text(ours) !== text(theirs))) {
    if (!isPicture(name, theirs)) { refused.push(name); continue; }
    fs.writeFileSync(path.join(LOGOS, name), theirs);
    logos++;
  }
}

// ---- whose code changed ----

const registry = is["registry.json"], ids = registry.map((p) => p.id), before_ = new Set(tables(tree(ported))["registry.json"].map((p) => p.id));
const stem = (id) => id.replace(/-(cn|intl|global|partner|coding)$/, "");
const kebab = (s) => s.replace(/\.[a-z]+$/, "").replace(/([a-z0-9])([A-Z])/g, "$1-$2").toLowerCase();
/** The services that a file belongs to by its name, such as `services/minimaxCodeLease.js`. */
function owners(file) {
  for (const part of file.split("/").slice(1).map(kebab)) {
    const fits = [...new Set(ids.flatMap((id) => [id, stem(id)]))].filter((id) => part === id || part.startsWith(`${id}-`)).sort((a, b) => b.length - a.length)[0];
    if (fits) return ids.filter((id) => id === fits || stem(id) === fits || (stem(id) === stem(fits) && !ids.some((x) => x !== id && part.startsWith(x) && x.length > stem(fits).length)));
  }
  return [];
}
const files = git("diff", "--name-only", ported, to, "--", "open-sse/executors", "open-sse/services", "open-sse/shared", "open-sse/utils", "open-sse/config", "open-sse/lib", "src/lib/oauth").split("\n").filter(Boolean);
const changed = new Set(), byHand = {};

for (const file of files) {
  for (const id of owners(file)) {
    if (BY_HAND.test(file)) continue;
    if (own(id) && !file.startsWith("src/lib/oauth/")) (byHand[id] ??= []).push(file);
    else changed.add(id);
  }
}

// ---- the copies of its code ----

const COPIES = [
  // All of `open-sse` is there, of the rest only what is needed.
  { here: path.join(BRIDGE, "open-sse"), there: "open-sse", all: true },
  { here: path.join(BRIDGE, "src"), there: "src" },
  { here: path.join(PAGES, "vendor/open-sse"), there: "open-sse" },
  { here: path.join(PAGES, "vendor/src"), there: "src" },
];
const BUNDLES = [BRIDGE, PAGES];
const MADE = [path.join(EXEC, "assets/open-sse-bridge.mjs"), path.join(EXEC, "assets/deepseek-pow-worker.mjs"), path.join(ROOT, "crates/rorchestrator-server/ui/connect.js"), path.join(ROOT, "crates/rorchestrator-server/ui/connect.css")];
const walk = (dir) => (fs.existsSync(dir) ? fs.readdirSync(dir, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? walk(path.join(dir, e.name)) : [path.join(dir, e.name)])) : []);
const lines = (file) => { try { return fs.readFileSync(file).toString("latin1").replaceAll("\r\n", "\n"); } catch { return null; } };
const left = new Set(), kept = [];
function write(file, text) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, Buffer.from(text, "latin1"));
}
function copyOver() {
  for (const { here, there, all } of COPIES) {
    const names = new Set([...walk(here).map((f) => path.relative(here, f)), ...(all ? walk(path.join(next, there)).map((f) => path.relative(path.join(next, there), f)) : [])]);
    for (const name of names) {
      const shown = `${there}/${name.replaceAll("\\", "/")}`;
      const [base, ours, theirs] = [lines(path.join(old, there, name)), lines(path.join(here, name)), lines(path.join(next, there, name))];
      if (theirs === base || theirs === ours) continue;
      if (BY_HAND.test(shown)) left.add(shown);
      // Changed here, or only here.
      else if (ours !== base) kept.push(shown);
      else if (theirs === null) fs.rmSync(path.join(here, name));
      else write(path.join(here, name), theirs);
    }
  }
}
/** Builds a bundle. A file that the new version needs as well is brought in, and it is tried again. */
function bundle(dir) {
  for (let n = 0; n < 200; n++) {
    try {
      return run(process.execPath, ["build.mjs"], { cwd: dir, stdio: ["ignore", "pipe", "pipe"] });
    } catch (e) {
      const said = String(e.stderr), found = /Could not resolve "([^"]+)"[\s\S]*?\n\s+(\S.*?):\d+:\d+:/.exec(said);
      const copy = found && COPIES.find((c) => path.resolve(dir, found[2]).startsWith(c.here + path.sep));
      const name = copy && (found[1].startsWith("@/") ? `src/${found[1].slice(2)}` : found[1].startsWith("open-sse/") ? found[1] : path.posix.join(copy.there, path.relative(copy.here, path.dirname(path.resolve(dir, found[2]))).replaceAll("\\", "/"), found[1]));
      const file = name && ["", ".js", ".jsx", ".json", "/index.js"].map((end) => name + end).find((f) => fs.existsSync(path.join(next, f)) && fs.statSync(path.join(next, f)).isFile());
      const to = file && COPIES.find((c) => c.here.startsWith(dir) && file.startsWith(`${c.there}/`));
      const place = to && path.join(to.here, file.slice(to.there.length + 1));
      if (!place || fs.existsSync(place)) throw new Error(said.split("\n").filter((l) => l.includes("ERROR")).slice(0, 5).join("\n") || said.slice(0, 600));
      write(place, lines(path.join(next, file)));
    }
  }
  throw new Error("Too many files are missing");
}
/** Starts the bridge the way ROrchestrator does, and returns what it says about its sign-ins. */
async function start() {
  const file = path.join(work, "bridge.mjs");
  fs.copyFileSync(MADE[0], file);
  const child = spawn(process.execPath, [file], { cwd: work, env: { SystemRoot: process.env.SystemRoot || "", DATA_DIR: work }, stdio: ["pipe", "pipe", "pipe"] });
  let trouble = "";
  child.stderr.on("data", (d) => (trouble += d));
  child.stdin.write(JSON.stringify({ version: "0.0.0", folder: work, registry: json(path.join(TABLES, "registry.json")) }) + "\n");
  try {
    const port = await new Promise((done, fail) => {
      createInterface({ input: child.stdout }).on("line", (line) => line.startsWith("READY ") && done(line.slice(6)));
      child.once("exit", () => fail(new Error(`The bridge does not start: ${trouble.slice(0, 2000)}`)));
      setTimeout(() => fail(new Error("The bridge does not answer")), 30_000).unref();
    });
    const answer = await fetch(`http://127.0.0.1:${port}/call`, { method: "POST", body: JSON.stringify({ call: "flows", args: {} }) });
    return (await answer.json()).done;
  } finally {
    child.kill();
  }
}

// When the new code does not fit, the old one stays and a person has to look.
const safe = path.join(work, "safe");
const places = [...COPIES.map((c) => c.here), ...MADE];
places.forEach((p, i) => fs.cpSync(p, path.join(safe, String(i)), { recursive: true }));
let flows = before?.flows ?? {}, trouble = "";
try {
  copyOver();
  BUNDLES.forEach(bundle);
  flows = await start();
} catch (e) {
  trouble = e.message;
  places.forEach((p, i) => { fs.rmSync(p, { recursive: true, force: true }); fs.cpSync(path.join(safe, String(i)), p, { recursive: true }); });
  changed.clear();
}
const added = ids.filter((id) => !before_.has(id));
const info = {
  version, commit: to, ported,
  // The JavaScript of these is newer than the Rust code; there is no Rust code for the second.
  newer: [...changed].sort(),
  only: added.filter((id) => changed.has(id)),
  // How each service signs in.
  flows,
};
fs.writeFileSync(INFO, JSON.stringify(info, null, 1) + "\n");

// ---- what a person has to know ----

const names = (list) => list.map((id) => registry.find((p) => p.id === id)?.display?.name || id).join(", ");
const models = (t) => new Map(Object.entries(t["providers.json"].models).flatMap(([p, list]) => (Array.isArray(list) ? list : []).map((m) => [`${p}/${m.id}`, m])));
const [oldModels, newModels] = [models(was), models(is)];
const plus = [...newModels.keys()].filter((m) => !oldModels.has(m)), minus = [...oldModels.keys()].filter((m) => !newModels.has(m));
const hosts = (t) => new Set(JSON.stringify([t["registry.json"], t["providers.json"]]).match(/https?:\/\/[^\s"'\\/?#]+/g));
const newHosts = [...hosts(is)].filter((h) => !hosts(was).has(h));
const list = (title, items, most = 60) => (items.length ? `\n**${title}**\n${items.slice(0, most).map((x) => `- ${x}`).join("\n")}${items.length > most ? `\n- and ${items.length - most} more` : ""}\n` : "");
const code_ = (x) => `\`${x}\``;
const summary = `Takes over [9Router ${version}](${URL_}/compare/${from.slice(0, 12)}...${to.slice(0, 12)}).

- Services: ${registry.length}${added.length ? `, new since the Rust code: ${names(added)}` : ""}
- Models: ${plus.length} new, ${minus.length} gone. Logos: ${logos}
- Changed sign-ins and requests: ${changed.size ? names([...changed].sort()) : "none"}
${trouble ? `\n**The code of the new version does not fit into the bundles. It stayed as it was; only tables and logos are new**\n\n\`\`\`\n${trouble.replaceAll("`", "'").slice(0, 1500)}\n\`\`\`\n` : ""}${list("Addresses that are new. Accounts can be sent there, so look at each one", newHosts.map(code_))}${list("Changed in 9Router and not taken over: this code poses as another program or gets past checks. Whether to carry it over is up to you", [...left].sort().map(code_))}${list("The Rust code makes the requests of these. Look whether it has to follow", Object.entries(byHand).map(([id, f]) => `${id} (${own(id)}): ${f.map(code_).join(", ")}`))}${list("Changed here and in 9Router; what is here stayed", [...conflicts, ...new Set(kept)].map(code_))}${list("Logos that were left out, because they are more than a picture", refused.map(code_))}${list("New models", plus.map(code_))}${list("Gone models", minus.map(code_))}`;
if (option("--summary")) fs.writeFileSync(option("--summary"), summary);
console.log(summary);
process.exit(0);
