import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import type { MockInstance } from 'vitest';
import * as api from './api';
import App from './App';
import type { AppSettings, AppStatsDto, SearchResponseDto, SearchResultDto } from './types';

const events = vi.hoisted(() => new Map<string, () => void>());

vi.mock('./api', () => ({
  FOCUS_SEARCH_EVENT: 'echoclip://focus-search',
  OPEN_SETTINGS_EVENT: 'echoclip://open-settings',
  DATA_CHANGED_EVENT: 'echoclip://data-changed',
  searchItems: vi.fn(),
  copyItemToClipboard: vi.fn(),
  copyOcrText: vi.fn(),
  togglePin: vi.fn(),
  deleteItem: vi.fn(),
  purgeRecent: vi.fn(),
  getStats: vi.fn(),
  getSettings: vi.fn(),
  updateSettings: vi.fn(),
  setCapturePaused: vi.fn(),
  testEmbeddingProvider: vi.fn(),
  reindexEmbeddings: vi.fn(),
  getMcpConfigSnippet: vi.fn(),
  setSettingsOpen: vi.fn(),
  hideWindow: vi.fn(),
  openExternalUrl: vi.fn(),
  imageSrc: (path: string | null) => (path ? `asset://${path}` : null),
  onBackendEvent: (event: string, handler: () => void) => {
    events.set(event, handler);
    return () => events.delete(event);
  },
}));

function item(id: string, extra: Partial<SearchResultDto> = {}): SearchResultDto {
  return {
    id,
    kind: 'text',
    content_text: `conteúdo ${id}`,
    ocr_text: null,
    image_path: null,
    source_app: 'editor',
    window_title: null,
    pinned: false,
    has_embedding: true,
    created_at: Date.now(),
    expires_at: null,
    score: 0.0325,
    match_kind: 'Exact',
    ...extra,
  };
}

const ITEMS = [
  item('alpha', { match_kind: 'Hybrid' }),
  item('print', {
    kind: 'image',
    content_text: null,
    ocr_text: 'texto do print',
    image_path: 'shot.png',
    match_kind: 'Semantic',
  }),
  item('snippet', { kind: 'code', content_text: 'fn main() {\n}' }),
  item('site', { kind: 'link', content_text: 'https://www.example.com/docs' }),
];

const response = (results: SearchResultDto[]): SearchResponseDto => ({
  results,
  search_mode: 'lexical',
  active_provider: 'local-ngram',
  active_model: 'local-ngram-v1',
});

const STATS: AppStatsDto = {
  total_items: 4,
  items_with_embeddings: 4,
  pinned_items: 0,
  db_size_bytes: 2048,
  counts_by_kind: { text: 1, code: 1, link: 1, image: 1 },
  firewall_blocked_count: 3,
  capture_paused: false,
  paused_until: null,
  active_provider: 'local-ngram',
  active_model: 'local-ngram-v1',
  active_dimensions: 384,
  mcp_http_enabled: false,
  mcp_http_addr: null,
  db_path: '/data/echoclip.db',
  active_shortcut: 'Alt+Space',
};

const SETTINGS: AppSettings = {
  retention_days: 30,
  blocklist: ['KeePass'],
  entropy_enabled: true,
  clipboard_enabled: true,
  screenshot_dirs: [],
  global_shortcut: 'Alt+Space',
  embedding_mode: 'LocalNgram',
  ollama_url: 'http://127.0.0.1:11434',
  ollama_model: 'nomic-embed-text',
  mcp_http_enabled: false,
  mcp_http_port: 47821,
};

const writeText = vi.fn();
let consoleError: MockInstance;

