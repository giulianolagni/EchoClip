// Mirrors the IPC DTOs of `src-tauri/src/commands.rs` and `settings.rs`.
// Fields are snake_case, as serde emits them.

export type ItemKind = 'text' | 'code' | 'link' | 'image';

export type MatchKind = 'Exact' | 'Semantic' | 'Hybrid';

export type EmbeddingMode = 'Ollama' | 'LocalNgram' | 'LexicalOnly';

export interface ItemDto {
  id: string;
  kind: ItemKind;
  content_text: string | null;
  ocr_text: string | null;
  image_path: string | null;
  source_app: string | null;
  window_title: string | null;
  pinned: boolean;
  has_embedding: boolean;
  /** Unix epoch milliseconds. */
  created_at: number;
  expires_at: number | null;
}

export interface SearchResultDto extends ItemDto {
  score: number;
  match_kind: MatchKind;
}

export interface SearchResponseDto {
  results: SearchResultDto[];
  /** Always `lexical` for an empty query. */
  search_mode: 'hybrid' | 'lexical';
  /** `none` when search is text only. */
  active_provider: string;
  active_model: string;
}

export interface AppStatsDto {
  total_items: number;
  items_with_embeddings: number;
  pinned_items: number;
  db_size_bytes: number;
  counts_by_kind: Record<ItemKind, number>;
  firewall_blocked_count: number;
  capture_paused: boolean;
  /** Unix epoch milliseconds; `null` for an indefinite pause. */
  paused_until: number | null;
  active_provider: string;
  active_model: string;
  active_dimensions: number;
  mcp_http_enabled: boolean;
  mcp_http_addr: string | null;
  db_path: string | null;
  active_shortcut: string | null;
}

export interface AppSettings {
  /** `null` keeps captures forever. */
  retention_days: number | null;
  blocklist: string[];
  entropy_enabled: boolean;
  clipboard_enabled: boolean;
  screenshot_dirs: string[];
  global_shortcut: string;
  embedding_mode: EmbeddingMode;
  ollama_url: string;
  ollama_model: string;
  mcp_http_enabled: boolean;
  mcp_http_port: number;
}

export interface ProviderStatus {
  provider: string;
  model: string;
  dimensions: number;
  available: boolean;
  detail: string;
}

export interface CaptureStatusDto {
  paused: boolean;
  paused_until: number | null;
}

export interface McpConfigDto {
  executable_path: string;
  db_path: string;
  json_snippet: string;
  http_enabled: boolean;
  http_url: string | null;
}
