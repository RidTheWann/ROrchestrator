// Read the checkout as data. No application code or npm dependencies are loaded.
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { resolve, join, relative, dirname, sep } from "node:path";
import { fileURLToPath } from "node:url";
import assert from "node:assert/strict";

const root = fileURLToPath(new URL("../", import.meta.url));
const reference = resolve(process.argv[2] || "../9router");
const app = join(reference, "src/app");
const read = path => readFileSync(path, "utf8").replaceAll("\r\n", "\n");
const license = read(join(reference, "LICENSE")).trim();
assert.equal(read(join(root, "LICENSE")).replace(/^Copyright \(c\) 2026 Ridwan Gatro\n/m, "").trim(), license,
  "Original MIT terms or upstream copyright changed");
assert.match(read(join(root, "README.md")), /fork of \[9Router\]\(https:\/\/github.com\/decolua\/9router\)/i);
const ui = join(root, "crates/rorchestrator-server/ui");
assert.match(read(join(ui, "landing.html")), /fork of .*decolua\/9router.*MIT License/);
const logos = readdirSync(join(reference, "public/providers"));
for (const logo of logos) {
  const upstream = join(reference, "public/providers", logo);
  const local = join(ui, "providers", logo);
  const equal = logo.endsWith(".svg") ? read(upstream) === read(local) : readFileSync(upstream).equals(readFileSync(local));
  assert.ok(equal, "Provider logo changed: " + logo);
}
const locales = readdirSync(join(reference, "public/i18n/literals")).filter(f => f.endsWith(".json"));
const rebrand = text => text.replaceAll("9Router", "ROrchestrator").replaceAll("9router", "rorchestrator")
  .replaceAll("npx rorchestrator", "cargo run --locked --release -p rorchestrator-server");
let translations = 0;
for (const lang of locales) {
  const original = JSON.parse(read(join(reference, "public/i18n/literals", lang)));
  const local = JSON.parse(read(join(ui, "i18n", lang)));
  for (const [label, translation] of Object.entries(original)) {
    assert.equal(local[rebrand(label)], rebrand(translation), lang + " " + label);
    translations++;
  }
}
console.log(logos.length, "provider assets,", locales.length, "dictionaries,", translations, "reference entries checked.");
const entries = [];
for (const file of readdirSync(app, {recursive:true})) {
  if (!/(^|[\\/])(route|page)\.js$/.test(file)) continue;
  const path = "/" + dirname(file).split(sep).filter(p => !p.startsWith("(") && p !== ".").join("/");
  if (file.endsWith("page.js")) {
    entries.push("PAGE " + path);
    continue;
  }
  const source = read(join(app, file));
  const names = [...source.matchAll(/^export (?:async )?(?:function|const) (\w+)/gm)].map(m => m[1]);
  for (const [,list] of source.matchAll(/^export\s*\{([^}]+)\}/gm)) {
    names.push(...list.split(",").map(s => s.trim().split(/\s+as\s+/).at(-1)));
  }
  const methods = [...new Set(names.filter(n => /^(GET|HEAD|PUT|POST|DELETE|OPTIONS|PATCH)$/.test(n)))].sort();
  assert.ok(methods.length, "Check exports in " + relative(reference, join(app, file)));
  entries.push(methods.join(",") + " " + path);
}
const target = join(root, "crates/rorchestrator-server/tests/oracle/routes.txt");
const routes = entries.sort().join("\n") + "\n";
if (process.argv.includes("--write")) writeFileSync(target, routes);
else assert.equal(read(target), routes, "Upstream routes changed. Inspect before using --write.");
const pages = entries.filter(s => s.startsWith("PAGE ")).length;
const methods = entries.reduce((n, s) => n + (s.startsWith("PAGE ") ? 0 : s.split(",").length), 0);
console.log("MIT and attribution match. Reference inventory", entries.length - pages, "API paths,", methods, "methods,", pages, "pages.");
