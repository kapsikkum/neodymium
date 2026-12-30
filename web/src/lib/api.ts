import { authState, clearSession } from './auth.svelte';
import { navigate, router } from './router.svelte';

export class ApiError extends Error {
  status: number;
  retryAfter: number | null;

  constructor(status: number, message: string, retryAfter: number | null = null) {
    super(message);
    this.name = 'ApiError';
    this.status = status;
    this.retryAfter = retryAfter;
  }
}

export interface RequestOptions {
  method?: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE';
  body?: unknown;
  headers?: Record<string, string>;
  skipAuthRedirect?: boolean;
  signal?: AbortSignal;
  rawBody?: BodyInit;
}

function handleUnauthorized(): void {
  const onAuthPage = router.route.name === 'login' || router.route.name === 'setup';
  if (authState.authenticated) {
    clearSession();
  }
  if (!onAuthPage) {
    navigate(authState.initialized ? '/login' : '/setup', { replace: true });
  }
}

async function parseErrorResponse(res: Response): Promise<ApiError> {
  let message = res.statusText || `HTTP ${res.status}`;
  const retryHeader = res.headers.get('retry-after');
  const retryAfter = retryHeader ? Number.parseInt(retryHeader, 10) : null;
  try {
    const contentType = res.headers.get('content-type') || '';
    if (contentType.includes('application/json')) {
      const json = (await res.json()) as { error?: string };
      if (json && typeof json.error === 'string' && json.error.trim()) {
        message = json.error;
      }
    } else {
      const text = await res.text();
      if (text.trim()) message = text.trim();
    }
  } catch {
    // Keep status text fallback.
  }
  return new ApiError(
    res.status,
    message,
    Number.isFinite(retryAfter) ? retryAfter : null,
  );
}

export async function apiFetch<T>(path: string, opts: RequestOptions = {}): Promise<T> {
  const method = opts.method ?? 'GET';
  const headers: Record<string, string> = { ...(opts.headers ?? {}) };

  const isMutating = method !== 'GET';
  if (isMutating && authState.csrfToken) {
    headers['X-CSRF-Token'] = authState.csrfToken;
  }

  let body: BodyInit | undefined;
  if (opts.rawBody !== undefined) {
    body = opts.rawBody;
  } else if (opts.body !== undefined) {
    headers['Content-Type'] = headers['Content-Type'] ?? 'application/json';
    body = JSON.stringify(opts.body);
  }

  const res = await fetch(path, {
    method,
    headers,
    body,
    credentials: 'same-origin',
    signal: opts.signal,
  });

  if (res.status === 401) {
    const err = await parseErrorResponse(res);
    if (!opts.skipAuthRedirect) {
      handleUnauthorized();
    }
    throw err;
  }

  if (!res.ok) {
    throw await parseErrorResponse(res);
  }

  if (res.status === 204) {
    return undefined as T;
  }

  const contentType = res.headers.get('content-type') || '';
  if (contentType.includes('application/json')) {
    return (await res.json()) as T;
  }
  return (await res.text()) as unknown as T;
}

export async function apiDownloadBlob(path: string, fallbackFilename: string): Promise<void> {
  const res = await fetch(path, {
    method: 'GET',
    credentials: 'same-origin',
  });
  if (res.status === 401) {
    handleUnauthorized();
    throw await parseErrorResponse(res);
  }
  if (!res.ok) {
    throw await parseErrorResponse(res);
  }
  const disposition = res.headers.get('content-disposition') || '';
  const match = /filename="?([^";]+)"?/i.exec(disposition);
  const filename = match ? match[1] : fallbackFilename;
  const blob = await res.blob();
  const url = URL.createObjectURL(blob);
  const link = document.createElement('a');
  link.href = url;
  link.download = filename;
  document.body.appendChild(link);
  link.click();
  document.body.removeChild(link);
  window.setTimeout(() => URL.revokeObjectURL(url), 1000);
}
