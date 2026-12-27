import {
  cycleFilter,
  domainOf,
  errorMessage,
  filterOptions,
  formatBytes,
  kindLabel,
  matchLabel,
  previewText,
  relativeTime,
  shortcutHints,
} from './format';

describe('format', () => {
  it('formats relative times in PT-BR', () => {
    const now = 1_000_000_000_000;
    const ago = (ms: number) => relativeTime(now - ms, now);
    expect(ago(5_000)).toBe('agora');
    expect(ago(-5_000)).toBe('agora');
    expect(ago(2 * 60_000)).toBe('2m');
    expect(ago(3_600_000)).toBe('1h');
    expect(ago(3 * 86_400_000)).toBe('3d');
    expect(ago(31 * 86_400_000)).toBe('1 mês');
    expect(ago(65 * 86_400_000)).toBe('2 meses');
    expect(ago(400 * 86_400_000)).toBe('1a');
  });

  it('extracts domains', () => {
    expect(domainOf('https://www.example.com/a?b=1')).toBe('example.com');
    expect(domainOf('not a url')).toBe('');
  });

  it('formats byte sizes', () => {
    expect(formatBytes(512)).toBe('512 B');
    expect(formatBytes(1536)).toBe('1,5 KB');
    expect(formatBytes(3 * 1024 * 1024)).toBe('3 MB');
  });

  it('labels kinds, matches, filters and hints', () => {
    expect(kindLabel('code')).toBe('Código');
    expect(matchLabel('Semantic')).toBe('Semântico');
    expect(filterOptions('pinned')).toEqual({ pinnedOnly: true });
    expect(filterOptions('image')).toEqual({ kind: 'image' });
    expect(cycleFilter('all', -1)).toBe('pinned');
    expect(cycleFilter('pinned', 1)).toBe('all');
    expect(shortcutHints('image').map((hint) => hint.keys)).toContain('Ctrl+O');
    expect(shortcutHints('text').map((hint) => hint.keys)).not.toContain('Ctrl+Enter');
  });

  it('shortens previews and reads string errors', () => {
    expect(previewText('a\n\n  b')).toBe('a b');
    expect(previewText('x'.repeat(1000), 10)).toBe(`${'x'.repeat(10)}…`);
    expect(previewText(null)).toBe('');
    expect(errorMessage('busy port')).toBe('busy port');
    expect(errorMessage(new Error('boom'))).toBe('boom');
  });
});
