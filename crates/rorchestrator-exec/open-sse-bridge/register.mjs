import { register } from "node:module";
import { pathToFileURL } from "node:url";

const wrapperUrl = new URL("./node-machine-id-esm.mjs", import.meta.url).href;
const loaderCode = `
export async function resolve(specifier, context, nextResolve) {
  if (specifier === "node-machine-id" && context.parentURL !== ${JSON.stringify(wrapperUrl)}) {
    return { url: ${JSON.stringify(wrapperUrl)}, shortCircuit: true };
  }
  return nextResolve(specifier, context);
}
`;
register("data:text/javascript," + encodeURIComponent(loaderCode), pathToFileURL(import.meta.filename));
