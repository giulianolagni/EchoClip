import { Copy, ExternalLink, Pin, PinOff, ScanText, Trash2 } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import type { SearchResultDto } from '../types';
import { domainOf, fullTimestamp, kindLabel, matchLabel } from '../utils/format';
import KindIcon from './KindIcon';
import Thumbnail from './Thumbnail';

export interface ItemActions {
  onCopy: (item: SearchResultDto) => void;
  onCopyOcr: (item: SearchResultDto) => void;
  onTogglePin: (item: SearchResultDto) => void;
  onDelete: (item: SearchResultDto) => void;
  onOpenLink: (item: SearchResultDto) => void;
}

interface Props extends ItemActions {
  item: SearchResultDto | undefined;
  searching: boolean;
}

function CopyButton({ label, onClick }: { label: string; onClick: () => void }) {
  return (
    <button type="button" className="btn btn-primary" onClick={onClick}>
      <Copy size={12} aria-hidden="true" /> {label}
      <kbd className="font-mono text-[10px] text-subtle">Enter</kbd>
    </button>
  );
}

function CodeView({ code }: { code: string }) {
  const lines = code.split('\n').length;
  const numbers = Array.from({ length: lines }, (_, index) => index + 1).join('\n');
  return (
    <div
      data-testid="code-view"
      className="flex min-h-0 flex-1 overflow-auto rounded-md border border-line bg-panel font-mono text-xs leading-5"
    >
      <pre aria-hidden="true" className="border-r border-line px-2 py-2 text-right text-subtle select-none">
        {numbers}
      </pre>
      <pre className="flex-1 px-3 py-2 select-text">{code}</pre>
    </div>
  );
}

/** Deleting with the mouse takes two clicks. Keyed by item id. */
function DeleteButton({ onDelete }: { onDelete: () => void }) {
  const [armed, setArmed] = useState(false);
  return (
    <button
      type="button"
      className={`btn ${armed ? 'btn-danger' : 'px-1.5'}`}
      aria-label={armed ? 'Confirmar exclusão' : 'Excluir item'}
      title="Excluir (Ctrl+Delete)"
      onClick={() => (armed ? onDelete() : setArmed(true))}
      onMouseLeave={() => setArmed(false)}
    >
      <Trash2 size={13} aria-hidden="true" />
      {armed && 'Excluir?'}
    </button>
  );
}

function body(item: SearchResultDto, actions: ItemActions): { content: ReactNode; buttons: ReactNode } {
  const text = item.content_text ?? item.ocr_text ?? '';
  switch (item.kind) {
    case 'image':
      return {
        content: (
          <>
            <Thumbnail
              key={item.id}
              path={item.image_path}
              alt="Pré-visualização do print"
              className="min-h-0 w-full flex-[3]"
            />
            <section aria-label="Texto OCR" className="flex min-h-0 flex-[2] flex-col gap-1">
              <h3 className="text-[10px] font-semibold tracking-wider text-subtle uppercase">Texto OCR</h3>
              <pre className="min-h-0 flex-1 overflow-auto rounded-md border border-line bg-panel p-2 font-mono text-xs whitespace-pre-wrap select-text">
                {item.ocr_text || <span className="text-subtle">Nenhum texto reconhecido.</span>}
              </pre>
            </section>
          </>
        ),
        buttons: (
          <>
            <CopyButton label="Copiar Imagem" onClick={() => actions.onCopy(item)} />
            <button
              type="button"
              className="btn"
              disabled={!item.ocr_text}
              onClick={() => actions.onCopyOcr(item)}
            >
              <ScanText size={12} aria-hidden="true" /> Copiar Texto OCR
              <kbd className="font-mono text-[10px] text-subtle">Ctrl+O</kbd>
            </button>
          </>
        ),
      };
    case 'code':
      return {
        content: <CodeView code={text} />,
        buttons: <CopyButton label="Copiar Código" onClick={() => actions.onCopy(item)} />,
      };
    case 'link':
      return {
        content: (
          <div className="min-h-0 flex-1 overflow-auto">
            <p className="text-xs text-muted">{domainOf(text)}</p>
            <p className="mt-1 text-lg leading-snug break-all text-accent select-text">{text}</p>
          </div>
        ),
        buttons: (
          <>
            <CopyButton label="Copiar Link" onClick={() => actions.onCopy(item)} />
            <button type="button" className="btn" onClick={() => actions.onOpenLink(item)}>
              <ExternalLink size={12} aria-hidden="true" /> Abrir no navegador
              <kbd className="font-mono text-[10px] text-subtle">Ctrl+Enter</kbd>
            </button>
          </>
        ),
      };
    case 'text':
      return {
        content: (
          <div className="min-h-0 flex-1 overflow-auto text-sm leading-relaxed break-words whitespace-pre-wrap select-text">
            {text}
          </div>
        ),
        buttons: <CopyButton label="Copiar Texto" onClick={() => actions.onCopy(item)} />,
      };
  }
}

export default function Inspector({ item, searching, ...actions }: Props) {
  if (!item) {
    return (
      <section aria-label="Inspetor" className="flex flex-1 items-center justify-center text-xs text-subtle">
        Nenhum item selecionado
      </section>
    );
  }
  const { content, buttons } = body(item, actions);
  return (
    <section aria-label="Inspetor" className="flex min-w-0 flex-1 flex-col gap-3 p-3">
      <div className="flex items-start gap-2 border-b border-line pb-2">
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-1.5 text-[11px] text-muted">
            <span className="badge text-accent">
              <KindIcon kind={item.kind} size={10} /> {kindLabel(item.kind)}
            </span>
            <span>{item.source_app ?? 'Origem desconhecida'}</span>
            <span>·</span>
            <time className="font-mono">{fullTimestamp(item.created_at)}</time>
            {searching && (
              <span className="font-mono">
                · {matchLabel(item.match_kind)} {item.score.toFixed(4)}
              </span>
            )}
          </div>
          {item.window_title && (
            <p className="mt-1 truncate text-xs text-subtle" title={item.window_title}>
              {item.window_title}
            </p>
          )}
        </div>
        <button
          type="button"
          className={`btn px-1.5 ${item.pinned ? 'text-accent' : ''}`}
          aria-label={item.pinned ? 'Desafixar item' : 'Fixar item'}
          title="Fixar (Ctrl+P)"
          onClick={() => actions.onTogglePin(item)}
        >
          {item.pinned ? <PinOff size={13} aria-hidden="true" /> : <Pin size={13} aria-hidden="true" />}
        </button>
        <DeleteButton key={item.id} onDelete={() => actions.onDelete(item)} />
      </div>
      {content}
      <div className="flex flex-wrap gap-2">{buttons}</div>
    </section>
  );
}
