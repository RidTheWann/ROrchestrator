import React from "react";
import { createRoot } from "react-dom/client";
import ProvidersPage from "@/app/(dashboard)/dashboard/providers/page.js";
import ProviderDetailPage from "@/app/(dashboard)/dashboard/providers/[id]/page.js";
import EndpointPageClient from "@/app/(dashboard)/dashboard/endpoint/EndpointPageClient.js";
import CLIToolsPageClient from "@/app/(dashboard)/dashboard/cli-tools/CLIToolsPageClient.js";
import ToolDetailClient from "@/app/(dashboard)/dashboard/cli-tools/[toolId]/ToolDetailClient.js";
import MitmPageClient from "@/app/(dashboard)/dashboard/mitm/MitmPageClient.js";
import { useHeaderFilterStore } from "@/store/headerFilterStore";
import { useHeaderSearchStore } from "@/store/headerSearchStore";
import { useNotificationStore } from "@/store/notificationStore";
import { initRuntimeI18n } from "@/i18n/runtime";

function bridgeHeaderFilter() {
  const form = document.querySelector("form.provider-filter");
  if (!form) return;
  const select = form.querySelector('select[name="status"]');
  const input = form.querySelector('input[name="q"]');
  const params = new URLSearchParams(window.location.search);
  const initStatus = params.get("status");
  const initQ = params.get("q");

  if (initStatus && select) {
    select.value = initStatus;
  }
  if (initQ && input) {
    input.value = initQ;
  }

  // Push initial values after the page effect registers defaults
  queueMicrotask(() => {
    if (initStatus) useHeaderFilterStore.getState().setValue(initStatus);
    if (initQ) useHeaderSearchStore.getState().setQuery(initQ);
  });

  form.addEventListener("submit", (e) => {
    e.preventDefault();
    if (select) useHeaderFilterStore.getState().setValue(select.value || "all");
    if (input) useHeaderSearchStore.getState().setQuery(input.value || "");
  });

  if (select) {
    select.addEventListener("change", () => {
      useHeaderFilterStore.getState().setValue(select.value || "all");
    });
  }
  if (input) {
    input.addEventListener("input", () => {
      useHeaderSearchStore.getState().setQuery(input.value || "");
    });
    input.addEventListener("search", () => {
      useHeaderSearchStore.getState().setQuery(input.value || "");
    });
  }
}

function bridgeNotifications() {
  const seen = new Set();
  const showFallbackToast = (message, ok) => {
    let box = document.getElementById("toasts");
    if (!box) {
      box = document.createElement("div");
      box.id = "toasts";
      document.body.appendChild(box);
    }
    const item = document.createElement("div");
    item.className = `toast ${ok ? "" : "bad"}`;
    item.setAttribute("role", ok ? "status" : "alert");
    const p = document.createElement("p");
    p.textContent = message;
    item.appendChild(p);
    box.appendChild(item);
    setTimeout(() => item.remove(), ok ? 4500 : 10000);
  };

  useNotificationStore.subscribe((state) => {
    for (const n of state.notifications) {
      if (seen.has(n.id)) continue;
      seen.add(n.id);
      const ok = n.type === "success" || n.type === "info";
      const text = n.title ? `${n.title}: ${n.message}` : n.message;
      if (typeof window.RO?.toast === "function") {
        window.RO.toast(text, ok);
      } else {
        showFallbackToast(text, ok);
      }
      // Clear from store so it doesn't accumulate
      useNotificationStore.getState().removeNotification(n.id);
    }
  });
}

function renderPage(page, { providerId, toolId, machineId }) {
  switch (page) {
    case "providers":
      return <ProvidersPage />;
    case "provider-detail":
      return <ProviderDetailPage />;
    case "endpoint":
      return <EndpointPageClient machineId={machineId} />;
    case "cli-tools":
      return <CLIToolsPageClient machineId={machineId} />;
    case "cli-tool-detail":
      return <ToolDetailClient toolId={toolId} machineId={machineId} />;
    case "mitm":
      return <MitmPageClient machineId={machineId} />;
    default:
      return null;
  }
}

async function boot() {
  const rootEl = document.getElementById("connect-root");
  if (!rootEl) return;

  const page = rootEl.dataset.connectPage || "";
  const providerId = rootEl.dataset.providerId || "";
  const toolId = rootEl.dataset.toolId || "";
  const machineId = rootEl.dataset.machineId || "";

  window.__RO_CONNECT__ = {
    params: {
      id: providerId,
      toolId,
    },
  };

  const view = renderPage(page, { providerId, toolId, machineId });
  if (!view) return;

  bridgeNotifications();
  if (page === "providers") bridgeHeaderFilter();

  // Load i18n dictionary first so initial render & translate() work immediately
  await initRuntimeI18n(rootEl);

  // Guard against SSR fallback markup leaking into React
  rootEl.innerHTML = "";
  const root = createRoot(rootEl);
  root.render(view);
}

if (document.readyState === "loading") {
  document.addEventListener("DOMContentLoaded", boot, { once: true });
} else {
  boot();
}
