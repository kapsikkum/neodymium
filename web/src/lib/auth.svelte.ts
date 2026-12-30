import type { AuthStatusResponse, UserDto } from './types';

export const authState = $state<{
  loaded: boolean;
  initialized: boolean;
  authenticated: boolean;
  publicUi: boolean;
  user: UserDto | null;
  csrfToken: string | null;
  notice: string | null;
}>({
  loaded: false,
  initialized: true,
  authenticated: false,
  publicUi: false,
  user: null,
  csrfToken: null,
  notice: null,
});

export function applyAuthStatus(status: AuthStatusResponse): void {
  authState.loaded = true;
  authState.initialized = status.initialized;
  authState.authenticated = status.authenticated;
  authState.publicUi = status.public_ui;
  authState.user = status.user;
  authState.csrfToken = status.csrf_token;
}

export function applySession(user: UserDto, csrfToken: string): void {
  authState.loaded = true;
  authState.initialized = true;
  authState.authenticated = true;
  authState.user = user;
  authState.csrfToken = csrfToken;
}

export function clearSession(notice?: string): void {
  authState.authenticated = false;
  authState.user = null;
  authState.csrfToken = null;
  if (notice !== undefined) {
    authState.notice = notice;
  }
}

export function consumeNotice(): string | null {
  const n = authState.notice;
  authState.notice = null;
  return n;
}

export function isAdmin(): boolean {
  return authState.authenticated && authState.user?.role.toLowerCase() === 'admin';
}

export function canReadUi(): boolean {
  return authState.initialized && (authState.authenticated || authState.publicUi);
}
