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
  plugins: [aliasPlugin],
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
