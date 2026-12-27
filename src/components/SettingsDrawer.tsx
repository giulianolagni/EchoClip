import { X } from 'lucide-react';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import * as api from '../api';
import type {
  AppSettings,
  AppStatsDto,
  EmbeddingMode,
  McpConfigDto,
  ProviderStatus,
} from '../types';
import { errorMessage, formatBytes } from '../utils/format';

const SECTIONS = ['Privacidade', 'Captura', 'IA & Embeddings', 'MCP para Agentes'] as const;
type Section = (typeof SECTIONS)[number];

const RETENTION_CHOICES = [7, 30, 90];
const SHORTCUTS = ['Alt+Space', 'Ctrl+Shift+V'];
const PROVIDERS: { value: EmbeddingMode; label: string }[] = [
  { value: 'LocalNgram', label: 'Local Offline (Char-Ngram)' },
  { value: 'Ollama', label: 'Ollama Local' },
  { value: 'LexicalOnly', label: 'Somente Lexical (FTS5)' },
];
const PURGE_MINUTES = 15;
const PAUSE_MINUTES = 15;
const CONFIRM_TIMEOUT_MS = 4000;
const COPIED_MS = 2000;

interface Props {
  stats: AppStatsDto | null;
  onClose: () => void;
  onSaved: () => void;
  onPurged: (count: number) => void;
  onCaptureChanged: () => void;
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="flex flex-col gap-1 text-xs text-muted">
      {label}
      {children}
    </label>
  );
}

function Toggle(props: { label: string; checked: boolean; onChange: (checked: boolean) => void }) {
  return (
    <label className="flex cursor-pointer items-center justify-between gap-3 text-xs">
      {props.label}
      <input
        type="checkbox"
        role="switch"
        className="size-4 accent-accent-strong"
        checked={props.checked}
        onChange={(event) => props.onChange(event.target.checked)}
      />
    </label>
  );
}

interface ListEditorProps {
  label: string;
  placeholder: string;
  values: string[];
  pending: string;
  onPendingChange: (value: string) => void;
  onChange: (values: string[]) => void;
}

/** Adds the trimmed `value` unless it is blank or already listed. */
function withEntry(values: string[], value: string): string[] {
  const entry = value.trim();
  return !entry || values.includes(entry) ? values : [...values, entry];
}

function ListEditor(props: ListEditorProps) {
  const add = () => {
    props.onChange(withEntry(props.values, props.pending));
    props.onPendingChange('');
  };
  return (
    <div className="flex flex-col gap-1.5">
      <span className="text-xs text-muted">{props.label}</span>
      <ul className="flex flex-wrap gap-1">
        {props.values.map((value) => (
          <li key={value} className="badge text-ink">
            <span className="max-w-80 truncate font-mono">{value}</span>
            <button
              type="button"
              className="cursor-pointer text-subtle hover:text-ink"
              aria-label={`Remover ${value}`}
              onClick={() => props.onChange(props.values.filter((other) => other !== value))}
            >
              <X size={10} aria-hidden="true" />
            </button>
          </li>
        ))}
      </ul>
      <div className="flex gap-2">
        <input
          className="field"
          aria-label={props.label}
          placeholder={props.placeholder}
          value={props.pending}
          onChange={(event) => props.onPendingChange(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && !event.nativeEvent.isComposing) {
              event.preventDefault();
              add();
            }
          }}
        />
        <button type="button" className="btn" aria-label={`Adicionar em ${props.label}`} onClick={add}>
          Adicionar
        </button>
      </div>
    </div>
  );
}

