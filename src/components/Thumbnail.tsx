import { ImageOff } from 'lucide-react';
import { useState } from 'react';
import { imageSrc } from '../api';

interface Props {
  path: string | null;
  alt: string;
  className: string;
}

/** A cached image with a placeholder for missing files. Key it by item id. */
export default function Thumbnail({ path, alt, className }: Props) {
  const [failed, setFailed] = useState(false);
  const src = imageSrc(path);
  if (!src || failed) {
    return (
      <div
        role="img"
        aria-label="Imagem indisponível"
        className={`flex items-center justify-center rounded border border-line text-subtle ${className}`}
      >
        <ImageOff size={14} aria-hidden="true" />
      </div>
    );
  }
  return (
    <img
      src={src}
      alt={alt}
      loading="lazy"
      onError={() => setFailed(true)}
      className={`rounded border border-line bg-canvas object-contain ${className}`}
    />
  );
}
