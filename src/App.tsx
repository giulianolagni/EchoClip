import { useCallback, useEffect, useRef, useState, type MouseEvent } from 'react';
import * as api from './api';
import Footer from './components/Footer';
import Inspector from './components/Inspector';
import ResultsList, { optionId } from './components/ResultsList';
import SearchBar from './components/SearchBar';
import SettingsDrawer from './components/SettingsDrawer';
import type { AppStatsDto, SearchResponseDto, SearchResultDto } from './types';
import { cycleFilter, errorMessage, filterOptions, type FilterId } from './utils/format';

const SEARCH_DEBOUNCE_MS = 80;
const TOAST_MS = 1800;
/** Captures, tray pauses and pause expiry emit no event, so they are polled. */
const STATS_POLL_MS = 3000;

const searchKey = (query: string, filter: FilterId): string => JSON.stringify([filter, query]);

interface SearchData {
  key: string;
  query: string;
  response: SearchResponseDto;
}

export default function App() {
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<FilterId>('all');
  const [data, setData] = useState<SearchData | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [stats, setStats] = useState<AppStatsDto | null>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [toast, setToast] = useState<{ message: string } | null>(null);

  const inputRef = useRef<HTMLInputElement>(null);
  // Refs mirror state so that key handlers and events never read stale values.
  const queryRef = useRef(query);
  const filterRef = useRef(filter);
  const dataRef = useRef(data);
  const selectedRef = useRef(selectedId);
  const settingsOpenRef = useRef(settingsOpen);
  const sequenceRef = useRef(0);
  const totalRef = useRef<number | null>(null);
  settingsOpenRef.current = settingsOpen;

  const notify = useCallback((message: string) => setToast({ message }), []);
  const fail = useCallback((error: unknown) => notify(errorMessage(error)), [notify]);

  const select = useCallback((id: string | null) => {
    selectedRef.current = id;
    setSelectedId(id);
  }, []);

  /** Searches for the current query. Only the latest request updates the view. */
  const runSearch = useCallback(async (): Promise<SearchData | null> => {
    const query = queryRef.current;
    const key = searchKey(query, filterRef.current);
    const sequence = ++sequenceRef.current;
    try {
      const response = await api.searchItems(query, filterOptions(filterRef.current));
      const next = { key, query, response };
      if (sequence === sequenceRef.current) {
        const previous = dataRef.current;
        const { results } = response;
        if (previous?.key !== key) {
          select(results[0]?.id ?? null);
        } else if (!results.some((item) => item.id === selectedRef.current)) {
          // The selected item is gone: stay at the same position.
          const index = previous.response.results.findIndex((i) => i.id === selectedRef.current);
          select(results[Math.max(0, Math.min(index, results.length - 1))]?.id ?? null);
        }
        dataRef.current = next;
        setData(next);
      }
      return next;
    } catch (error) {
      if (sequence === sequenceRef.current) fail(error);
      return null;
    }
  }, [fail, select]);

  const refreshStats = useCallback(async () => {
    try {
      const next = await api.getStats();
      const changed = totalRef.current !== null && totalRef.current !== next.total_items;
      totalRef.current = next.total_items;
      setStats(next);
      if (changed) void runSearch();
    } catch (error) {
      console.warn('echoclip: could not read stats', error);
    }
  }, [runSearch]);

  const refresh = useCallback(() => {
    void runSearch();
    void refreshStats();
  }, [runSearch, refreshStats]);

  const changeQuery = (value: string) => {
    queryRef.current = value;
    setQuery(value);
  };

  const changeFilter = (value: FilterId) => {
    filterRef.current = value;
    setFilter(value);
  };

  useEffect(() => {
    const timer = setTimeout(() => void runSearch(), SEARCH_DEBOUNCE_MS);
    return () => clearTimeout(timer);
  }, [query, filter, runSearch]);

  useEffect(() => {
    void refreshStats();
    const timer = setInterval(() => void refreshStats(), STATS_POLL_MS);
    return () => clearInterval(timer);
  }, [refreshStats]);

  useEffect(() => {
    const stops = [
      api.onBackendEvent(api.FOCUS_SEARCH_EVENT, () => {
        if (!settingsOpenRef.current) {
          inputRef.current?.focus();
          inputRef.current?.select();
        }
        // Reopening starts at the newest item, and an Enter that beats the
        // refresh must not act on the old list.
        dataRef.current = null;
        refresh();
      }),
      api.onBackendEvent(api.OPEN_SETTINGS_EVENT, () => setSettingsOpen(true)),
      api.onBackendEvent(api.DATA_CHANGED_EVENT, refresh),
    ];
    return () => stops.forEach((stop) => stop());
  }, [refresh]);

  useEffect(() => {
    if (!settingsOpen) inputRef.current?.focus();
  }, [settingsOpen]);

  useEffect(() => {
    if (!toast) return;
    const timer = setTimeout(() => setToast(null), TOAST_MS);
    return () => clearTimeout(timer);
  }, [toast]);

  const results = data?.response.results ?? [];
  const selected = results.find((item) => item.id === selectedId);
  // Describes the results on screen, which lag the input by the debounce.
  const searching = !!data?.query.trim();

  const copy = async (item: SearchResultDto) => {
    try {
      await api.copyItemToClipboard(item.id);
      notify('Copiado');
      await api.hideWindow();
    } catch (error) {
      fail(error);
    }
  };

  const copyOcr = async (item: SearchResultDto) => {
    if (item.kind !== 'image' || !item.ocr_text) return;
    try {
      await api.copyOcrText(item.id);
      notify('Texto OCR copiado');
    } catch (error) {
      fail(error);
    }
  };

  const pin = async (item: SearchResultDto) => {
    try {
      const pinned = await api.togglePin(item.id);
      notify(pinned ? 'Item fixado' : 'Item desafixado');
      refresh();
    } catch (error) {
      fail(error);
    }
  };

  const remove = async (item: SearchResultDto) => {
    try {
      await api.deleteItem(item.id);
      notify('Item excluído');
      refresh();
    } catch (error) {
      fail(error);
    }
  };

  const openLink = async (item: SearchResultDto) => {
    if (item.kind !== 'link' || !item.content_text) return;
    try {
      await api.openExternalUrl(item.content_text.trim());
    } catch (error) {
      fail(error);
    }
  };

  const resultsAreCurrent = () =>
    dataRef.current?.key === searchKey(queryRef.current, filterRef.current);

  /**
   * The selected item. If the user typed faster than the debounce, searches
   * first so that an action never applies to the previous query's results.
   */
  const withSelected = async (action: (item: SearchResultDto) => Promise<void>) => {
    let found: SearchResultDto | undefined;
    if (resultsAreCurrent()) {
      found = dataRef.current?.response.results.find((item) => item.id === selectedRef.current);
    } else {
      const next = await runSearch();
      if (next?.key === searchKey(queryRef.current, filterRef.current)) {
        found = next.response.results[0];
      }
    }
    if (found) await action(found);
  };

  const move = (step: 1 | -1) => {
    if (results.length === 0) return;
    const index = results.findIndex((item) => item.id === selectedRef.current);
    select(results[(index + step + results.length) % results.length].id);
  };

  const wantsDelete = (event: KeyboardEvent): boolean => {
    // Ctrl+Backspace stays the text field's delete-word and never deletes a clip.
    if (event.ctrlKey) return event.key === 'Delete';
    if (event.key !== 'Delete') return false;
    if (event.shiftKey) return true;
    const input = inputRef.current;
    if (input && event.target === input) {
      // Only when the key would not edit the query.
      const end = input.value.length;
      return input.selectionStart === end && input.selectionEnd === end;
    }
    return !window.getSelection()?.toString();
  };

  const handleKey = (event: KeyboardEvent) => {
    if (event.isComposing) return;
    const key = event.key.toLowerCase();
    const command = event.ctrlKey && !event.altKey;
    // Keep the webview's print and open-file dialogs away.
    if (command && (key === 'p' || key === 'o')) event.preventDefault();

    if (event.key === 'Escape') {
      event.preventDefault();
      if (settingsOpen) setSettingsOpen(false);
      else if (queryRef.current) changeQuery('');
      else api.hideWindow().catch(fail);
      return;
    }
    if (settingsOpen) return;

    if (command && event.key === ',') {
      event.preventDefault();
      setSettingsOpen(true);
    } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      move(event.key === 'ArrowDown' ? 1 : -1);
    } else if (event.key === 'Tab') {
      event.preventDefault();
      changeFilter(cycleFilter(filterRef.current, event.shiftKey ? -1 : 1));
    } else if (event.key === 'Enter') {
      // A focused button handles its own Enter.
      if (event.target instanceof HTMLButtonElement) return;
      event.preventDefault();
      if (!event.repeat) void withSelected(command ? openLink : copy);
    } else if (command && key === 'o') {
      if (!event.repeat) void withSelected(copyOcr);
    } else if (command && key === 'p') {
      if (!event.repeat) void withSelected(pin);
    } else if (wantsDelete(event)) {
      event.preventDefault();
      // Never delete from outdated results, nor repeatedly from a held key.
      if (!event.repeat && resultsAreCurrent()) void withSelected(remove);
    } else if (event.key.length === 1 && !event.ctrlKey && !event.metaKey) {
      // Typing after selecting text in the inspector goes back to the search.
      inputRef.current?.focus();
    }
  };

  const keyHandlerRef = useRef(handleKey);
  keyHandlerRef.current = handleKey;
  useEffect(() => {
    const listener = (event: KeyboardEvent) => keyHandlerRef.current(event);
    window.addEventListener('keydown', listener);
    return () => window.removeEventListener('keydown', listener);
  }, []);

  /** Clicks on rows and buttons must not take focus from the search input. */
  const keepSearchFocus = (event: MouseEvent) => {
    if (event.target instanceof Element && event.target.closest('button, [role="option"]')) {
      event.preventDefault();
    }
  };

  // An empty query is never embedded, so the response alone would say lexical.
  const hybrid =
    data && searching && query.trim()
      ? data.response.search_mode === 'hybrid'
      : (stats?.active_provider ?? data?.response.active_provider ?? 'none') !== 'none';

  return (
    <main className="relative flex h-screen flex-col overflow-hidden bg-canvas">
      <div
        className="flex min-h-0 flex-1 flex-col"
        inert={settingsOpen}
        onMouseDown={keepSearchFocus}
      >
        <SearchBar
          inputRef={inputRef}
          query={query}
          filter={filter}
          hybrid={hybrid}
          paused={stats?.capture_paused ?? false}
          activeOptionId={selected && optionId(selected.id)}
          onQueryChange={changeQuery}
          onFilterChange={changeFilter}
          onOpenSettings={() => setSettingsOpen(true)}
        />
        <div className="flex min-h-0 flex-1">
          <ResultsList
            loaded={data !== null}
            results={results}
            selectedId={selectedId}
            searching={searching}
            filtered={filter !== 'all'}
            onSelect={select}
            onActivate={(item) => void copy(item)}
          />
          <Inspector
            item={selected}
            searching={searching}
            onCopy={(item) => void copy(item)}
            onCopyOcr={(item) => void copyOcr(item)}
            onTogglePin={(item) => void pin(item)}
            onDelete={(item) => void remove(item)}
            onOpenLink={(item) => void openLink(item)}
          />
        </div>
        <Footer
          kind={selected?.kind}
          blockedCount={stats?.firewall_blocked_count ?? 0}
          paused={stats?.capture_paused ?? false}
        />
      </div>
      {settingsOpen && (
        <SettingsDrawer
          stats={stats}
          onClose={() => setSettingsOpen(false)}
          onSaved={() => {
            setSettingsOpen(false);
            notify('Configurações salvas');
            refresh();
          }}
          onPurged={() => {
            notify('Últimos 15 min purgados');
            refresh();
          }}
          onCaptureChanged={() => void refreshStats()}
        />
      )}
      <div
        aria-live="polite"
        className="pointer-events-none absolute inset-x-0 bottom-10 z-20 flex justify-center"
      >
        {toast && (
          <div className="rounded-md border border-line-strong bg-panel px-3 py-1.5 text-xs shadow-lg">
            {toast.message}
          </div>
        )}
      </div>
    </main>
  );
}