export default function SettingsDrawer(props: Props) {
  const [section, setSection] = useState<Section>('Privacidade');
  const [saved, setSaved] = useState<AppSettings | null>(null);
  const [draft, setDraft] = useState<AppSettings | null>(null);
  const [port, setPort] = useState('');
  const [pendingBlock, setPendingBlock] = useState('');
  const [pendingDir, setPendingDir] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [purgeArmed, setPurgeArmed] = useState(false);
  const [providerStatus, setProviderStatus] = useState<ProviderStatus | null>(null);
  const [testing, setTesting] = useState(false);
  const [reindexMessage, setReindexMessage] = useState<string | null>(null);
  const [mcp, setMcp] = useState<McpConfigDto | null>(null);
  const [copied, setCopied] = useState(false);
  const closeRef = useRef<HTMLButtonElement>(null);
  const testSequence = useRef(0);

  // While open, the backend keeps the window visible when it loses focus.
  useEffect(() => {
    api.setSettingsOpen(true).catch((cause: unknown) => setError(errorMessage(cause)));
    closeRef.current?.focus();
    return () => {
      api.setSettingsOpen(false).catch((cause: unknown) => {
        console.warn('echoclip: could not report that settings closed', cause);
      });
    };
  }, []);

  useEffect(() => {
    let active = true;
    const fail = (cause: unknown) => {
      if (active) setError(errorMessage(cause));
    };
    api
      .getSettings()
      .then((settings) => {
        if (!active) return;
        setSaved(settings);
        setDraft(settings);
        setPort(String(settings.mcp_http_port));
      })
      .catch(fail);
    api
      .getMcpConfigSnippet()
      .then((config) => {
        if (active) setMcp(config);
      })
      .catch(fail);
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    if (!purgeArmed) return;
    const timer = setTimeout(() => setPurgeArmed(false), CONFIRM_TIMEOUT_MS);
    return () => clearTimeout(timer);
  }, [purgeArmed]);

  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), COPIED_MS);
    return () => clearTimeout(timer);
  }, [copied]);

  const patch = (changes: Partial<AppSettings>) => {
    setDraft((current) => (current ? { ...current, ...changes } : current));
    setError(null);
  };

  const patchProvider = (changes: Partial<AppSettings>) => {
    testSequence.current += 1;
    setProviderStatus(null);
    setTesting(false);
    patch(changes);
  };

  /** Runs an action that takes effect at once, outside the draft. */
  const run = async (action: () => Promise<void>) => {
    setError(null);
    try {
      await action();
    } catch (cause) {
      setError(errorMessage(cause));
    }
  };

  const save = async () => {
    if (!draft) return;
    const portNumber = Number(port);
    if (!Number.isInteger(portNumber) || portNumber < 1 || portNumber > 65535) {
      setError('A porta MCP deve ser um número de 1 a 65535.');
      return;
    }
    setSaving(true);
    setError(null);
    try {
      await api.updateSettings({
        ...draft,
        blocklist: withEntry(draft.blocklist, pendingBlock),
        screenshot_dirs: withEntry(draft.screenshot_dirs, pendingDir),
        mcp_http_port: portNumber,
      });
      props.onSaved();
    } catch (cause) {
      setError(errorMessage(cause));
      setSaving(false);
    }
  };

  const purge = () => {
    if (!purgeArmed) {
      setPurgeArmed(true);
      return;
    }
    setPurgeArmed(false);
    void run(async () => props.onPurged(await api.purgeRecent(PURGE_MINUTES)));
  };

  const setPaused = (paused: boolean, minutes?: number) =>
    void run(async () => {
      await api.setCapturePaused(paused, minutes);
      props.onCaptureChanged();
    });

  const testProvider = () => {
    if (!draft) return;
    const sequence = ++testSequence.current;
    setTesting(true);
    setProviderStatus(null);
    void run(async () => {
      try {
        const status = await api.testEmbeddingProvider(
          draft.embedding_mode,
          draft.ollama_url,
          draft.ollama_model,
        );
        if (sequence === testSequence.current) setProviderStatus(status);
      } finally {
        if (sequence === testSequence.current) setTesting(false);
      }
    });
  };

  const reindex = () => {
    setReindexMessage('Reindexando…');
    void run(async () => {
      try {
        const count = await api.reindexEmbeddings();
        setReindexMessage(count === 1 ? '1 item reindexado' : `${count} itens reindexados`);
      } catch (cause) {
        setReindexMessage(null);
        throw cause;
      }
    });
  };

  const copyMcpConfig = () => {
    if (!mcp) return;
    void run(async () => {
      await navigator.clipboard.writeText(mcp.json_snippet);
      setCopied(true);
    });
  };

  const paused = props.stats?.capture_paused ?? false;
  const providerUnsaved =
    !!draft &&
    !!saved &&
    (draft.embedding_mode !== saved.embedding_mode ||
      draft.ollama_url !== saved.ollama_url ||
      draft.ollama_model !== saved.ollama_model);

  const sections: Record<Section, (settings: AppSettings) => ReactNode> = {
    Privacidade: (settings) => (
      <>
        <Field label="Retenção automática (vale para novas capturas)">
          <select
            className="field"
            value={settings.retention_days ?? 'manual'}
            onChange={(event) =>
              patch({
                retention_days: event.target.value === 'manual' ? null : Number(event.target.value),
              })
            }
          >
            {RETENTION_CHOICES.map((days) => (
              <option key={days} value={days}>
                {days} dias
              </option>
            ))}
            {saved?.retention_days != null && !RETENTION_CHOICES.includes(saved.retention_days) && (
              <option value={saved.retention_days}>{saved.retention_days} dias</option>
            )}
            <option value="manual">Manual</option>
          </select>
        </Field>
        <Toggle
          label="Bloquear segredos por entropia"
          checked={settings.entropy_enabled}
          onChange={(entropy_enabled) => patch({ entropy_enabled })}
        />
        <ListEditor
          label="Apps e janelas bloqueados"
          placeholder="Ex.: KeePass"
          values={settings.blocklist}
          pending={pendingBlock}
          onPendingChange={setPendingBlock}
          onChange={(blocklist) => patch({ blocklist })}
        />
        <div>
          <button type="button" className="btn btn-danger" onClick={purge}>
            {purgeArmed ? 'Clique de novo para confirmar' : 'Purgar últimos 15 min'}
          </button>
        </div>
      </>
    ),
    Captura: (settings) => (
      <>
        <Toggle
          label="Capturar a área de transferência"
          checked={settings.clipboard_enabled}
          onChange={(clipboard_enabled) => patch({ clipboard_enabled })}
        />
        <div className="flex items-center gap-2 text-xs">
          <span className="mr-auto">{paused ? 'Captura pausada' : 'Captura ativa'}</span>
          <button type="button" className="btn" onClick={() => setPaused(!paused)}>
            {paused ? 'Retomar' : 'Pausar'}
          </button>
          <button type="button" className="btn" onClick={() => setPaused(true, PAUSE_MINUTES)}>
            Pausar 15 min
          </button>
        </div>
        <ListEditor
          label="Pastas de screenshots monitoradas"
          placeholder="Caminho absoluto da pasta"
          values={settings.screenshot_dirs}
          pending={pendingDir}
          onPendingChange={setPendingDir}
          onChange={(screenshot_dirs) => patch({ screenshot_dirs })}
        />
        <Field label="Atalho global">
          <select
            className="field font-mono"
            value={settings.global_shortcut}
            onChange={(event) => patch({ global_shortcut: event.target.value })}
          >
            {SHORTCUTS.map((shortcut) => (
              <option key={shortcut}>{shortcut}</option>
            ))}
          </select>
        </Field>
        {props.stats && props.stats.active_shortcut !== saved?.global_shortcut && (
          <p className="text-xs text-muted">
            {props.stats.active_shortcut
              ? `Atalho ativo agora: ${props.stats.active_shortcut} (o configurado está indisponível).`
              : 'Nenhum atalho global está ativo; abra o EchoClip pela bandeja.'}
          </p>
        )}
      </>
    ),
    'IA & Embeddings': (settings) => (
      <>
        <Field label="Provedor">
          <select
            className="field"
            value={settings.embedding_mode}
            onChange={(event) =>
              patchProvider({ embedding_mode: event.target.value as EmbeddingMode })
            }
          >
            {PROVIDERS.map(({ value, label }) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
        </Field>
        {settings.embedding_mode === 'Ollama' && (
          <>
            <Field label="URL do Ollama">
              <input
                className="field font-mono"
                value={settings.ollama_url}
                onChange={(event) => patchProvider({ ollama_url: event.target.value })}
              />
            </Field>
            <Field label="Modelo">
              <input
                className="field font-mono"
                value={settings.ollama_model}
                onChange={(event) => patchProvider({ ollama_model: event.target.value })}
              />
            </Field>
          </>
        )}
        <div className="flex gap-2">
          <button type="button" className="btn" disabled={testing} onClick={testProvider}>
            {testing ? 'Testando…' : 'Testar conexão'}
          </button>
          <button type="button" className="btn" disabled={providerUnsaved} onClick={reindex}>
            Reindexar pendentes
          </button>
        </div>
        {providerUnsaved && (
          <p className="text-xs text-subtle">Salve o novo provedor antes de reindexar.</p>
        )}
        {providerStatus && (
          <div role="status" className="rounded-md border border-line bg-canvas p-2 text-xs">
            <p className={providerStatus.available ? 'text-accent' : 'text-ink'}>
              {providerStatus.available ? 'Disponível' : 'Indisponível'}
            </p>
            <p className="font-mono text-muted">
              {providerStatus.provider}
              {providerStatus.model && ` · ${providerStatus.model}`}
              {providerStatus.dimensions > 0 && ` · ${providerStatus.dimensions}d`}
            </p>
            <p className="text-muted select-text">{providerStatus.detail}</p>
          </div>
        )}
        {reindexMessage && <p className="text-xs text-muted">{reindexMessage}</p>}
        {props.stats && (
          <p className="font-mono text-[11px] text-subtle">
            {props.stats.items_with_embeddings}/{props.stats.total_items} itens com embedding ·{' '}
            {formatBytes(props.stats.db_size_bytes)}
          </p>
        )}
      </>
    ),
    'MCP para Agentes': (settings) => (
      <>
        <Toggle
          label={`Servidor HTTP local (127.0.0.1:${port})`}
          checked={settings.mcp_http_enabled}
          onChange={(mcp_http_enabled) => patch({ mcp_http_enabled })}
        />
        <Field label="Porta">
          <input
            className="field w-28 font-mono"
            inputMode="numeric"
            value={port}
            onChange={(event) => {
              setPort(event.target.value);
              setError(null);
            }}
          />
        </Field>
        {mcp && (
          <>
            <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs">
              <dt className="text-muted">Executável</dt>
              <dd className="font-mono break-all select-text">{mcp.executable_path}</dd>
              <dt className="text-muted">Banco</dt>
              <dd className="font-mono break-all select-text">{mcp.db_path}</dd>
              {mcp.http_url && (
                <>
                  <dt className="text-muted">HTTP</dt>
                  <dd className="font-mono break-all select-text">{mcp.http_url}</dd>
                </>
              )}
            </dl>
            <div className="flex items-center gap-2">
              <button type="button" className="btn btn-primary" onClick={copyMcpConfig}>
                Copiar JSON de configuração MCP
              </button>
              <span role="status" className="text-xs text-accent">
                {copied && 'Copiado!'}
              </span>
            </div>
            <p className="text-xs text-subtle">Cole no Claude Code, Cursor ou Antigravity.</p>
            <pre className="overflow-auto rounded-md border border-line bg-canvas p-2 font-mono text-[11px] select-text">
              {mcp.json_snippet}
            </pre>
          </>
        )}
      </>
    ),
  };

  return (
    <div className="absolute inset-0 z-10 flex justify-end bg-black/50">
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Configurações"
        className="flex h-full w-[520px] max-w-full flex-col border-l border-line bg-panel"
      >
        <div data-tauri-drag-region className="flex items-center justify-between px-4 py-2">
          <h2 data-tauri-drag-region className="text-sm font-semibold">
            Configurações
          </h2>
          <button
            ref={closeRef}
            type="button"
            className="btn px-1.5"
            aria-label="Fechar configurações"
            onClick={props.onClose}
          >
            <X size={14} aria-hidden="true" />
          </button>
        </div>
        <div role="tablist" className="flex gap-3 border-b border-line px-4">
          {SECTIONS.map((name) => (
            <button
              key={name}
              type="button"
              role="tab"
              aria-selected={section === name}
              onClick={() => setSection(name)}
              className={`cursor-pointer border-b-2 pb-1.5 text-xs ${
                section === name
                  ? 'border-accent text-ink'
                  : 'border-transparent text-muted hover:text-ink'
              }`}
            >
              {name}
            </button>
          ))}
        </div>
        <div role="tabpanel" aria-label={section} className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
          {draft ? sections[section](draft) : !error && <p className="text-xs text-subtle">Carregando…</p>}
        </div>
        <div className="flex items-center gap-2 border-t border-line px-4 py-2">
          <p role="alert" className="mr-auto min-w-0 text-xs text-danger select-text">
            {error}
          </p>
          <button type="button" className="btn" onClick={props.onClose}>
            Cancelar
          </button>
          <button type="button" className="btn btn-primary" disabled={!draft || saving} onClick={() => void save()}>
            Salvar alterações
          </button>
        </div>
      </div>
    </div>
  );
}
