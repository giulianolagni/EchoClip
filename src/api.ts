// The only module that talks to the Tauri backend.
import { convertFileSrc, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import type {
  AppSettings,
  AppStatsDto,
  CaptureStatusDto,
  EmbeddingMode,
  ItemKind,
  McpConfigDto,
  ProviderStatus,
  SearchResponseDto,
} from './types';

export const FOCUS_SEARCH_EVENT = 'echoclip://focus-search';
export const OPEN_SETTINGS_EVENT = 'echoclip://open-settings';
export const DATA_CHANGED_EVENT = 'echoclip://data-changed';

export interface SearchOptions {
  kind?: ItemKind;
  pinnedOnly?: boolean;
  limit?: number;
}

export function searchItems(query: string, options: SearchOptions = {}): Promise<SearchResponseDto> {
  return invoke('search_items', {
    query,
    kind: options.kind ?? null,
    pinnedOnly: options.pinnedOnly ?? false,
    limit: options.limit ?? null,
  });
}

export function copyItemToClipboard(id: string): Promise<void> {
  return invoke('copy_item_to_clipboard', { id });
}

export function copyOcrText(id: string): Promise<void> {
  return invoke('copy_ocr_text', { id });
}

/** Resolves to the new pinned state. */
export function togglePin(id: string): Promise<boolean> {
  return invoke('toggle_pin', { id });
}

export function deleteItem(id: string): Promise<boolean> {
  return invoke('delete_item', { id });
}

/** Resolves to the number of items deleted. */
export function purgeRecent(minutes: number): Promise<number> {
  return invoke('purge_recent', { minutes });
}

export function getStats(): Promise<AppStatsDto> {
  return invoke('get_stats');
}

export function getSettings(): Promise<AppSettings> {
  return invoke('get_settings');
}

export function updateSettings(settings: AppSettings): Promise<AppSettings> {
  return invoke('update_settings', { settings });
}

export function setCapturePaused(paused: boolean, minutes?: number): Promise<CaptureStatusDto> {
  return invoke('set_capture_paused', { paused, minutes: minutes ?? null });
}

export function testEmbeddingProvider(
  mode: EmbeddingMode,
  ollamaUrl: string,
  ollamaModel: string,
): Promise<ProviderStatus> {
  return invoke('test_embedding_provider', { mode, ollamaUrl, ollamaModel });
}

/** Resolves to the number of items embedded. */
export function reindexEmbeddings(): Promise<number> {
  return invoke('reindex_embeddings');
}

export function getMcpConfigSnippet(): Promise<McpConfigDto> {
  return invoke('get_mcp_config_snippet');
}

export function setSettingsOpen(open: boolean): Promise<void> {
  return invoke('set_settings_open', { open });
}

export function hideWindow(): Promise<void> {
  return invoke('hide_window');
}

export function openExternalUrl(url: string): Promise<void> {
  return invoke('open_external_url', { url });
}

/** The webview URL of a cached image, or `null` if it cannot be built. */
export function imageSrc(path: string | null): string | null {
  if (!path) return null;
  try {
    return convertFileSrc(path);
  } catch {
    return null;
  }
}

/**
 * Subscribes to a backend event. The returned function unsubscribes, even if
 * it is called before the subscription has been established.
 */
export function onBackendEvent(event: string, handler: () => void): () => void {
  let cancelled = false;
  let unlisten: (() => void) | undefined;
  listen(event, () => {
    if (!cancelled) handler();
  })
    .then((stop) => {
      if (cancelled) stop();
      else unlisten = stop;
    })
    .catch((error: unknown) => {
      console.warn(`echoclip: could not listen to ${event}`, error);
    });
  return () => {
    cancelled = true;
    unlisten?.();
  };
}
