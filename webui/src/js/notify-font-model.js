// FontLibrary v2 view helpers (no DOM / fetch).
export const INSTALL_COPY = {
  installed: '已安装',
  missing: '文件缺失 · 可按原链接重装',
  installing: '安装中…',
  failed: '安装失败',
  not_installed: '未安装',
};

export function installStateLabel(state) {
  return INSTALL_COPY[String(state || '')] || INSTALL_COPY.not_installed;
}

export function fontBytesLabel(bytes) {
  const n = Number(bytes) || 0;
  if (!n) return '';
  return `${(n / 1024 / 1024).toFixed(1)} MB`;
}

export function libraryFromCard(card) {
  if (!card || typeof card !== 'object') return null;
  const entries = Array.isArray(card.entries)
    ? card.entries
    : (Array.isArray(card.fonts) ? card.fonts.map(legacyEntry) : []);
  return {
    version: Number(card.version) || 0,
    revision: Number(card.revision) || 0,
    available: card.available === true,
    emoji_available: card.emoji_available === true,
    managed: card.managed === true,
    active: Array.isArray(card.active) ? card.active.map(String) : [],
    installed_bytes: Number(card.installed_bytes) || 0,
    entries: entries.map(normalizeEntry),
    templates: Array.isArray(card.templates) ? card.templates.map(normalizeTemplate) : [],
    installing: Array.isArray(card.installing) ? card.installing.map(String) : [],
    emoji: normalizeEmoji(card.emoji),
  };
}

function legacyEntry(font) {
  const row = font && typeof font === 'object' ? font : {};
  return {
    id: String(row.id || ''),
    label: String(row.label || ''),
    source: { kind: 'download', urls: [] },
    install_state: row.installed ? 'installed' : 'not_installed',
    installed: row.installed
      ? { bytes: Number(row.installed_bytes || row.size) || 0 }
      : null,
    active: row.active === true,
    source_hint: '',
    last_error: null,
  };
}

function normalizeEntry(raw) {
  const row = raw && typeof raw === 'object' ? raw : {};
  const source = row.source && typeof row.source === 'object' ? row.source : {};
  const kind = String(source.kind || (source.filename ? 'upload' : 'download'));
  return {
    id: String(row.id || ''),
    label: String(row.label || ''),
    source: kind === 'upload'
      ? { kind: 'upload', filename: String(source.filename || row.source_hint || '') }
      : {
        kind: 'download',
        urls: Array.isArray(source.urls) ? source.urls.map(String) : [],
        expected_sha256: source.expected_sha256 ? String(source.expected_sha256) : null,
      },
    install_state: String(row.install_state || (row.installed ? 'installed' : 'not_installed')),
    installed: row.installed && typeof row.installed === 'object' ? row.installed : null,
    active: row.active === true,
    source_hint: String(row.source_hint || ''),
    last_error: row.last_error == null || row.last_error === '' ? null : String(row.last_error),
  };
}

function normalizeTemplate(raw) {
  const row = raw && typeof raw === 'object' ? raw : {};
  return {
    id: String(row.id || ''),
    label: String(row.label || ''),
    size: Number(row.size) || 0,
    urls: Array.isArray(row.urls) ? row.urls.map(String) : [],
    expected_sha256: String(row.expected_sha256 || ''),
  };
}

function normalizeEmoji(raw) {
  const row = raw && typeof raw === 'object' ? raw : {};
  return {
    id: String(row.id || 'openmoji'),
    label: String(row.label || 'OpenMoji'),
    size: Number(row.size) || 0,
    installed: row.installed === true,
    active: row.active === true,
    installed_bytes: row.installed_bytes == null ? null : Number(row.installed_bytes) || 0,
  };
}

export function mergeLibraryIntoCard(card, library) {
  const view = libraryFromCard(library) || libraryFromCard(card);
  if (!view) return card;
  const next = card && typeof card === 'object' ? { ...card } : {};
  next.version = view.version;
  next.revision = view.revision;
  next.available = view.available;
  next.emoji_available = view.emoji_available;
  next.managed = view.managed;
  next.active = view.active;
  next.installed_bytes = view.installed_bytes;
  next.entries = view.entries;
  next.templates = view.templates;
  next.installing = view.installing;
  next.emoji = view.emoji;
  // Legacy list = entries only (templates live under templates).
  next.fonts = view.entries.map(entry => ({
    id: entry.id,
    label: entry.label,
    size: entry.installed?.bytes || 0,
    installed: entry.install_state === 'installed',
    active: entry.active,
    installed_bytes: entry.installed?.bytes ?? null,
    install_state: entry.install_state,
    source_hint: entry.source_hint,
  }));
  return next;
}
