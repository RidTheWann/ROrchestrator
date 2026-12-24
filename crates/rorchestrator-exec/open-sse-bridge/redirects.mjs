// `undici` for the code of 9Router, with the rule that `http.rs` has for redirects: what was sent
// does not go on to another address, and neither does anything that belongs to an account.
import { fetch as send } from "undici";
export * from "undici";

const MOST = 20;
const HARMLESS = new Set(["accept", "accept-language", "accept-encoding", "range"]);
const failed = (why, code) => Object.assign(new TypeError("fetch failed"), { cause: Object.assign(new Error(why), code && { code }) });

export async function fetch(input, options = {}) {
  const isOurs = (typeof input === "string" && URL.canParse(input)) || input instanceof URL;
  if (!isOurs || (options.redirect ?? "follow") !== "follow") return send(input, options);
  let url = new URL(input), { method = "GET", headers, body, ...rest } = options;
  for (let n = 0; n <= MOST; n++) {
    const answer = await send(url, { ...rest, method, headers, body, redirect: "manual" });
    const to = [301, 302, 303, 307, 308].includes(answer.status) && answer.headers.get("location");
    if (!to) return answer;
    await answer.body?.cancel();
    if (!URL.canParse(to, url)) throw failed("Invalid URL", "ERR_INVALID_URL");
    const next = new URL(to, url);
    if (!/^https?:$/.test(next.protocol)) throw failed("URL scheme must be a HTTP(S) scheme");
    const kind = method.toUpperCase();
    if ((answer.status === 303 && kind !== "HEAD") || (answer.status < 303 && kind === "POST")) {
      method = "GET";
      body = undefined;
      headers = [...new Headers(headers)].filter(([name]) => !/^content-(encoding|language|location|type|length)$/.test(name));
    }
    if (next.origin !== url.origin) {
      if (body != null || !/^(GET|HEAD)$/i.test(method)) throw new Error("Cross-origin redirect refused");
      headers = [...new Headers(headers)].filter(([name]) => HARMLESS.has(name));
    }
    url = next;
  }
  throw failed("redirect count exceeded");
}
