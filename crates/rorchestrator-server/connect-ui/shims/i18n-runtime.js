let translationMap = {};
let currentLocale = "en";
let reloadCallbacks = [];
const translationCache = new Map();
const translationLoads = new Map();
let observer = null;

export const TRANSLATABLE_ATTRIBUTES = ["placeholder", "title", "aria-label", "alt"];
const ATTRIBUTE_STATE = Symbol("i18nAttributeOriginals");

function activeLocale() {
  if (typeof document === "undefined") return "en";
  return (document.documentElement.lang || "en").trim() || "en";
}

async function loadTranslations(locale) {
  if (!locale || locale === "en") {
    translationMap = {};
    return;
  }
  if (translationCache.has(locale)) {
    translationMap = translationCache.get(locale);
    return;
  }
  let pending = translationLoads.get(locale);
  if (!pending) {
    pending = fetch(`/ui/i18n/${encodeURIComponent(locale)}.json`)
      .then((res) => {
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        return res.json();
      })
      .then((data) => {
        translationCache.set(locale, data || {});
        return data || {};
      })
      .finally(() => {
        translationLoads.delete(locale);
      });
    translationLoads.set(locale, pending);
  }
  try {
    translationMap = await pending;
  } catch {
    translationMap = {};
  }
}

export function translate(text) {
  if (!text || typeof text !== "string") return text;
  const core = text.trim();
  if (!core || currentLocale === "en") return text;
  const hit = Object.hasOwn(translationMap, core) ? translationMap[core] : null;
  if (!hit) return text;
  const start = text.indexOf(core);
  return text.slice(0, start) + hit + text.slice(start + core.length);
}

export function getCurrentLocale() {
  return currentLocale;
}

export function onLocaleChange(callback) {
  reloadCallbacks.push(callback);
  return () => {
    reloadCallbacks = reloadCallbacks.filter((cb) => cb !== callback);
  };
}

function shouldSkip(element) {
  for (let el = element; el; el = el.parentElement) {
    if (el.hasAttribute && el.hasAttribute("data-i18n-skip")) return true;
  }
  return false;
}

function processAttribute(element, name) {
  if (!element || typeof element.hasAttribute !== "function" || !element.hasAttribute(name)) return;
  if (shouldSkip(element)) return;
  const current = element.getAttribute(name);
  if (!current || !current.trim()) return;
  const state = element[ATTRIBUTE_STATE] || (element[ATTRIBUTE_STATE] = {});
  const original = state[name];
  const isOurTranslation = original != null && current === translate(original);
  if (original == null || (current !== original && !isOurTranslation)) {
    state[name] = current;
  }
  const translated = translate(state[name]);
  if (translated !== current) element.setAttribute(name, translated);
}

function processTextNode(node) {
  const current = node.nodeValue;
  if (!current || !current.trim()) return;
  const parent = node.parentElement;
  if (!parent || shouldSkip(parent)) return;
  if (parent.classList && parent.classList.contains("material-symbols-outlined")) return;
  const tagName = parent.tagName?.toLowerCase();
  if (["script", "style", "code", "pre", "colgroup", "table", "thead", "tbody", "tfoot", "tr", "select", "datalist", "optgroup", "svg", "use"].includes(tagName)) {
    return;
  }
  const isOurTranslation = node._translated != null && current === node._translated;
  const isSameAsOriginal = current === node._originalText;
  if (!isOurTranslation && !isSameAsOriginal) node._originalText = current;
  if (node._originalText == null) node._originalText = current;
  const translated = translate(node._originalText);
  node._translated = translated;
  if (translated !== node.nodeValue) node.nodeValue = translated;
}

function processElement(element) {
  if (!element) return;
  const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT, null, false);
  const nodes = [];
  let n;
  while ((n = walker.nextNode())) nodes.push(n);
  nodes.forEach(processTextNode);
  TRANSLATABLE_ATTRIBUTES.forEach((attr) => processAttribute(element, attr));
  if (element.querySelectorAll) {
    const sel = TRANSLATABLE_ATTRIBUTES.map((a) => `[${a}]`).join(",");
    element.querySelectorAll(sel).forEach((el) => {
      TRANSLATABLE_ATTRIBUTES.forEach((attr) => processAttribute(el, attr));
    });
  }
}

function startObserver(target) {
  if (!target) return;
  if (!observer) {
    observer = new MutationObserver((mutations) => {
      mutations.forEach((mutation) => {
        if (mutation.type === "characterData") {
          processTextNode(mutation.target);
        } else if (mutation.type === "attributes") {
          processAttribute(mutation.target, mutation.attributeName);
        } else {
          mutation.addedNodes.forEach((node) => {
            if (node.nodeType === Node.ELEMENT_NODE) processElement(node);
            else if (node.nodeType === Node.TEXT_NODE) processTextNode(node);
          });
        }
      });
    });
  }
  observer.observe(target, {
    childList: true,
    subtree: true,
    characterData: true,
    attributes: true,
    attributeFilter: TRANSLATABLE_ATTRIBUTES,
  });
}

export async function initRuntimeI18n(rootEl) {
  if (typeof window === "undefined") return;
  currentLocale = activeLocale();
  if (currentLocale === "en") return;
  await loadTranslations(currentLocale);
  const roots = [rootEl, document.querySelector("[data-connect-portal]")].filter(Boolean);
  roots.forEach(processElement);
  if (rootEl) startObserver(rootEl);
  // Observe body only for connect portal additions
  const portalWatcher = new MutationObserver((mutations) => {
    mutations.forEach((m) => {
      m.addedNodes.forEach((node) => {
        if (node.nodeType === Node.ELEMENT_NODE && node.hasAttribute?.("data-connect-portal")) {
          processElement(node);
          startObserver(node);
        }
      });
    });
  });
  portalWatcher.observe(document.body, { childList: true });
}

export async function reloadTranslations() {
  currentLocale = activeLocale();
  await loadTranslations(currentLocale);
  reloadCallbacks.forEach((cb) => cb());
  const rootEl = document.getElementById("connect-root");
  if (rootEl) processElement(rootEl);
  const portal = document.querySelector("[data-connect-portal]");
  if (portal) processElement(portal);
}
