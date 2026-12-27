import { convertFileSrc, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import * as api from './api';
import type { AppSettings } from './types';

vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn(), convertFileSrc: vi.fn() }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn() }));

describe('api', () => {
  beforeEach(() => vi.resetAllMocks());

  it('uses the command and argument names of the Rust backend', () => {
    const settings = { retention_days: null } as AppSettings;
    const cases: [() => unknown, unknown[]][] = [
      [
        () => api.searchItems('q', { kind: 'code' }),
        ['search_items', { query: 'q', kind: 'code', pinnedOnly: false, limit: null }],
      ],
      [() => api.copyItemToClipboard('1'), ['copy_item_to_clipboard', { id: '1' }]],
      [() => api.copyOcrText('1'), ['copy_ocr_text', { id: '1' }]],
      [() => api.togglePin('1'), ['toggle_pin', { id: '1' }]],
      [() => api.deleteItem('1'), ['delete_item', { id: '1' }]],
      [() => api.purgeRecent(15), ['purge_recent', { minutes: 15 }]],
      [() => api.getStats(), ['get_stats']],
      [() => api.getSettings(), ['get_settings']],
      [() => api.updateSettings(settings), ['update_settings', { settings }]],
      [() => api.setCapturePaused(true, 15), ['set_capture_paused', { paused: true, minutes: 15 }]],
      [() => api.setCapturePaused(false), ['set_capture_paused', { paused: false, minutes: null }]],
      [
        () => api.testEmbeddingProvider('Ollama', 'u', 'm'),
        ['test_embedding_provider', { mode: 'Ollama', ollamaUrl: 'u', ollamaModel: 'm' }],
      ],
      [() => api.reindexEmbeddings(), ['reindex_embeddings']],
      [() => api.getMcpConfigSnippet(), ['get_mcp_config_snippet']],
      [() => api.setSettingsOpen(true), ['set_settings_open', { open: true }]],
      [() => api.hideWindow(), ['hide_window']],
      [() => api.openExternalUrl('https://a.b'), ['open_external_url', { url: 'https://a.b' }]],
    ];
    for (const [call, expected] of cases) {
      vi.mocked(invoke).mockClear();
      call();
      expect(vi.mocked(invoke).mock.calls).toEqual([expected]);
    }
  });

  it('builds image URLs defensively', () => {
    vi.mocked(convertFileSrc).mockReturnValueOnce('asset://x');
    expect(api.imageSrc('x')).toBe('asset://x');
    expect(api.imageSrc(null)).toBeNull();
    vi.mocked(convertFileSrc).mockImplementationOnce(() => {
      throw new Error('outside Tauri');
    });
    expect(api.imageSrc('x')).toBeNull();
  });

  it('unsubscribes even before the subscription resolves', async () => {
    const stop = vi.fn();
    vi.mocked(listen).mockResolvedValue(stop);
    api.onBackendEvent(api.DATA_CHANGED_EVENT, vi.fn())();
    await Promise.resolve();
    expect(stop).toHaveBeenCalled();
  });
});
