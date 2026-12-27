import type { ItemKind, MatchKind } from '../types';

export type FilterId = 'all' | ItemKind | 'pinned';

export const FILTERS: readonly { id: FilterId; label: string }[] = [
  { id: 'all', label: 'Tudo' },
  { id: 'text', label: 'Texto' },
  { id: 'code', label: 'Código' },
  { id: 'link', label: 'Links' },
  { id: 'image', label: 'Prints' },
  { id: 'pinned', label: 'Fixados' },
];

export function filterOptions(filter: FilterId): { kind?: ItemKind; pinnedOnly?: boolean } {
  if (filter === 'all') return {};
  if (filter === 'pinned') return { pinnedOnly: true };
  return { kind: filter };
}

export function cycleFilter(current: FilterId, step: 1 | -1): FilterId {
  const index = FILTERS.findIndex((filter) => filter.id === current);
  return FILTERS[(index + step + FILTERS.length) % FILTERS.length].id;
}

const KIND_LABELS: Record<ItemKind, string> = {
  text: 'Texto',
  code: 'Código',
  link: 'Link',
  image: 'Print',
};

const MATCH_LABELS: Record<MatchKind, string> = {
  Exact: 'Exato',
  Semantic: 'Semântico',
  Hybrid: 'Híbrido',
};

export const kindLabel = (kind: ItemKind): string => KIND_LABELS[kind];

export const matchLabel = (match: MatchKind): string => MATCH_LABELS[match];

/** Compact age such as `agora`, `2m`, `1h` or `3d`. */
export function relativeTime(timestampMs: number, nowMs: number = Date.now()): string {
  const minutes = Math.floor((nowMs - timestampMs) / 60_000);
  if (minutes < 1) return 'agora';
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  if (days < 30) return `${days}d`;
  if (days < 365) {
    const months = Math.floor(days / 30);
    return months === 1 ? '1 mês' : `${months} meses`;
  }
  return `${Math.floor(days / 365)}a`;
}

export function fullTimestamp(timestampMs: number): string {
  return new Date(timestampMs).toLocaleString('pt-BR', { dateStyle: 'short', timeStyle: 'short' });
}

/** The host of a link without `www.`, or an empty string if it is not a URL. */
export function domainOf(url: string): string {
  try {
    return new URL(url.trim()).hostname.replace(/^www\./, '');
  } catch {
    return '';
  }
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB'];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toLocaleString('pt-BR', { maximumFractionDigits: 1 })} ${units[unit]}`;
}

export interface ShortcutHint {
  keys: string;
  label: string;
}

/** The footer hints; links also get the shortcut that opens them. */
export function shortcutHints(kind?: ItemKind): ShortcutHint[] {
  const hints: ShortcutHint[] = [
    { keys: '↑↓', label: 'navegar' },
    { keys: 'Enter', label: 'copiar' },
  ];
  if (kind === 'link') hints.push({ keys: 'Ctrl+Enter', label: 'abrir' });
  hints.push(
    { keys: 'Ctrl+O', label: 'OCR' },
    { keys: 'Ctrl+P', label: 'fixar' },
    { keys: 'Tab', label: 'filtro' },
    { keys: 'Esc', label: 'fechar' },
  );
  return hints;
}

/** A short single string for list rows; clips can be megabytes long. */
export function previewText(text: string | null, max = 180): string {
  const compact = (text ?? '').slice(0, max * 2).replace(/\s+/g, ' ').trim();
  return compact.length > max ? `${compact.slice(0, max)}…` : compact;
}

/** `invoke` rejects with the backend's message as a plain string. */
export function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