beforeEach(() => {
  vi.resetAllMocks();
  events.clear();
  consoleError = vi.spyOn(console, 'error');
  Element.prototype.scrollIntoView = vi.fn();
  Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
  writeText.mockResolvedValue(undefined);
  vi.mocked(api.searchItems).mockImplementation(async (_query, options = {}) =>
    response(
      ITEMS.filter(
        (entry) =>
          (!options.kind || entry.kind === options.kind) && (!options.pinnedOnly || entry.pinned),
      ),
    ),
  );
  vi.mocked(api.getStats).mockResolvedValue(STATS);
  vi.mocked(api.getSettings).mockResolvedValue(SETTINGS);
  vi.mocked(api.updateSettings).mockImplementation(async (settings) => settings);
  vi.mocked(api.getMcpConfigSnippet).mockResolvedValue({
    executable_path: '/bin/echoclip',
    db_path: '/data/echoclip.db',
    json_snippet: '{ "mcpServers": {} }',
    http_enabled: false,
    http_url: null,
  });
  vi.mocked(api.setSettingsOpen).mockResolvedValue(undefined);
  vi.mocked(api.hideWindow).mockResolvedValue(undefined);
  vi.mocked(api.copyItemToClipboard).mockResolvedValue(undefined);
  vi.mocked(api.copyOcrText).mockResolvedValue(undefined);
  vi.mocked(api.togglePin).mockResolvedValue(true);
  vi.mocked(api.deleteItem).mockResolvedValue(true);
  vi.mocked(api.openExternalUrl).mockResolvedValue(undefined);
  vi.mocked(api.purgeRecent).mockResolvedValue(2);
});

afterEach(() => {
  expect(consoleError).not.toHaveBeenCalled();
  consoleError.mockRestore();
});

const search = () => screen.getByRole<HTMLInputElement>('combobox');
const press = (key: string, options: Partial<KeyboardEventInit> = {}) =>
  fireEvent.keyDown(document.activeElement ?? document.body, { key, ...options });
const inspector = () => screen.getByRole('region', { name: 'Inspetor' });
const selectedOption = () => screen.getByRole('option', { selected: true });

async function renderApp() {
  render(<App />);
  await screen.findAllByRole('option');
  await screen.findByText('3 segredos bloqueados nesta sessão');
}

async function openSettings() {
  fireEvent.click(screen.getByRole('button', { name: 'Configurações' }));
  const dialog = screen.getByRole('dialog');
  await within(dialog).findByText('KeePass');
  return dialog;
}

const openTab = (name: string) => fireEvent.click(screen.getByRole('tab', { name }));

