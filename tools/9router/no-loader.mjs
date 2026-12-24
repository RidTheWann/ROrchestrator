// In place of `open-sse/services/lazyRuntime.js`, which installs npm packages while it runs.
export async function loadRuntimeDep(name) {
  throw new Error(`${name} is not part of ROrchestrator`);
}
