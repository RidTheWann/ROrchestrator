import * as ReactJSX from "react/jsx-runtime";

export const Fragment = ReactJSX.Fragment;

function toIconSprite(type, props, key, factory) {
  if (
    type === "span" &&
    props &&
    typeof props.className === "string" &&
    props.className.includes("material-symbols-outlined") &&
    typeof props.children === "string"
  ) {
    const name = props.children.trim();
    if (name && /^[a-z0-9_]+$/.test(name)) {
      const { children, ...rest } = props;
      if (rest["aria-hidden"] === undefined && !rest["aria-label"] && !rest.title) {
        rest["aria-hidden"] = "true";
      }
      const useEl = factory("use", { href: `/ui/icons.svg#${name}` });
      return factory("svg", { ...rest, children: useEl }, key);
    }
  }
  return factory(type, props, key);
}

export function jsx(type, props, key) {
  return toIconSprite(type, props, key, ReactJSX.jsx);
}

export function jsxs(type, props, key) {
  return toIconSprite(type, props, key, ReactJSX.jsxs);
}