describe('Spotlight', () => {
  it('renders focused search, filters and the firewall counter', async () => {
    await renderApp();

    expect(search()).toHaveFocus();
    for (const name of ['Tudo', 'Texto', 'Código', 'Links', 'Prints', 'Fixados']) {
      expect(screen.getByRole('button', { name })).toBeInTheDocument();
    }
    expect(screen.getByText('Híbrida')).toBeInTheDocument();
    expect(screen.queryByText('Semântico')).not.toBeInTheDocument();
  });

  it('debounces the search and shows match badges', async () => {
    await renderApp();
    vi.mocked(api.searchItems).mockClear();

    fireEvent.change(search(), { target: { value: 'co' } });
    fireEvent.change(search(), { target: { value: 'con' } });

    const list = screen.getByRole('listbox');
    expect(await within(list).findByText('Semântico')).toBeInTheDocument();
    expect(within(list).getByText('Híbrido')).toBeInTheDocument();
    expect(within(list).getAllByText('Exato')).toHaveLength(2);
    expect(api.searchItems).toHaveBeenCalledTimes(1);
    expect(api.searchItems).toHaveBeenCalledWith('con', {});
    expect(screen.getByText('Lexical')).toBeInTheDocument();
  });

  it('ignores a response that arrives after a newer one', async () => {
    await renderApp();
    let release: (value: SearchResponseDto) => void = () => {};
    vi.mocked(api.searchItems)
      .mockImplementationOnce(() => new Promise((resolve) => (release = resolve)))
      .mockResolvedValueOnce(response([item('new')]));

    fireEvent.change(search(), { target: { value: 'ol' } });
    await waitFor(() => expect(api.searchItems).toHaveBeenLastCalledWith('ol', {}));
    fireEvent.change(search(), { target: { value: 'new' } });
    await waitFor(() => expect(screen.getAllByRole('option')).toHaveLength(1));
    await act(async () => release(response([item('old')])));

    expect(selectedOption()).toHaveTextContent('conteúdo new');
  });

  it('copies the result of the query being typed, not the previous one', async () => {
    await renderApp();
    vi.mocked(api.searchItems).mockResolvedValue(response([item('fresh')]));

    fireEvent.change(search(), { target: { value: 'fresh' } });
    press('Enter');

    await waitFor(() => expect(api.copyItemToClipboard).toHaveBeenCalledWith('fresh'));
    expect(api.copyItemToClipboard).toHaveBeenCalledTimes(1);
  });

  it('filters by pill and by Tab', async () => {
    await renderApp();

    fireEvent.click(screen.getByRole('button', { name: 'Código' }));
    await waitFor(() => expect(screen.getAllByRole('option')).toHaveLength(1));
    expect(api.searchItems).toHaveBeenLastCalledWith('', { kind: 'code' });

    press('Tab');
    await waitFor(() => expect(api.searchItems).toHaveBeenLastCalledWith('', { kind: 'link' }));
    press('Tab');
    press('Tab');
    await waitFor(() => expect(api.searchItems).toHaveBeenLastCalledWith('', { pinnedOnly: true }));
    expect(await screen.findByText('Nada neste filtro')).toBeInTheDocument();
    press('Tab', { shiftKey: true });
    await waitFor(() => expect(api.searchItems).toHaveBeenLastCalledWith('', { kind: 'image' }));
  });

  it('distinguishes an empty memory from a search without matches', async () => {
    vi.mocked(api.searchItems).mockResolvedValue(response([]));
    render(<App />);
    expect(await screen.findByText('Nada capturado ainda')).toBeInTheDocument();

    fireEvent.change(search(), { target: { value: 'zzz' } });
    expect(await screen.findByText('Nenhum resultado')).toBeInTheDocument();
  });

  it('navigates, inspects and copies with the keyboard', async () => {
    await renderApp();
    expect(selectedOption()).toHaveTextContent('conteúdo alpha');

    press('ArrowUp');
    expect(within(inspector()).getByText('example.com')).toBeInTheDocument();
    press('ArrowDown');
    press('ArrowDown');

    expect(screen.getByAltText('Pré-visualização do print')).toHaveAttribute('src', 'asset://shot.png');
    const ocr = screen.getByRole('region', { name: 'Texto OCR' });
    expect(within(ocr).getByText('texto do print')).toHaveClass('select-text');
    expect(screen.getByRole('button', { name: /Copiar Texto OCR/ })).toBeEnabled();

    press('o', { ctrlKey: true });
    await waitFor(() => expect(api.copyOcrText).toHaveBeenCalledWith('print'));
    expect(await screen.findByText('Texto OCR copiado')).toBeInTheDocument();
    expect(api.hideWindow).not.toHaveBeenCalled();

    press('p', { ctrlKey: true });
    await waitFor(() => expect(api.togglePin).toHaveBeenCalledWith('print'));
    expect(await screen.findByText('Item fixado')).toBeInTheDocument();

    press('Enter');
    await waitFor(() => expect(api.hideWindow).toHaveBeenCalled());
    expect(api.copyItemToClipboard).toHaveBeenCalledWith('print');
  });

  it('keeps the window open when copying fails', async () => {
    vi.mocked(api.copyItemToClipboard).mockRejectedValue('could not write to the clipboard');
    await renderApp();

    press('Enter');

    expect(await screen.findByText('could not write to the clipboard')).toBeInTheDocument();
    expect(api.hideWindow).not.toHaveBeenCalled();
  });

  it('clears the query on Escape, then hides', async () => {
    await renderApp();
    fireEvent.change(search(), { target: { value: 'abc' } });

    press('Escape');
    expect(search()).toHaveValue('');
    expect(api.hideWindow).not.toHaveBeenCalled();
    press('Escape');
    expect(api.hideWindow).toHaveBeenCalled();
  });

  it('shows code in a monospace view and opens links', async () => {
    await renderApp();

    fireEvent.click(screen.getAllByRole('option')[2]);
    expect(screen.getByTestId('code-view')).toHaveClass('font-mono');
    expect(screen.getByRole('button', { name: /Copiar Código/ })).toBeInTheDocument();

    fireEvent.click(screen.getAllByRole('option')[3]);
    fireEvent.click(screen.getByRole('button', { name: /Abrir no navegador/ }));
    expect(api.openExternalUrl).toHaveBeenCalledWith('https://www.example.com/docs');
    press('Enter', { ctrlKey: true });
    await waitFor(() => expect(api.openExternalUrl).toHaveBeenCalledTimes(2));
    expect(api.copyItemToClipboard).not.toHaveBeenCalled();
  });

  it('deletes only when Delete would not edit the query', async () => {
    await renderApp();
    fireEvent.change(search(), { target: { value: 'abc' } });
    await screen.findByText('Semântico', { selector: '.badge' });

    search().setSelectionRange(1, 1);
    press('Delete');
    expect(api.deleteItem).not.toHaveBeenCalled();
    search().setSelectionRange(3, 3);
    press('Delete', { repeat: true });
    expect(api.deleteItem).not.toHaveBeenCalled();
    press('Delete');
    await waitFor(() => expect(api.deleteItem).toHaveBeenCalledWith('alpha'));
    search().setSelectionRange(0, 0);
    // Ctrl+Backspace is the text field's delete-word: never taken over.
    expect(press('Backspace', { ctrlKey: true })).toBe(true);
    expect(api.deleteItem).toHaveBeenCalledTimes(1);
    press('Delete', { ctrlKey: true });
    await waitFor(() => expect(api.deleteItem).toHaveBeenCalledTimes(2));
  });

  it('confirms deletion from the trash button', async () => {
    await renderApp();

    fireEvent.click(screen.getByRole('button', { name: 'Excluir item' }));
    expect(api.deleteItem).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Confirmar exclusão' }));

    await waitFor(() => expect(api.deleteItem).toHaveBeenCalledWith('alpha'));
  });

  it('refreshes and refocuses on backend events', async () => {
    await renderApp();
    search().blur();
    vi.mocked(api.searchItems).mockClear();
    vi.mocked(api.getStats).mockResolvedValue({ ...STATS, capture_paused: true });

    await act(async () => events.get(api.FOCUS_SEARCH_EVENT)?.());

    expect(search()).toHaveFocus();
    expect(api.searchItems).toHaveBeenCalled();
    expect(screen.getByText('Pausado')).toBeInTheDocument();
    expect(screen.getByText('Captura pausada')).toBeInTheDocument();

    vi.mocked(api.searchItems).mockClear();
    await act(async () => events.get(api.DATA_CHANGED_EVENT)?.());
    expect(api.searchItems).toHaveBeenCalled();

    await act(async () => events.get(api.OPEN_SETTINGS_EVENT)?.());
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });
});

