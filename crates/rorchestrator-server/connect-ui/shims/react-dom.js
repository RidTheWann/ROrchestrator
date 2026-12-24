import * as ReactDOMReal from "react-dom";

let portalHost = null;

function getPortalHost() {
  if (portalHost && portalHost.isConnected) return portalHost;
  const div = document.createElement("div");
  div.className = "ref";
  div.setAttribute("data-connect-portal", "1");
  document.body.appendChild(div);
  portalHost = div;
  return div;
}

export * from "react-dom";
export default ReactDOMReal;

export function createPortal(children, container, key) {
  const target =
    typeof document !== "undefined" && container === document.body
      ? getPortalHost()
      : container;
  return ReactDOMReal.createPortal(children, target, key);
}
