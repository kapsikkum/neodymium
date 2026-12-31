export type Route =
  | { name: 'index' }
  | { name: 'fresh' }
  | { name: 'torrent'; id: number }
  | { name: 'dht' }
  | { name: 'admin'; tab: 'sources' | 'keys' | 'storage' | 'security' }
  | { name: 'login' }
  | { name: 'setup' };

function parseLocation(): { route: Route; path: string; search: string } {
  const path = typeof window !== 'undefined' ? window.location.pathname : '/';
  const search = typeof window !== 'undefined' ? window.location.search : '';
  const params = new URLSearchParams(search);

  if (path === '/setup') {
    return { route: { name: 'setup' }, path, search };
  }
  if (path === '/login') {
    return { route: { name: 'login' }, path, search };
  }
  if (path === '/dht') {
    return { route: { name: 'dht' }, path, search };
  }
  if (path === '/fresh' || path === '/fresh/') {
    return { route: { name: 'fresh' }, path, search };
  }
  if (path === '/admin' || path.startsWith('/admin/')) {
    const seg = path.slice('/admin/'.length).split('/')[0] || params.get('tab') || 'sources';
    const tab =
      seg === 'keys' || seg === 'storage' || seg === 'security' || seg === 'sources'
        ? seg
        : 'sources';
    return { route: { name: 'admin', tab }, path, search };
  }
  const torrentMatch = /^\/torrents\/(\d+)$/.exec(path);
  if (torrentMatch) {
    return { route: { name: 'torrent', id: Number(torrentMatch[1]) }, path, search };
  }
  return { route: { name: 'index' }, path, search };
}

const initial = parseLocation();

export const router = $state<{ route: Route; path: string; search: string }>({
  route: initial.route,
  path: initial.path,
  search: initial.search,
});

let listenersBound = false;

export function initRouter(): () => void {
  if (listenersBound || typeof window === 'undefined') {
    return () => {};
  }
  listenersBound = true;
  const onPopState = () => {
    const next = parseLocation();
    router.route = next.route;
    router.path = next.path;
    router.search = next.search;
  };
  window.addEventListener('popstate', onPopState);
  return () => {
    window.removeEventListener('popstate', onPopState);
    listenersBound = false;
  };
}

export function navigate(to: string, opts?: { replace?: boolean; state?: unknown }): void {
  if (typeof window === 'undefined') return;
  const current = window.location.pathname + window.location.search;
  if (current === to) {
    const next = parseLocation();
    router.route = next.route;
    router.path = next.path;
    router.search = next.search;
    return;
  }
  if (opts?.replace) {
    window.history.replaceState(opts?.state ?? null, '', to);
  } else {
    window.history.pushState(opts?.state ?? null, '', to);
  }
  const next = parseLocation();
  router.route = next.route;
  router.path = next.path;
  router.search = next.search;
}

export function replaceSearch(search: string): void {
  if (typeof window === 'undefined') return;
  const normalized = search && !search.startsWith('?') ? `?${search}` : search;
  const nextUrl = window.location.pathname + normalized;
  if (nextUrl === window.location.pathname + window.location.search) return;
  window.history.replaceState(null, '', nextUrl);
  router.search = normalized;
}
