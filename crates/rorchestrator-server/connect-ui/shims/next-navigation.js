export function useParams() {
  return (typeof window !== "undefined" && window.__RO_CONNECT__?.params) || {};
}

export function useRouter() {
  return {
    push: (url) => {
      if (typeof window !== "undefined") window.location.assign(url);
    },
    replace: (url) => {
      if (typeof window !== "undefined") window.location.replace(url);
    },
    back: () => {
      if (typeof window !== "undefined") window.history.back();
    },
    refresh: () => {
      if (typeof window !== "undefined") window.location.reload();
    },
    prefetch: () => {},
  };
}

export function usePathname() {
  return typeof window !== "undefined" ? window.location.pathname : "";
}

export function useSearchParams() {
  return new URLSearchParams(typeof window !== "undefined" ? window.location.search : "");
}
