// The page of 9Router asks the address of a tunnel itself whether it works. Our pages may only talk
// to their own server (`connect-src 'self'` in `src/ui/mod.rs`), so the server looks instead.

/** In place of `fetch("<address of a tunnel>/api/health")`. */
export async function tunnelHealth(url, { signal } = {}) {
  const address = url.replace(/\/api\/health$/, "");
  // `reachable` is null while the server is looking, which takes it some seconds at most.
  for (let tries = 0; tries < 20; tries++) {
    const res = await fetch("/api/tunnel/status", { cache: "no-store", signal });
    if (!res.ok) break;
    const { tunnel, tailscale } = await res.json();
    const found = [tunnel, tailscale].find((t) => t && [t.publicUrl, t.tunnelUrl].includes(address));
    if (found?.reachable !== null) return { ok: found?.reachable === true };
    await new Promise((done) => setTimeout(done, 500));
  }
  return { ok: false };
}
