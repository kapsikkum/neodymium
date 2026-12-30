import type { ThemeId } from './types';

export const THEME_OPTIONS: { id: ThemeId; label: string; short: string }[] = [
  { id: 'metalheart', label: 'Metalheart', short: 'MH' },
  { id: 'aluminum', label: 'Aluminum', short: 'AL' },
  { id: 'modern-dark', label: 'Modern Dark', short: 'MD' },
  { id: 'modern-light', label: 'Modern Light', short: 'ML' },
];

const ALLOWED: ThemeId[] = ['metalheart', 'aluminum', 'modern-dark', 'modern-light'];

function readInitialTheme(): ThemeId {
  if (typeof document !== 'undefined') {
    const attr = document.documentElement.getAttribute('data-theme');
    if (attr && ALLOWED.includes(attr as ThemeId)) {
      return attr as ThemeId;
    }
  }
  return 'metalheart';
}

export const themeState = $state({
  current: readInitialTheme() as ThemeId,
});

export function setTheme(next: ThemeId): void {
  if (!ALLOWED.includes(next)) return;
  themeState.current = next;
  if (typeof document !== 'undefined') {
    document.documentElement.setAttribute('data-theme', next);
  }
  try {
    window.localStorage.setItem('nd_theme', next);
  } catch {
    // Ignore storage quota or private-mode restrictions.
  }
}

export function isRetroTheme(theme: ThemeId = themeState.current): boolean {
  return theme === 'metalheart' || theme === 'aluminum';
}

export function isModernTheme(theme: ThemeId = themeState.current): boolean {
  return theme === 'modern-dark' || theme === 'modern-light';
}
