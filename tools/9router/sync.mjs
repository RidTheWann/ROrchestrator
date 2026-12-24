// Brings what ROrchestrator takes from 9Router (https://github.com/decolua/9router, MIT) up to date:
// - the tables in `crates/rorchestrator-providers/assets`, without losing what was changed here,
// - the logos of services,
// - the engine: its sign-in and request code as one file, for the services where that code is
//   newer than the Rust code (`crates/rorchestrator-exec/assets/9router`).
//
//   npm ci --ignore-scripts && node sync.mjs [--source <clone>] [--to <commit>] [--summary <file>]
//
// It runs code of 9Router, so give it no secrets. Nothing is written when there is no new version.
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { gzipSync } from "node:zlib";
import { build } from "esbuild";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "../..");
const TABLES = path.join(ROOT, "crates/rorchestrator-providers/assets");
const ENGINE = path.join(ROOT, "crates/rorchestrator-exec/assets/9router");
const LOGOS = path.join(ROOT, "crates/rorchestrator-server/ui/providers");
const URL_ = "https://github.com/decolua/9router";
/** The version that the Rust code was written after. */
const PORTED = "e6214d74";
/** Services that stay with the Rust code, and why. Changes to them have to be carried over by hand. */
const OWN = {
  codex: "effort levels and stored reasoning of its own", cursor: "its own protocol code",
  claude: "9Router rewrites requests to look like Claude Code", opencode: "9Router imitates the OpenCode program",
  "opencode-zen": "9Router imitates the OpenCode program", "mimo-free": "9Router imitates another program", mmf: "9Router imitates another program",
};
const own = (id) => OWN[id] || (/-web$|^veo-free$|^devin-cli$/.test(id) ? "a web session, which is used as it is" : "");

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
const before = fs.existsSync(path.join(ENGINE, "engine.json")) ? json(path.join(ENGINE, "engine.json")) : null;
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
const js = new Set(), byHand = {}, common = [];

// ---- the engine ----

const find = (base) => ["", ".js", ".mjs", ".json", "/index.js"].map((e) => base + e).find((f) => fs.existsSync(f) && fs.statSync(f).isFile());
const nothing = { path: path.join(HERE, "nothing.cjs") };
const plugin = {
  name: "9router",
  setup(b) {
    b.onResolve({ filter: /^(@\/|open-sse\/)/ }, ({ path: p }) => {
      const file = find(p.startsWith("@/") ? path.join(next, "src", p.slice(2)) : path.join(next, p));
      return file && place(file);
    });
    b.onResolve({ filter: /^\.\.?\// }, ({ path: p, resolveDir }) => {
      const file = resolveDir.startsWith(next) && find(path.resolve(resolveDir, p));
      return file ? place(file) : undefined;
    });
    // Not used here, and only there as an extra in 9Router.
    b.onResolve({ filter: /^(got-scraping|wreq-js|better-sqlite3|bun:sqlite|sql\.js|chalk|ora|@aws-sdk\/.+|playwright.*|patchright.*|puppeteer.*)$/ }, () => nothing);
    // Its packages come from here, in versions that are fixed in package-lock.json.
    b.onResolve({ filter: /^[^./]/ }, ({ path: p, resolveDir, kind }) => (resolveDir.startsWith(next) && !p.startsWith("node:") ? b.resolve(p, { resolveDir: HERE, kind }) : undefined));
  },
};
function place(file) {
  const name = path.relative(next, file).replaceAll("\\", "/");
  if (/^src\/lib\/(db\/|localDb|usageDb|requestDetailsDb)|^src\/models\//.test(name)) return nothing;
  if (name === "open-sse/services/lazyRuntime.js") return { path: path.join(HERE, "no-loader.mjs") };
  // The sign-ins only want the proxy settings of it. All of it imports them back, which a bundle cannot start.
  if (name === "open-sse/index.js") return { path: path.join(next, "open-sse/utils/proxyFetch.js") };
  return { path: file };
}
const license = fs.readFileSync(path.join(next, "LICENSE"), "utf8").trim().replaceAll("*/", "");
const made = await build({
  entryPoints: [path.join(HERE, "host.mjs")], bundle: true, platform: "node", format: "esm", target: "node22", minify: true, legalComments: "none", write: false, metafile: true, logLevel: "error", plugins: [plugin],
  banner: { js: `/* 9Router ${version}, ${URL_}\n\n${license}\n\nwith undici, ajv, jose, uuid, open, node-machine-id and socks-proxy-agent (MIT) */\nimport { createRequire as __r } from "node:module"; const require = __r(import.meta.url);` },
});
const code = Buffer.from(made.outputFiles[0].contents);
const used = new Set(Object.keys(made.metafile.inputs).map((f) => f.replaceAll("\\", "/").split(`${path.basename(next)}/`)[1]).filter(Boolean));
for (const file of files.filter((f) => used.has(f))) {
  const of = owners(file);
  if (!of.length) common.push(file);
  for (const id of of) {
    if (own(id)) (byHand[id] ??= []).push(file);
    else js.add(id);
  }
}

/** Starts the engine the way ROrchestrator does, and returns what it says about its sign-ins. */
async function start() {
  const file = path.join(work, "engine.mjs");
  fs.writeFileSync(file, code);
  const [major] = process.versions.node.split(".").map(Number);
  const child = spawn(process.execPath, ["--permission", `--allow-fs-read=${file}`, ...(major >= 25 ? ["--allow-net"] : []), file], { cwd: work, env: { SystemRoot: process.env.SystemRoot || "" }, stdio: ["pipe", "pipe", "pipe"] });
  let trouble = "";
  child.stderr.on("data", (d) => (trouble += d));
  try {
    return await new Promise((done, fail) => {
      createInterface({ input: child.stdout }).once("line", (line) => done(JSON.parse(line).flows));
      child.once("exit", () => fail(new Error(`The engine does not start: ${trouble.slice(0, 2000)}`)));
      setTimeout(() => fail(new Error("The engine does not answer")), 30_000).unref();
    });
  } finally {
    child.kill();
  }
}
const flows = await start();
const added = ids.filter((id) => !before_.has(id));
const info = {
  version, commit: to, ported, js: [...js].sort(), new: added.filter((id) => js.has(id)),
  // How a service signs in that the Rust code has never heard of.
  flows: Object.fromEntries(added.filter((id) => js.has(id) && flows[id]).map((id) => [id, flows[id]])),
  sha256: createHash("sha256").update(code).digest("hex"),
};
fs.mkdirSync(ENGINE, { recursive: true });
fs.writeFileSync(path.join(ENGINE, "engine.mjs.gz"), gzipSync(code, { level: 9 }));
fs.writeFileSync(path.join(ENGINE, "engine.json"), JSON.stringify(info, null, 1) + "\n");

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
- Sign-in and requests in JavaScript: ${info.js.length ? names(info.js) : "none, the Rust code is up to date"}
${list("Addresses that are new. Accounts can be sent there, so look at each one", newHosts.map(code_))}${list("To carry over by hand, because the Rust code has something of its own", Object.entries(byHand).map(([id, f]) => `${id} (${own(id)}): ${f.map(code_).join(", ")}`))}${list("Changed code that several services share. The Rust code may need the same", common.map(code_))}${list("Changed here and in 9Router; what is here stayed", conflicts.map(code_))}${list("Logos that were left out, because they are more than a picture", refused.map(code_))}${list("New models", plus.map(code_))}${list("Gone models", minus.map(code_))}`;
if (option("--summary")) fs.writeFileSync(option("--summary"), summary);
console.log(summary);
process.exit(0);
