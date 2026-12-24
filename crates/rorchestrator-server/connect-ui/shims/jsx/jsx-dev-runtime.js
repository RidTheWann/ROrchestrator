import * as ReactJSX from "react/jsx-runtime";
import { jsx, jsxs, Fragment } from "./jsx-runtime.js";

export { jsx, jsxs, Fragment };

export function jsxDEV(type, props, key, isStaticChildren) {
  return isStaticChildren ? jsxs(type, props, key) : jsx(type, props, key);
}

export default { jsx, jsxs, jsxDEV, Fragment };
