import { Pause, ShieldCheck } from 'lucide-react';
import type { ItemKind } from '../types';
import { shortcutHints } from '../utils/format';

interface Props {
  kind: ItemKind | undefined;
  blockedCount: number;
  paused: boolean;
}

export default function Footer({ kind, blockedCount, paused }: Props) {
  return (
    <footer className="flex items-center justify-between gap-3 border-t border-line bg-panel px-3 py-1.5 text-[11px] text-subtle">
      <ul className="flex min-w-0 gap-3 overflow-hidden whitespace-nowrap">
        {shortcutHints(kind).map((hint) => (
          <li key={hint.keys}>
            <kbd className="font-mono text-muted">{hint.keys}</kbd> {hint.label}
          </li>
        ))}
      </ul>
      {paused ? (
        <span className="badge text-ink">
          <Pause size={10} aria-hidden="true" /> Pausado
        </span>
      ) : (
        <span className="flex shrink-0 items-center gap-1">
          <ShieldCheck size={12} aria-hidden="true" className="text-accent" />
          {blockedCount === 1
            ? '1 segredo bloqueado nesta sessão'
            : `${blockedCount} segredos bloqueados nesta sessão`}
        </span>
      )}
    </footer>
  );
}
