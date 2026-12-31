const BINARY_UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];
const INT_FORMATTER = new Intl.NumberFormat('en-US');
export const PATH_COLLATOR = new Intl.Collator(undefined, {
  numeric: true,
  sensitivity: 'base',
});

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) {
    return '0 B';
  }
  if (bytes < 1024) {
    return `${Math.round(bytes)} B`;
  }
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < BINARY_UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const decimals = value >= 100 ? 0 : value >= 10 ? 1 : 2;
  return `${value.toFixed(decimals)} ${BINARY_UNITS[unit]}`;
}

export function formatRate(bytesPerSec: number | null | undefined): string {
  return `${formatBytes(bytesPerSec)}/s`;
}

export function formatInt(n: number): string {
  return INT_FORMATTER.format(n);
}

export function formatNumber(n: number | null | undefined): string {
  if (n === null || n === undefined || !Number.isFinite(n)) {
    return '—';
  }
  return INT_FORMATTER.format(Math.round(n));
}

export function formatRelativeAge(
  unixSeconds: number | null | undefined,
  nowSecs = Math.floor(Date.now() / 1000),
): string {
  if (!unixSeconds || !Number.isFinite(unixSeconds) || unixSeconds <= 0) {
    return '—';
  }
  const diff = Math.max(0, nowSecs - unixSeconds);
  if (diff < 60) return `${diff}s`;
  const mins = Math.floor(diff / 60);
  if (mins < 60) return `${mins}m`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days}d`;
  const months = Math.floor(days / 30);
  if (months < 12) return `${months}mo`;
  const years = Math.floor(days / 365);
  return `${years}y`;
}

export function formatRfc3339(unixSeconds: number | null | undefined): string {
  if (!unixSeconds || !Number.isFinite(unixSeconds) || unixSeconds <= 0) {
    return '—';
  }
  return new Date(unixSeconds * 1000).toISOString().replace('.000Z', 'Z');
}

export async function copyText(text: string): Promise<boolean> {
  if (!text) return false;
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // Fallback below for non-HTTPS LAN origins.
  }
  try {
    const area = document.createElement('textarea');
    area.value = text;
    area.setAttribute('readonly', '');
    area.style.position = 'fixed';
    area.style.left = '-9999px';
    area.style.opacity = '0';
    document.body.appendChild(area);
    area.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(area);
    return ok;
  } catch {
    return false;
  }
}

export function sanitizeExternalUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      return parsed.toString();
    }
  } catch {
    return null;
  }
  return null;
}

export function sanitizeMagnetUrl(raw: string | null | undefined): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  return trimmed.toLowerCase().startsWith('magnet:') ? trimmed : null;
}

export function formatCompactCount(n: number | null | undefined): string {
  if (n === null || n === undefined || !Number.isFinite(n)) return '0';
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1).replace(/\.0$/, '')}M`;
  if (n >= 10_000) return `${Math.round(n / 1_000)}k`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1).replace(/\.0$/, '')}k`;
  return String(Math.round(n));
}

export function formatClockTime(input: string | number | null | undefined): string {
  if (input === null || input === undefined || input === '') return '--:--:--';
  const date = typeof input === 'number' ? new Date(input * 1000) : new Date(input);
  if (Number.isNaN(date.getTime())) return '--:--:--';
  const hh = String(date.getHours()).padStart(2, '0');
  const mm = String(date.getMinutes()).padStart(2, '0');
  const ss = String(date.getSeconds()).padStart(2, '0');
  return `${hh}:${mm}:${ss}`;
}

export function isFresh(
  unixSeconds: number | null | undefined,
  windowSecs = 86400,
  nowSecs = Math.floor(Date.now() / 1000),
): boolean {
  if (!unixSeconds || !Number.isFinite(unixSeconds) || unixSeconds <= 0) return false;
  const age = nowSecs - unixSeconds;
  return age < windowSecs && age >= -3600;
}

export type SceneBadgeTone =
  | 'mov'
  | 'tv'
  | 'anime'
  | 'audio'
  | 'book'
  | 'pc'
  | 'console'
  | 'xxx'
  | 'other';

export interface SceneBadge {
  label: string;
  short: string;
  tone: SceneBadgeTone;
}

export function sceneBadge(categoryId: number, categoryName: string): SceneBadge {
  if (categoryId === 5070 || categoryName.toLowerCase().includes('anime')) {
    return { label: 'ANIME', short: 'ANIME', tone: 'anime' };
  }
  if (categoryId === 2045) return { label: 'MOV/UHD', short: 'MOV', tone: 'mov' };
  if (categoryId === 2040 || categoryId === 2050 || categoryId === 2080) {
    return { label: 'MOV/HD', short: 'MOV', tone: 'mov' };
  }
  if (categoryId >= 2000 && categoryId < 3000) {
    return { label: 'MOV', short: 'MOV', tone: 'mov' };
  }
  if (categoryId === 5045) return { label: 'TV/UHD', short: 'TV', tone: 'tv' };
  if (categoryId === 5040 || categoryId === 5010 || categoryId === 5090) {
    return { label: 'TV/HD', short: 'TV', tone: 'tv' };
  }
  if (categoryId >= 5000 && categoryId < 6000) {
    return { label: 'TV', short: 'TV', tone: 'tv' };
  }
  if (categoryId >= 3000 && categoryId < 4000) {
    return { label: 'AUDIO', short: 'AUDIO', tone: 'audio' };
  }
  if (categoryId >= 7000 && categoryId < 8000) {
    return { label: 'BOOK', short: 'DOCS', tone: 'book' };
  }
  if (categoryId === 4020) return { label: 'PC/ISO', short: 'SOFT', tone: 'pc' };
  if (categoryId === 4050) return { label: 'PC/GAMES', short: 'GAME', tone: 'pc' };
  if (categoryId >= 4000 && categoryId < 5000) {
    return { label: 'PC/ISO', short: 'SOFT', tone: 'pc' };
  }
  if (categoryId >= 1000 && categoryId < 2000) {
    return { label: 'CONSOLE', short: 'GAME', tone: 'console' };
  }
  if (categoryId >= 6000 && categoryId < 7000) {
    return { label: 'XXX', short: 'XXX', tone: 'xxx' };
  }
  return { label: 'OTHER', short: 'OTHER', tone: 'other' };
}

export function shortSourceCode(slug: string, name?: string): string {
  const s = (slug || name || '').toLowerCase().replace(/[^a-z0-9]/g, '');
  if (s === 'thepiratebay' || s === 'tpb') return 'TPB';
  if (s === 'nyaa' || s === 'nyaasi') return 'NYAA';
  if (s === 'yts') return 'YTS';
  if (s === 'eztv') return 'EZTV';
  if (s === 'audiobookbay' || s === 'abb') return 'ABB';
  if (s === 'torrentdownloads') return 'TD';
  if (s === 'sukebei') return 'SUK';
  if (s === 'ox' || s === 'ext' || s === 'oxtorrent') return 'OX';
  if (s === 'dht') return 'DHT';
  return s.toUpperCase().slice(0, 6) || 'SRC';
}
