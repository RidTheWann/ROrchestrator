import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const esbuildPath = path.resolve(
  __dirname,
  "../../rorchestrator-server/connect-ui/node_modules/esbuild/lib/main.js"
);
const esbuild = await import(pathToFileURL(esbuildPath).href);
const outDir = path.resolve(__dirname, "../assets");
fs.mkdirSync(outDir, { recursive: true });

const nodeMachineIdWrapper = path.join(__dirname, "node-machine-id-esm.mjs");
const aliasPlugin = {
  name: "bridge-aliases",
  setup(build) {
    build.onResolve({ filter: /^node-machine-id$/ }, (args) => {
      if (args.importer === nodeMachineIdWrapper) return null;
      return { path: nodeMachineIdWrapper };
    });
  },
};

// What the sign-ins, the renewals and the other services need besides.
const inHere = (...parts) => path.join(__dirname, ...parts);
const relative = (file) => path.relative(__dirname, file).replaceAll("\\", "/");
const isTheirs = (file) => /^(open-sse|src)\//.test(relative(file));
const find = (base) => ["", ".js", ".mjs", ".json", "/index.js"].map((end) => base + end).find((f) => fs.existsSync(f) && fs.statSync(f).isFile());
const instead = {
  // The models and efforts of ROrchestrator.
  "open-sse/providers/registry/index.js": inHere("registry.mjs"),
  // The sign-ins only want the network of it. All of it imports them back.
  "open-sse/index.js": inHere("open-sse/utils/proxyFetch.js"),
  "package.json": inHere("program.mjs"),
};
// To services this is ROrchestrator. The files of the services in `providers.mjs` stay as they are.
const KEEPS_NAME = /claude|antigravity|opencode|mimo|grok-?web|grokTls|chatgpt-?web|deepseek|webIdentity/i;
const rorchestratorPlugin = {
  name: "rorchestrator",
  setup(build) {
    build.onResolve({ filter: /^9router:registry$/ }, () => ({ path: inHere("open-sse/providers/registry/index.js") }));
    build.onResolve({ filter: /^@\/lib\/localDb$/ }, () => ({ path: inHere("nothing.cjs") }));
    // The browser is opened, and its answer received, by ROrchestrator.
    build.onResolve({ filter: /^(open|ora|chalk)$|\/utils\/(server|ui)\.js$/ }, ({ path: name, importer }) => (name.startsWith(".") && !relative(importer).startsWith("src/lib/oauth/") ? undefined : { path: inHere("nothing.cjs") }));
    build.onResolve({ filter: /^undici$/ }, ({ importer }) => (isTheirs(importer) ? { path: inHere("redirects.mjs") } : undefined));
    build.onResolve({ filter: /^(\.\.?|@|open-sse)\// }, ({ path: name, importer, resolveDir }) => {
      if (importer && !isTheirs(importer)) return;
      const base = name.startsWith("@/") ? inHere("src", name.slice(2)) : name.startsWith("open-sse/") ? inHere(name) : path.resolve(resolveDir, name);
      const file = find(base);
      return file && { path: instead[relative(file)] ?? file };
    });
    build.onLoad({ filter: /\.js$/ }, ({ path: file }) => {
      if (!isTheirs(file)) return;
      let text = fs.readFileSync(file, "utf8");
      if (relative(file) === "open-sse/utils/proxyFetch.js") {
        // A renewal goes through the proxy of its account.
        text = replaced(text, "export async function proxyAwareFetch(url, options = {}, proxyOptions = null) {", "$&\n  proxyOptions ??= globalThis.rorchestrator.proxy.getStore() ?? null;");
      }
      if (relative(file) === "open-sse/shared/commandCodeHeaders.js") {
        // The bridge runs in a folder of its own.
        text = replaced(text, "COMMAND_CODE_WORKING_DIR = process.cwd()", "COMMAND_CODE_WORKING_DIR = globalThis.rorchestrator.folder");
      }
      if (relative(file) === "src/lib/oauth/providers/claude.js") {
        // An account is known by its email: without one, the next sign-in would add it again.
        text = replaced(text, "    scope: tokens.scope,\n", "$&    email: tokens.account?.email_address,\n");
      }
      if (relative(file) === "open-sse/config/appConstants.js") {
        text = replaced(text, 'require("../../package.json").version', "globalThis.rorchestrator.version");
      }
      if (!KEEPS_NAME.test(relative(file))) text = text.replaceAll("9Router", "ROrchestrator").replaceAll("9router", "rorchestrator");
      return { contents: text.replace(/ with \{ type: "json" \}/g, ""), loader: "js" };
    });
  },
};
function replaced(text, old, by) {
  if (text.split(old).length !== 2) throw new Error(`9Router has changed: ${old}`);
  return text.replace(old, by);
}

const banner = {
  js: 'import { createRequire as __roCreateRequire } from "node:module"; const require = __roCreateRequire(import.meta.url);',
};

const external = [
  "playwright-core",
  "wreq-js",
  "@aws-sdk/credential-providers",
  "got-scraping",
];

await esbuild.build({
  entryPoints: [path.join(__dirname, "server.mjs")],
  bundle: true,
  minify: true,
  format: "esm",
  platform: "node",
  target: ["node20"],
  outfile: path.join(outDir, "open-sse-bridge.mjs"),
  banner,
  external,
  plugins: [aliasPlugin, rorchestratorPlugin],
  logLevel: "info",
});

const workerEntry = path.join(__dirname, "open-sse", "lib", "deepseek-pow-worker.mjs");
if (fs.existsSync(workerEntry)) {
  await esbuild.build({
    entryPoints: [workerEntry],
    bundle: true,
    minify: true,
    format: "esm",
    platform: "node",
    target: ["node20"],
    outfile: path.join(outDir, "deepseek-pow-worker.mjs"),
    banner,
    logLevel: "info",
  });
}

console.log("Bundled open-sse-bridge assets into", outDir);
