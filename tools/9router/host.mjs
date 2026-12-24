// The door between ROrchestrator and the sign-in and request code of 9Router. It reads one JSON
// call per line and answers in lines with the same id; `crates/rorchestrator-exec/src/js_engine.rs`
// is the other side. It opens no port and writes no file.
import "./quiet.mjs";
import { createInterface } from "node:readline";

// One after the other: these import each other, and the bundle starts them in this order.
await import("open-sse/utils/proxyFetch.js");
const { getExecutor } = await import("open-sse/executors/index.js");
const { refreshTokenByProvider } = await import("open-sse/services/tokenRefresh.js");
const oauth = await import("@/lib/oauth/providers.js");

const log = { debug() {}, info() {}, warn() {}, error() {}, log() {} };
const write = (line) => new Promise((done) => process.stdout.write(JSON.stringify(line) + "\n", done));

const calls = {
  async execute(a, signal, send) {
    const sent = await getExecutor(a.provider).execute({
      model: a.model, body: a.body, stream: a.stream, credentials: a.credentials, proxyOptions: a.proxy, providerOverrides: a.overrides,
      providerSessionId: a.sessionId || undefined, clientTool: a.clientTool || undefined, clientRequestedStreaming: a.buffersJson ? false : undefined, signal, log,
    });
    const { status, headers, body } = sent.response;
    await send({ head: { status, headers: [...headers].filter(([name]) => !/^(content-encoding|content-length|transfer-encoding|connection)$/i.test(name)), url: sent.url || "", sent: sent.headers || null, body: sent.transformedBody ?? null } });
    if (body) for await (const chunk of body) await send({ chunk: Buffer.from(chunk).toString("base64") });
  },
  refresh: (a) => refreshTokenByProvider(a.provider, a.credentials, log),
  rejected: (a) => getExecutor(a.provider).refreshCredentials(a.credentials, log, a.proxy),
  authorize: (a) => oauth.generateAuthData(a.provider, a.redirect, a.meta),
  exchange: (a) => oauth.exchangeTokens(a.provider, a.code, a.redirect, a.verifier, a.state, a.meta),
  device: (a) => oauth.requestDeviceCode(a.provider, a.challenge, a.options),
  poll: (a) => oauth.pollForToken(a.provider, a.code, a.verifier, a.extra),
};

const running = new Map();
createInterface({ input: process.stdin }).on("line", async (line) => {
  const { id, call, args, cancel } = JSON.parse(line);
  if (cancel) return running.get(id)?.abort();
  const abort = new AbortController();
  running.set(id, abort);
  try {
    if (!Object.hasOwn(calls, call)) throw new Error("Unknown call");
    const value = await calls[call](args, abort.signal, (part) => write({ id, ...part }));
    await write({ id, done: value ?? null });
  } catch (e) {
    await write({ id, error: String(e?.message || e), status: Number(e?.status || e?.statusCode) || null });
  }
  running.delete(id);
}).on("close", () => process.exit(0));
// One broken call must not end the others.
process.on("uncaughtException", () => {});
process.on("unhandledRejection", () => {});
await write({ ready: true, flows: Object.fromEntries(Object.entries(oauth.PROVIDERS).map(([name, p]) => [name, p.flowType])) });
