export const MAX_DESKTOP_FILE_BYTES = 256 * 1024 * 1024;
export const MAX_WEB_FILE_BYTES = 100 * 1024 * 1024;
// Read Tauri's runtime flag directly so shared limits do not pull @tauri-apps/api into Web bundles.
export const MAX_FILE_BYTES = (globalThis as { isTauri?: unknown }).isTauri
  ? MAX_DESKTOP_FILE_BYTES
  : MAX_WEB_FILE_BYTES;
