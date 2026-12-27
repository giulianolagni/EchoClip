import { Pause, Search, Settings } from 'lucide-react';
import type { RefObject } from 'react';
import { FILTERS, type FilterId } from '../utils/format';

interface Props {
  inputRef: RefObject<HTMLInputElement | null>;
  query: string;
  filter: FilterId;
  hybrid: boolean;
  paused: boolean;
  activeOptionId: string | undefined;
  onQueryChange: (query: string) => void;
  onFilterChange: (filter: FilterId) => void;
  onOpenSettings: () => void;
}

export default function SearchBar(props: Props) {
  return (
    <header className="border-b border-line bg-panel">
      {/* Tauri drags only from the element carrying the attribute, not its children. */}
      <div data-tauri-drag-region className="flex items-center gap-3 px-4 pt-3 pb-2">
        <Search size={18} aria-hidden="true" className="shrink-0 text-muted" />
        <input
          ref={props.inputRef}
          autoFocus
          type="text"
          role="combobox"
          aria-label="Buscar na memória"
          aria-expanded="true"
          aria-controls="results"
          aria-activedescendant={props.activeOptionId}
          spellCheck={false}
          autoComplete="off"
          placeholder="Buscar na memória…"
          value={props.query}
          onChange={(event) => props.onQueryChange(event.target.value)}
          className="min-w-0 flex-1 bg-transparent text-base text-ink outline-none placeholder:text-subtle"
        />
        {props.paused && (
          <span className="badge text-ink">
            <Pause size={10} aria-hidden="true" /> Captura pausada
          </span>
        )}
        <span className={`badge font-mono ${props.hybrid ? 'text-accent' : ''}`}>
          {props.hybrid ? 'Híbrida' : 'Lexical'}
        </span>
        <button
          type="button"
          className="btn px-1.5"
          aria-label="Configurações"
          title="Configurações (Ctrl+,)"
          onClick={props.onOpenSettings}
        >
          <Settings size={14} aria-hidden="true" />
        </button>
      </div>
      <div data-tauri-drag-region className="flex gap-1 px-4 pb-2" role="group" aria-label="Filtros">
        {FILTERS.map(({ id, label }) => (
          <button
            key={id}
            type="button"
            aria-pressed={props.filter === id}
            onClick={() => props.onFilterChange(id)}
            className={`cursor-pointer rounded-full border px-2.5 py-0.5 text-xs transition-colors duration-100 ${
              props.filter === id
                ? 'border-accent-strong/60 text-accent'
                : 'border-line text-muted hover:border-line-strong hover:text-ink'
            }`}
          >
            {label}
          </button>
        ))}
      </div>
    </header>
  );
}
