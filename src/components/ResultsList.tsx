import { Pin } from 'lucide-react';
import { useEffect, useRef } from 'react';
import type { SearchResultDto } from '../types';
import { matchLabel, previewText, relativeTime } from '../utils/format';
import KindIcon from './KindIcon';
import Thumbnail from './Thumbnail';

export const optionId = (id: string): string => `result-${id}`;

interface Props {
  /** False until the first search has answered. */
  loaded: boolean;
  results: SearchResultDto[];
  selectedId: string | null;
  searching: boolean;
  filtered: boolean;
  onSelect: (id: string) => void;
  onActivate: (item: SearchResultDto) => void;
}

function emptyCopy(searching: boolean, filtered: boolean): [string, string] {
  if (searching) return ['Nenhum resultado', 'Tente outros termos ou troque o filtro.'];
  if (filtered) return ['Nada neste filtro', 'Pressione Tab para ver outras categorias.'];
  return ['Nada capturado ainda', 'Copie um texto ou tire um print para começar.'];
}

export default function ResultsList(props: Props) {
  const selectedRef = useRef<HTMLLIElement>(null);

  useEffect(() => {
    selectedRef.current?.scrollIntoView({ block: 'nearest' });
  }, [props.selectedId]);

  const [title, hint] = emptyCopy(props.searching, props.filtered);

  return (
    <div className="w-[42%] shrink-0 overflow-y-auto border-r border-line">
      {props.loaded && props.results.length === 0 && (
        <div className="px-6 py-10 text-center">
          <p className="text-sm text-ink">{title}</p>
          <p className="mt-1 text-xs text-muted">{hint}</p>
        </div>
      )}
      <ul id="results" role="listbox" aria-label="Resultados">
        {props.results.map((item) => {
          const selected = item.id === props.selectedId;
          const preview = previewText(
            item.kind === 'image' ? item.ocr_text : (item.content_text ?? item.ocr_text),
          );
          return (
            <li
              key={item.id}
              id={optionId(item.id)}
              ref={selected ? selectedRef : undefined}
              role="option"
              aria-selected={selected}
              onClick={() => props.onSelect(item.id)}
              onDoubleClick={() => props.onActivate(item)}
              className={`flex cursor-pointer gap-2.5 border-b border-l-2 border-b-line px-3 py-2 ${
                selected ? 'border-l-accent bg-panel' : 'border-l-transparent hover:bg-panel/60'
              }`}
            >
              <span className={`mt-0.5 ${selected ? 'text-accent' : 'text-muted'}`}>
                <KindIcon kind={item.kind} />
              </span>
              <div className="min-w-0 flex-1">
                <div className="flex gap-2">
                  {item.kind === 'image' && (
                    <Thumbnail key={item.id} path={item.image_path} alt="" className="h-9 w-14 shrink-0" />
                  )}
                  <p
                    className={`line-clamp-2 min-w-0 text-xs leading-[18px] break-all ${
                      item.kind === 'code' ? 'font-mono' : ''
                    }`}
                  >
                    {preview || <span className="text-subtle">Print sem texto reconhecido</span>}
                  </p>
                </div>
                <div className="mt-1 flex items-center gap-1.5 text-[10px] text-subtle">
                  {item.pinned && <Pin size={10} aria-label="Fixado" className="text-accent" />}
                  <span className="truncate">{item.source_app ?? 'Origem desconhecida'}</span>
                  <span>·</span>
                  <span className="shrink-0 font-mono">{relativeTime(item.created_at)}</span>
                  {props.searching && (
                    <span className="badge ml-auto">{matchLabel(item.match_kind)}</span>
                  )}
                </div>
              </div>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