describe('Selection on refresh', () => {
  it('is kept on data changes and reset to the newest item on reopening', async () => {
    await renderApp();
    press('ArrowDown');
    vi.mocked(api.searchItems).mockResolvedValue(response([item('newest'), ...ITEMS]));

    await act(async () => events.get(api.DATA_CHANGED_EVENT)?.());
    expect(selectedOption()).toHaveTextContent('texto do print');

    await act(async () => events.get(api.FOCUS_SEARCH_EVENT)?.());
    expect(selectedOption()).toHaveTextContent('conteúdo newest');
  });
});

describe('Settings drawer', () => {
  it('reports when it opens and closes', async () => {
    await renderApp();

    press(',', { ctrlKey: true });
    await screen.findByText('KeePass');
    expect(api.setSettingsOpen).toHaveBeenLastCalledWith(true);

    press('Enter');
    press('Delete');
    press('Escape');

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(api.setSettingsOpen).toHaveBeenLastCalledWith(false);
    expect(search()).toHaveFocus();
    expect(api.copyItemToClipboard).not.toHaveBeenCalled();
    expect(api.deleteItem).not.toHaveBeenCalled();
    expect(api.hideWindow).not.toHaveBeenCalled();
  });

  it('saves the edited settings', async () => {
    await renderApp();
    const dialog = await openSettings();

    fireEvent.change(within(dialog).getByRole('combobox'), { target: { value: 'manual' } });
    fireEvent.click(within(dialog).getByRole('switch', { name: /entropia/ }));
    fireEvent.click(within(dialog).getByRole('button', { name: 'Remover KeePass' }));
    const blocked = within(dialog).getByRole('textbox', { name: 'Apps e janelas bloqueados' });
    fireEvent.change(blocked, { target: { value: ' Vault ' } });
    fireEvent.keyDown(blocked, { key: 'Enter' });
    openTab('Captura');
    fireEvent.change(within(dialog).getByRole('textbox'), { target: { value: '/shots' } });
    fireEvent.click(within(dialog).getByRole('button', { name: /Adicionar em/ }));
    fireEvent.click(within(dialog).getByRole('button', { name: 'Salvar alterações' }));

    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(api.updateSettings).toHaveBeenCalledWith({
      ...SETTINGS,
      retention_days: null,
      entropy_enabled: false,
      blocklist: ['Vault'],
      screenshot_dirs: ['/shots'],
    });
    expect(api.copyItemToClipboard).not.toHaveBeenCalled();
    expect(api.setSettingsOpen).toHaveBeenLastCalledWith(false);
  });

  it('stays open and shows why saving failed', async () => {
    vi.mocked(api.updateSettings).mockRejectedValue('could not register Ctrl+Shift+V');
    await renderApp();
    const dialog = await openSettings();

    fireEvent.click(within(dialog).getByRole('button', { name: 'Salvar alterações' }));

    expect(await within(dialog).findByText('could not register Ctrl+Shift+V')).toBeInTheDocument();
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });

  it('purges only after a second click', async () => {
    await renderApp();
    await openSettings();

    fireEvent.click(screen.getByRole('button', { name: 'Purgar últimos 15 min' }));
    expect(api.purgeRecent).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Clique de novo para confirmar' }));

    expect(await screen.findByText('Últimos 15 min purgados')).toBeInTheDocument();
    expect(api.purgeRecent).toHaveBeenCalledWith(15);
  });

  it('pauses capture at once', async () => {
    vi.mocked(api.setCapturePaused).mockResolvedValue({ paused: true, paused_until: 1 });
    await renderApp();
    await openSettings();
    openTab('Captura');

    await act(async () => fireEvent.click(screen.getByRole('button', { name: 'Pausar 15 min' })));

    expect(api.setCapturePaused).toHaveBeenCalledWith(true, 15);
  });

  it('tests the drafted provider and reindexes the saved one', async () => {
    vi.mocked(api.testEmbeddingProvider).mockResolvedValue({
      provider: 'ollama',
      model: 'custom',
      dimensions: 768,
      available: false,
      detail: 'connection refused',
    });
    vi.mocked(api.reindexEmbeddings).mockResolvedValue(5);
    await renderApp();
    const dialog = await openSettings();
    openTab('IA & Embeddings');

    await act(async () =>
      fireEvent.click(screen.getByRole('button', { name: 'Reindexar pendentes' })),
    );
    expect(screen.getByText('5 itens reindexados')).toBeInTheDocument();

    fireEvent.change(within(dialog).getByRole('combobox'), { target: { value: 'Ollama' } });
    fireEvent.change(screen.getByRole('textbox', { name: 'Modelo' }), {
      target: { value: 'custom' },
    });
    expect(screen.getByRole('button', { name: 'Reindexar pendentes' })).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: 'Testar conexão' }));

    expect(await screen.findByText('connection refused')).toBeInTheDocument();
    expect(screen.getByText('Indisponível')).toBeInTheDocument();
    expect(api.testEmbeddingProvider).toHaveBeenCalledWith('Ollama', SETTINGS.ollama_url, 'custom');
  });

  it('copies the MCP configuration and validates the port', async () => {
    await renderApp();
    const dialog = await openSettings();
    openTab('MCP para Agentes');

    fireEvent.click(screen.getByRole('button', { name: 'Copiar JSON de configuração MCP' }));
    expect(await screen.findByText('Copiado!')).toBeInTheDocument();
    expect(writeText).toHaveBeenCalledWith('{ "mcpServers": {} }');

    fireEvent.change(screen.getByRole('textbox', { name: 'Porta' }), { target: { value: '0' } });
    fireEvent.click(within(dialog).getByRole('button', { name: 'Salvar alterações' }));
    expect(screen.getByRole('alert')).toHaveTextContent('porta MCP');
    expect(api.updateSettings).not.toHaveBeenCalled();
  });
});
