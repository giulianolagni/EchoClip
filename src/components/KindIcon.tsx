import { Code2, Image, Link2, Type } from 'lucide-react';
import type { ItemKind } from '../types';

const ICONS = { text: Type, code: Code2, link: Link2, image: Image };

export default function KindIcon({ kind, size = 14 }: { kind: ItemKind; size?: number }) {
  const Icon = ICONS[kind];
  return <Icon size={size} aria-hidden="true" className="shrink-0" />;
}
