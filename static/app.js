/* ==========================================================================
   Visor de Fotos — frontend sin dependencias ni build step
   ========================================================================== */
(() => {
  'use strict';

  const SVG_NS = 'http://www.w3.org/2000/svg';
  const DEFAULT_THUMB_HEIGHT = 320;
  const GRID_GAP = 4;
  // Cantidad de fotos que se insertan en el DOM por lote para no bloquear
  // la interfaz ni encolar cientos de peticiones de miniaturas a la vez.
  const RENDER_BATCH = 60;

  // -------------------------------------------------------------------------
  // Utilidades DOM
  // -------------------------------------------------------------------------

  function h(tag, props = {}, ...children) {
    const node = document.createElement(tag);
    for (const [key, value] of Object.entries(props || {})) {
      if (value === undefined || value === null || value === false) continue;
      if (key === 'class') node.className = value;
      else if (key === 'style' && typeof value === 'object') {
        for (const [prop, val] of Object.entries(value)) node.style.setProperty(prop, val);
      } else if (key === 'dataset') Object.assign(node.dataset, value);
      else if (key.startsWith('on') && typeof value === 'function') {
        node.addEventListener(key.slice(2).toLowerCase(), value);
      } else if (key === 'text') node.textContent = value;
      else if (value === true) node.setAttribute(key, '');
      else node.setAttribute(key, String(value));
    }
    appendChildren(node, children);
    return node;
  }

  function appendChildren(node, children) {
    for (const child of children) {
      if (child === undefined || child === null || child === false) continue;
      if (Array.isArray(child)) appendChildren(node, child);
      else if (child instanceof Node) node.appendChild(child);
      else node.appendChild(document.createTextNode(String(child)));
    }
  }

  function icon(name, cls = 'icon') {
    const svg = document.createElementNS(SVG_NS, 'svg');
    svg.setAttribute('class', cls);
    svg.setAttribute('aria-hidden', 'true');
    const use = document.createElementNS(SVG_NS, 'use');
    use.setAttribute('href', `#i-${name}`);
    svg.appendChild(use);
    return svg;
  }

  function clear(node) {
    while (node.firstChild) node.removeChild(node.firstChild);
  }

  const $ = (id) => document.getElementById(id);

  // -------------------------------------------------------------------------
  // Estado
  // -------------------------------------------------------------------------

  const state = {
    config: null,
    resolvedDefaultView: null,
    defaultViewWarning: null,
    startupWarnings: [],
    scanWarnings: [],
    albums: [],
    folders: [],
    view: { kind: 'all' },
    viewMode: 'justified',
    photos: [],
    photoByPath: new Map(),
    missing: [],
    currentAlbum: null,
    selection: new Set(),
    selecting: false,
    loadToken: 0,
    pageSession: Date.now() * 1000 + Math.floor(Math.random() * 1000),
    thumbToken: '',
    viewAbort: null,
    gridSections: [],
    sectionByKey: new Map(),
    groupTotals: new Map(),
    renderLimit: 0,
    thumbsPaused: false,
    streaming: false,
    streamStarted: false,
    streamDone: false,
    verifying: false,
    expandedFolders: new Set(),
    folderTrees: {},
    backupModal: null,
    capabilities: { photo_edit: true, video_edit: false, ffmpeg: false },
    appInfo: { name: 'Visor de Fotos', version: '' },
    thumbHeight: DEFAULT_THUMB_HEIGHT,
    sortOrder: 'date_desc',
    showFolderPaths: true,
    compactSidebar: false,
    autoRefresh: true,
    watchTimer: 0,
    // path -> { favorite, rating, tags }
    marks: new Map(),
    tags: [],
    knownTags: [],
    // Rostros: personas con nombre y grupos anónimos.
    faces: { people: [], groups: [], total_faces: 0, total_photos: 0 },
    // Carpetas protegidas y su estado (bloqueada/desbloqueada).
    locks: { folders: [], timeout_minutes: 10 },
    // Grupos de rostros tal como se muestran (para el menú contextual).
    faceGroups: [],
    // Cajas de rostros sobre el visor (preferencia persistente, por defecto no).
    showFaceBoxes: false,
    // Ruta -> caducidad: cambios hechos por la propia app que no deben
    // recargar la vista cuando el vigilante los detecta.
    selfChanges: new Map(),
    // Pestaña activa de la vista Rostros: 'named' (predeterminada) o 'unnamed'.
    facesTab: 'named',
    faceDetection: { running: false, controller: null, progress: '' },
    // Ruta actual del explorador de carpetas de la vista "Todas las fotos"
    // y si se están mostrando sus fotos en vez de sus subcarpetas.
    browsePath: null,
    browsePhotos: false,
  };

  const modalStack = [];
  const modalRoot = $('modal-root');
  const toastRoot = $('toast-root');
  const gallery = $('gallery');
  let galleryMore = null;
  let thumbObserver = null;
  let loadMoreFrame = 0;
  const emptyState = $('empty-state');
  const loadingState = $('loading-state');
  const missingSection = $('missing-section');
  const missingList = $('missing-list');
  const bannerArea = $('banner-area');
  const explorerBar = $('explorer-bar');
  const selectionBar = $('selection-bar');
  const selectionCount = $('selection-count');
  const selectionAddAlbum = $('selection-add-album');
  const selectionRemoveAlbum = $('selection-remove-album');
  const selectionTrash = $('selection-trash');
  const selectionTag = $('selection-tag');
  const selectionSendPerson = $('selection-send-person');
  const selectionStars = $('selection-stars');
  const selectionRotateLeft = $('selection-rotate-left');
  const selectionRotateRight = $('selection-rotate-right');
  const selectionClear = $('selection-clear');
  const selectModeBtn = $('select-mode-btn');
  const pinBadge = $('pinned-badge');
  const pinViewBtn = $('pin-view-btn');
  const folderList = $('folder-list');
  const albumList = $('album-list');
  const navFaces = $('nav-faces');
  const mainEl = $('main');
  const searchInput = $('search-input');
  const searchResults = $('search-results');
  const timelineScrubber = $('timeline-scrubber');

  // -------------------------------------------------------------------------
  // API
  // -------------------------------------------------------------------------

  async function api(path, options = {}) {
    const { method = 'GET', body, raw = false, signal } = options;
    const init = { method, headers: {} };
    if (signal) init.signal = signal;
    if (body !== undefined) {
      if (raw) {
        init.headers['Content-Type'] = 'application/json';
        init.body = body;
      } else {
        init.headers['Content-Type'] = 'application/json';
        init.body = JSON.stringify(body);
      }
    }
    let response;
    try {
      response = await fetch(path, init);
    } catch (error) {
      if (error && error.name === 'AbortError') throw error;
      throw new Error('No se pudo conectar con el servidor local. ¿Sigue en marcha?');
    }
    const contentType = response.headers.get('content-type') || '';
    let data = null;
    if (contentType.includes('application/json')) {
      data = await response.json().catch(() => null);
    } else {
      data = await response.text().catch(() => '');
    }
    if (!response.ok) {
      let message = null;
      if (data && typeof data === 'object' && typeof data.error === 'string') message = data.error;
      else if (typeof data === 'string' && data.trim()) message = data.trim().slice(0, 300);
      throw new Error(message || `Error ${response.status}`);
    }
    return data;
  }

  // Lee la respuesta NDJSON de /api/photos?stream=1 y entrega cada lote en
  // cuanto llega. Así la cuadrícula muestra contenido mientras el escaneo
  // continúa, en vez de esperar a que termine toda la carpeta.
  async function readPhotoStream(url, signal, onBatch) {
    let response;
    try {
      response = await fetch(url, { signal });
    } catch (error) {
      if (error && error.name === 'AbortError') throw error;
      throw new Error('No se pudo conectar con el servidor local. ¿Sigue en marcha?');
    }
    if (!response.ok) {
      let message = null;
      const text = await response.text().catch(() => '');
      if (text) {
        try {
          const parsed = JSON.parse(text);
          if (parsed && typeof parsed.error === 'string') message = parsed.error;
        } catch {
          message = text.trim().slice(0, 300);
        }
      }
      throw new Error(message || `Error ${response.status}`);
    }
    if (!response.body) throw new Error('Este navegador no permite la carga progresiva.');

    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    const warnings = [];
    let buffer = '';
    let done = false;

    const consume = (line) => {
      if (!line) return;
      const event = JSON.parse(line);
      if (event.error) throw new Error(event.error);
      if (Array.isArray(event.photos) && event.photos.length > 0) {
        onBatch({
          photos: event.photos,
          cached: Boolean(event.cached),
          updated: Boolean(event.updated),
        });
      } else if (Array.isArray(event.removed) && event.removed.length > 0) {
        onBatch({ removed: event.removed });
      }
      if (Array.isArray(event.warnings)) warnings.push(...event.warnings);
      if (event.done) done = true;
    };

    try {
      while (true) {
        const chunk = await reader.read();
        if (chunk.done) break;
        buffer += decoder.decode(chunk.value, { stream: true });
        let newline = buffer.indexOf('\n');
        while (newline >= 0) {
          const line = buffer.slice(0, newline).trim();
          buffer = buffer.slice(newline + 1);
          consume(line);
          newline = buffer.indexOf('\n');
        }
      }
      buffer += decoder.decode();
      if (buffer.trim()) consume(buffer.trim());
    } finally {
      reader.releaseLock();
    }
    return { warnings, done };
  }

  function photoRef(photo) {
    return { path: photo.path, folder: photo.folder };
  }

  // Versión de caché de una foto: cambia al editar, girar o reemplazar el
  // archivo aunque la fecha de modificación se conserve.
  function photoVersion(photo) {
    return [photo.modified_ms || 0, photo.size_bytes || 0, photo.orientation || 1].join('-');
  }

  function thumbUrl(photo, height = state.thumbHeight) {
    return `/api/thumb?path=${encodeURIComponent(photo.path)}&h=${height}&v=${encodeURIComponent(photoVersion(photo))}`;
  }

  function photoUrl(photo) {
    return `/api/photo?path=${encodeURIComponent(photo.path)}&v=${encodeURIComponent(photoVersion(photo))}`;
  }

  // Formatos cuyo EXIF puede guardar la orientación elegida.
  const ROTATABLE_FORMATS = new Set(['jpg', 'jpeg', 'jfif', 'png', 'webp', 'tif', 'tiff']);

  // -------------------------------------------------------------------------
  // Marcadores: favoritos, estrellas y etiquetas
  // -------------------------------------------------------------------------

  function markFor(path) {
    const mark = state.marks.get(path);
    if (!mark) return { favorite: false, rating: 0, tags: [] };
    return {
      favorite: Boolean(mark.favorite),
      rating: Number(mark.rating) || 0,
      tags: Array.isArray(mark.tags) ? mark.tags : [],
    };
  }

  function marksBadge(path) {
    const mark = markFor(path);
    if (!mark.favorite && mark.rating === 0) return null;
    return h(
      'div',
      { class: 'card-marks' },
      mark.favorite ? h('span', { class: 'favorite' }, icon('heart')) : null,
      mark.rating > 0 ? h('span', {}, `★${mark.rating}`) : null
    );
  }

  function findCardByPath(path) {
    for (const entry of state.gridSections) {
      const card = entry.cards.get(path);
      if (card) return card;
    }
    return null;
  }

  function refreshCardMarks(path) {
    const card = findCardByPath(path);
    if (!card) return;
    const existing = card.querySelector('.card-marks');
    if (existing) existing.remove();
    const badge = marksBadge(path);
    if (badge) card.appendChild(badge);
  }

  // Peticiones de marcador en curso por foto: se serializan para que dos
  // cambios rápidos (corazón y estrella) no se pisen entre sí.
  const markSaves = new Map();

  function refreshMarkUi(path) {
    refreshCardMarks(path);
    const photo = state.photoByPath.get(path) || lb.items.find((item) => item.path === path);
    if (photo && lb.open) {
      renderLightboxInfo(photo);
      updateFavoriteButton(photo);
      updateMarksBar(photo);
    }
  }

  function saveMark(path, mark) {
    // Actualización optimista: la interfaz refleja el cambio al instante.
    if (mark.favorite || mark.rating || (mark.tags && mark.tags.length)) {
      state.marks.set(path, mark);
    } else {
      state.marks.delete(path);
    }
    refreshMarkUi(path);

    const previous = markSaves.get(path) || Promise.resolve();
    const request = previous.catch(() => {}).then(async () => {
      try {
        const response = await api('/api/marks', { method: 'PUT', body: { path, mark } });
        // Solo la última petición de esta foto puede sobrescribir el estado.
        if (markSaves.get(path) === request) {
          if (response.mark) {
            state.marks.set(path, response.mark);
            for (const tag of response.mark.tags || []) {
              if (!state.knownTags.some((known) => known.toLowerCase() === tag.toLowerCase())) {
                state.knownTags.push(tag);
              }
            }
          } else {
            state.marks.delete(path);
          }
          refreshMarkUi(path);
        }
        if (state.view.kind === 'favorites') scheduleWatchRefresh();
        return true;
      } catch (error) {
        toast(error.message, 'error', 5200);
        return false;
      }
    });
    markSaves.set(path, request);
    request.finally(() => {
      if (markSaves.get(path) === request) markSaves.delete(path);
    });
    return request;
  }

  async function refreshMarks() {
    try {
      const data = await api('/api/marks');
      state.marks = new Map(Object.entries(data.marks || {}));
    } catch {
      /* los marcadores son opcionales para seguir navegando */
    }
  }

  // -------------------------------------------------------------------------
  // Toasts
  // -------------------------------------------------------------------------

  function toast(message, kind = 'info', duration = 3800) {
    const icons = { success: 'check-circle', error: 'alert', info: 'info' };
    const node = h(
      'div',
      { class: `toast ${kind}`, role: kind === 'error' ? 'alert' : 'status' },
      icon(icons[kind] || 'info', 'icon toast-icon'),
      h('span', {}, String(message))
    );
    toastRoot.appendChild(node);
    const remove = () => {
      if (!node.isConnected) return;
      node.classList.add('leaving');
      setTimeout(() => node.remove(), 230);
    };
    setTimeout(remove, duration);
  }

  // -------------------------------------------------------------------------
  // Modales
  // -------------------------------------------------------------------------

  function openModal(options) {
    const { title, description, body, footer, wide = false, modalClass = '', onClose } = options;
    const backdrop = h('div', { class: 'modal-backdrop' });
    const modal = h('div', {
      class: `modal${wide ? ' modal-wide' : ''}${modalClass ? ` ${modalClass}` : ''}`,
      role: 'dialog',
      'aria-modal': 'true',
      'aria-label': title || 'Diálogo',
    });

    const heading = h('div', { class: 'modal-heading' }, h('h2', { class: 'modal-title' }, title || ''));
    if (description) heading.appendChild(h('p', { class: 'modal-description' }, description));

    const closeBtn = h(
      'button',
      { class: 'icon-btn', type: 'button', 'aria-label': 'Cerrar', title: 'Cerrar' },
      icon('close')
    );
    const header = h('div', { class: 'modal-header' }, heading, closeBtn);
    modal.appendChild(header);

    if (body) {
      const bodyEl = h('div', { class: 'modal-body' });
      appendChildren(bodyEl, Array.isArray(body) ? body : [body]);
      modal.appendChild(bodyEl);
    }
    if (footer) {
      const footerEl = h('div', { class: 'modal-footer' });
      appendChildren(footerEl, Array.isArray(footer) ? footer : [footer]);
      modal.appendChild(footerEl);
    }
    backdrop.appendChild(modal);

    const entry = {
      backdrop,
      modalEl: modal,
      busy: false,
      closed: false,
      close,
      focus() {
        const target =
          modal.querySelector('[autofocus]') ||
          modal.querySelector('input:not([type="hidden"]):not([disabled])') ||
          modal.querySelector('button:not([disabled])');
        if (target) target.focus();
      },
    };

    function close() {
      if (entry.closed) return;
      entry.closed = true;
      const index = modalStack.indexOf(entry);
      if (index >= 0) modalStack.splice(index, 1);
      backdrop.remove();
      if (typeof onClose === 'function') onClose();
      if (modalStack.length) modalStack[modalStack.length - 1].focus();
      else if (document.body.classList.contains('lightbox-open')) showLightboxControls();
    }

    closeBtn.addEventListener('click', () => {
      if (!entry.busy) close();
    });
    backdrop.addEventListener('pointerdown', (event) => {
      if (event.target === backdrop && !entry.busy) close();
    });

    modalStack.push(entry);
    modalRoot.appendChild(backdrop);
    requestAnimationFrame(() => entry.focus());
    return entry;
  }

  function confirmDialog({ title, message, confirmLabel = 'Aceptar', danger = false }) {
    return new Promise((resolve) => {
      let done = false;
      let entry = null;
      const finish = (value) => {
        if (done) return;
        done = true;
        resolve(value);
        if (entry) entry.close();
      };
      entry = openModal({
        title,
        body: h('p', { style: { margin: '0', color: 'var(--text-secondary)', 'line-height': '1.55', 'font-size': '13.5px', 'overflow-wrap': 'anywhere' } }, message),
        footer: [
          h('button', { class: 'btn btn-glass', type: 'button', onclick: () => finish(false) }, 'Cancelar'),
          h(
            'button',
            {
              class: `btn ${danger ? 'btn-danger' : 'btn-primary'}`,
              type: 'button',
              autofocus: true,
              onclick: () => finish(true),
            },
            confirmLabel
          ),
        ],
        onClose: () => {
          if (!done) {
            done = true;
            resolve(false);
          }
        },
      });
    });
  }

  // -------------------------------------------------------------------------
  // Vistas, configuración y cabecera
  // -------------------------------------------------------------------------

  function normalizeView(view) {
    if (!view || typeof view !== 'object') return { kind: 'all' };
    if (view.kind === 'folder' && typeof view.path === 'string') return { kind: 'folder', path: view.path };
    if (view.kind === 'albums') return { kind: 'albums' };
    if (view.kind === 'favorites') return { kind: 'favorites' };
    if (view.kind === 'tags') return { kind: 'tags' };
    if (view.kind === 'tag' && typeof view.tag === 'string') return { kind: 'tag', tag: view.tag };
    if (view.kind === 'album' && typeof view.album_id === 'string') return { kind: 'album', album_id: view.album_id };
    if (view.kind === 'faces') return { kind: 'faces' };
    if (view.kind === 'search' && typeof view.query === 'string') return { kind: 'search', query: view.query };
    if (view.kind === 'face' && typeof view.person === 'string') return { kind: 'face', person: view.person };
    if (view.kind === 'face-group' && typeof view.cluster === 'string') {
      return { kind: 'face-group', cluster: view.cluster, label: typeof view.label === 'string' ? view.label : '' };
    }
    return { kind: 'all' };
  }

  function sameView(a, b) {
    if (!a || !b || a.kind !== b.kind) return false;
    if (a.kind === 'folder') return a.path === b.path;
    if (a.kind === 'album') return a.album_id === b.album_id;
    if (a.kind === 'face') return a.person === b.person;
    if (a.kind === 'face-group') return a.cluster === b.cluster;
    if (a.kind === 'search') return a.query === b.query;
    return true;
  }

  function folderName(path) {
    const cleaned = String(path || '').replace(/\/+$/, '');
    const parts = cleaned.split('/');
    return parts[parts.length - 1] || '/';
  }

  function basename(path) {
    return String(path || '').split('/').pop() || String(path || '');
  }

  function normalizeViewForSort(photos) {
    return [...photos].sort(comparePhotos);
  }

  const VIEW_MODES = ['justified', 'grid', 'list'];

  function normalizeViewMode(mode) {
    return VIEW_MODES.includes(mode) ? mode : 'justified';
  }

  function updateViewModeUI() {
    gallery.classList.remove('view-mode-justified', 'view-mode-grid', 'view-mode-list');
    gallery.classList.add(`view-mode-${state.viewMode}`);
    for (const btn of document.querySelectorAll('.view-mode-btn')) {
      const active = btn.dataset.viewMode === state.viewMode;
      btn.classList.toggle('active', active);
      btn.setAttribute('aria-pressed', active ? 'true' : 'false');
    }
  }

  function applyPreferencesFromConfig() {
    const prefs = (state.config && state.config.preferences) || {};
    state.thumbHeight = Number(prefs.thumb_height) || DEFAULT_THUMB_HEIGHT;
    state.sortOrder = prefs.sort_order || 'date_desc';
    state.showFolderPaths = prefs.show_folder_paths !== false;
    state.compactSidebar = prefs.compact_sidebar === true;
    state.autoRefresh = prefs.auto_refresh !== false;
    state.showFaceBoxes = prefs.show_face_boxes === true;
    applyAppearance(prefs);
  }

  function parseHexColor(value) {
    const match = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(String(value || ''));
    if (!match) return { r: 143, g: 180, b: 255 };
    return {
      r: parseInt(match[1], 16),
      g: parseInt(match[2], 16),
      b: parseInt(match[3], 16),
    };
  }

  function mixHex(value, target, amount) {
    const from = parseHexColor(value);
    const to = parseHexColor(target);
    const mix = (a, b) => Math.round(a + (b - a) * amount).toString(16).padStart(2, '0');
    return `#${mix(from.r, to.r)}${mix(from.g, to.g)}${mix(from.b, to.b)}`;
  }

  // El acento se propaga por variables CSS derivadas para no tener que
  // reescribir cada regla que lo usa.
  function applyAccent(value) {
    const accent = /^#[0-9a-f]{6}$/i.test(String(value || '')) ? value : '#8fb4ff';
    const { r, g, b } = parseHexColor(accent);
    const root = document.documentElement.style;
    root.setProperty('--accent', accent);
    root.setProperty('--accent-strong', mixHex(accent, '#000000', 0.2));
    root.setProperty('--accent-light', mixHex(accent, '#ffffff', 0.3));
    root.setProperty('--accent-soft', `rgba(${r}, ${g}, ${b}, 0.16)`);
    root.setProperty('--accent-border', `rgba(${r}, ${g}, ${b}, 0.45)`);
  }

  const prefersLight = window.matchMedia
    ? window.matchMedia('(prefers-color-scheme: light)')
    : null;

  function applyAppearance(prefs = (state.config && state.config.preferences) || {}) {
    const theme = prefs.theme || 'dark';
    const resolved =
      theme === 'auto' ? (prefersLight && prefersLight.matches ? 'light' : 'dark') : theme;
    document.documentElement.dataset.theme = resolved;
    document.documentElement.dataset.compact = prefs.compact_header ? '1' : '0';
    document.documentElement.dataset.compactSidebar = prefs.compact_sidebar ? '1' : '0';
    applyAccent(prefs.accent);
  }

  if (prefersLight && prefersLight.addEventListener) {
    prefersLight.addEventListener('change', () => {
      const theme = state.config && state.config.preferences && state.config.preferences.theme;
      if (theme === 'auto') applyAppearance();
    });
  }

  function applyConfigPayload(payload) {
    if (!payload) return;
    if (payload.config) {
      state.config = payload.config;
      state.viewMode = normalizeViewMode(payload.config.view_mode);
      applyPreferencesFromConfig();
      updateViewModeUI();
    }
    if (payload.resolved_default_view) state.resolvedDefaultView = payload.resolved_default_view;
    if ('default_view_warning' in payload) state.defaultViewWarning = payload.default_view_warning || null;
    renderBanners();
    updatePinned();
    renderSidebar();
  }

  function findAlbumSummary(id) {
    return state.albums.find((album) => album.id === id) || null;
  }

  function upsertAlbumSummary(summary) {
    if (!summary) return;
    const index = state.albums.findIndex((album) => album.id === summary.id);
    if (index >= 0) state.albums[index] = summary;
    else state.albums.push(summary);
  }

  function renderBanners() {
    clear(bannerArea);
    const messages = [];
    const push = (msg) => {
      if (msg && !messages.includes(msg)) messages.push(msg);
    };
    for (const msg of state.startupWarnings) push(msg);
    if (state.defaultViewWarning) push(state.defaultViewWarning);
    for (const msg of state.scanWarnings) push(msg);
    for (const message of messages) {
      bannerArea.appendChild(
        h('div', { class: 'banner', role: 'status' }, icon('alert'), h('span', {}, message))
      );
    }
  }

  function updateHeaderTitle() {
    const view = state.view;
    const title = $('view-title');
    const subtitle = $('view-subtitle');
    if (view.kind === 'all') {
      title.textContent = state.browsePath ? basename(state.browsePath) : 'Todas las fotos';
      subtitle.textContent = state.browsePath && state.showFolderPaths ? state.browsePath : '';
    } else if (view.kind === 'folder') {
      title.textContent = folderName(view.path);
      subtitle.textContent = view.path;
    } else if (view.kind === 'albums') {
      title.textContent = 'Álbumes';
      subtitle.textContent = '';
    } else if (view.kind === 'favorites') {
      title.textContent = 'Favoritos';
      subtitle.textContent = '';
    } else if (view.kind === 'tags') {
      title.textContent = 'Etiquetas';
      subtitle.textContent = '';
    } else if (view.kind === 'tag') {
      title.textContent = view.tag;
      subtitle.textContent = '';
    } else if (view.kind === 'faces') {
      title.textContent = 'Rostros';
      subtitle.textContent = '';
    } else if (view.kind === 'face') {
      title.textContent = view.person;
      subtitle.textContent = '';
    } else if (view.kind === 'face-group') {
      title.textContent = view.label || 'Rostros sin nombre';
      subtitle.textContent = '';
    } else if (view.kind === 'search') {
      title.textContent = 'Búsqueda';
      subtitle.textContent = view.query;
    } else {
      const album = state.currentAlbum || findAlbumSummary(view.album_id);
      title.textContent = album ? album.name : 'Álbum';
      subtitle.textContent = '';
    }
  }

  function updateHeader() {
    const view = state.view;
    const title = $('view-title');
    const subtitle = $('view-subtitle');
    const count = state.photos.length;
    if (view.kind === 'all') {
      const folderCount = state.folders.length;
      title.textContent = state.browsePath ? basename(state.browsePath) : 'Todas las fotos';
      if (state.browsePath && state.browsePhotos) {
        subtitle.textContent = state.showFolderPaths
          ? `${state.browsePath} · ${mediaCountText(count)}`
          : mediaCountText(count);
      } else if (state.browsePath) {
        subtitle.textContent = state.showFolderPaths ? state.browsePath : '';
      } else {
        subtitle.textContent =
          folderCount > 0
            ? `${folderCount} ${folderCount === 1 ? 'carpeta' : 'carpetas'} · elige una para navegar`
            : 'Añade una carpeta para empezar';
      }
    } else if (view.kind === 'folder') {
      title.textContent = folderName(view.path);
      const folder = state.folders.find((item) => item.path === view.path);
      const parts = [view.path];
      if (folder && !folder.exists) parts.push('la carpeta no existe');
      parts.push(mediaCountText(count));
      if (state.streaming) parts.push('cargando…');
      subtitle.textContent = parts.join(' · ');
    } else if (view.kind === 'albums') {
      title.textContent = 'Álbumes';
      const albumCount = state.albums.length;
      subtitle.textContent =
        albumCount === 0
          ? 'Crea un álbum para agrupar fotos sin moverlas'
          : `${albumCount} ${albumCount === 1 ? 'álbum' : 'álbumes'}`;
    } else if (view.kind === 'favorites') {
      title.textContent = 'Favoritos';
      subtitle.textContent = count > 0 ? mediaCountText(count) : 'Marca fotos con el corazón';
    } else if (view.kind === 'tags') {
      title.textContent = 'Etiquetas';
      subtitle.textContent =
        state.tags.length > 0
          ? `${state.tags.length} ${state.tags.length === 1 ? 'etiqueta' : 'etiquetas'}`
          : 'Añade etiquetas desde el visor';
    } else if (view.kind === 'tag') {
      title.textContent = view.tag;
      subtitle.textContent = count > 0 ? mediaCountText(count) : 'Sin fotos con esta etiqueta';
    } else if (view.kind === 'faces') {
      title.textContent = 'Rostros';
      const people = (state.faces.people || []).length;
      const groups = (state.faces.groups || []).length;
      if (state.faceDetection.running) {
        subtitle.textContent = state.faceDetection.progress
          ? `Analizando rostros… ${state.faceDetection.progress}`
          : 'Analizando rostros…';
      } else {
        subtitle.textContent = `${people} ${people === 1 ? 'persona' : 'personas'} · ${groups} ${groups === 1 ? 'grupo' : 'grupos'}`;
      }
    } else if (view.kind === 'face') {
      title.textContent = view.person;
      subtitle.textContent = count > 0 ? mediaCountText(count) : 'Sin fotos con esta persona';
    } else if (view.kind === 'face-group') {
      title.textContent = view.label || 'Rostros sin nombre';
      subtitle.textContent = count > 0 ? mediaCountText(count) : 'Sin fotos en este grupo';
    } else if (view.kind === 'search') {
      title.textContent = 'Búsqueda';
      subtitle.textContent = `«${view.query}» · ${mediaCountText(count)}`;
    } else {
      const album = state.currentAlbum || findAlbumSummary(view.album_id);
      title.textContent = album ? album.name : 'Álbum';
      const parts = [mediaCountText(count)];
      if (state.missing.length > 0) parts.push(`${state.missing.length} ${state.missing.length === 1 ? 'ruta faltante' : 'rutas faltantes'}`);
      subtitle.textContent = parts.join(' · ');
    }
    updatePinned();
  }

  function updatePinned() {
    if (
      state.view.kind === 'albums' ||
      state.view.kind === 'favorites' ||
      state.view.kind === 'tags' ||
      state.view.kind === 'tag' ||
      state.view.kind === 'faces' ||
      state.view.kind === 'face' ||
      state.view.kind === 'face-group' ||
      state.view.kind === 'search'
    ) {
      pinBadge.classList.add('hidden');
      pinViewBtn.classList.add('hidden');
      return;
    }
    const pinned = sameView(state.view, state.config && state.config.default_view);
    // Si ya está fijada solo se muestra la insignia: el botón de fijar sobra.
    pinBadge.classList.toggle('hidden', !pinned);
    pinViewBtn.classList.toggle('hidden', pinned);
    pinViewBtn.disabled = false;
    const label = pinViewBtn.querySelector('span');
    if (label) label.textContent = 'Fijar vista';
    pinViewBtn.title = 'Usar esta vista al abrir la aplicación';
  }

  function updateHeaderActions() {
    const isAlbum = state.view.kind === 'album';
    const isAlbumsOverview = state.view.kind === 'albums';
    const isFoldersOverview = state.view.kind === 'all' && !state.browsePhotos;
    const isTagsOverview = state.view.kind === 'tags';
    $('back-btn').classList.toggle('hidden', !isAlbum);
    $('rename-album-btn').classList.toggle('hidden', !isAlbum);
    $('delete-album-btn').classList.toggle('hidden', !isAlbum);
    $('add-photos-btn').classList.toggle('hidden', !isAlbum);
    coverBtn.classList.toggle('hidden', !isAlbum);
    faceCoverBtn.classList.toggle('hidden', state.view.kind !== 'face');
    clearCoverBtn.classList.toggle(
      'hidden',
      !(isAlbum && state.currentAlbum && state.currentAlbum.manual_cover)
    );
    const isFacesOverview = state.view.kind === 'faces';
    $('add-folder-main-btn').classList.toggle(
      'hidden',
      !(state.view.kind === 'all' && !state.browsePath)
    );
    $('view-mode-switch').classList.toggle(
      'hidden',
      isAlbumsOverview || isFoldersOverview || isTagsOverview || isFacesOverview
    );
    $('tag-create-bar').classList.toggle('hidden', !isTagsOverview);
    $('album-create-bar').classList.toggle('hidden', !isAlbumsOverview);
    $('faces-detect-bar').classList.toggle(
      'hidden',
      !isFacesOverview || !state.faceDetection.running
    );
    if (isFacesOverview && state.faceDetection.running) {
      $('faces-detect-status').textContent = state.faceDetection.progress
        ? `Analizando rostros… ${state.faceDetection.progress}`
        : 'Preparando el análisis de rostros…';
    }
    const hasPhotos = state.photos.length > 0;
    selectModeBtn.classList.toggle(
      'hidden',
      isFoldersOverview || isTagsOverview || (!hasPhotos && !state.selecting)
    );
    const label = selectModeBtn.querySelector('span');
    if (label) label.textContent = state.selecting ? 'Cancelar selección' : 'Seleccionar';
    updatePinned();
  }

  // -------------------------------------------------------------------------
  // Sidebar
  // -------------------------------------------------------------------------

  function pinSpan(title) {
    return h('span', { class: 'nav-pin', title }, icon('pin'));
  }

  function parentDirOf(path) {
    const index = String(path).lastIndexOf('/');
    if (index <= 0) return null;
    return path.slice(0, index);
  }

  function rootForPath(path) {
    for (const folder of state.folders) {
      if (path === folder.path || String(path).startsWith(`${folder.path}/`)) return folder.path;
    }
    return null;
  }

  function isFolderExpanded(path) {
    return state.expandedFolders.has(path);
  }

  async function loadFolderTree(path) {
    if (state.folderTrees[path]) return;
    try {
      const data = await api(`/api/tree?folder=${encodeURIComponent(path)}`);
      state.folderTrees[path] = data.folders && data.folders[0] ? data.folders[0] : null;
    } catch (error) {
      state.folderTrees[path] = null;
    }
    renderSidebar();
  }

  function toggleFolder(path) {
    if (state.expandedFolders.has(path)) {
      state.expandedFolders.delete(path);
    } else {
      state.expandedFolders.add(path);
      loadFolderTree(path);
    }
    renderSidebar();
  }

  function ensureFolderExpanded(path) {
    const root = rootForPath(path);
    if (!root) return;
    if (!state.expandedFolders.has(root)) {
      state.expandedFolders.add(root);
      loadFolderTree(root);
    }
    let current = path;
    while (current && current !== root) {
      if (!state.expandedFolders.has(current)) {
        state.expandedFolders.add(current);
        loadFolderTree(current);
      }
      current = parentDirOf(current);
    }
  }

  function compareFolderNames(a, b) {
    return String(a.name || '').localeCompare(String(b.name || ''), 'es', {
      numeric: true,
      sensitivity: 'base',
    });
  }

  // El orden elegido en Ajustes también afecta a las carpetas: A-Z y Z-A
  // cambian su orden; para fecha y tamaño se mantiene el orden natural.
  function sortFolderNodes(nodes) {
    const list = [...(nodes || [])];
    const descending = state.sortOrder === 'name_desc';
    list.sort((a, b) => (descending ? -compareFolderNames(a, b) : compareFolderNames(a, b)));
    return list;
  }

  function renderFolderNode(node, depth) {
    const row = h('div', { class: 'folder-node-row' });
    const isActive = state.view.kind === 'folder' && state.view.path === node.path;
    const isDefault = sameView(state.config && state.config.default_view, {
      kind: 'folder',
      path: node.path,
    });
    const expanded = isFolderExpanded(node.path);
    const children = Array.isArray(node.children) ? sortFolderNodes(node.children) : node.children;
    const canExpand = !Array.isArray(children) || children.length > 0;
    const toggle = h(
      'button',
      {
        class: `icon-btn icon-btn-sm tree-toggle${expanded ? ' open' : ''}`,
        type: 'button',
        'aria-expanded': expanded ? 'true' : 'false',
        title: expanded ? `Contraer «${node.name}»` : `Expandir «${node.name}»`,
        onclick: (event) => {
          event.stopPropagation();
          toggleFolder(node.path);
        },
      },
      icon('chevron-right')
    );
    if (!canExpand) toggle.classList.add('hidden');

    const navBtn = h(
      'button',
      {
        class: `nav-item${isActive ? ' active' : ''}`,
        type: 'button',
        title: node.path,
        onclick: () => navigate({ kind: 'folder', path: node.path }),
      },
      icon('folder'),
      h('span', { class: 'nav-label' }, node.name)
    );
    if (isDefault) navBtn.appendChild(pinSpan('Vista predeterminada'));

    row.appendChild(toggle);
    row.appendChild(navBtn);

    if (depth === 0) {
      const removeBtn = h(
        'button',
        {
          class: 'icon-btn icon-btn-sm row-action',
          type: 'button',
          title: 'Quitar carpeta de la biblioteca',
          'aria-label': `Quitar carpeta ${node.name}`,
          onclick: (event) => {
            event.stopPropagation();
            removeFolder(node.path);
          },
        },
        icon('close')
      );
      row.appendChild(removeBtn);
    }

    const container = h('div', { class: 'folder-node' });
    container.appendChild(row);
    if (Array.isArray(children) && expanded) {
      const childrenDiv = h('div', { class: 'folder-children' });
      for (const child of children) {
        childrenDiv.appendChild(renderFolderNode(child, depth + 1));
      }
      container.appendChild(childrenDiv);
    }
    return container;
  }

  function renderSidebar() {
    const view = state.view;
    const defaultView = state.config && state.config.default_view;

    const navAll = $('nav-all');
    navAll.classList.toggle('active', view.kind === 'all');
    $('nav-favorites').classList.toggle('active', view.kind === 'favorites');
    $('nav-tags').classList.toggle('active', view.kind === 'tags' || view.kind === 'tag');
    navFaces.classList.toggle(
      'active',
      view.kind === 'faces' || view.kind === 'face' || view.kind === 'face-group'
    );
    const allPin = navAll.querySelector('.nav-pin');
    if (allPin) allPin.classList.toggle('hidden', !sameView(defaultView, { kind: 'all' }));

    clear(folderList);
    if (state.folders.length === 0) {
      folderList.appendChild(h('p', { class: 'sidebar-empty' }, 'Añade una carpeta para ver tus fotos.'));
    } else {
      for (const folder of state.folders) {
        const treeNode = state.folderTrees[folder.path] || { name: folderName(folder.path), path: folder.path, children: undefined };
        folderList.appendChild(renderFolderNode(treeNode, 0));
      }
    }

    clear(albumList);
    const albumsActive = view.kind === 'albums' || view.kind === 'album';
    albumList.appendChild(
      h(
        'button',
        {
          class: `nav-item${albumsActive ? ' active' : ''}`,
          type: 'button',
          title: state.albums.length === 0 ? 'Álbumes' : `${state.albums.length} álbumes`,
          onclick: () => navigate({ kind: 'albums' }),
        },
        icon('album'),
        h('span', { class: 'nav-label' }, 'Álbumes'),
        state.albums.length > 0 ? h('span', { class: 'nav-count' }, String(state.albums.length)) : null
      )
    );
  }

  function closeSidebar() {
    document.body.classList.remove('sidebar-open');
  }

  // -------------------------------------------------------------------------
  // Carga de vistas
  // -------------------------------------------------------------------------

  function showLoading(show) {
    loadingState.classList.toggle('hidden', !show);
    loadingState.setAttribute('aria-hidden', show ? 'false' : 'true');
  }

  function navigate(view) {
    state.view = normalizeView(view);
    if (state.view.kind === 'all') {
      state.browsePath = null;
      state.browsePhotos = false;
    }
    closeSidebar();
    clearSelectionState();
    updateHeaderTitle();
    renderSidebar();
    updatePinned();
    if (mainEl) mainEl.scrollTop = 0;
    if (state.view.kind === 'folder') ensureFolderExpanded(state.view.path);
    loadView();
  }

  async function loadView() {
    const token = ++state.loadToken;
    state.thumbToken = `${state.pageSession}-${token}`;
    const view = state.view;
    // Cancela la vista anterior antes de pedir la nueva: peticiones de fotos
    // y miniaturas pendientes dejan de competir por red y CPU.
    if (state.viewAbort) state.viewAbort.abort();
    const controller = new AbortController();
    state.viewAbort = controller;
    pauseCardThumbs();
    explorerBar.classList.add('hidden');
    clear(explorerBar);
    timelineScrubber.classList.add('hidden');
    clearSelectionState();
    state.scanWarnings = [];
    state.missing = [];
    state.gridSections = [];
    state.streaming = false;
    state.streamStarted = false;
    state.streamDone = false;
    state.verifying = false;
    galleryMore = null;
    clear(gallery);
    clear(missingList);
    missingSection.classList.add('hidden');
    emptyState.classList.add('hidden');
    clear(emptyState);
    showLoading(true);
    renderBanners();
    updateSelectionUI();
    updateHeaderActions();
    updateHeaderTitle();

    const signal = controller.signal;
    const vt = `vt=${encodeURIComponent(state.thumbToken)}`;
    let data;
    try {
      if (view.kind === 'all') {
        // La vista raíz es un explorador de carpetas; las fotos se cargan al
        // entrar en cada carpeta.
        data = await api('/api/folders', { signal });
        if (state.browsePath) {
          const root = rootForPath(state.browsePath);
          if (!root) {
            state.browsePath = null;
          } else {
            if (!state.folderTrees[root]) {
              const treeData = await api(`/api/tree?folder=${encodeURIComponent(root)}`, { signal });
              state.folderTrees[root] =
                treeData.folders && treeData.folders[0] ? treeData.folders[0] : null;
            }
            const tree = state.folderTrees[root];
            if (!tree || !findFolderNode(tree, state.browsePath)) {
              state.browsePath = null;
              state.browsePhotos = false;
            }
          }
        }
        const node = explorerNode();
        // Sin subcarpetas no hay nada que listar: se muestran sus fotos y
        // vídeos directamente (antes quedaba una pantalla vacía al abrirla).
        if (state.browsePath && !state.browsePhotos && node && node.children.length === 0) {
          state.browsePhotos = true;
        }
        if (state.browsePath && state.browsePhotos && node) {
          // Fotos de una carpeta del explorador: la vista sigue siendo
          // "Todas las fotos" para no saltar a la carpeta en la barra lateral.
          state.streaming = true;
          state.photos = [];
          state.photoByPath = new Map();
          state.currentAlbum = null;
          state.missing = [];
          state.groupTotals = new Map();
          state.renderLimit = 0;
          renderExplorerBar();
          const streamUrl = `/api/photos?folder=${encodeURIComponent(state.browsePath)}&stream=1&${vt}`;
          const result = await readPhotoStream(streamUrl, signal, (event) => {
            if (token !== state.loadToken) return;
            applyStreamEvent(event);
          });
          if (token !== state.loadToken) return;
          finishStreamView(result);
          return;
        }
        state.browsePhotos = false;
      } else if (view.kind === 'folder') {
        state.streaming = true;
        state.photos = [];
        state.photoByPath = new Map();
        state.currentAlbum = null;
        state.missing = [];
        state.groupTotals = new Map();
        state.renderLimit = 0;
        const streamUrl = `/api/photos?folder=${encodeURIComponent(view.path)}&stream=1&${vt}`;
        const result = await readPhotoStream(streamUrl, signal, (event) => {
          if (token !== state.loadToken) return;
          applyStreamEvent(event);
        });
        if (token !== state.loadToken) return;
        finishStreamView(result);
        return;
      } else if (view.kind === 'albums') {
        data = await api(`/api/albums?${vt}`, { signal });
      } else if (view.kind === 'favorites') {
        data = await api('/api/favorites', { signal });
      } else if (view.kind === 'tags') {
        data = await api('/api/tags', { signal });
      } else if (view.kind === 'tag') {
        data = await api(`/api/tags/photos?tag=${encodeURIComponent(view.tag)}`, { signal });
      } else if (view.kind === 'faces') {
        data = await api(`/api/faces?${vt}`, { signal });
      } else if (view.kind === 'face') {
        data = await api(`/api/faces/photos?person=${encodeURIComponent(view.person)}`, { signal });
      } else if (view.kind === 'face-group') {
        data = await api(`/api/faces/photos?cluster=${encodeURIComponent(view.cluster)}`, { signal });
      } else if (view.kind === 'search') {
        data = await api(`/api/search?q=${encodeURIComponent(view.query)}`, { signal });
      } else {
        data = await api(`/api/albums/${encodeURIComponent(view.album_id)}/photos?${vt}`, { signal });
      }
    } catch (error) {
      if (error && error.name === 'AbortError') return;
      if (token !== state.loadToken) return;
      state.streaming = false;
      showLoading(false);
      if (state.photos.length > 0) {
        state.scanWarnings = [error.message];
        renderBanners();
        updateMoreIndicator();
        updateHeader();
        updateHeaderActions();
        toast(error.message, 'error');
        return;
      }
      state.photos = [];
      state.photoByPath = new Map();
      state.currentAlbum = null;
      if (view.kind === 'album' && /no existe/i.test(error.message)) {
        await refreshAlbums();
        toast(error.message, 'error');
        navigate({ kind: 'all' });
        return;
      }
      state.scanWarnings = [error.message];
      renderBanners();
      renderEmpty('error', error.message);
      updateHeader();
      updateHeaderActions();
      renderSidebar();
      return;
    } finally {
      if (state.viewAbort === controller) state.viewAbort = null;
    }
    if (token !== state.loadToken) return;

    if (view.kind === 'tags') {
      state.tags = data.tags || [];
      state.photos = [];
      state.photoByPath = new Map();
      state.missing = [];
      state.currentAlbum = null;
      showLoading(false);
      renderBanners();
      renderSidebar();
      updateHeader();
      updateHeaderActions();
      updateSelectionUI();
      renderTagsOverview(state.tags);
      return;
    }

    if (view.kind === 'faces') {
      state.faces = data;
      state.photos = [];
      state.photoByPath = new Map();
      state.missing = [];
      state.currentAlbum = null;
      showLoading(false);
      renderBanners();
      renderSidebar();
      updateHeader();
      updateHeaderActions();
      updateSelectionUI();
      renderFacesOverview();
      startFaceDetection();
      return;
    }

    if (view.kind === 'all') {
      state.folders = data.folders || [];
      state.photos = [];
      state.photoByPath = new Map();
      state.missing = [];
      state.currentAlbum = null;
      showLoading(false);
      renderBanners();
      renderSidebar();
      updateHeader();
      updateHeaderActions();
      updateSelectionUI();
      renderFoldersOverview();
      return;
    }

    if (view.kind === 'albums') {
      state.albums = data.albums || [];
      state.photos = [];
      state.photoByPath = new Map();
      state.missing = [];
      state.currentAlbum = null;
      showLoading(false);
      renderBanners();
      renderSidebar();
      updateHeader();
      renderContent();
      updateHeaderActions();
      updateSelectionUI();
      return;
    }

    if (view.kind === 'tag') renderTagBar();
    if (view.kind === 'face' || view.kind === 'face-group') renderFaceBar();

    if (view.kind === 'album') {
      state.photos = normalizeViewForSort(data.photos || []);
      state.missing = data.missing || [];
      state.currentAlbum = data.album || null;
      upsertAlbumSummary(data.album);
    } else {
      state.photos = normalizeViewForSort(data.photos || []);
      state.missing = [];
      state.currentAlbum = null;
      state.scanWarnings = data.warnings || [];
    }
    state.photoByPath = new Map(state.photos.map((photo) => [photo.path, photo]));

    showLoading(false);
    renderBanners();
    renderSidebar();
    updateHeader();
    renderContent();
    updateHeaderActions();
    updateSelectionUI();
  }

  async function refreshAlbums() {
    try {
      const data = await api('/api/albums');
      state.albums = data.albums || [];
      renderSidebar();
    } catch (error) {
      toast(error.message, 'error');
    }
    return state.albums;
  }

  async function refreshFolders() {
    try {
      const data = await api('/api/folders');
      state.folders = data.folders || [];
      state.folderTrees = {};
      renderSidebar();
    } catch (error) {
      toast(error.message, 'error');
    }
    return state.folders;
  }

  async function refreshAll() {
    const btn = $('refresh-btn');
    btn.disabled = true;
    try {
      const boot = await api('/api/bootstrap');
      state.config = boot.config;
      state.viewMode = normalizeViewMode(boot.config && boot.config.view_mode);
      applyPreferencesFromConfig();
      updateViewModeUI();
      state.resolvedDefaultView = boot.resolved_default_view;
      state.defaultViewWarning = boot.default_view_warning || null;
      state.startupWarnings = boot.warnings || [];
      state.capabilities = boot.capabilities || state.capabilities;
      state.appInfo = boot.app || state.appInfo;
      state.marks = new Map(Object.entries(boot.marks || {}));
      state.knownTags = boot.known_tags || [];
      state.albums = boot.albums || [];
      await refreshFolders();
      if (state.view.kind === 'album' && !findAlbumSummary(state.view.album_id)) {
        const target = normalizeView(state.resolvedDefaultView || { kind: 'all' });
        navigate(target);
        toast('Vista actualizada.', 'success');
        return;
      }
      renderSidebar();
      updatePinned();
      await loadView();
      toast('Vista actualizada.', 'success');
    } catch (error) {
      toast(error.message, 'error');
    } finally {
      btn.disabled = false;
    }
  }

  // -------------------------------------------------------------------------
  // Actualización automática (eventos del servidor)
  // -------------------------------------------------------------------------

  // `true` si un cambio en esas rutas puede afectar a la vista actual.
  function changesAffectCurrentView(paths) {
    const view = state.view;
    if (view.kind === 'all') return true;
    if (view.kind === 'folder') {
      return paths.some(
        (path) =>
          path === view.path ||
          path.startsWith(`${view.path}/`) ||
          view.path.startsWith(`${path}/`)
      );
    }
    if (view.kind === 'album') {
      return paths.some((path) => {
        if (state.photoByPath.has(path)) return true;
        const prefix = `${path}/`;
        return [...state.photoByPath.keys()].some((photoPath) => photoPath.startsWith(prefix));
      });
    }
    if (
      view.kind === 'faces' ||
      view.kind === 'face' ||
      view.kind === 'face-group' ||
      view.kind === 'search'
    ) {
      return true;
    }
    return false;
  }

  // Se espera a que haya varios cambios seguidos y a que no haya un diálogo
  // o el visor abiertos antes de recargar.
  function scheduleWatchRefresh() {
    if (state.watchTimer) return;
    state.watchTimer = setTimeout(() => {
      state.watchTimer = 0;
      if (modalStack.length > 0 || lb.open) {
        scheduleWatchRefresh();
        return;
      }
      loadView();
    }, 1500);
  }

  function handleLibraryChange(paths, overflow) {
    if (!state.autoRefresh || !state.config) return;
    if (!overflow && paths.length > 0) {
      const now = Date.now();
      for (const [path, expiry] of state.selfChanges) {
        if (expiry < now) state.selfChanges.delete(path);
      }
      const foreign = paths.filter((path) => !state.selfChanges.has(path));
      if (foreign.length === 0) return;
      paths = foreign;
    }
    if (!overflow && paths.length > 0 && !changesAffectCurrentView(paths)) return;
    scheduleWatchRefresh();
  }

  async function connectEvents() {
    while (true) {
      try {
        const response = await fetch('/api/events');
        if (!response.ok || !response.body) throw new Error('sin eventos');
        const reader = response.body.getReader();
        const decoder = new TextDecoder();
        let buffer = '';
        while (true) {
          const { value, done } = await reader.read();
          if (done) break;
          buffer += decoder.decode(value, { stream: true });
          let newline;
          while ((newline = buffer.indexOf('\n')) >= 0) {
            const line = buffer.slice(0, newline).trim();
            buffer = buffer.slice(newline + 1);
            if (!line) continue;
            let event;
            try {
              event = JSON.parse(line);
            } catch {
              continue;
            }
            handleLibraryChange(event.changed || [], event.overflow === true);
          }
        }
      } catch {
        /* el servidor puede estar reiniciándose: se reintenta abajo */
      }
      await new Promise((resolve) => setTimeout(resolve, 4000));
    }
  }

  // -------------------------------------------------------------------------
  // Contenido: estados vacíos, cuadrícula justificada y rutas faltantes
  // -------------------------------------------------------------------------

  function renderEmpty(kind, message) {
    clear(emptyState);
    emptyState.classList.remove('hidden');
    teardownThumbObserver();
    clear(gallery);
    galleryMore = null;
    state.gridSections = [];

    let iconName = 'photos';
    let title = 'No hay fotos';
    let text = '';
    const actions = [];
    const view = state.view;

    const addAction = (label, iconNameAction, cls, onclick) => {
      actions.push(
        h('button', { class: `btn ${cls}`, type: 'button', onclick }, icon(iconNameAction), h('span', {}, label))
      );
    };

    if (kind === 'error') {
      iconName = 'alert';
      title = 'No se pudo cargar la vista';
      text = message || 'Ha ocurrido un error inesperado.';
      addAction('Reintentar', 'refresh', 'btn-primary', () => loadView());
      if (view.kind !== 'all') addAction('Ir a Todas las fotos', 'photos', 'btn-glass', () => navigate({ kind: 'all' }));
    } else if (view.kind === 'all') {
      if (state.folders.length === 0) {
        iconName = 'folder-plus';
        title = 'Tu biblioteca está vacía';
        text = 'Añade una carpeta con fotos para empezar. Las fotos se leen en su sitio original y nunca se mueven al añadirlas.';
        addAction('Añadir carpeta', 'folder-plus', 'btn-primary', () => openAddFolderModal());
        addAction('Restaurar respaldo', 'upload', 'btn-glass', () => openBackupModal());
      } else {
        iconName = 'photos';
        title = 'No se encontraron fotos';
        text = 'Las carpetas añadidas no contienen imágenes ni vídeos compatibles (JPG, PNG, WebP, GIF, BMP, TIFF, MP4, WebM, MOV, MKV o AVI) en este momento, o están ocultas.';
        addAction('Actualizar', 'refresh', 'btn-primary', () => loadView());
        addAction('Añadir carpeta', 'folder-plus', 'btn-glass', () => openAddFolderModal());
      }
    } else if (view.kind === 'folder') {
      iconName = 'folder';
      title = 'Esta carpeta no tiene fotos';
      text = 'No se encontraron imágenes ni vídeos en esta carpeta ni en sus subcarpetas. Las carpetas u archivos ocultos se omiten.';
      addAction('Actualizar', 'refresh', 'btn-primary', () => loadView());
      addAction('Ver todas las fotos', 'photos', 'btn-glass', () => navigate({ kind: 'all' }));
    } else if (view.kind === 'favorites') {
      iconName = 'heart';
      title = 'Aún no hay favoritas';
      text = 'Abre una foto o vídeo y pulsa el corazón para guardarlo aquí.';
    } else if (view.kind === 'tags') {
      iconName = 'tag';
      title = 'Aún no hay etiquetas';
      text = 'Abre una foto y añade etiquetas desde el visor para agruparlas aquí.';
    } else if (view.kind === 'tag') {
      iconName = 'tag';
      title = 'Sin fotos con esta etiqueta';
      text = 'Ninguna foto disponible lleva esta etiqueta ahora mismo.';
      addAction('Ver todas las etiquetas', 'tag', 'btn-glass', () => navigate({ kind: 'tags' }));
    } else if (view.kind === 'albums') {
      iconName = 'album';
      title = 'Aún no hay álbumes';
      text = 'Crea un álbum para agrupar fotos y vídeos sin copiarlos ni moverlos.';
      addAction('Crear álbum', 'plus', 'btn-primary', () => openNewAlbumModal());
    } else if (view.kind === 'faces') {
      iconName = 'face';
      title = 'Aún no hay rostros';
      text = 'La detección se ejecuta en tu equipo al abrir esta sección y no envía nada fuera. Si acaba de terminar, pulsa Actualizar.';
      addAction('Actualizar', 'refresh', 'btn-primary', () => loadView());
    } else if (view.kind === 'face' || view.kind === 'face-group') {
      iconName = 'face';
      title = 'Sin fotos en este grupo';
      text = 'Las caras de este grupo ya no están disponibles o sus fotos se movieron.';
      addAction('Ver todos los rostros', 'face', 'btn-glass', () => navigate({ kind: 'faces' }));
    } else if (view.kind === 'search') {
      iconName = 'search';
      title = 'Sin resultados';
      text = `Ninguna foto coincide con «${view.query}».`;
      addAction('Ver todas las fotos', 'photos', 'btn-glass', () => navigate({ kind: 'all' }));
    } else {
      const album = state.currentAlbum || findAlbumSummary(view.album_id);
      const totalItems = album ? album.item_count : state.missing.length;
      iconName = 'album';
      if (totalItems === 0) {
        title = 'Este álbum está vacío';
        text = 'Añade fotos desde tu biblioteca. Los álbumes solo guardan referencias: las fotos no se copian ni se mueven.';
        addAction('Añadir fotos', 'plus', 'btn-primary', () => openAddPhotosPicker(view.album_id, album ? album.name : 'Álbum'));
      } else {
        title = 'No hay fotos disponibles';
        text = 'Todas las referencias de este álbum apuntan a rutas que ya no existen. Revisa las rutas faltantes al final de la página o añade fotos nuevas.';
        addAction('Añadir fotos', 'plus', 'btn-primary', () => openAddPhotosPicker(view.album_id, album ? album.name : 'Álbum'));
        addAction('Ver todas las fotos', 'photos', 'btn-glass', () => navigate({ kind: 'all' }));
      }
    }

    appendChildren(emptyState, [
      h('div', { class: 'empty-icon' }, icon(iconName)),
      h('h2', { class: 'empty-title' }, title),
      h('p', { class: 'empty-text' }, text),
    ]);
    if (actions.length) emptyState.appendChild(h('div', { class: 'empty-actions' }, ...actions));
  }

  function albumThumbUrl(preview, height = 480) {
    const version = preview && preview.modified_ms ? preview.modified_ms : 0;
    return `/api/thumb?path=${encodeURIComponent(preview.path)}&h=${height}&v=${version}`;
  }

  function createAlbumCard(album) {
    const previews =
      Array.isArray(album.previews) && album.previews.length > 0
        ? album.previews.slice(0, 4)
        : album.cover_path
          ? [{ path: album.cover_path, modified_ms: 0 }]
          : [];
    const cover = h('div', { class: `album-cover album-cover-${Math.min(previews.length, 4)}` });
    if (previews.length === 0) {
      cover.appendChild(h('div', { class: 'album-cover-empty' }, icon('album')));
    } else {
      for (const preview of previews) {
        const img = h('img', {
          src: albumThumbUrl(preview),
          alt: '',
          loading: 'lazy',
          decoding: 'async',
          draggable: false,
        });
        img.addEventListener('load', () => img.classList.add('loaded'));
        cover.appendChild(img);
      }
    }

    const count = `${album.available_count} ${album.available_count === 1 ? 'elemento' : 'elementos'}`;
    const meta = album.missing_count > 0 ? `${count} · ${album.missing_count} faltantes` : count;
    const open = () => navigate({ kind: 'album', album_id: album.id });
    cover.appendChild(
      h(
        'button',
        {
          class: 'album-delete',
          type: 'button',
          title: `Eliminar «${album.name}»`,
          'aria-label': `Eliminar álbum ${album.name}`,
          onclick: async (event) => {
            event.stopPropagation();
            const deleted = await deleteAlbum(album);
            if (deleted && state.view.kind === 'albums') await loadView();
          },
        },
        icon('close')
      )
    );
    return h(
      'article',
      {
        class: 'album-card',
        tabindex: 0,
        role: 'button',
        title: 'Abrir álbum',
        'aria-label': `${album.name}: ${meta}`,
        dataset: { albumId: album.id },
        onclick: open,
        onkeydown: (event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            open();
          }
        },
      },
      cover,
      h(
        'div',
        { class: 'album-card-info' },
        h('div', { class: 'album-card-name' }, album.name),
        h('div', { class: 'album-card-meta' }, meta)
      )
    );
  }

  function findFolderNode(node, path) {
    if (!node) return null;
    if (node.path === path) return node;
    for (const child of node.children || []) {
      const found = findFolderNode(child, path);
      if (found) return found;
    }
    return null;
  }

  // Nodo actual del explorador dentro de la vista "Todas las fotos".
  function explorerNode() {
    if (!state.browsePath) return null;
    const root = rootForPath(state.browsePath);
    if (!root) return null;
    const tree = state.folderTrees[root];
    return tree ? findFolderNode(tree, state.browsePath) : null;
  }

  function explorerUp() {
    if (state.browsePhotos) {
      state.browsePhotos = false;
      const node = explorerNode();
      // Si la carpeta no tiene subcarpetas no se muestra un listado vacío:
      // se sube directamente al nivel del que se vino.
      if (!node || !node.children || node.children.length === 0) {
        const root = rootForPath(state.browsePath);
        state.browsePath =
          !root || state.browsePath === root ? null : parentDirOf(state.browsePath);
      }
      loadView();
      return;
    }
    const root = rootForPath(state.browsePath);
    if (!root || state.browsePath === root) state.browsePath = null;
    else state.browsePath = parentDirOf(state.browsePath);
    loadView();
  }

  function explorerCrumb(label, path, current) {
    return h(
      'button',
      {
        class: `explorer-crumb${current ? ' current' : ''}`,
        type: 'button',
        title: path || 'Todas las fotos',
        onclick: () => {
          state.browsePath = path;
          state.browsePhotos = false;
          loadView();
        },
      },
      label
    );
  }

  function createFolderCard(folder) {
    const name = folder.name || folderName(folder.path);
    const subfolders = Array.isArray(folder.children) ? folder.children.length : null;
    // Sin subcarpetas se abre directamente la vista de fotos; con ellas se
    // navega dentro del explorador.
    const open = () => {
      state.browsePath = folder.path;
      state.browsePhotos = subfolders === 0;
      loadView();
    };
    const cover = h(
      'div',
      { class: 'album-cover folder-cover' },
      h('div', { class: 'album-cover-empty' }, icon('folder'))
    );
    const path = state.showFolderPaths ? folder.path : '';
    const meta =
      subfolders === null
        ? path
        : subfolders === 0
          ? path
            ? `Sin subcarpetas · ${path}`
            : 'Abre sus fotos'
          : `${subfolders} ${subfolders === 1 ? 'subcarpeta' : 'subcarpetas'}${path ? ` · ${path}` : ''}`;
    return h(
      'article',
      {
        class: 'album-card folder-card',
        tabindex: 0,
        role: 'button',
        title: folder.path,
        'aria-label': `Carpeta ${name}`,
        onclick: open,
        onkeydown: (event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            open();
          }
        },
      },
      cover,
      h(
        'div',
        { class: 'album-card-info' },
        h('div', { class: 'album-card-name' }, name),
        meta ? h('div', { class: 'album-card-meta' }, meta) : null
      )
    );
  }

  // Barra de la vista de una etiqueta: mismo botón Atrás que el explorador
  // de carpetas.
  function renderTagBar() {
    clear(explorerBar);
    explorerBar.classList.remove('hidden');
    explorerBar.appendChild(
      h(
        'button',
        {
          class: 'btn btn-glass',
          type: 'button',
          title: 'Volver a las etiquetas',
          onclick: () => navigate({ kind: 'tags' }),
        },
        icon('chevron-left'),
        h('span', {}, 'Atrás')
      )
    );
    explorerBar.appendChild(
      h(
        'div',
        { class: 'explorer-crumbs' },
        h('span', { class: 'explorer-sep' }, '›'),
        h('span', { class: 'explorer-crumb current' }, state.view.tag)
      )
    );
  }

  // Barra de la vista de una persona o grupo: mismo botón Atrás y migas que
  // el explorador de carpetas y la vista de etiquetas.
  function renderFaceBar() {
    clear(explorerBar);
    explorerBar.classList.remove('hidden');
    explorerBar.appendChild(
      h(
        'button',
        {
          class: 'btn btn-glass',
          type: 'button',
          title: 'Volver a los rostros',
          onclick: () => navigate({ kind: 'faces' }),
        },
        icon('chevron-left'),
        h('span', {}, 'Atrás')
      )
    );
    const label =
      state.view.kind === 'face' ? state.view.person : state.view.label || 'Sin nombre';
    explorerBar.appendChild(
      h(
        'div',
        { class: 'explorer-crumbs' },
        h('span', { class: 'explorer-sep' }, '›'),
        h('span', { class: 'explorer-crumb current' }, label)
      )
    );
  }

  // Barra del explorador, compartida entre el listado de carpetas y la vista
  // de fotos de una carpeta.
  function renderExplorerBar() {
    clear(explorerBar);
    explorerBar.classList.toggle('hidden', state.view.kind !== 'all');
    if (state.view.kind !== 'all') return;
    const browsing = Boolean(state.browsePath);
    if (browsing) {
      explorerBar.appendChild(
        h(
          'button',
          {
            class: 'btn btn-glass',
            type: 'button',
            title: state.browsePhotos ? 'Volver a las subcarpetas' : 'Subir un nivel',
            onclick: explorerUp,
          },
          icon('chevron-left'),
          h('span', {}, 'Atrás')
        )
      );
    }
    const crumbs = h('div', { class: 'explorer-crumbs' });
    crumbs.appendChild(explorerCrumb('Todas las fotos', null, !browsing));
    if (browsing) {
      const root = rootForPath(state.browsePath);
      const relative = root ? state.browsePath.slice(root.length).split('/').filter(Boolean) : [];
      let accumulated = root;
      for (const segment of relative) {
        accumulated = `${accumulated}/${segment}`;
        crumbs.appendChild(h('span', { class: 'explorer-sep' }, '›'));
        crumbs.appendChild(
          explorerCrumb(segment, accumulated, accumulated === state.browsePath)
        );
      }
    }
    explorerBar.appendChild(crumbs);
    if (browsing && !state.browsePhotos) {
      explorerBar.appendChild(
        h(
          'button',
          {
            class: 'btn btn-primary',
            type: 'button',
            title: 'Ver las fotos de esta carpeta',
            onclick: () => {
              state.browsePhotos = true;
              loadView();
            },
          },
          icon('photos'),
          h('span', {}, 'Ver fotos')
        )
      );
    }
  }

  // Pide las portadas de las tarjetas visibles; si una carpeta no tiene
  // ninguna foto conocida se queda el icono.
  async function loadFolderCovers(paths, cards) {
    if (paths.length === 0) return;
    let covers;
    try {
      const data = await api('/api/folder-covers', {
        method: 'POST',
        body: { folders: paths },
      });
      covers = data.covers || {};
    } catch {
      return;
    }
    if (state.view.kind !== 'all' || state.browsePhotos) return;
    for (const [path, cover] of Object.entries(covers)) {
      if (!cover) continue;
      const card = cards.get(path);
      const coverEl = card && card.querySelector('.folder-cover');
      if (!coverEl || coverEl.querySelector('img')) continue;
      const img = h('img', {
        src: thumbUrl(cover, 240),
        alt: '',
        loading: 'lazy',
        decoding: 'async',
        draggable: false,
      });
      img.addEventListener('load', () => {
        img.classList.add('loaded');
        coverEl.classList.add('has-thumb');
      });
      img.addEventListener('error', () => img.remove());
      coverEl.prepend(img);
    }
  }

  // Vista raíz: explorador de carpetas (solo en "Todas las fotos").
  function renderFoldersOverview() {
    missingSection.classList.add('hidden');
    teardownThumbObserver();
    clear(gallery);
    galleryMore = null;
    state.gridSections = [];
    state.sectionByKey = new Map();
    state.photos = [];
    state.photoByPath = new Map();

    const browsing = Boolean(state.browsePath);
    if (state.folders.length === 0 && !browsing) {
      renderEmpty('normal', '');
      return;
    }
    emptyState.classList.add('hidden');

    renderExplorerBar();

    const node = browsing ? explorerNode() : null;
    const children = sortFolderNodes(
      browsing
        ? node
          ? node.children
          : []
        : state.folders.map((folder, index) => ({
            name: folderName(folder.path),
            path: folder.path,
            children: null,
            key: index,
          }))
    );

    if (children.length === 0) {
      gallery.appendChild(
        h(
          'div',
          { class: 'explorer-empty' },
          icon('folder'),
          h('p', {}, browsing ? 'Esta carpeta no tiene subcarpetas.' : 'No hay carpetas registradas.'),
          browsing
            ? h(
                'button',
                {
                  class: 'btn btn-primary',
                  type: 'button',
                  onclick: () => navigate({ kind: 'folder', path: state.browsePath }),
                },
                icon('photos'),
                h('span', {}, 'Ver sus fotos')
              )
            : h(
                'button',
                { class: 'btn btn-primary', type: 'button', onclick: openAddFolderModal },
                icon('folder-plus'),
                h('span', {}, 'Añadir carpeta')
              )
        )
      );
      return;
    }

    const grid = h('div', { class: 'album-grid' });
    const cards = new Map();
    for (const child of children) {
      const card = createFolderCard(child);
      cards.set(child.path, card);
      grid.appendChild(card);
    }
    gallery.appendChild(grid);
    loadFolderCovers(
      children.map((child) => child.path),
      cards
    );
  }

  function createTagButton(item) {
    return h(
      'div',
      { class: 'tag-item' },
      h(
        'button',
        {
          class: 'tag-button',
          type: 'button',
          title: `Ver fotos con la etiqueta «${item.name}»`,
          onclick: () => navigate({ kind: 'tag', tag: item.name }),
        },
        icon('tag'),
        h('span', { class: 'tag-button-name' }, item.name),
        h('span', { class: 'tag-button-count' }, String(item.count))
      ),
      h(
        'button',
        {
          class: 'tag-action',
          type: 'button',
          title: `Renombrar «${item.name}»`,
          'aria-label': `Renombrar etiqueta ${item.name}`,
          onclick: () => openRenameTagModal(item.name),
        },
        icon('edit')
      ),
      h(
        'button',
        {
          class: 'tag-action tag-action-danger',
          type: 'button',
          title: `Eliminar «${item.name}»`,
          'aria-label': `Eliminar etiqueta ${item.name}`,
          onclick: () => deleteTag(item),
        },
        icon('trash')
      )
    );
  }

  async function deleteTag(item) {
    const ok = await confirmDialog({
      title: `¿Eliminar la etiqueta «${item.name}»?`,
      message: `Se quitará de ${item.count} ${item.count === 1 ? 'elemento' : 'elementos'} y del registro de etiquetas. Las fotos no se tocan.`,
      confirmLabel: 'Eliminar etiqueta',
      danger: true,
    });
    if (!ok) return;
    try {
      const data = await api('/api/tags', { method: 'DELETE', body: { name: item.name } });
      state.knownTags = (data.tags || []).map((tag) => tag.name);
      await refreshMarks();
      await loadView();
      toast('Etiqueta eliminada.', 'success');
    } catch (error) {
      toast(error.message, 'error', 5200);
    }
  }

  function openRenameTagModal(tag) {
    let entry = null;
    const input = h('input', {
      class: 'input',
      type: 'text',
      maxlength: 40,
      value: tag,
      autofocus: true,
    });
    input.id = 'rename-tag-input';
    const errorEl = h('p', { class: 'form-error', role: 'alert' });
    const saveBtn = h(
      'button',
      { class: 'btn btn-primary', type: 'submit', form: 'rename-tag-form' },
      'Renombrar'
    );
    const form = h(
      'form',
      {
        id: 'rename-tag-form',
        class: 'field',
        onsubmit: async (event) => {
          event.preventDefault();
          const name = input.value.trim();
          if (!name) {
            errorEl.textContent = 'Escribe un nombre.';
            return;
          }
          if (name.toLowerCase() === tag.toLowerCase()) {
            entry.close();
            return;
          }
          saveBtn.disabled = true;
          try {
            const data = await api('/api/tags', {
              method: 'PATCH',
              body: { from: tag, to: name },
            });
            state.knownTags = (data.tags || []).map((item) => item.name);
            await refreshMarks();
            entry.close();
            await loadView();
            toast('Etiqueta renombrada.', 'success');
          } catch (error) {
            errorEl.textContent = error.message;
          } finally {
            saveBtn.disabled = false;
          }
        },
      },
      h('label', { for: 'rename-tag-input' }, 'Nuevo nombre'),
      input,
      errorEl
    );
    entry = openModal({
      title: `Renombrar «${tag}»`,
      description: 'Si el nombre ya existe, las dos etiquetas se fusionan.',
      body: form,
      footer: [
        h(
          'button',
          { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() },
          'Cancelar'
        ),
        saveBtn,
      ],
    });
  }

  // Etiquetas usadas, como botones compactos.
  function renderTagsOverview(tags) {
    missingSection.classList.add('hidden');
    teardownThumbObserver();
    clear(gallery);
    galleryMore = null;
    state.gridSections = [];
    state.sectionByKey = new Map();
    state.photos = [];
    state.photoByPath = new Map();
    emptyState.classList.add('hidden');
    for (const item of tags || []) {
      if (!state.knownTags.some((known) => known.toLowerCase() === item.name.toLowerCase())) {
        state.knownTags.push(item.name);
      }
    }

    if (!tags || tags.length === 0) {
      gallery.appendChild(
        h(
          'div',
          { class: 'explorer-empty' },
          icon('tag'),
          h('p', {}, 'Aún no hay etiquetas. Crea una arriba o añádela desde una foto.')
        )
      );
      return;
    }
    const list = h('div', { class: 'tag-buttons' });
    for (const item of tags) list.appendChild(createTagButton(item));
    gallery.appendChild(list);
  }

  function faceAvatarUrl(cover) {
    if (!cover) return '';
    return `/api/face/avatar?path=${encodeURIComponent(cover.path)}&index=${cover.index}&v=${cover.mtime}`;
  }

  async function refreshFaces() {
    try {
      const data = await api('/api/faces');
      state.faces = data;
      renderSidebar();
      return data;
    } catch (error) {
      toast(error.message, 'error');
      return state.faces;
    }
  }

  function createFaceCard(group, named) {
    const cover = h('div', { class: 'album-cover album-cover-1 face-cover' });
    if (group.cover) {
      const img = h('img', {
        src: faceAvatarUrl(group.cover),
        alt: '',
        loading: 'lazy',
        decoding: 'async',
        draggable: false,
      });
      img.addEventListener('load', () => img.classList.add('loaded'));
      cover.appendChild(img);
    } else {
      cover.appendChild(h('div', { class: 'album-cover-empty' }, icon('face')));
    }
    if (!named) {
      cover.appendChild(
        h(
          'button',
          {
            class: 'album-delete',
            type: 'button',
            title: 'Eliminar este grupo',
            'aria-label': 'Eliminar este grupo de rostros',
            onclick: (event) => {
              event.stopPropagation();
              deleteFaceGroup(group);
            },
          },
          icon('close')
        )
      );
    }

    const name = named ? group.name : 'Sin nombre';
    const meta = `${group.count} ${group.count === 1 ? 'cara' : 'caras'} · ${group.photos} ${
      group.photos === 1 ? 'foto' : 'fotos'
    }`;
    const open = () =>
      navigate(
        named
          ? { kind: 'face', person: group.name }
          : { kind: 'face-group', cluster: group.key, label: name }
      );
    return h(
      'article',
      {
        class: 'album-card face-card',
        tabindex: 0,
        role: 'button',
        title: named ? `Ver fotos de ${name}` : 'Ver este grupo de rostros',
        'aria-label': `${name}: ${meta}`,
        dataset: { faceKey: group.key },
        onclick: open,
        onkeydown: (event) => {
          if (event.key === 'Enter' || event.key === ' ') {
            event.preventDefault();
            open();
          }
        },
      },
      cover,
      h(
        'div',
        { class: 'album-card-info' },
        h('div', { class: 'album-card-name' }, name),
        h('div', { class: 'album-card-meta' }, meta)
      )
    );
  }

  function faceContextItems(group) {
    const named = !!group.name;
    const items = [
      {
        icon: 'photos',
        label: 'Ver fotos',
        action: () =>
          navigate(
            named
              ? { kind: 'face', person: group.name }
              : { kind: 'face-group', cluster: group.key, label: 'Sin nombre' }
          ),
      },
      { icon: 'edit', label: named ? 'Renombrar persona…' : 'Poner nombre…', action: () => openFaceNameModal(group) },
    ];
    if (named) {
      items.push({
        icon: 'face',
        label: 'Cambiar foto…',
        action: () => openFaceCoverPicker(group.name),
      });
    }
    if (named) {
      items.push({ icon: 'close', label: 'Quitar nombre', danger: true, action: () => deletePerson(group.name) });
    }
    const others = (state.faces.people || []).filter(
      (person) => !named || person.name.toLowerCase() !== group.name.toLowerCase()
    );
    if (others.length > 0) {
      items.push({
        icon: 'folder',
        label: 'Enviar a',
        submenu: others.map((person) => ({
          icon: 'face',
          label: person.name,
          action: () => sendGroupTo(group, person.name),
        })),
      });
    }
    items.push(
      { separator: true },
      { icon: 'trash', label: 'Eliminar grupo', danger: true, action: () => deleteFaceGroup(group) }
    );
    return items;
  }

  // Descarta un grupo de rostros que no interesa (las fotos no se tocan).
  async function deleteFaceGroup(group) {
    const ok = await confirmDialog({
      title: group.name ? `¿Eliminar el grupo «${group.name}»?` : '¿Eliminar este grupo de rostros?',
      message: group.name
        ? 'Se descartan sus caras detectadas y no volverán a aparecer mientras las fotos no cambien. Si solo quieres conservar la persona, usa «Quitar nombre».'
        : 'Se descartan sus caras detectadas y no volverán a aparecer mientras las fotos no cambien. Las fotos no se tocan.',
      confirmLabel: 'Eliminar grupo',
      danger: true,
    });
    if (!ok) return;
    try {
      await api('/api/faces/group', { method: 'DELETE', body: { cluster: group.key } });
      await refreshFaces();
      await loadView();
      toast('Grupo eliminado.', 'success');
    } catch (error) {
      toast(error.message, 'error', 5200);
    }
  }

  // Fusiona un grupo con una persona existente.
  async function sendGroupTo(group, target) {
    try {
      if (group.name) {
        await api('/api/faces/person', {
          method: 'PUT',
          body: { from: group.name, to: target },
        });
      } else {
        await api('/api/faces/cluster', {
          method: 'PUT',
          body: { cluster: group.key, name: target },
        });
      }
      await refreshFaces();
      await loadView();
      toast(`Enviado a «${target}».`, 'success');
    } catch (error) {
      toast(error.message, 'error', 5200);
    }
  }

  function createFaceChip(person) {
    return h(
      'button',
      {
        class: 'face-chip',
        type: 'button',
        dataset: { faceKey: person.key },
        title: `${person.count} ${person.count === 1 ? 'cara' : 'caras'} · ${person.photos} ${
          person.photos === 1 ? 'foto' : 'fotos'
        }`,
        onclick: () => navigate({ kind: 'face', person: person.name }),
      },
      person.cover
        ? h('img', {
            class: 'face-chip-avatar',
            src: faceAvatarUrl(person.cover),
            alt: '',
            loading: 'lazy',
            decoding: 'async',
          })
        : h('span', { class: 'face-chip-avatar face-person-avatar-empty' }, icon('face')),
      h('span', { class: 'face-chip-name' }, person.name),
      h('span', { class: 'face-chip-count' }, String(person.count))
    );
  }

  function renderFacesOverview() {
    missingSection.classList.add('hidden');
    teardownThumbObserver();
    clear(gallery);
    galleryMore = null;
    state.gridSections = [];
    state.sectionByKey = new Map();
    state.photos = [];
    state.photoByPath = new Map();
    const people = state.faces.people || [];
    const groups = state.faces.groups || [];
    if (people.length === 0 && groups.length === 0) {
      renderEmpty('normal', '');
      return;
    }
    emptyState.classList.add('hidden');
    // «Con nombre» es la pestaña predeterminada; si aún no hay nombres se
    // muestra la de grupos para no dejar una vista vacía al abrirla.
    if (people.length === 0 && groups.length > 0) state.facesTab = 'unnamed';
    const visibleGroups = groups.slice(0, 300);
    state.faceGroups = [...people, ...visibleGroups];

    gallery.appendChild(
      h(
        'div',
        { class: 'faces-tabs', role: 'tablist' },
        h(
          'button',
          {
            class: `faces-tab${state.facesTab === 'named' ? ' active' : ''}`,
            type: 'button',
            role: 'tab',
            'aria-selected': String(state.facesTab === 'named'),
            onclick: () => {
              state.facesTab = 'named';
              renderFacesOverview();
            },
          },
          `Con nombre (${people.length})`
        ),
        h(
          'button',
          {
            class: `faces-tab${state.facesTab === 'unnamed' ? ' active' : ''}`,
            type: 'button',
            role: 'tab',
            'aria-selected': String(state.facesTab === 'unnamed'),
            onclick: () => {
              state.facesTab = 'unnamed';
              renderFacesOverview();
            },
          },
          `Sin nombre (${groups.length})`
        )
      )
    );

    if (state.facesTab === 'named') {
      if (people.length === 0) {
        gallery.appendChild(
          h(
            'div',
            { class: 'explorer-empty' },
            icon('face'),
            h('p', {}, 'Aún no hay personas con nombre. Ponle nombre a un grupo desde la pestaña Sin nombre.')
          )
        );
        return;
      }
      const list = h('div', { class: 'face-people-list' });
      for (const person of people) list.appendChild(createFaceChip(person));
      gallery.appendChild(list);
      return;
    }

    if (visibleGroups.length === 0) {
      gallery.appendChild(
        h(
          'div',
          { class: 'explorer-empty' },
          icon('face'),
          h('p', {}, 'Todos los rostros detectados tienen nombre.')
        )
      );
      return;
    }
    const grid = h('div', { class: 'album-grid' });
    for (const group of visibleGroups) grid.appendChild(createFaceCard(group, false));
    gallery.appendChild(grid);
  }

  function openFaceNameModal(group) {
    let entry = null;
    const current = group.name || '';
    const input = h('input', {
      class: 'input',
      type: 'text',
      maxlength: 40,
      value: current,
      autofocus: true,
    });
    input.id = 'face-name-input';
    const errorEl = h('p', { class: 'form-error', role: 'alert' });
    const saveBtn = h(
      'button',
      { class: 'btn btn-primary', type: 'submit', form: 'face-name-form' },
      current ? 'Renombrar' : 'Poner nombre'
    );
    const form = h(
      'form',
      {
        id: 'face-name-form',
        class: 'field',
        onsubmit: async (event) => {
          event.preventDefault();
          const name = input.value.trim();
          if (!name) {
            errorEl.textContent = 'Escribe un nombre.';
            return;
          }
          if (current && name.toLowerCase() === current.toLowerCase()) {
            entry.close();
            return;
          }
          saveBtn.disabled = true;
          try {
            if (current) {
              await api('/api/faces/person', {
                method: 'PUT',
                body: { from: current, to: name },
              });
            } else {
              await api('/api/faces/cluster', {
                method: 'PUT',
                body: { cluster: group.key, name },
              });
            }
            entry.close();
            await refreshFaces();
            await loadView();
            toast('Persona guardada.', 'success');
          } catch (error) {
            errorEl.textContent = error.message;
          } finally {
            saveBtn.disabled = false;
          }
        },
      },
      h('label', { for: 'face-name-input' }, 'Nombre de la persona'),
      input,
      errorEl
    );
    entry = openModal({
      title: current ? `Renombrar «${current}»` : 'Poner nombre al grupo',
      description: 'Si el nombre ya existe, los grupos se fusionan.',
      body: form,
      footer: [
        h(
          'button',
          { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() },
          'Cancelar'
        ),
        saveBtn,
      ],
    });
  }

  async function deletePerson(name) {
    const ok = await confirmDialog({
      title: `¿Quitar el nombre «${name}»?`,
      message: 'Sus caras volverán al grupo «Sin nombre». Las fotos no se tocan.',
      confirmLabel: 'Quitar nombre',
      danger: true,
    });
    if (!ok) return;
    try {
      await api(`/api/faces/person?name=${encodeURIComponent(name)}`, { method: 'DELETE' });
      await refreshFaces();
      await loadView();
      toast('Nombre eliminado.', 'success');
    } catch (error) {
      toast(error.message, 'error', 5200);
    }
  }

  async function startFaceDetection() {
    if (state.faceDetection.running) return;
    state.faceDetection.running = true;
    state.faceDetection.progress = '';
    const controller = new AbortController();
    state.faceDetection.controller = controller;
    updateHeader();
    updateHeaderActions();
    let finished = false;
    let detected = 0;
    try {
      const response = await fetch('/api/faces/detect', {
        method: 'POST',
        signal: controller.signal,
      });
      if (!response.ok) {
        const text = await response.text().catch(() => '');
        let message = `Error ${response.status}`;
        try {
          const parsed = JSON.parse(text);
          if (parsed && parsed.error) message = parsed.error;
        } catch {
          if (text.trim()) message = text.trim().slice(0, 300);
        }
        throw new Error(message);
      }
      const reader = response.body.getReader();
      const decoder = new TextDecoder();
      let buffer = '';
      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let newline;
        while ((newline = buffer.indexOf('\n')) >= 0) {
          const line = buffer.slice(0, newline).trim();
          buffer = buffer.slice(newline + 1);
          if (!line) continue;
          let event;
          try {
            event = JSON.parse(line);
          } catch {
            continue;
          }
          if (typeof event.progress === 'number') {
            state.faceDetection.progress = `${event.done}/${event.total}`;
            updateHeader();
            updateHeaderActions();
          } else if (event.finished) {
            finished = true;
            detected = Number(event.detected) || 0;
          } else if (event.error && !event.path) {
            toast(event.error, 'error', 5200);
          }
        }
      }
    } catch (error) {
      if (!(error && error.name === 'AbortError')) toast(error.message, 'error', 5200);
    } finally {
      state.faceDetection.running = false;
      state.faceDetection.controller = null;
      state.faceDetection.progress = '';
      try {
        state.faces = await api('/api/faces');
      } catch {
        // Sin conexión: se conserva el resumen anterior.
      }
      renderSidebar();
      updateHeader();
      updateHeaderActions();
      if (state.view.kind === 'faces') renderFacesOverview();
      if (finished && detected > 0) toast('Análisis de rostros completado.', 'success');
    }
  }

  async function cancelFaceDetection() {
    if (state.faceDetection.controller) state.faceDetection.controller.abort();
    try {
      await api('/api/faces/detect', { method: 'DELETE' });
    } catch {
      // El análisis pudo terminar justo antes de cancelar.
    }
  }

  // -------------------------------------------------------------------------
  // Buscador global
  // -------------------------------------------------------------------------

  let searchSeq = 0;
  let searchTimer = 0;
  let searchPhotos = [];

  function hideSearchResults() {
    searchResults.classList.add('hidden');
    clear(searchResults);
  }

  function searchItem(iconName, label, detail, action) {
    return h(
      'button',
      { class: 'search-item', type: 'button', role: 'option', onclick: action },
      icon(iconName),
      h('span', {}, label),
      detail ? h('span', { class: 'search-item-detail' }, detail) : null
    );
  }

  async function runSearch(query) {
    const token = ++searchSeq;
    const value = query.trim();
    if (value.length < 2) {
      hideSearchResults();
      return;
    }
    try {
      const data = await api(`/api/search?q=${encodeURIComponent(value)}`);
      if (token !== searchSeq || searchInput.value.trim() !== value) return;
      renderSearchResults(data);
    } catch {
      if (token === searchSeq) hideSearchResults();
    }
  }

  function renderSearchResults(data) {
    clear(searchResults);
    searchPhotos = data.photos || [];
    const photos = searchPhotos.slice(0, 8);
    const tags = data.tags || [];
    const people = data.people || [];
    const albums = data.albums || [];
    const folders = data.folders || [];
    if (
      !photos.length &&
      !tags.length &&
      !people.length &&
      !albums.length &&
      !folders.length
    ) {
      searchResults.appendChild(h('div', { class: 'search-empty' }, 'Sin resultados'));
      searchResults.classList.remove('hidden');
      return;
    }
    const group = (title, node) => {
      searchResults.appendChild(h('div', { class: 'search-group-title' }, title));
      searchResults.appendChild(node);
    };
    if (photos.length) {
      const grid = h('div', { class: 'search-photos' });
      photos.forEach((photo, index) => {
        grid.appendChild(
          h(
            'button',
            {
              class: 'search-photo',
              type: 'button',
              title: photo.filename,
              onclick: () => {
                hideSearchResults();
                openLightboxItems(searchPhotos, index);
              },
            },
            h('img', {
              src: thumbUrl(photo, 160),
              alt: photo.filename,
              loading: 'lazy',
              decoding: 'async',
            })
          )
        );
      });
      group(`Fotos (${searchPhotos.length})`, grid);
    }
    if (tags.length) {
      const list = h('div', { class: 'search-list' });
      for (const tag of tags) {
        list.appendChild(
          searchItem('tag', tag, '', () => {
            hideSearchResults();
            navigate({ kind: 'tag', tag });
          })
        );
      }
      group('Etiquetas', list);
    }
    if (people.length) {
      const list = h('div', { class: 'search-list' });
      for (const person of people) {
        list.appendChild(
          searchItem('face', person, '', () => {
            hideSearchResults();
            navigate({ kind: 'face', person });
          })
        );
      }
      group('Personas', list);
    }
    if (albums.length) {
      const list = h('div', { class: 'search-list' });
      for (const album of albums) {
        list.appendChild(
          searchItem('album', album.name, '', () => {
            hideSearchResults();
            navigate({ kind: 'album', album_id: album.id });
          })
        );
      }
      group('Álbumes', list);
    }
    if (folders.length) {
      const list = h('div', { class: 'search-list' });
      for (const folder of folders) {
        list.appendChild(
          searchItem('folder', folderName(folder), folder, () => {
            hideSearchResults();
            navigate({ kind: 'folder', path: folder });
          })
        );
      }
      group('Carpetas', list);
    }
    searchResults.classList.remove('hidden');
  }

  function renderAlbumsOverview() {
    missingSection.classList.add('hidden');
    teardownThumbObserver();
    clear(gallery);
    galleryMore = null;
    state.gridSections = [];
    state.sectionByKey = new Map();
    if (state.albums.length === 0) {
      renderEmpty('normal', '');
      return;
    }
    emptyState.classList.add('hidden');
    const grid = h('div', { class: 'album-grid' });
    for (const album of state.albums) grid.appendChild(createAlbumCard(album));
    gallery.appendChild(grid);
  }

  function groupKeyFor(photo) {
    return /^\d{4}-\d{2}-\d{2}$/.test(photo.date || '') ? photo.date : 'unknown';
  }

  function compareNames(a, b) {
    const byName = String(a.filename).localeCompare(String(b.filename), 'es', {
      numeric: true,
      sensitivity: 'base',
    });
    if (byName !== 0) return byName;
    return String(a.path).localeCompare(String(b.path));
  }

  function compareByDate(a, b) {
    if (b.taken_at !== a.taken_at) return b.taken_at - a.taken_at;
    return compareNames(a, b);
  }

  // El orden elegido en Ajustes se aplica a la vez a los lotes del escaneo
  // progresivo y a las listas ya cargadas.
  function comparePhotos(a, b) {
    switch (state.sortOrder) {
      case 'date_asc':
        if (a.taken_at !== b.taken_at) return a.taken_at - b.taken_at;
        return compareNames(a, b);
      case 'name_asc':
        return compareNames(a, b);
      case 'name_desc':
        return -compareNames(a, b);
      case 'size_desc':
        return (Number(b.size_bytes) || 0) - (Number(a.size_bytes) || 0) || compareByDate(a, b);
      default:
        return compareByDate(a, b);
    }
  }

  function mergePhotoLists(first, second) {
    const merged = [];
    let i = 0;
    let j = 0;
    while (i < first.length && j < second.length) {
      if (comparePhotos(first[i], second[j]) <= 0) merged.push(first[i++]);
      else merged.push(second[j++]);
    }
    while (i < first.length) merged.push(first[i++]);
    while (j < second.length) merged.push(second[j++]);
    return merged;
  }

  function sectionKeyBefore(a, b) {
    if (a === b) return false;
    if (a === 'unknown') return false;
    if (b === 'unknown') return true;
    if (state.sortOrder === 'date_asc') return a < b;
    return a > b;
  }

  function createDateSection(key) {
    const section = h('section', { class: key === null ? 'album-section' : 'date-section' });
    if (key !== null) {
      section.appendChild(
        h(
          'div',
          { class: 'date-header' },
          h('h2', { class: 'date-title' }, formatDateHeading(key)),
          h('span', { class: 'date-count' }, mediaCountText(0))
        )
      );
    }
    return { key, section, photos: [], cards: new Map() };
  }

  function insertSectionSorted(entry) {
    let index = state.gridSections.length;
    for (let i = 0; i < state.gridSections.length; i += 1) {
      if (sectionKeyBefore(entry.key, state.gridSections[i].key)) {
        index = i;
        break;
      }
    }
    if (index >= state.gridSections.length) {
      if (galleryMore && galleryMore.parentNode === gallery) gallery.insertBefore(entry.section, galleryMore);
      else gallery.appendChild(entry.section);
      state.gridSections.push(entry);
    } else {
      gallery.insertBefore(entry.section, state.gridSections[index].section);
      state.gridSections.splice(index, 0, entry);
    }
    state.sectionByKey.set(entry.key, entry);
  }

  function updateSectionCount(entry) {
    if (entry.key === null) return;
    const countEl = entry.section.querySelector('.date-count');
    if (countEl) countEl.textContent = mediaCountText(entry.photos.length);
  }

  function ensureStreamGallery() {
    if (state.streamStarted) return;
    state.streamStarted = true;
    showLoading(false);
    emptyState.classList.add('hidden');
    teardownThumbObserver();
    state.thumbsPaused = false;
    clear(gallery);
    state.gridSections = [];
    state.sectionByKey = new Map();
    state.groupTotals = new Map();
    state.renderLimit = 0;
    galleryMore = h('div', { class: 'gallery-more hidden' });
    gallery.appendChild(galleryMore);
    updateViewModeUI();
    ensureThumbObserver();
  }

  function appendStreamPhotos(photos) {
    const incoming = photos.filter((photo) => !state.photoByPath.has(photo.path));
    if (incoming.length === 0) return;
    ensureStreamGallery();

    const groups = new Map();
    for (const photo of incoming) {
      const key = groupKeyFor(photo);
      const list = groups.get(key);
      if (list) list.push(photo);
      else groups.set(key, [photo]);
    }

    const newCards = [];
    for (const [key, list] of groups) {
      list.sort(comparePhotos);
      let entry = state.sectionByKey.get(key);
      if (!entry) {
        entry = createDateSection(key);
        insertSectionSorted(entry);
      }
      for (const photo of list) {
        const card = createPhotoCard(photo);
        entry.cards.set(photo.path, card);
        newCards.push(card);
      }
      entry.photos = mergePhotoLists(entry.photos, list);
      updateSectionCount(entry);
      layoutSection(entry);
    }

    state.photos = mergePhotoLists(state.photos, normalizeViewForSort(incoming));
    for (const photo of incoming) state.photoByPath.set(photo.path, photo);
    state.renderLimit = state.photos.length;
    observeCardThumbs(newCards);
    updateMoreIndicator();
    updateHeader();
    updateHeaderActions();
  }

  // Procesa los eventos del escaneo progresivo: la lista cacheada se pinta
  // al instante y la verificación del disco solo envía diferencias.
  function applyStreamEvent(event) {
    if (event.removed) {
      removeStreamPhotos(event.removed);
      return;
    }
    if (event.cached) {
      state.verifying = true;
      appendStreamPhotos(event.photos);
      return;
    }
    if (event.updated) updateStreamPhotos(event.photos);
  }

  function updateStreamPhotos(photos) {
    if (!photos || photos.length === 0) return;
    const replaced = photos
      .filter((photo) => state.photoByPath.has(photo.path))
      .map((photo) => photo.path);
    if (replaced.length > 0) removeStreamPhotos(replaced);
    appendStreamPhotos(photos);
  }

  function removeStreamPhotos(paths) {
    if (!paths || paths.length === 0) return;
    const removing = new Set(paths);
    const dirty = new Set();
    for (const path of removing) {
      const photo = state.photoByPath.get(path);
      if (!photo) continue;
      state.photoByPath.delete(path);
      const key = state.view.kind === 'album' ? null : groupKeyFor(photo);
      const entry = state.sectionByKey.get(key);
      if (!entry) continue;
      const card = entry.cards.get(path);
      if (card) card.remove();
      entry.cards.delete(path);
      entry.photos = entry.photos.filter((item) => item.path !== path);
      dirty.add(entry);
    }
    state.photos = state.photos.filter((photo) => !removing.has(photo.path));
    state.renderLimit = state.photos.length;
    for (const entry of dirty) {
      if (entry.photos.length === 0) {
        entry.section.remove();
        state.gridSections = state.gridSections.filter((item) => item !== entry);
        state.sectionByKey.delete(entry.key);
      } else {
        updateSectionCount(entry);
        layoutSection(entry);
      }
    }
    updateMoreIndicator();
    updateHeader();
    updateHeaderActions();
  }

  function finishStreamView(result) {
    state.streaming = false;
    state.streamDone = true;
    state.verifying = false;
    state.scanWarnings = result.warnings || [];
    showLoading(false);
    renderBanners();
    if (state.photos.length === 0) {
      renderEmpty('normal', '');
      return;
    }
    emptyState.classList.add('hidden');
    updateMoreIndicator();
    updateHeader();
    updateHeaderActions();
    updateSelectionUI();
  }

  function teardownThumbObserver() {
    if (thumbObserver) {
      thumbObserver.disconnect();
      thumbObserver = null;
    }
  }

  function loadCardThumb(img) {
    if (!img || state.thumbsPaused) return;
    if (img.classList.contains('loaded') || img.closest('.card-broken')) return;
    if (!img.getAttribute('src')) {
      const src = img.dataset.thumbSrc;
      if (src) img.src = src;
    }
  }

  function observePendingThumbs() {
    if (!gallery) return;
    for (const img of gallery.querySelectorAll('.photo-card img[data-thumb-src]')) {
      if (img.classList.contains('loaded') || img.closest('.card-broken')) continue;
      if (img.dataset.thumbObserved === '1') continue;
      img.dataset.thumbObserved = '1';
      if (thumbObserver) thumbObserver.observe(img);
      else loadCardThumb(img);
    }
  }

  function ensureThumbObserver() {
    if (thumbObserver) thumbObserver.disconnect();
    if (!('IntersectionObserver' in window)) {
      thumbObserver = null;
      observePendingThumbs();
      return;
    }
    thumbObserver = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (!entry.isIntersecting) continue;
          const img = entry.target;
          thumbObserver?.unobserve(img);
          if (!state.thumbsPaused) loadCardThumb(img);
        }
      },
      { root: mainEl, rootMargin: '600px 0px', threshold: 0.01 }
    );
    observePendingThumbs();
  }

  function pauseCardThumbs() {
    if (state.thumbsPaused) return;
    state.thumbsPaused = true;
    teardownThumbObserver();
    for (const img of gallery.querySelectorAll('.photo-card img')) {
      if (img.classList.contains('loaded')) continue;
      delete img.dataset.thumbObserved;
      if (img.getAttribute('src')) img.removeAttribute('src');
    }
  }

  function resumeCardThumbs() {
    if (!state.thumbsPaused) return;
    state.thumbsPaused = false;
    for (const img of gallery.querySelectorAll('.photo-card img[data-thumb-src]')) {
      if (img.classList.contains('loaded') || img.closest('.card-broken')) continue;
      delete img.dataset.thumbObserved;
    }
    if (!thumbObserver) ensureThumbObserver();
    else observePendingThumbs();
  }

  function observeCardThumbs(cards) {
    for (const card of cards) {
      const img = card.querySelector('img[data-thumb-src]');
      if (!img) continue;
      if (img.classList.contains('loaded') || img.closest('.card-broken')) continue;
      if (img.dataset.thumbObserved === '1') continue;
      img.dataset.thumbObserved = '1';
      if (thumbObserver) thumbObserver.observe(img);
      else loadCardThumb(img);
    }
  }

  function appendPhotoBatch(start, end) {
    const grouped = state.view.kind !== 'album';
    const dirty = new Set();
    const newCards = [];
    for (let i = start; i < end; i += 1) {
      const photo = state.photos[i];
      if (!photo) continue;
      const key = grouped ? groupKeyFor(photo) : null;
      let entry = state.sectionByKey.get(key);
      if (!entry) {
        entry = createDateSection(key);
        if (galleryMore && galleryMore.parentNode === gallery) gallery.insertBefore(entry.section, galleryMore);
        else gallery.appendChild(entry.section);
        state.gridSections.push(entry);
        state.sectionByKey.set(key, entry);
      }
      const card = createPhotoCard(photo);
      entry.photos.push(photo);
      entry.cards.set(photo.path, card);
      newCards.push(card);
      dirty.add(entry);
    }
    state.renderLimit = end;
    // Solo se recalcula la maquetación de las secciones que han cambiado.
    for (const entry of dirty) {
      if (entry.key !== null) {
        const countEl = entry.section.querySelector('.date-count');
        if (countEl) countEl.textContent = mediaCountText(state.groupTotals.get(entry.key) || entry.photos.length);
      }
      layoutSection(entry);
    }
    observeCardThumbs(newCards);
    scheduleTimeline();
  }

  function updateMoreIndicator() {
    if (!galleryMore) return;
    clear(galleryMore);
    if (state.streaming) {
      galleryMore.classList.remove('hidden');
      galleryMore.appendChild(
        h(
          'span',
          { class: 'gallery-more-text' },
          state.verifying
            ? 'Verificando cambios en la carpeta…'
            : `Cargando… ${mediaCountText(state.photos.length)} mostrados`
        )
      );
      return;
    }
    const remaining = state.photos.length - state.renderLimit;
    if (remaining <= 0) {
      galleryMore.classList.add('hidden');
      return;
    }
    galleryMore.classList.remove('hidden');
    appendChildren(galleryMore, [
      h('span', { class: 'gallery-more-text' }, `Mostrando ${state.renderLimit} de ${state.photos.length} elementos`),
      h(
        'button',
        {
          class: 'btn btn-glass gallery-more-btn',
          type: 'button',
          onclick: () => renderMorePhotos(),
        },
        `Mostrar ${Math.min(RENDER_BATCH, remaining)} más`
      ),
    ]);
  }

  function renderMorePhotos() {
    if (state.streaming || state.renderLimit >= state.photos.length) return;
    const start = state.renderLimit;
    const end = Math.min(start + RENDER_BATCH, state.photos.length);
    appendPhotoBatch(start, end);
    updateMoreIndicator();
  }

  function maybeAutoFillGallery() {
    if (state.streaming || !galleryMore || state.renderLimit >= state.photos.length) return;
    let guard = 0;
    while (guard < 100 && state.renderLimit < state.photos.length && mainEl.scrollHeight <= mainEl.clientHeight + 500) {
      renderMorePhotos();
      guard += 1;
    }
  }

  // -------------------------------------------------------------------------
  // Línea de tiempo de la cuadrícula
  // -------------------------------------------------------------------------

  const MONTH_SHORT = ['ene', 'feb', 'mar', 'abr', 'may', 'jun', 'jul', 'ago', 'sep', 'oct', 'nov', 'dic'];
  let timelineFrame = 0;
  let timelineScrollFrame = 0;
  let timelineEntries = [];

  function scheduleTimeline() {
    if (timelineFrame) return;
    timelineFrame = requestAnimationFrame(() => {
      timelineFrame = 0;
      renderTimeline();
    });
  }

  function renderTimeline() {
    clear(timelineScrubber);
    timelineEntries = [];
    const noTimeline = new Set(['album', 'faces', 'face', 'face-group', 'tags', 'search']);
    const dated = state.gridSections.filter(
      (entry) => entry.key && /^\d{4}-\d{2}-\d{2}$/.test(entry.key)
    );
    if (noTimeline.has(state.view.kind) || dated.length <= 1) {
      timelineScrubber.classList.add('hidden');
      return;
    }
    const years = new Set(dated.map((entry) => entry.key.slice(0, 4)));
    const useMonths = years.size <= 2;
    const periods = new Map();
    for (const entry of dated) {
      const period = useMonths ? entry.key.slice(0, 7) : entry.key.slice(0, 4);
      if (!periods.has(period)) periods.set(period, entry);
    }
    for (const [period, entry] of periods) {
      const label = useMonths
        ? `${MONTH_SHORT[Number(period.slice(5, 7)) - 1]} ${period.slice(2, 4)}`
        : period;
      const tick = h(
        'button',
        {
          class: 'timeline-tick',
          type: 'button',
          title: formatDateHeading(entry.key),
          onclick: () => entry.section.scrollIntoView({ behavior: 'smooth', block: 'start' }),
        },
        label
      );
      timelineEntries.push({ entry, tick });
      timelineScrubber.appendChild(tick);
    }
    timelineScrubber.classList.remove('hidden');
  }

  function renderContent() {
    if (state.view.kind === 'albums') {
      renderAlbumsOverview();
      return;
    }
    if (state.missing.length > 0) renderMissing();
    else missingSection.classList.add('hidden');

    if (state.photos.length === 0) {
      renderEmpty('normal', '');
      return;
    }

    emptyState.classList.add('hidden');
    teardownThumbObserver();
    state.thumbsPaused = false;
    clear(gallery);
    state.gridSections = [];
    state.sectionByKey = new Map();
    state.groupTotals = new Map();
    state.renderLimit = 0;
    galleryMore = h('div', { class: 'gallery-more hidden' });
    gallery.appendChild(galleryMore);
    updateViewModeUI();

    // Los álbumes muestran una colección plana, sin agrupar por fecha.
    const groupedByDate = state.view.kind !== 'album';
    if (groupedByDate) {
      for (const photo of state.photos) {
        const key = groupKeyFor(photo);
        state.groupTotals.set(key, (state.groupTotals.get(key) || 0) + 1);
      }
    } else {
      state.groupTotals.set(null, state.photos.length);
    }

    ensureThumbObserver();
    appendPhotoBatch(0, Math.min(RENDER_BATCH, state.photos.length));
    updateMoreIndicator();
    updateSelectionUI();
    maybeAutoFillGallery();
    scheduleTimeline();
  }

  function parseYMD(value) {
    const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value || '');
    if (!match) return null;
    return new Date(Number(match[1]), Number(match[2]) - 1, Number(match[3]));
  }

  function formatDateHeading(key) {
    if (key === 'unknown') return 'Sin fecha';
    const date = parseYMD(key);
    if (!date) return key;
    const now = new Date();
    const today = new Date(now.getFullYear(), now.getMonth(), now.getDate());
    const diff = Math.round((today - date) / 86400000);
    const long = new Intl.DateTimeFormat('es-ES', {
      weekday: 'long',
      day: 'numeric',
      month: 'long',
      year: 'numeric',
    }).format(date);
    if (diff === 0) return `Hoy · ${long}`;
    if (diff === 1) return `Ayer · ${long}`;
    return long;
  }

  function formatVideoDuration(seconds) {
    if (!seconds || !Number.isFinite(seconds) || seconds < 0) return null;
    const total = Math.round(seconds);
    if (total < 60) return `${total}s`;
    const minutes = Math.floor(total / 60);
    const rest = total % 60;
    return `${minutes}:${String(rest).padStart(2, '0')}`;
  }

  // Único par de botones de giro visible (el de la tarjeta bajo el puntero).
  let activeRotateControls = null;

  function hideCardRotateControls() {
    if (!activeRotateControls) return;
    activeRotateControls.left.remove();
    activeRotateControls.right.remove();
    activeRotateControls = null;
  }

  function createPhotoCard(photo) {
    const isVideo = photo.kind === 'video';
    // La miniatura se solicita únicamente cuando la tarjeta está cerca del
    // área visible (ver observePendingThumbs). Así una carpeta con miles de
    // fotos no bloquea la cola de red del visor.
    const img = h('img', {
      alt: photo.filename,
      decoding: 'async',
      draggable: false,
      dataset: { thumbSrc: thumbUrl(photo) },
    });
    img.addEventListener('load', () => {
      img.classList.add('loaded');
      img.closest('.photo-card')?.classList.remove('card-broken');
    });
    img.addEventListener('error', () => {
      if (state.thumbsPaused || !img.getAttribute('src')) return;
      img.closest('.photo-card')?.classList.add('card-broken');
    });

    const checkBtn = h(
      'button',
      {
        class: 'card-check',
        type: 'button',
        'aria-label': `Seleccionar ${photo.filename}`,
        'aria-pressed': 'false',
        title: 'Seleccionar',
        onclick: (event) => {
          event.stopPropagation();
          toggleSelect(photo.path);
        },
      },
      icon('check')
    );

    const metaDate = /^\d{4}-\d{2}-\d{2}$/.test(photo.date || '') ? photo.date : 'Sin fecha';
    const metaParts = [];
    if (!isVideo) metaParts.push(`${photo.width}×${photo.height}`);
    metaParts.push(formatBytes(photo.size_bytes));
    if (isVideo && photo.duration_ms) {
      const duration = formatVideoDuration(photo.duration_ms / 1000);
      if (duration) metaParts.push(duration);
    }
    metaParts.push(metaDate);
    const meta = h(
      'div',
      { class: 'photo-meta' },
      h('div', { class: 'photo-meta-name', title: photo.filename }, photo.filename),
      h(
        'div',
        { class: 'photo-meta-detail' },
        metaParts.join(' · ')
      )
    );

    const card = h(
      'article',
      {
        class: `photo-card${isVideo ? ' is-video' : ''}`,
        tabindex: 0,
        role: 'button',
        'aria-label': isVideo ? `${photo.filename} (vídeo)` : photo.filename,
        dataset: { path: photo.path },
        onclick: (event) => {
          if (state.selecting || event.ctrlKey || event.metaKey) {
            toggleSelect(photo.path);
          } else {
            openLightbox(photo.path);
          }
        },
        onkeydown: (event) => {
          if (event.target !== card) return;
          if (event.key === 'Enter') {
            event.preventDefault();
            if (state.selecting) toggleSelect(photo.path);
            else openLightbox(photo.path);
          } else if (event.key === ' ') {
            // El espacio selecciona, como en el resto de la cuadrícula.
            event.preventDefault();
            toggleSelect(photo.path);
          }
        },
      },
      img,
      meta,
      checkBtn
    );
    if (isVideo) {
      const durationText = photo.duration_ms ? formatVideoDuration(photo.duration_ms / 1000) : null;
      card.appendChild(
        h(
          'div',
          { class: 'video-badge' },
          icon('play'),
          durationText ? h('span', { class: 'video-duration' }, durationText) : null
        )
      );
    } else if (ROTATABLE_FORMATS.has(String(photo.format || '').toLowerCase())) {
      // Los controles se crean solo mientras el puntero está sobre la tarjeta:
      // miles de botones ocultos a la vez bloquean el render de WebKit.
      card.addEventListener('pointerenter', (event) => {
        if (event.pointerType === 'touch' || state.selecting) return;
        if (activeRotateControls && activeRotateControls.card === card) return;
        // Solo puede existir un par de botones en toda la galería.
        hideCardRotateControls();
        const rotateLeft = h('button', {
          class: 'card-rotate card-rotate-left',
          type: 'button',
          title: 'Girar a la izquierda',
          'aria-label': `Girar ${photo.filename} a la izquierda`,
        }, icon('rotate-left'));
        const rotateRight = h('button', {
          class: 'card-rotate card-rotate-right',
          type: 'button',
          title: 'Girar a la derecha',
          'aria-label': `Girar ${photo.filename} a la derecha`,
        }, icon('rotate-right'));
        const rotate = (clockwise, ...buttons) =>
          rotateCardPhoto(photo, clockwise, ...buttons);
        rotateLeft.addEventListener('click', (event) => {
          event.stopPropagation();
          rotate(false, rotateLeft, rotateRight);
        });
        rotateRight.addEventListener('click', (event) => {
          event.stopPropagation();
          rotate(true, rotateLeft, rotateRight);
        });
        card.appendChild(rotateLeft);
        card.appendChild(rotateRight);
        activeRotateControls = { card, left: rotateLeft, right: rotateRight };
      });
      card.addEventListener('pointerleave', () => {
        if (activeRotateControls && activeRotateControls.card === card) hideCardRotateControls();
      });
    }
    const marks = marksBadge(photo.path);
    if (marks) card.appendChild(marks);
    return card;
  }

  function clampAspect(value) {
    const num = Number(value);
    if (!Number.isFinite(num) || num <= 0) return 1;
    return Math.min(6, Math.max(0.25, num));
  }

  function layoutCollectionSection(entry) {
    const { section, photos, cards } = entry;
    for (const row of Array.from(section.querySelectorAll('.photo-row, .photo-collection'))) row.remove();
    const collection = h('div', { class: 'photo-collection' });
    for (const photo of photos) {
      const card = cards.get(photo.path);
      if (!card) continue;
      card.style.height = '';
      card.style.width = '';
      collection.appendChild(card);
    }
    section.appendChild(collection);
  }

  function layoutMetrics() {
    const width = gallery.clientWidth;
    if (!width) return null;
    const narrow = width < 520;
    const targetH = narrow
      ? Math.max(120, Math.min(190, width / 2.6))
      : Math.max(165, Math.min(255, width / 5.2));
    return { width, narrow, targetH, maxRowH: targetH * (narrow ? 1.45 : 1.55) };
  }

  function layoutJustifiedSection(entry, metrics) {
    const { width, targetH, maxRowH } = metrics;
    const { section, photos, cards } = entry;
    for (const row of Array.from(section.querySelectorAll('.photo-row, .photo-collection'))) row.remove();
    let index = 0;
    while (index < photos.length) {
      const rowPhotos = [];
      let sumAR = 0;
      while (index < photos.length) {
        const photo = photos[index];
        rowPhotos.push(photo);
        sumAR += clampAspect(photo.aspect_ratio);
        index += 1;
        if (sumAR * targetH + GRID_GAP * (rowPhotos.length - 1) >= width) break;
      }
      const isLast = index >= photos.length;
      let rowH;
      if (isLast) {
        rowH = targetH;
      } else {
        rowH = (width - GRID_GAP * (rowPhotos.length - 1)) / sumAR;
        rowH = Math.min(rowH, maxRowH);
      }
      let widths = rowPhotos.map((photo) => clampAspect(photo.aspect_ratio) * rowH);
      let sumW = widths.reduce((acc, value) => acc + value, 0);
      const totalGaps = GRID_GAP * (rowPhotos.length - 1);
      if (sumW + totalGaps > width + 0.5) {
        const scale = (width - totalGaps) / sumW;
        widths = widths.map((value) => value * scale);
        rowH *= scale;
        sumW = widths.reduce((acc, value) => acc + value, 0);
      } else if (!isLast) {
        const used = widths.slice(0, -1).reduce((acc, value) => acc + value, 0) + totalGaps;
        widths[widths.length - 1] = Math.max(24, width - used);
      }

      const rowEl = h('div', { class: 'photo-row' });
      // Permite que WebKit omita el dibujo de filas fuera de pantalla.
      rowEl.style.setProperty('contain-intrinsic-size', `auto ${rowH.toFixed(2)}px`);
      rowPhotos.forEach((photo, i) => {
        const card = cards.get(photo.path);
        if (!card) return;
        card.style.height = `${rowH.toFixed(2)}px`;
        card.style.width = `${widths[i].toFixed(2)}px`;
        rowEl.appendChild(card);
      });
      section.appendChild(rowEl);
    }
  }

  function layoutSection(entry) {
    if (state.viewMode !== 'justified') {
      layoutCollectionSection(entry);
    } else {
      const metrics = layoutMetrics();
      if (metrics) layoutJustifiedSection(entry, metrics);
    }
    scheduleTimeline();
  }

  function layoutGallery() {
    if (state.gridSections.length === 0) return;
    if (state.viewMode !== 'justified') {
      for (const entry of state.gridSections) layoutCollectionSection(entry);
      return;
    }
    const metrics = layoutMetrics();
    if (!metrics) return;
    for (const entry of state.gridSections) layoutJustifiedSection(entry, metrics);
  }

  let resizeFrame = 0;
  window.addEventListener('resize', () => {
    syncFaceOverlay();
    if (resizeFrame) cancelAnimationFrame(resizeFrame);
    resizeFrame = requestAnimationFrame(() => {
      resizeFrame = 0;
      layoutGallery();
      maybeAutoFillGallery();
    });
  });

  mainEl.addEventListener(
    'scroll',
    () => {
      if (state.streaming || loadMoreFrame || state.renderLimit >= state.photos.length) return;
      loadMoreFrame = requestAnimationFrame(() => {
        loadMoreFrame = 0;
        if (state.renderLimit >= state.photos.length) return;
        if (mainEl.scrollTop + mainEl.clientHeight >= mainEl.scrollHeight - 700) renderMorePhotos();
      });
    },
    { passive: true }
  );

  function renderMissing() {
    missingSection.classList.remove('hidden');
    clear(missingList);
    for (const item of state.missing) {
      const removeBtn = h(
        'button',
        { class: 'btn btn-glass missing-remove', type: 'button' },
        'Quitar del álbum'
      );
      removeBtn.addEventListener('click', async () => {
        if (state.view.kind !== 'album' || removeBtn.disabled) return;
        removeBtn.disabled = true;
        try {
          await api(`/api/albums/${encodeURIComponent(state.view.album_id)}/items`, {
            method: 'DELETE',
            body: { items: [{ path: item.path, folder: item.folder }] },
          });
          toast('Referencia quitada del álbum. El archivo no se ha tocado.', 'success');
          await refreshAlbums();
          await loadView();
        } catch (error) {
          removeBtn.disabled = false;
          toast(error.message, 'error');
        }
      });
      missingList.appendChild(
        h(
          'div',
          { class: 'missing-card' },
          h('div', { class: 'missing-icon' }, icon('alert')),
          h(
            'div',
            { class: 'missing-info' },
            h('div', { class: 'missing-name', title: item.path }, basename(item.path)),
            h('div', { class: 'missing-reason' }, item.message || 'ruta no disponible'),
            h('div', { class: 'missing-path', title: item.path }, item.path),
            removeBtn
          )
        )
      );
    }
  }

  // -------------------------------------------------------------------------
  // Selección múltiple
  // -------------------------------------------------------------------------

  function clearSelectionState() {
    state.selection.clear();
    state.selecting = false;
  }

  function exitSelection() {
    clearSelectionState();
    updateSelectionUI();
    updateHeaderActions();
  }

  function toggleSelect(path) {
    if (!state.selecting) state.selecting = true;
    if (state.selection.has(path)) state.selection.delete(path);
    else state.selection.add(path);
    updateSelectionUI();
    updateHeaderActions();
  }

  function updateSelectionUI() {
    const count = state.selection.size;
    document.body.classList.toggle('selection-active', state.selecting);
    selectionBar.classList.toggle('hidden', !state.selecting);
    selectionCount.textContent = `${count} ${count === 1 ? 'seleccionada' : 'seleccionadas'}`;
    selectionAddAlbum.disabled = count === 0;
    selectionTrash.disabled = count === 0;
    selectionSendPerson.classList.toggle('hidden', state.view.kind !== 'face-group');
    selectionSendPerson.disabled = count === 0;
    selectionTag.disabled = count === 0;
    selectionStars.disabled = count === 0;
    selectionRotateLeft.disabled = count === 0;
    selectionRotateRight.disabled = count === 0;
    selectionRemoveAlbum.classList.toggle('hidden', state.view.kind !== 'album');
    selectionRemoveAlbum.disabled = count === 0;
    const selectLabel = selectModeBtn.querySelector('span');
    if (selectLabel) selectLabel.textContent = state.selecting ? 'Cancelar selección' : 'Seleccionar';

    for (const card of gallery.querySelectorAll('.photo-card')) {
      const selected = state.selection.has(card.dataset.path);
      card.classList.toggle('selected', selected);
      const check = card.querySelector('.card-check');
      if (check) check.setAttribute('aria-pressed', selected ? 'true' : 'false');
    }
  }

  // -------------------------------------------------------------------------
  // Acciones en lote de la selección
  // -------------------------------------------------------------------------

  async function applyBatchMarks(extra) {
    const paths = [...state.selection];
    if (paths.length === 0) return;
    const response = await api('/api/marks/batch', {
      method: 'POST',
      body: { paths, ...extra },
    });
    for (const [path, mark] of Object.entries(response.marks || {})) {
      if (mark) state.marks.set(path, mark);
      else state.marks.delete(path);
      refreshMarkUi(path);
    }
    state.knownTags = response.known_tags || state.knownTags;
    if (state.view.kind === 'favorites') scheduleWatchRefresh();
  }

  function openBatchTagModal() {
    if (state.selection.size === 0) return;
    let entry = null;
    const formId = 'batch-tag-form';
    const input = h('input', {
      class: 'input',
      type: 'text',
      maxlength: 40,
      placeholder: 'Etiqueta',
      autofocus: true,
    });
    input.id = `${formId}-input`;
    const errorEl = h('p', { class: 'form-error', role: 'alert' });
    const submit = async (remove) => {
      const value = input.value.trim();
      if (!value) {
        errorEl.textContent = 'Escribe una etiqueta.';
        return;
      }
      try {
        await applyBatchMarks(
          remove ? { remove_tags: [value] } : { add_tags: [value] }
        );
        entry.close();
        toast(remove ? 'Etiqueta quitada.' : 'Etiqueta añadida.', 'success');
      } catch (error) {
        errorEl.textContent = error.message;
      }
    };
    const form = h(
      'form',
      {
        id: formId,
        class: 'field',
        onsubmit: (event) => {
          event.preventDefault();
          submit(false);
        },
      },
      h('label', { for: input.id }, 'Etiqueta para la selección'),
      input,
      errorEl
    );
    entry = openModal({
      title: 'Etiquetar selección',
      description: `${state.selection.size} ${state.selection.size === 1 ? 'elemento' : 'elementos'}`,
      body: form,
      footer: [
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => submit(true) }, 'Quitar etiqueta'),
        h('button', { class: 'btn btn-primary', type: 'submit', form: formId }, 'Añadir etiqueta'),
      ],
    });
  }

  function openBatchStarsModal() {
    if (state.selection.size === 0) return;
    let entry = null;
    const apply = async (value) => {
      try {
        await applyBatchMarks({ rating: value });
        entry.close();
        toast(value ? `${value} ${value === 1 ? 'estrella aplicada' : 'estrellas aplicadas'}.` : 'Puntuación quitada.', 'success');
      } catch (error) {
        toast(error.message, 'error', 5200);
      }
    };
    const row = h('div', { class: 'mark-actions batch-stars' });
    for (let value = 1; value <= 5; value += 1) {
      row.appendChild(
        h(
          'button',
          {
            class: 'mark-star',
            type: 'button',
            title: `${value} ${value === 1 ? 'estrella' : 'estrellas'}`,
            onclick: () => apply(value),
          },
          icon('star')
        )
      );
    }
    entry = openModal({
      title: 'Puntuar selección',
      description: `${state.selection.size} ${state.selection.size === 1 ? 'elemento' : 'elementos'}`,
      body: row,
      footer: [
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => apply(0) }, 'Sin estrellas'),
      ],
    });
  }

  // Asigna a una persona las caras del grupo presentes en esas fotos.
  async function sendClusterPhotosTo(paths, name) {
    if (state.view.kind !== 'face-group' || paths.length === 0) return;
    try {
      const response = await api('/api/faces/cluster/photos', {
        method: 'PUT',
        body: { cluster: state.view.cluster, paths, name },
      });
      await refreshFaces();
      // El grupo puede dejar de existir tras mover sus caras: se vuelve al
      // resumen de Rostros para seguir desde ahí.
      navigate({ kind: 'faces' });
      toast(
        `${response.assigned} ${response.assigned === 1 ? 'cara enviada' : 'caras enviadas'} a «${name}».`,
        'success'
      );
    } catch (error) {
      toast(error.message, 'error', 5200);
    }
  }

  function openSendToPersonModal() {
    const paths = [...state.selection];
    if (paths.length === 0) return;
    let entry = null;
    const list = h('div', { class: 'search-list' });
    for (const person of state.faces.people || []) {
      list.appendChild(
        h(
          'button',
          {
            class: 'search-item',
            type: 'button',
            onclick: async () => {
              entry.close();
              await sendClusterPhotosTo(paths, person.name);
            },
          },
          icon('face'),
          h('span', {}, person.name)
        )
      );
    }
    if (!(state.faces.people || []).length) {
      list.appendChild(
        h('p', { class: 'settings-hint' }, 'Aún no hay personas con nombre: escribe uno abajo.')
      );
    }
    const formId = 'send-person-form';
    const input = h('input', {
      class: 'input',
      type: 'text',
      maxlength: 40,
      placeholder: 'Nombre nuevo o existente',
    });
    input.id = `${formId}-input`;
    const errorEl = h('p', { class: 'form-error', role: 'alert' });
    const form = h(
      'form',
      {
        id: formId,
        class: 'field',
        onsubmit: async (event) => {
          event.preventDefault();
          const name = input.value.trim();
          if (!name) {
            errorEl.textContent = 'Escribe un nombre.';
            return;
          }
          entry.close();
          await sendClusterPhotosTo(paths, name);
        },
      },
      h('label', { for: input.id }, 'Enviar a una persona'),
      list,
      input,
      errorEl
    );
    entry = openModal({
      title: 'Enviar a persona',
      description: `${paths.length} ${paths.length === 1 ? 'foto' : 'fotos'} del grupo`,
      body: form,
      footer: [
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
        h('button', { class: 'btn btn-primary', type: 'submit', form: formId }, 'Enviar'),
      ],
    });
  }

  async function rotateSelection(clockwise) {
    const photos = selectedPhotos().filter(
      (photo) =>
        photo.kind !== 'video' &&
        ROTATABLE_FORMATS.has(String(photo.format || '').toLowerCase())
    );
    if (photos.length === 0) {
      toast('No hay fotos que se puedan girar en la selección.', 'info');
      return;
    }
    selectionRotateLeft.disabled = true;
    selectionRotateRight.disabled = true;
    let done = 0;
    let failed = 0;
    for (const photo of photos) {
      try {
        await rotatePhoto(photo, clockwise);
        done += 1;
      } catch {
        failed += 1;
      }
    }
    toast(
      `Giradas ${done}${failed ? ` · ${failed} fallaron` : ''}.`,
      failed ? 'error' : 'success',
      5200
    );
    await loadView();
    updateSelectionUI();
  }

  function selectedPhotos() {
    const result = [];
    for (const path of state.selection) {
      const photo = state.photoByPath.get(path);
      if (photo) result.push(photo);
    }
    return result;
  }

  async function trashSelected() {
    const photos = selectedPhotos();
    if (photos.length === 0) return;
    const ok = await confirmDialog({
      title: '¿Mover a la papelera?',
      message: `Se moverán ${photos.length} ${photos.length === 1 ? 'foto' : 'fotos'} a la papelera del sistema. Las referencias en álbumes se conservarán como rutas faltantes; no se borrará ningún álbum.`,
      confirmLabel: 'Mover a papelera',
      danger: true,
    });
    if (!ok) return;
    selectionTrash.disabled = true;
    try {
      const response = await api('/api/trash', {
        method: 'POST',
        body: { items: photos.map(photoRef) },
      });
      if (response.failed > 0) {
        const firstError = response.results.find((item) => !item.ok)?.error;
        toast(
          `${response.trashed} en papelera, ${response.failed} con error${firstError ? `: ${firstError}` : '.'}`,
          response.trashed > 0 ? 'info' : 'error',
          5200
        );
      } else {
        toast(`${response.trashed} ${response.trashed === 1 ? 'foto movida' : 'fotos movidas'} a la papelera.`, 'success');
      }
      exitSelection();
      await refreshAlbums();
      await loadView();
    } catch (error) {
      selectionTrash.disabled = false;
      toast(error.message, 'error');
    }
  }

  async function removeSelectedFromAlbum() {
    if (state.view.kind !== 'album') return;
    const photos = selectedPhotos();
    if (photos.length === 0) return;
    const albumId = state.view.album_id;
    selectionRemoveAlbum.disabled = true;
    try {
      const response = await api(`/api/albums/${encodeURIComponent(albumId)}/items`, {
        method: 'DELETE',
        body: { items: photos.map(photoRef) },
      });
      toast(
        `${response.removed} ${response.removed === 1 ? 'foto quitada' : 'fotos quitadas'} del álbum. Los archivos no se han tocado.`,
        'success'
      );
      exitSelection();
      await refreshAlbums();
      await loadView();
    } catch (error) {
      selectionRemoveAlbum.disabled = false;
      toast(error.message, 'error');
    }
  }

  // -------------------------------------------------------------------------
  // Álbumes
  // -------------------------------------------------------------------------

  async function createAlbum(name) {
    const response = await api('/api/albums', { method: 'POST', body: { name } });
    return response.album;
  }

  function openNewAlbumModal() {
    const input = h('input', {
      class: 'input',
      type: 'text',
      maxlength: 120,
      placeholder: 'Nombre del álbum',
      autocomplete: 'off',
      autofocus: true,
    });
    const errorEl = h('p', { class: 'form-error', role: 'alert' });
    const submitBtn = h('button', { class: 'btn btn-primary', type: 'submit' }, 'Crear álbum');
    let entry = null;

    const form = h(
      'form',
      {
        class: 'field',
        onsubmit: async (event) => {
          event.preventDefault();
          const name = input.value.trim();
          if (!name) {
            errorEl.textContent = 'Escribe un nombre para el álbum.';
            input.focus();
            return;
          }
          submitBtn.disabled = true;
          errorEl.textContent = '';
          try {
            const album = await createAlbum(name);
            entry.close();
            toast(`Álbum «${album.name}» creado.`, 'success');
            await refreshAlbums();
            if (state.view.kind === 'albums') await loadView();
            else navigate({ kind: 'album', album_id: album.id });
          } catch (error) {
            errorEl.textContent = error.message;
            submitBtn.disabled = false;
          }
        },
      },
      h('label', { for: 'new-album-name' }, 'Nombre del álbum'),
      input,
      errorEl
    );
    input.id = 'new-album-name';

    entry = openModal({
      title: 'Nuevo álbum',
      description: 'Los álbumes son virtuales: guardan referencias a las fotos sin copiarlas ni moverlas.',
      body: form,
      footer: [
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
        h(
          'button',
          { class: 'btn btn-primary', type: 'button', onclick: () => form.requestSubmit() },
          'Crear álbum'
        ),
      ],
    });
  }

  function openRenameAlbumModal(album) {
    const input = h('input', {
      class: 'input',
      type: 'text',
      maxlength: 120,
      autocomplete: 'off',
      value: album.name,
      autofocus: true,
    });
    const errorEl = h('p', { class: 'form-error', role: 'alert' });
    let entry = null;
    const form = h(
      'form',
      {
        class: 'field',
        onsubmit: async (event) => {
          event.preventDefault();
          const name = input.value.trim();
          if (!name) {
            errorEl.textContent = 'El nombre no puede estar vacío.';
            return;
          }
          try {
            const response = await api(`/api/albums/${encodeURIComponent(album.id)}`, {
              method: 'PATCH',
              body: { name },
            });
            entry.close();
            toast('Álbum renombrado.', 'success');
            if (state.currentAlbum && state.currentAlbum.id === album.id) {
              state.currentAlbum = response.album;
              updateHeader();
            }
            await refreshAlbums();
            // El resumen de álbumes se repinta al momento: la tarjeta no debe
            // conservar el nombre anterior hasta entrar y salir del álbum.
            if (state.view.kind === 'albums') {
              renderAlbumsOverview();
            } else if (state.view.kind === 'album' && state.view.album_id === album.id) {
              await loadView();
            }
          } catch (error) {
            errorEl.textContent = error.message;
          }
        },
      },
      h('label', { for: 'rename-album-name' }, 'Nuevo nombre'),
      input,
      errorEl
    );
    input.id = 'rename-album-name';
    Hooks.selectAllOnFocus(input);
    entry = openModal({
      title: 'Renombrar álbum',
      body: form,
      footer: [
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
        h('button', { class: 'btn btn-primary', type: 'button', onclick: () => form.requestSubmit() }, 'Guardar'),
      ],
    });
  }

  async function deleteAlbum(album) {
    const ok = await confirmDialog({
      title: `¿Eliminar el álbum «${album.name}»?`,
      message: 'Se eliminará el álbum y sus referencias. Las fotos originales no se borran ni se modifican.',
      confirmLabel: 'Eliminar álbum',
      danger: true,
    });
    if (!ok) return false;
    try {
      await api(`/api/albums/${encodeURIComponent(album.id)}`, { method: 'DELETE' });
      toast('Álbum eliminado. Las fotos originales siguen intactas.', 'success');
      const configData = await api('/api/config');
      applyConfigPayload(configData);
      await refreshAlbums();
      return true;
    } catch (error) {
      toast(error.message, 'error');
      return false;
    }
  }

  async function deleteCurrentAlbum() {
    if (state.view.kind !== 'album' || !state.currentAlbum) return;
    const album = state.currentAlbum;
    const deleted = await deleteAlbum(album);
    if (deleted && state.view.kind === 'album' && state.view.album_id === album.id) {
      navigate({ kind: 'albums' });
    }
  }

  const Hooks = {
    selectAllOnFocus(input) {
      input.addEventListener('focus', () => input.select());
    },
  };

  function openAddToAlbumModal(photos) {
    if (photos.length === 0) return;
    let entry = null;
    const errorEl = h('p', { class: 'form-error', role: 'alert' });
    const radios = [];
    const list = h('div', { class: 'choice-list' });

    if (state.albums.length === 0) {
      list.appendChild(h('p', { class: 'hint', style: { padding: '4px 2px' } }, 'Todavía no hay álbumes. Crea el primero abajo.'));
    } else {
      for (const album of state.albums) {
        const radio = h('input', {
          type: 'radio',
          name: 'album-target',
          value: album.id,
        });
        if (state.view.kind === 'album' && state.view.album_id === album.id) radio.checked = true;
        radios.push(radio);
        list.appendChild(
          h(
            'label',
            { class: 'choice' },
            radio,
            h(
              'span',
              { class: 'choice-text' },
              h('span', { class: 'choice-name' }, album.name),
              h('span', { class: 'choice-meta' }, `${album.available_count} ${album.available_count === 1 ? 'foto' : 'fotos'}`)
            )
          )
        );
      }
      if (!radios.some((radio) => radio.checked)) radios[0].checked = true;
    }

    const newInput = h('input', {
      class: 'input',
      type: 'text',
      maxlength: 120,
      placeholder: 'Nombre de un álbum nuevo (opcional)',
      autocomplete: 'off',
    });

    const body = [
      h('p', { class: 'hint' }, `Se añadirán ${photos.length} ${photos.length === 1 ? 'foto seleccionada' : 'fotos seleccionadas'} al álbum elegido.`),
      list,
      h('div', { class: 'divider-text' }, 'o crea un álbum nuevo'),
      h('div', { class: 'field' }, h('label', { for: 'add-to-new-album' }, 'Nuevo álbum'), newInput),
      errorEl,
    ];
    newInput.id = 'add-to-new-album';

    async function submit() {
      const newName = newInput.value.trim();
      let targetId = null;
      let createdNew = false;
      if (newName) {
        try {
          const album = await createAlbum(newName);
          targetId = album.id;
          createdNew = true;
          upsertAlbumSummary(album);
          await refreshAlbums();
        } catch (error) {
          errorEl.textContent = error.message;
          return;
        }
      } else {
        const checked = radios.find((radio) => radio.checked);
        if (!checked) {
          errorEl.textContent = 'Elige un álbum o escribe un nombre para crear uno nuevo.';
          return;
        }
        targetId = checked.value;
      }

      errorEl.textContent = '';
      submitBtn.disabled = true;
      try {
        const response = await api(`/api/albums/${encodeURIComponent(targetId)}/items`, {
          method: 'POST',
          body: { items: photos.map(photoRef) },
        });
        const parts = [`${response.added} ${response.added === 1 ? 'añadida' : 'añadidas'}`];
        if (response.duplicates > 0) parts.push(`${response.duplicates} ya estaban`);
        if (response.unavailable && response.unavailable.length > 0) parts.push(`${response.unavailable.length} no disponibles`);
        toast(`${createdNew ? 'Álbum creado. ' : ''}${parts.join(' · ')}.`, 'success');
        entry.close();
        exitSelection();
        await refreshAlbums();
        if (state.view.kind === 'album' && state.view.album_id === targetId) {
          await loadView();
        } else if (createdNew) {
          navigate({ kind: 'album', album_id: targetId });
        }
      } catch (error) {
        errorEl.textContent = error.message;
        submitBtn.disabled = false;
      }
    }

    const submitBtn = h('button', { class: 'btn btn-primary', type: 'button', onclick: submit }, 'Añadir');

    entry = openModal({
      title: 'Añadir a álbum',
      body,
      footer: [
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
        submitBtn,
      ],
    });
  }

  async function openAddPhotosPicker(albumId, albumName) {
    let data;
    try {
      data = await api('/api/photos');
    } catch (error) {
      toast(error.message, 'error');
      return;
    }
    const photos = normalizeViewForSort(data.photos || []);
    if (photos.length === 0) {
      toast('No hay fotos en la biblioteca. Añade una carpeta primero.', 'info', 4500);
      return;
    }
    let entry = null;
    const selected = new Set();
    const countEl = h('span', { class: 'hint' }, '0 seleccionadas');
    const grid = h('div', { class: 'picker-grid' });
    const pickerMore = h('div', { class: 'gallery-more hidden' });
    const cards = new Map();
    const PICKER_BATCH = 120;
    let renderedCount = 0;
    const pickerObserver =
      'IntersectionObserver' in window
        ? new IntersectionObserver(
            (entries) => {
              for (const item of entries) {
                if (!item.isIntersecting) continue;
                const img = item.target;
                pickerObserver.unobserve(img);
                if (!img.getAttribute('src')) img.src = img.dataset.thumbSrc;
              }
            },
            { root: null, rootMargin: '320px 0px', threshold: 0.01 }
          )
        : null;

    function renderPickerBatch() {
      const endIndex = Math.min(renderedCount + PICKER_BATCH, photos.length);
      for (; renderedCount < endIndex; renderedCount += 1) {
        const photo = photos[renderedCount];
        const img = h('img', {
          alt: photo.filename,
          decoding: 'async',
          draggable: false,
          dataset: { thumbSrc: thumbUrl(photo, 240) },
        });
        img.addEventListener('load', () => img.classList.add('loaded'));
        const button = h(
          'button',
          {
            class: 'picker-item',
            type: 'button',
            title: photo.filename,
            'aria-label': `Seleccionar ${photo.filename}`,
            'aria-pressed': 'false',
            onclick: () => {
              if (selected.has(photo.path)) selected.delete(photo.path);
              else selected.add(photo.path);
              button.classList.toggle('selected', selected.has(photo.path));
              button.setAttribute('aria-pressed', selected.has(photo.path) ? 'true' : 'false');
              updatePickerState();
            },
          },
          img,
          h('span', { class: 'picker-check' }, icon('check'))
        );
        if (selected.has(photo.path)) {
          button.classList.add('selected');
          button.setAttribute('aria-pressed', 'true');
        }
        cards.set(photo.path, button);
        grid.appendChild(button);
        if (pickerObserver) pickerObserver.observe(img);
        else img.src = img.dataset.thumbSrc;
      }
      updatePickerMore();
    }

    function updatePickerMore() {
      clear(pickerMore);
      const remaining = photos.length - renderedCount;
      if (remaining <= 0) {
        pickerMore.classList.add('hidden');
        return;
      }
      pickerMore.classList.remove('hidden');
      appendChildren(pickerMore, [
        h('span', { class: 'gallery-more-text' }, `Mostrando ${renderedCount} de ${photos.length} elementos`),
        h(
          'button',
          {
            class: 'btn btn-glass gallery-more-btn',
            type: 'button',
            onclick: () => renderPickerBatch(),
          },
          `Mostrar ${Math.min(PICKER_BATCH, remaining)} más`
        ),
      ]);
    }

    function maybeRenderMoreFromScroll() {
      if (renderedCount >= photos.length) return;
      const bodyEl = grid.closest('.modal-body');
      if (!bodyEl) return;
      if (bodyEl.scrollTop + bodyEl.clientHeight >= bodyEl.scrollHeight - 400) renderPickerBatch();
    }

    renderPickerBatch();

    const confirmBtn = h('button', { class: 'btn btn-primary', type: 'button', disabled: true }, 'Añadir');

    function updatePickerState() {
      countEl.textContent = `${selected.size} ${selected.size === 1 ? 'seleccionada' : 'seleccionadas'}`;
      confirmBtn.disabled = selected.size === 0;
    }

    const selectAllBtn = h(
      'button',
      {
        class: 'btn btn-glass btn-sm',
        type: 'button',
        onclick: () => {
          for (const photo of photos) selected.add(photo.path);
          for (const [path, button] of cards) {
            button.classList.add('selected');
            button.setAttribute('aria-pressed', 'true');
            void path;
          }
          updatePickerState();
        },
      },
      'Todas'
    );
    const selectNoneBtn = h(
      'button',
      {
        class: 'btn btn-glass btn-sm',
        type: 'button',
        onclick: () => {
          selected.clear();
          for (const button of cards.values()) {
            button.classList.remove('selected');
            button.setAttribute('aria-pressed', 'false');
          }
          updatePickerState();
        },
      },
      'Ninguna'
    );

    confirmBtn.addEventListener('click', async () => {
      if (selected.size === 0) return;
      const refs = photos.filter((photo) => selected.has(photo.path)).map(photoRef);
      confirmBtn.disabled = true;
      try {
        const response = await api(`/api/albums/${encodeURIComponent(albumId)}/items`, {
          method: 'POST',
          body: { items: refs },
        });
        const parts = [`${response.added} ${response.added === 1 ? 'añadida' : 'añadidas'}`];
        if (response.duplicates > 0) parts.push(`${response.duplicates} ya estaban en el álbum`);
        if (response.unavailable && response.unavailable.length > 0) parts.push(`${response.unavailable.length} no disponibles`);
        toast(parts.join(' · ') + '.', 'success');
        entry.close();
        await refreshAlbums();
        if (state.view.kind === 'album' && state.view.album_id === albumId) await loadView();
      } catch (error) {
        toast(error.message, 'error');
        confirmBtn.disabled = false;
      }
    });

    entry = openModal({
      title: `Añadir fotos a «${albumName}»`,
      description: 'Selecciona fotos de tu biblioteca. Solo se guardarán referencias en el álbum.',
      wide: true,
      body: [
        h('div', { class: 'picker-toolbar' }, countEl, h('div', { style: { display: 'flex', gap: '6px' } }, selectAllBtn, selectNoneBtn)),
        grid,
        pickerMore,
      ],
      footer: [
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
        confirmBtn,
      ],
      onClose: () => pickerObserver?.disconnect(),
    });

    const pickerBody = grid.closest('.modal-body');
    if (pickerBody) {
      pickerBody.addEventListener('scroll', maybeRenderMoreFromScroll, { passive: true });
      requestAnimationFrame(() => {
        let guard = 0;
        while (guard < 100 && renderedCount < photos.length && pickerBody.scrollHeight <= pickerBody.clientHeight + 300) {
          renderPickerBatch();
          guard += 1;
        }
      });
    }
  }

  // -------------------------------------------------------------------------
  // Carpetas
  // -------------------------------------------------------------------------

  function openAddFolderModal() {
    let entry = null;
    const errorEl = h('p', { class: 'form-error', role: 'alert' });
    const pickBtn = h('button', { class: 'btn btn-primary', type: 'button' }, icon('folder-open'), h('span', {}, 'Elegir carpeta…'));
    const input = h('input', {
      class: 'input',
      type: 'text',
      placeholder: '/ruta/a/tus/fotos',
      autocomplete: 'off',
      spellcheck: 'false',
    });
    const addBtn = h('button', { class: 'btn btn-primary', type: 'submit' }, icon('folder-plus'), h('span', {}, 'Añadir ruta'));

    async function handleFolderResult(response) {
      applyConfigPayload({
        config: response.config,
        resolved_default_view: response.resolved_default_view,
        default_view_warning: response.default_view_warning,
      });
      await refreshFolders();
      entry.close();
      const folder = response.folder;
      toast(
        response.added === false ? 'Esa carpeta ya estaba añadida a la biblioteca.' : 'Carpeta añadida a la biblioteca.',
        response.added === false ? 'info' : 'success'
      );
      if (folder && (response.added !== false || state.view.kind !== 'folder')) {
        navigate({ kind: 'folder', path: folder });
      }
    }

    pickBtn.addEventListener('click', async () => {
      if (pickBtn.disabled) return;
      const label = pickBtn.querySelector('span');
      pickBtn.disabled = true;
      if (label) label.textContent = 'Abriendo diálogo…';
      errorEl.textContent = '';
      try {
        const response = await api('/api/folders/pick', { method: 'POST' });
        if (response.cancelled) return;
        await handleFolderResult(response);
      } catch (error) {
        errorEl.textContent = error.message;
        toast(error.message, 'error');
      } finally {
        if (!entry.closed) {
          pickBtn.disabled = false;
          if (label) label.textContent = 'Elegir carpeta…';
        }
      }
    });

    const form = h(
      'form',
      {
        class: 'field',
        onsubmit: async (event) => {
          event.preventDefault();
          const path = input.value.trim();
          if (!path) {
            errorEl.textContent = 'Escribe una ruta de carpeta.';
            input.focus();
            return;
          }
          addBtn.disabled = true;
          errorEl.textContent = '';
          try {
            const response = await api('/api/folders', { method: 'POST', body: { path } });
            await handleFolderResult(response);
          } catch (error) {
            errorEl.textContent = error.message;
          } finally {
            if (!entry.closed) addBtn.disabled = false;
          }
        },
      },
      h('label', { for: 'folder-path-input' }, 'Ruta manual'),
      h('div', { class: 'folder-picker-row' }, input, addBtn),
      errorEl
    );
    input.id = 'folder-path-input';

    entry = openModal({
      title: 'Añadir carpeta de fotos',
      description: 'Elige una carpeta para añadirla a la biblioteca. Las fotos no se copian ni se mueven; se leerán desde su ubicación original.',
      body: [
        h('div', { class: 'backup-actions' }, pickBtn),
        h('div', { class: 'divider-text' }, 'o escribe una ruta'),
        form,
      ],
      footer: [h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cerrar')],
    });
  }

  async function removeFolder(path) {
    const folder = state.folders.find((item) => item.path === path);
    const name = folderName(path);
    const ok = await confirmDialog({
      title: `¿Quitar la carpeta «${name}»?`,
      message: 'Se quitará de la biblioteca. No se borrarán ni modificarán las fotos del disco, y los álbumes que las referencian seguirán existiendo (las fotos que ya no estén en ninguna carpeta registrada podrían aparecer como rutas faltantes).',
      confirmLabel: 'Quitar de la biblioteca',
      danger: true,
    });
    if (!ok) return;
    try {
      const response = await api('/api/folders', { method: 'DELETE', body: { path } });
      applyConfigPayload(response);
      await refreshFolders();
      await refreshAlbums();
      if (response.removed) toast('Carpeta quitada de la biblioteca. Los archivos siguen en su sitio.', 'success');
      else toast('La carpeta no estaba registrada.', 'info');
      if (state.view.kind === 'folder' && state.view.path === path) {
        navigate(normalizeView(state.resolvedDefaultView || { kind: 'all' }));
      } else if (state.view.kind === 'all' || state.view.kind === 'folder') {
        await loadView();
      } else {
        await loadView();
      }
    } catch (error) {
      toast(error.message, 'error');
    }
  }

  // -------------------------------------------------------------------------
  // Respaldo y restauración
  // -------------------------------------------------------------------------

  async function finishRestore(response) {
    state.startupWarnings = [];
    applyConfigPayload({
      config: response.config,
      resolved_default_view: response.resolved_default_view,
      default_view_warning: response.default_view_warning,
    });
    if (state.backupModal && !state.backupModal.closed) state.backupModal.close();
    await refreshFolders();
    await refreshAlbums();
    await refreshMarks();
    const target = normalizeView(response.resolved_default_view || (state.config && state.config.default_view) || { kind: 'all' });
    state.view = target;
    const copies = (response.pre_restore_files || []).length;
    toast(
      copies > 0
        ? `Respaldo restaurado. Se guardaron ${copies} ${copies === 1 ? 'copia previa' : 'copias previas'} de los archivos anteriores.`
        : 'Respaldo restaurado.',
      'success',
      5200
    );
    renderSidebar();
    updatePinned();
    await loadView();
    if (state.view.kind === 'album' && /no existe/i.test(state.defaultViewWarning || '')) {
      // El backend ya resuelve la vista por defecto; no se necesita nada más.
    }
  }

  // Acciones de respaldo compartidas por el diálogo de respaldo y Ajustes.
  function createBackupActions(onRestored) {
    const errorEl = h('p', { class: 'form-error', role: 'alert' });

    const downloadBtn = h(
      'button',
      { class: 'btn btn-primary', type: 'button' },
      icon('download'),
      h('span', {}, 'Descargar JSON')
    );
    const saveBtn = h(
      'button',
      { class: 'btn btn-glass', type: 'button' },
      icon('backup'),
      h('span', {}, 'Guardar con diálogo…')
    );
    const nativeRestoreBtn = h(
      'button',
      { class: 'btn btn-glass', type: 'button' },
      icon('upload'),
      h('span', {}, 'Elegir respaldo con diálogo…')
    );
    const fileInput = h('input', {
      type: 'file',
      accept: '.json,application/json',
      class: 'hidden',
    });
    const fileRestoreBtn = h(
      'button',
      { class: 'btn btn-glass', type: 'button' },
      icon('folder-open'),
      h('span', {}, 'Seleccionar archivo…')
    );

    downloadBtn.addEventListener('click', async () => {
      if (downloadBtn.disabled) return;
      downloadBtn.disabled = true;
      errorEl.textContent = '';
      try {
        const response = await fetch('/api/backup/export');
        if (!response.ok) {
          const data = await response.json().catch(() => null);
          throw new Error((data && data.error) || `Error ${response.status}`);
        }
        const blob = await response.blob();
        let filename = 'visor_fotos_respaldo.json';
        const disposition = response.headers.get('content-disposition') || '';
        const match = /filename="([^"]+)"/.exec(disposition);
        if (match) filename = match[1];
        const url = URL.createObjectURL(blob);
        const link = h('a', { href: url, download: filename });
        document.body.appendChild(link);
        link.click();
        link.remove();
        setTimeout(() => URL.revokeObjectURL(url), 1500);
        toast('Respaldo descargado.', 'success');
      } catch (error) {
        errorEl.textContent = error.message;
        toast(error.message, 'error');
      } finally {
        downloadBtn.disabled = false;
      }
    });

    saveBtn.addEventListener('click', async () => {
      if (saveBtn.disabled) return;
      saveBtn.disabled = true;
      errorEl.textContent = '';
      try {
        const response = await api('/api/backup/save', { method: 'POST' });
        if (response.cancelled) return;
        toast(`Respaldo guardado en ${response.path}`, 'success', 5200);
      } catch (error) {
        errorEl.textContent = error.message;
        toast(error.message, 'error');
      } finally {
        saveBtn.disabled = false;
      }
    });

    async function restoreFromText(filename, text) {
      const ok = await confirmDialog({
        title: '¿Restaurar este respaldo?',
        message: `Se reemplazarán la configuración y los álbumes actuales con el contenido de «${filename}». Antes se guardarán copias de seguridad (archivos .pre-restore-*) de los archivos actuales. Las fotos no se tocan.`,
        confirmLabel: 'Restaurar',
        danger: true,
      });
      if (!ok) return;
      errorEl.textContent = '';
      try {
        const response = await api('/api/backup/restore', { method: 'POST', body: text, raw: true });
        await finishRestore(response);
        if (typeof onRestored === 'function') onRestored();
      } catch (error) {
        errorEl.textContent = error.message;
        toast(error.message, 'error', 5200);
      }
    }

    fileRestoreBtn.addEventListener('click', () => {
      if (fileRestoreBtn.disabled) return;
      fileInput.value = '';
      fileInput.click();
    });

    fileInput.addEventListener('change', async () => {
      const file = fileInput.files && fileInput.files[0];
      if (!file) return;
      errorEl.textContent = '';
      try {
        const text = await file.text();
        await restoreFromText(file.name || 'respaldo.json', text);
      } catch (error) {
        errorEl.textContent = error.message;
        toast(error.message, 'error');
      } finally {
        fileInput.value = '';
      }
    });

    nativeRestoreBtn.addEventListener('click', async () => {
      if (nativeRestoreBtn.disabled) return;
      const ok = await confirmDialog({
        title: '¿Restaurar un respaldo?',
        message:
          'Se abrirá el diálogo del sistema para elegir un archivo JSON. El respaldo reemplazará la configuración y los álbumes actuales; antes se guardarán copias .pre-restore-* de los archivos actuales. Las fotos no se tocan.',
        confirmLabel: 'Elegir archivo',
        danger: true,
      });
      if (!ok) return;
      nativeRestoreBtn.disabled = true;
      errorEl.textContent = '';
      try {
        const response = await api('/api/backup/restore-file', { method: 'POST' });
        if (response.cancelled) return;
        await finishRestore(response);
        if (typeof onRestored === 'function') onRestored();
      } catch (error) {
        errorEl.textContent = error.message;
        toast(error.message, 'error', 5200);
      } finally {
        nativeRestoreBtn.disabled = false;
      }
    });

    return h(
      'div',
      { class: 'settings-panel' },
      h(
        'div',
        { class: 'backup-section' },
        h('h3', {}, icon('download'), 'Crear respaldo'),
        h(
          'p',
          {},
          'Descarga el respaldo como archivo JSON o guárdalo directamente en el disco con el diálogo del sistema.'
        ),
        h('div', { class: 'backup-actions' }, downloadBtn, saveBtn)
      ),
      h(
        'div',
        { class: 'backup-section backup-warning' },
        h('h3', {}, icon('upload'), 'Restaurar respaldo'),
        h(
          'p',
          {},
          'El archivo se valida antes de aplicarse. Si es inválido no se cambia nada. Al restaurar se reemplazan la configuración y los álbumes actuales, creando copias .pre-restore-* de los anteriores.'
        ),
        h('div', { class: 'backup-actions' }, nativeRestoreBtn, fileRestoreBtn, fileInput)
      ),
      errorEl
    );
  }

  function openBackupModal() {
    let entry = null;
    entry = openModal({
      title: 'Respaldo y restauración',
      description:
        'Guarda o recupera tus carpetas registradas, la vista predeterminada, los álbumes, los marcadores y las personas de Rostros. El respaldo es un JSON legible; no incluye las fotos.',
      body: createBackupActions(),
      footer: [
        h(
          'button',
          { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() },
          'Cerrar'
        ),
      ],
      onClose: () => {
        if (state.backupModal === entry) state.backupModal = null;
      },
    });
    state.backupModal = entry;
  }

  // -------------------------------------------------------------------------
  // Carpetas protegidas con contraseña
  // -------------------------------------------------------------------------

  let lockPromptSeq = 0;

  // Pide una contraseña en un modal; resuelve con el texto o null.
  function askPassword({ title, description, label = 'Contraseña', confirmLabel = 'Aceptar' }) {
    return new Promise((resolve) => {
      let entry = null;
      let done = false;
      const finish = (value) => {
        if (done) return;
        done = true;
        resolve(value);
      };
      const formId = `lock-password-${++lockPromptSeq}`;
      const inputId = `${formId}-input`;
      const input = h('input', {
        class: 'input',
        type: 'password',
        autocomplete: 'current-password',
      });
      input.id = inputId;
      const errorEl = h('p', { class: 'form-error', role: 'alert' });
      const form = h(
        'form',
        {
          id: formId,
          class: 'field',
          onsubmit: (event) => {
            event.preventDefault();
            if (!input.value) {
              errorEl.textContent = 'Escribe la contraseña.';
              return;
            }
            // Resolver antes de cerrar: `onClose` cancela si no hay valor.
            const value = input.value;
            finish(value);
            entry.close();
          },
        },
        h('label', { for: inputId }, label),
        input,
        errorEl
      );
      entry = openModal({
        title,
        description,
        body: form,
        footer: [
          h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
          h('button', { class: 'btn btn-primary', type: 'submit', form: formId }, confirmLabel),
        ],
        onClose: () => finish(null),
      });
      setTimeout(() => input.focus(), 0);
    });
  }

  // Aplica un cambio del candado y refresca la interfaz.
  async function lockRequest(url, options) {
    try {
      const status = await api(url, options);
      state.locks = status;
      await refreshFolders();
      if (
        state.view.kind === 'folder' &&
        !state.folders.some(
          (folder) =>
            state.view.path === folder.path || state.view.path.startsWith(`${folder.path}/`)
        )
      ) {
        navigate({ kind: 'all' });
      } else {
        await loadView();
      }
      toast('Carpetas protegidas actualizadas.', 'success');
      return status;
    } catch (error) {
      toast(error.message, 'error', 5200);
      return null;
    }
  }

  async function openLocksModal() {
    let entry = null;
    const body = h('div', { class: 'locks-body' });
    const list = h('div', { class: 'locks-list' });

    const renderList = async () => {
      clear(list);
      let status;
      try {
        status = await api('/api/locks');
        state.locks = status;
      } catch (error) {
        list.appendChild(h('p', { class: 'form-error' }, error.message));
        return;
      }
      if (status.folders.length === 0) {
        list.appendChild(h('p', { class: 'settings-hint' }, 'No hay carpetas protegidas todavía.'));
      }
      for (const folder of status.folders) {
        const name = folderName(folder.path);
        const actions = h('div', { class: 'lock-actions' });
        if (folder.locked) {
          actions.appendChild(
            h(
              'button',
              {
                class: 'btn btn-primary',
                type: 'button',
                onclick: async () => {
                  const password = await askPassword({
                    title: 'Desbloquear carpeta',
                    description: name,
                    confirmLabel: 'Desbloquear',
                  });
                  if (!password) return;
                  await lockRequest('/api/locks/unlock', {
                    method: 'POST',
                    body: { path: folder.path, password },
                  });
                  await renderList();
                },
              },
              'Desbloquear'
            )
          );
        } else {
          actions.appendChild(
            h(
              'button',
              {
                class: 'btn btn-glass',
                type: 'button',
                onclick: async () => {
                  await lockRequest('/api/locks/lock', {
                    method: 'POST',
                    body: { path: folder.path },
                  });
                  await renderList();
                },
              },
              'Bloquear ahora'
            )
          );
        }
        actions.appendChild(
          h(
            'button',
            {
              class: 'btn btn-glass',
              type: 'button',
              onclick: async () => {
                const current = await askPassword({
                  title: 'Cambiar contraseña',
                  description: name,
                  label: 'Contraseña actual',
                });
                if (!current) return;
                const next = await askPassword({
                  title: 'Nueva contraseña',
                  description: 'Mínimo 4 caracteres.',
                  label: 'Nueva contraseña',
                  confirmLabel: 'Cambiar',
                });
                if (!next) return;
                await lockRequest('/api/locks', {
                  method: 'PUT',
                  body: { path: folder.path, password: next, current },
                });
                await renderList();
              },
            },
            'Contraseña'
          )
        );
        actions.appendChild(
          h(
            'button',
            {
              class: 'btn btn-glass',
              type: 'button',
              onclick: async () => {
                const password = await askPassword({
                  title: 'Quitar protección',
                  description: `La carpeta ${folder.path} dejará de pedir contraseña.`,
                  confirmLabel: 'Quitar',
                });
                if (!password) return;
                await lockRequest('/api/locks', {
                  method: 'DELETE',
                  body: { path: folder.path, password },
                });
                await renderList();
              },
            },
            'Quitar'
          )
        );
        list.appendChild(
          h(
            'div',
            { class: 'lock-row' },
            h(
              'div',
              { class: 'lock-text' },
              h('span', { class: 'lock-name' }, name),
              folder.locked ? null : h('span', { class: 'lock-path' }, folder.path),
              h(
                'span',
                { class: `lock-badge${folder.locked ? '' : ' open'}` },
                folder.locked ? 'Bloqueada' : 'Desbloqueada'
              )
            ),
            actions
          )
        );
      }
    };

    const select = h('select', { class: 'input', 'aria-label': 'Carpeta a proteger' });
    for (const folder of state.folders) {
      select.appendChild(h('option', { value: folder.path }, folder.path));
    }
    const passwordInput = h('input', {
      class: 'input',
      type: 'password',
      placeholder: 'Contraseña',
      autocomplete: 'new-password',
    });
    const repeatInput = h('input', {
      class: 'input',
      type: 'password',
      placeholder: 'Repite la contraseña',
      autocomplete: 'new-password',
    });
    const protect = h(
      'button',
      {
        class: 'btn btn-primary',
        type: 'button',
        onclick: async () => {
          const path = select.value;
          if (!path) {
            toast('No hay carpetas registradas.', 'info');
            return;
          }
          if (passwordInput.value.length < 4) {
            toast('La contraseña debe tener al menos 4 caracteres.', 'error');
            return;
          }
          if (passwordInput.value !== repeatInput.value) {
            toast('Las contraseñas no coinciden.', 'error');
            return;
          }
          const status = await lockRequest('/api/locks', {
            method: 'PUT',
            body: { path, password: passwordInput.value },
          });
          if (status) {
            passwordInput.value = '';
            repeatInput.value = '';
          }
          await renderList();
        },
      },
      icon('lock'),
      h('span', {}, 'Proteger')
    );

    body.appendChild(list);
    body.appendChild(
      h(
        'div',
        { class: 'locks-form' },
        h('div', { class: 'locks-form-title' }, 'Proteger una carpeta'),
        h('div', { class: 'locks-form-row' }, select),
        h('div', { class: 'locks-form-row' }, passwordInput, repeatInput, protect),
        h(
          'p',
          { class: 'settings-hint' },
          'El candado protege el acceso dentro de la app y se vuelve a bloquear por inactividad o al cerrar. No cifra los archivos: otro programa con acceso al disco podría leerlos.'
        )
      )
    );

    entry = openModal({
      title: 'Carpetas protegidas',
      description: 'Las carpetas bloqueadas no aparecen en la biblioteca hasta desbloquearlas.',
      wide: true,
      body,
      footer: [
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cerrar'),
      ],
    });
    await renderList();
  }

  // Auto-bloqueo: si la vista actual queda dentro de una carpeta bloqueada,
  // se vuelve a Todas las fotos.
  async function checkLocks() {
    try {
      const status = await api('/api/locks');
      state.locks = status;
      if (status.folders.length === 0 || state.view.kind !== 'folder') return;
      const lockedNow = status.folders.some(
        (folder) =>
          folder.locked &&
          (state.view.path === folder.path || state.view.path.startsWith(`${folder.path}/`))
      );
      if (lockedNow) {
        await refreshFolders();
        navigate({ kind: 'all' });
        toast('La carpeta protegida se ha bloqueado.', 'info');
      }
    } catch {
      // Servidor ocupado o apagándose: se reintenta en el siguiente ciclo.
    }
  }
  setInterval(checkLocks, 60000);

  function openSettingsModal() {
    let entry = null;
    const prefs = (state.config && state.config.preferences) || {};
    const defaults = {
      thumb_height: DEFAULT_THUMB_HEIGHT,
      sort_order: 'date_desc',
      backup_on_edit: true,
      cache_max_age_days: 60,
      cache_max_bytes: 2 * 1024 * 1024 * 1024,
      index_ttl_days: 30,
      theme: 'dark',
      accent: '#8fb4ff',
      slideshow_seconds: 5,
      exclude_patterns: [],
      compact_header: false,
      show_folder_paths: true,
      compact_sidebar: false,
      auto_refresh: true,
      jpeg_quality: 92,
      video_quality: 'balanced',
      include_hidden: false,
      lock_timeout_minutes: 10,
      show_face_boxes: false,
    };
    const current = { ...defaults, ...prefs };
    const errorEl = h('p', { class: 'form-error', role: 'alert' });

    // Tema y acento
    const themeSelect = h('select', { class: 'input settings-select', 'aria-label': 'Tema' });
    for (const [value, label] of [
      ['dark', 'Oscuro'],
      ['light', 'Claro'],
      ['auto', 'Automático (sistema)'],
    ]) {
      themeSelect.appendChild(h('option', { value }, label));
    }
    themeSelect.value = current.theme;
    const accentInput = h('input', {
      class: 'settings-color',
      type: 'color',
      value: current.accent,
      'aria-label': 'Color de acento',
    });
    const accentValue = h('span', { class: 'settings-value' }, current.accent);
    accentInput.addEventListener('input', () => {
      accentValue.textContent = accentInput.value;
      applyAccent(accentInput.value);
    });
    // Restaura la apariencia guardada si se cancela.
    const restoreAppearance = () => applyAppearance();

    const compactInput = h('input', { class: 'settings-checkbox', type: 'checkbox' });
    compactInput.checked = Boolean(current.compact_header);
    const pathsInput = h('input', { class: 'settings-checkbox', type: 'checkbox' });
    pathsInput.checked = current.show_folder_paths !== false;
    const sidebarInput = h('input', { class: 'settings-checkbox', type: 'checkbox' });
    sidebarInput.checked = Boolean(current.compact_sidebar);
    const autoRefreshInput = h('input', { class: 'settings-checkbox', type: 'checkbox' });
    autoRefreshInput.checked = current.auto_refresh !== false;
    const includeHiddenInput = h('input', { class: 'settings-checkbox', type: 'checkbox' });
    includeHiddenInput.checked = current.include_hidden === true;
    const lockTimeoutInput = h('input', {
      class: 'input settings-number',
      type: 'number',
      min: 1,
      max: 120,
      value: String(current.lock_timeout_minutes),
    });
    const faceBoxesInput = h('input', { class: 'settings-checkbox', type: 'checkbox' });
    faceBoxesInput.checked = current.show_face_boxes === true;

    // Galería
    const thumbValue = h('span', { class: 'settings-value' }, `${current.thumb_height} px`);
    const thumbInput = h('input', {
      class: 'editor-slider',
      type: 'range',
      min: 160,
      max: 480,
      step: 20,
      value: current.thumb_height,
      'aria-label': 'Tamaño de miniaturas',
    });
    thumbInput.addEventListener('input', () => {
      thumbValue.textContent = `${thumbInput.value} px`;
    });

    const sortSelect = h('select', { class: 'input settings-select', 'aria-label': 'Orden de la galería' });
    for (const [value, label] of [
      ['date_desc', 'Fecha: más recientes primero'],
      ['date_asc', 'Fecha: más antiguas primero'],
      ['name_asc', 'Nombre: A → Z'],
      ['name_desc', 'Nombre: Z → A'],
      ['size_desc', 'Tamaño: mayor primero'],
    ]) {
      sortSelect.appendChild(h('option', { value }, label));
    }
    sortSelect.value = current.sort_order;

    const slideshowInput = h('input', {
      class: 'input settings-number',
      type: 'number',
      min: 2,
      max: 60,
      value: String(current.slideshow_seconds),
    });

    // Edición
    const backupInput = h('input', { class: 'settings-checkbox', type: 'checkbox' });
    backupInput.checked = current.backup_on_edit !== false;

    const jpegValue = h('span', { class: 'settings-value' }, `${current.jpeg_quality}%`);
    const jpegInput = h('input', {
      class: 'editor-slider',
      type: 'range',
      min: 50,
      max: 100,
      step: 1,
      value: current.jpeg_quality,
      'aria-label': 'Calidad JPEG',
    });
    jpegInput.addEventListener('input', () => {
      jpegValue.textContent = `${jpegInput.value}%`;
    });

    const videoSelect = h('select', { class: 'input settings-select', 'aria-label': 'Calidad de vídeo' });
    for (const [value, label] of [
      ['fast', 'Rápida (menos CPU)'],
      ['balanced', 'Equilibrada'],
      ['high', 'Alta calidad (más lenta)'],
    ]) {
      videoSelect.appendChild(h('option', { value }, label));
    }
    videoSelect.value = current.video_quality;

    // Caché y datos
    const numberInput = (value, min, max) =>
      h('input', { class: 'input settings-number', type: 'number', min, max, value: String(value) });
    const ageInput = numberInput(current.cache_max_age_days, 1, 3650);
    const sizeInput = numberInput(
      Math.round(current.cache_max_bytes / (1024 * 1024)),
      64,
      1048576
    );
    const ttlInput = numberInput(current.index_ttl_days, 1, 365);
    const excludeInput = h(
      'textarea',
      {
        class: 'input settings-textarea',
        rows: 3,
        placeholder: 'Una por línea: *.tmp, node_modules, /ruta/privada',
        'aria-label': 'Patrones de exclusión',
      },
      (current.exclude_patterns || []).join('\n')
    );

    const row = (name, hint, control) =>
      h(
        'div',
        { class: 'settings-row' },
        h(
          'div',
          { class: 'settings-text' },
          h('span', { class: 'settings-name' }, name),
          hint ? h('span', { class: 'settings-hint' }, hint) : null
        ),
        h('div', { class: 'settings-control' }, control)
      );

    const saveBtn = h(
      'button',
      { class: 'btn btn-primary', type: 'submit', form: 'settings-form' },
      icon('check'),
      h('span', {}, 'Guardar ajustes')
    );

    const appearancePanel = h(
      'div',
      { class: 'settings-panel' },
      row('Tema', 'Oscuro, claro o el del sistema.', themeSelect),
      row('Color de acento', 'Se usa en botones, focos y controles activos.', [accentInput, accentValue]),
      row('Cabecera compacta', 'Reduce la altura de la barra y de la zona del título.', compactInput),
      row(
        'Mostrar rutas de carpetas',
        'Muestra la ruta en las tarjetas del explorador y bajo el título.',
        pathsInput
      ),
      row('Barra lateral compacta', 'Reduce la anchura y la altura de las filas del menú lateral.', sidebarInput)
    );
    const galleryPanel = h(
      'div',
      { class: 'settings-panel hidden' },
      row('Tamaño de miniaturas', 'Altura de las miniaturas de la cuadrícula (160–480 px).', [thumbInput, thumbValue]),
      row('Orden de la galería', 'Cómo se ordenan las fotos y las secciones de fecha.', sortSelect),
      row('Presentación automática', 'Segundos entre fotos en el visor (2–60).', slideshowInput),
      row(
        'Actualización automática',
        'Refresca la vista cuando cambian archivos de las carpetas registradas.',
        autoRefreshInput
      ),
      row(
        'Incluir archivos ocultos',
        'Escanea también archivos y subcarpetas que empiezan por punto.',
        includeHiddenInput
      ),
      row(
        'Bloqueo por inactividad',
        'Minutos sin actividad antes de bloquear las carpetas protegidas (1–120).',
        lockTimeoutInput
      ),
      row(
        'Cajas de rostros en el visor',
        'Muestra las cajas sobre las caras (también se alternan con el botón Rostros del visor).',
        faceBoxesInput
      )
    );
    const editingPanel = h(
      'div',
      { class: 'settings-panel hidden' },
      row('Copia de seguridad al editar', 'Guarda el original como «.nombre.visor-bak» antes de reemplazarlo.', backupInput),
      row('Calidad JPEG', 'Calidad al guardar fotos editadas en JPEG (50–100).', [jpegInput, jpegValue]),
      row('Calidad de vídeo', 'Velocidad frente a calidad al recomprimir el vídeo.', videoSelect)
    );
    const cachePanel = h(
      'div',
      { class: 'settings-panel hidden' },
      row('Caducidad de miniaturas', 'Días sin usarse antes de borrarlas de la caché (al reiniciar).', ageInput),
      row('Tamaño máximo de caché', 'Límite en MB de la caché de miniaturas (al reiniciar).', sizeInput),
      row('Caducidad del índice', 'Días sin ver una ruta antes de descartarla del índice (al reiniciar).', ttlInput),
      row(
        'Exclusiones de la biblioteca',
        'Patrones con * y ? que no se escanean; aplica a nombres o rutas completas.',
        excludeInput
      )
    );

    const form = h(
      'form',
      {
        id: 'settings-form',
        class: 'settings-form',
        onsubmit: async (event) => {
          event.preventDefault();
          saveBtn.disabled = true;
          errorEl.textContent = '';
          try {
            const response = await api('/api/config/preferences', {
              method: 'PUT',
              body: {
                thumb_height: Number(thumbInput.value),
                sort_order: sortSelect.value,
                backup_on_edit: backupInput.checked,
                cache_max_age_days: Number(ageInput.value),
                cache_max_bytes: Math.round(Number(sizeInput.value) * 1024 * 1024),
                index_ttl_days: Number(ttlInput.value),
                theme: themeSelect.value,
                accent: accentInput.value,
                slideshow_seconds: Number(slideshowInput.value),
                exclude_patterns: excludeInput.value
                  .split('\n')
                  .map((line) => line.trim())
                  .filter(Boolean),
                compact_header: compactInput.checked,
                show_folder_paths: pathsInput.checked,
                compact_sidebar: sidebarInput.checked,
                auto_refresh: autoRefreshInput.checked,
                jpeg_quality: Number(jpegInput.value),
                video_quality: videoSelect.value,
                include_hidden: includeHiddenInput.checked,
                lock_timeout_minutes: Number(lockTimeoutInput.value),
                show_face_boxes: faceBoxesInput.checked,
              },
            });
            applyConfigPayload(response);
            entry.close();
            await loadView();
            toast('Ajustes guardados.', 'success');
          } catch (error) {
            errorEl.textContent = error.message;
            restoreAppearance();
          } finally {
            if (!entry.closed) saveBtn.disabled = false;
          }
        },
      },
      appearancePanel,
      galleryPanel,
      editingPanel,
      cachePanel,
      errorEl
    );

    const cancelBtn = h(
      'button',
      { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() },
      'Cancelar'
    );
    const aboutPanel = h(
      'div',
      { class: 'settings-panel hidden' },
      h(
        'div',
        { class: 'about-hero' },
        h('img', { class: 'about-icon', src: 'icon.png', alt: '', width: 64, height: 64 }),
        h(
          'div',
          {},
          h('div', { class: 'about-title' }, 'Visor de Fotos'),
          h('div', { class: 'about-subtitle' }, 'Galería local-first para Linux')
        )
      ),
      row(
        'Versión',
        '',
        h('span', { class: 'settings-value' }, state.appInfo?.version || '1.0.0')
      ),
      row('Creador', '', h('span', { class: 'settings-value' }, 'Arnaldo Ruiz')),
      row(
        'Desarrollado con',
        '',
        h('span', { class: 'settings-value' }, 'OpenCode · Powered by OpenCode')
      ),
      row(
        'Backend',
        'Servidor local y procesado de imágenes.',
        h('span', { class: 'settings-value' }, 'Rust · axum · tokio')
      ),
      row(
        'Frontend',
        'Interfaz sin paso de compilación.',
        h('span', { class: 'settings-value' }, 'HTML · CSS · JavaScript')
      ),
      row(
        'Ventana nativa',
        '',
        h('span', { class: 'settings-value' }, 'GTK4 · WebKitGTK 6.0')
      ),
      row(
        'Imágenes y metadatos',
        '',
        h('span', { class: 'settings-value' }, 'image · kamadak-exif')
      ),
      row(
        'Rostros',
        'Detección y agrupación con inferencia local.',
        h('span', { class: 'settings-value' }, 'tract ONNX · YuNet · SFace')
      ),
      row(
        'Vídeo',
        'Edición, póster y reproducción.',
        h('span', { class: 'settings-value' }, 'ffmpeg · ffprobe · GStreamer')
      ),
      row(
        'Seguridad',
        'Contraseñas de carpetas protegidas.',
        h('span', { class: 'settings-value' }, 'Argon2id')
      ),
      row('Empaquetado', '', h('span', { class: 'settings-value' }, 'AppImage'))
    );
    const backupPanel = h(
      'div',
      { class: 'settings-panel hidden' },
      createBackupActions(() => {
        if (entry && !entry.closed) entry.close();
      })
    );
    const panels = {
      appearance: appearancePanel,
      gallery: galleryPanel,
      editing: editingPanel,
      cache: cachePanel,
      backup: backupPanel,
      about: aboutPanel,
    };
    const tabButtons = {};
    const tabBar = h('div', { class: 'settings-tabs', role: 'tablist' });
    for (const [name, label] of [
      ['appearance', 'Apariencia'],
      ['gallery', 'Galería'],
      ['editing', 'Edición'],
      ['cache', 'Caché y datos'],
      ['backup', 'Respaldo'],
      ['about', 'Información'],
    ]) {
      const button = h(
        'button',
        {
          class: 'settings-tab',
          type: 'button',
          role: 'tab',
          'aria-selected': 'false',
          onclick: () => showTab(name),
        },
        label
      );
      tabButtons[name] = button;
      tabBar.appendChild(button);
    }
    function showTab(name) {
      for (const [key, button] of Object.entries(tabButtons)) {
        const active = key === name;
        button.classList.toggle('active', active);
        button.setAttribute('aria-selected', active ? 'true' : 'false');
      }
      for (const [key, panel] of Object.entries(panels)) {
        panel.classList.toggle('hidden', key !== name);
      }
      saveBtn.classList.toggle('hidden', name === 'backup' || name === 'about');
      cancelBtn.textContent = name === 'backup' || name === 'about' ? 'Cerrar' : 'Cancelar';
    }
    showTab('appearance');

    entry = openModal({
      title: 'Ajustes',
      description: 'Se guardan en config.json; tamaño, orden, tema y copias se aplican al instante.',
      wide: true,
      modalClass: 'modal-settings',
      body: [tabBar, form, backupPanel, aboutPanel],
      footer: [cancelBtn, saveBtn],
      onClose: restoreAppearance,
    });
  }

  function shortcutGrid() {
    const rows = [
      ['←', 'Foto anterior en el visor'],
      ['→', 'Foto siguiente en el visor'],
      ['Esc', 'Cerrar visor, panel de información o diálogo'],
      ['F', 'Activar o salir de pantalla completa'],
      ['E', 'Editar la foto o el vídeo actual'],
      ['P', 'Iniciar o detener la presentación automática'],
      ['I', 'Mostrar u ocultar información de la foto'],
      ['Supr', 'Mover la foto actual a la papelera del sistema'],
      ['Rueda', 'Acercar o alejar en el punto del cursor'],
      ['Doble clic', 'Alternar zoom 100% / 250%'],
      ['Arrastrar', 'Mover la foto ampliada'],
      ['Ctrl/⌘ + clic', 'Seleccionar varias fotos en la cuadrícula'],
      ['+ / − / 0', 'Zoom, alejar y ajustar a pantalla en el visor'],
    ];
    const grid = h('div', { class: 'shortcut-grid' });
    for (const [key, desc] of rows) {
      grid.appendChild(h('kbd', {}, key));
      grid.appendChild(h('span', { class: 'shortcut-desc' }, desc));
    }
    return grid;
  }

  function openShortcutsModal() {
    let entry = null;
    entry = openModal({
      title: 'Atajos de teclado',
      body: shortcutGrid(),
      footer: [
        h(
          'button',
          { class: 'btn btn-primary', type: 'button', onclick: () => entry.close() },
          'Entendido'
        ),
      ],
    });
  }

  // -------------------------------------------------------------------------
  // Lightbox
  // -------------------------------------------------------------------------

  const lightbox = $('lightbox');
  const lbStage = $('lb-stage');
  const lbImage = $('lb-image');
  const lbFaces = $('lb-faces');
  const lbFacesBtn = $('lb-faces-btn');
  const lbVideo = $('lb-video');
  const lbVideoLoading = $('lb-video-loading');
  const lbVideoSpinner = $('lb-video-spinner');
  const lbVideoLoadingText = $('lb-video-loading-text');
  const lbVideoPrepare = $('lb-video-prepare');
  let videoLoadingTimer = 0;
  let videoStallTimer = 0;
  let videoPrepareController = null;

  function hideVideoLoading() {
    lbVideoLoading.classList.add('hidden');
    clearTimeout(videoLoadingTimer);
    videoLoadingTimer = 0;
    clearTimeout(videoStallTimer);
    videoStallTimer = 0;
  }

  function resetVideoLoading() {
    hideVideoLoading();
    lbVideoSpinner.classList.remove('hidden');
    lbVideoLoadingText.textContent = 'Cargando vídeo…';
    lbVideoPrepare.classList.add('hidden');
    lbVideoPrepare.disabled = false;
    if (videoPrepareController) {
      videoPrepareController.abort();
      videoPrepareController = null;
    }
  }

  // Si el vídeo no da señales de vida (sin metadatos), se prepara una
  // versión compatible (H.264 + AAC) en caché y se usa como src del
  // <video>, sin bloquear la interfaz. El botón manual sigue disponible.
  function scheduleVideoStallCheck(path) {
    clearTimeout(videoStallTimer);
    videoStallTimer = setTimeout(() => {
      if (!lb.open || lb.currentPath !== path) return;
      const video = lbVideo;
      if (video.readyState >= 1 || video.error) return;
      prepareCurrentVideo();
    }, 6000);
  }

  async function prepareCurrentVideo() {
    const photo = lb.items[lb.index];
    if (!photo || lbVideoPrepare.disabled) return;
    lbVideoPrepare.disabled = true;
    lbVideoPrepare.classList.add('hidden');
    lbVideoLoading.classList.remove('hidden');
    lbVideoSpinner.classList.remove('hidden');
    lbVideoLoadingText.textContent = 'Preparando vídeo… 0%';
    videoPrepareController = new AbortController();
    try {
      const response = await fetch('/api/video/prepare', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ path: photo.path }),
        signal: videoPrepareController.signal,
      });
      if (!response.ok) {
        const text = await response.text().catch(() => '');
        let message = `Error ${response.status}`;
        try {
          const parsed = JSON.parse(text);
          if (parsed && parsed.error) message = parsed.error;
        } catch {
          if (text.trim()) message = text.trim().slice(0, 300);
        }
        throw new Error(message);
      }
      const reader = response.body.getReader();
      const decoder = new TextDecoder();
      let buffer = '';
      let finalUrl = null;
      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let newline;
        while ((newline = buffer.indexOf('\n')) >= 0) {
          const line = buffer.slice(0, newline).trim();
          buffer = buffer.slice(newline + 1);
          if (!line) continue;
          let event;
          try {
            event = JSON.parse(line);
          } catch {
            continue;
          }
          if (typeof event.progress === 'number') {
            lbVideoLoadingText.textContent = `Preparando vídeo… ${Math.round(event.progress * 100)}%`;
          } else if (event.done && event.url) {
            finalUrl = event.url;
          } else if (event.done === false || event.error) {
            throw new Error(event.error || 'No se pudo preparar el vídeo.');
          }
        }
      }
      if (!finalUrl) throw new Error('La preparación del vídeo no terminó.');
      const video = lbVideo;
      video.src = finalUrl;
      video.preload = 'auto';
      video.load();
      video.play().catch(() => {});
      hideVideoLoading();
      toast('Vídeo preparado.', 'success');
    } catch (error) {
      if (error && error.name === 'AbortError') return;
      lbVideoLoading.classList.remove('hidden');
      lbVideoSpinner.classList.add('hidden');
      lbVideoLoadingText.textContent = error.message;
      lbVideoPrepare.classList.remove('hidden');
      lbVideoPrepare.disabled = false;
      toast(error.message, 'error', 5200);
    } finally {
      videoPrepareController = null;
    }
  }
  const lbError = $('lb-error');
  const lbErrorText = $('lb-error-text');
  const lbTop = $('lb-top');
  const lbBottom = $('lb-bottom');
  const lbPrev = $('lb-prev');
  const lbNext = $('lb-next');
  const lbFilename = $('lb-filename');
  const lbCounter = $('lb-counter');
  const lbInfo = $('lb-info');
  const lbInfoList = $('lb-info-list');
  const lbZoomLevel = $('lb-zoom-level');
  const lbTrashBtn = $('lb-trash-btn');
  const lbInfoBtn = $('lb-info-btn');
  const lbFullscreenBtn = $('lb-fullscreen-btn');
  const lbRotateLeft = $('lb-rotate-left');
  const lbRotateRight = $('lb-rotate-right');
  const lbEditBtn = $('lb-edit-btn');
  const lbSlideshow = $('lb-slideshow');
  const lbFavorite = $('lb-favorite');
  const lbCoverBtn = $('lb-cover-btn');
  const coverBtn = $('cover-btn');
  const clearCoverBtn = $('clear-cover-btn');
  const faceCoverBtn = $('face-cover-btn');
  const lbStars = $('lb-stars');

  const lb = {
    open: false,
    items: [],
    index: 0,
    currentPath: null,
    scale: 1,
    tx: 0,
    ty: 0,
    infoOpen: false,
    rotating: false,
    slideshow: false,
    slideshowTimer: 0,
    hideTimer: 0,
    pan: null,
    previousFocus: null,
  };

  // Cajas de rostros: se colocan sobre la caja real de la imagen (sin
  // transformar) y heredan su misma transformación de zoom/paneo.
  function syncFaceOverlay() {
    if (!state.showFaceBoxes || !lb.open || lbIsVideo() || lbImage.classList.contains('hidden')) {
      lbFaces.classList.add('hidden');
      return;
    }
    const width = lbImage.offsetWidth;
    const height = lbImage.offsetHeight;
    if (!width || !height) {
      lbFaces.classList.add('hidden');
      return;
    }
    lbFaces.classList.remove('hidden');
    lbFaces.style.left = `${lbImage.offsetLeft}px`;
    lbFaces.style.top = `${lbImage.offsetTop}px`;
    lbFaces.style.width = `${width}px`;
    lbFaces.style.height = `${height}px`;
    lbFaces.style.transform = lbImage.style.transform || '';
  }

  function updateFaceBoxesButton() {
    lbFacesBtn.classList.toggle('active', state.showFaceBoxes);
    lbFacesBtn.setAttribute('aria-pressed', String(state.showFaceBoxes));
    lbFacesBtn.disabled = lbIsVideo();
  }

  function toggleFaceBoxes() {
    state.showFaceBoxes = !state.showFaceBoxes;
    updateFaceBoxesButton();
    const photo = lb.items[lb.index];
    if (photo) {
      if (state.showFaceBoxes) {
        renderFaceBoxes(photo);
      } else {
        clear(lbFaces);
        lbFaces.classList.add('hidden');
      }
    }
    saveFaceBoxesPreference(state.showFaceBoxes);
  }

  // Guarda el estado del interruptor para que se recuerde entre sesiones.
  async function saveFaceBoxesPreference(value) {
    try {
      const preferences = { ...(state.config?.preferences || {}), show_face_boxes: value };
      const response = await api('/api/config/preferences', {
        method: 'PUT',
        body: preferences,
      });
      applyConfigPayload(response);
    } catch (error) {
      toast(error.message, 'error', 5200);
    }
  }

  function renderFaceBoxes(photo) {
    clear(lbFaces);
    lbFaces.classList.add('hidden');
    if (!photo || photo.kind === 'video') return;
    const width = Number(photo.width) || 0;
    const height = Number(photo.height) || 0;
    if (!width || !height) return;
    api(`/api/faces/photo?path=${encodeURIComponent(photo.path)}`)
      .then((data) => {
        if (!lb.open || lb.items[lb.index]?.path !== photo.path) return;
        clear(lbFaces);
        for (const face of data.faces || []) {
          const named = Boolean(face.person);
          lbFaces.appendChild(
            h(
              'button',
              {
                class: `lb-face-box${named ? ' named' : ''}`,
                type: 'button',
                title: named
                  ? `Cara de ${face.person}`
                  : 'Cara sin nombre · clic para nombrar',
                'aria-label': named ? `Cara de ${face.person}` : 'Cara sin nombre',
                style: {
                  left: `${(face.x / width) * 100}%`,
                  top: `${(face.y / height) * 100}%`,
                  width: `${(face.width / width) * 100}%`,
                  height: `${(face.height / height) * 100}%`,
                },
                onpointerdown: (event) => event.stopPropagation(),
                onclick: (event) => {
                  event.stopPropagation();
                  openFaceEditor(photo, face);
                },
              },
              named ? h('span', { class: 'lb-face-name' }, face.person) : null
            )
          );
        }
        syncFaceOverlay();
      })
      .catch(() => syncFaceOverlay());
  }

  function openFaceEditor(photo, face) {
    let entry = null;
    const formId = 'face-editor-form';
    const input = h('input', {
      class: 'input',
      type: 'text',
      maxlength: 40,
      value: face.person || '',
      autofocus: true,
    });
    input.id = `${formId}-input`;
    const preview = h('img', {
      class: 'face-editor-avatar',
      src: `/api/face/avatar?path=${encodeURIComponent(photo.path)}&index=${face.index}&v=${photo.modified_ms || 0}`,
      alt: '',
    });
    const suggestions = h('div', { class: 'tag-suggestions' });
    for (const person of state.faces.people || []) {
      if (face.person && person.name.toLowerCase() === face.person.toLowerCase()) continue;
      suggestions.appendChild(
        h(
          'button',
          {
            class: 'tag-suggestion',
            type: 'button',
            onclick: () => {
              input.value = person.name;
              input.focus();
            },
          },
          `+ ${person.name}`
        )
      );
    }
    const errorEl = h('p', { class: 'form-error', role: 'alert' });
    const save = async (name) => {
      try {
        await api('/api/faces/face', {
          method: 'PUT',
          body: { path: photo.path, index: face.index, name },
        });
        entry.close();
        await refreshFaces();
        if (lb.open) {
          const current = lb.items[lb.index];
          if (current) {
            renderFaceBoxes(current);
            renderLightboxInfo(current);
          }
        }
        toast(name ? 'Persona asignada.' : 'Nombre quitado.', 'success');
      } catch (error) {
        errorEl.textContent = error.message;
      }
    };
    const form = h(
      'form',
      {
        id: formId,
        class: 'field',
        onsubmit: (event) => {
          event.preventDefault();
          const name = input.value.trim();
          if (!name) {
            errorEl.textContent = 'Escribe un nombre.';
            return;
          }
          save(name);
        },
      },
      h(
        'div',
        { class: 'face-editor-head' },
        preview,
        h(
          'div',
          {},
          h('label', { for: input.id }, 'Persona en esta cara'),
          input
        )
      ),
      suggestions,
      errorEl
    );
    const footer = [
      h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
    ];
    if (face.person) {
      footer.push(
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => save(null) }, 'Quitar nombre')
      );
    }
    footer.push(h('button', { class: 'btn btn-primary', type: 'submit', form: formId }, 'Guardar'));
    entry = openModal({
      title: 'Nombrar rostro',
      description: basename(photo.path),
      body: form,
      footer,
    });
  }

  function resetLightboxZoom(animate = false) {
    lb.scale = 1;
    lb.tx = 0;
    lb.ty = 0;
    lb.pan = null;
    lbStage.classList.remove('can-pan', 'is-panning');
    if (animate) {
      lbStage.classList.add('is-resetting');
      clearTimeout(lb.resetTimer);
      lb.resetTimer = setTimeout(() => lbStage.classList.remove('is-resetting'), 190);
    }
    lbImage.style.transform = '';
    syncFaceOverlay();
    updateZoomLabel();
  }

  function updateZoomLabel() {
    lbZoomLevel.textContent = `${Math.round(lb.scale * 100)}%`;
  }

  function applyZoomTransform(animate = false) {
    if (animate) {
      lbStage.classList.add('is-zooming');
      clearTimeout(lb.zoomTimer);
      lb.zoomTimer = setTimeout(() => lbStage.classList.remove('is-zooming'), 180);
    }
    lbImage.style.transform = `translate(${lb.tx.toFixed(2)}px, ${lb.ty.toFixed(2)}px) scale(${lb.scale.toFixed(4)})`;
    syncFaceOverlay();
    lbStage.classList.toggle('can-pan', lb.scale > 1.001);
    updateZoomLabel();
  }

  function clampPan() {
    const width = lbImage.clientWidth;
    const height = lbImage.clientHeight;
    if (!width || !height) return;
    const stageW = lbStage.clientWidth;
    const stageH = lbStage.clientHeight;
    const scaledW = width * lb.scale;
    const scaledH = height * lb.scale;
    const maxX = Math.max(0, (scaledW - stageW) / 2);
    const maxY = Math.max(0, (scaledH - stageH) / 2);
    lb.tx = Math.min(maxX, Math.max(-maxX, lb.tx));
    lb.ty = Math.min(maxY, Math.max(-maxY, lb.ty));
  }

  function zoomAt(newScale, clientX, clientY) {
    const width = lbImage.clientWidth;
    const height = lbImage.clientHeight;
    if (!width || !height) return;
    const rect = lbStage.getBoundingClientRect();
    const ox = clientX - (rect.left + rect.width / 2);
    const oy = clientY - (rect.top + rect.height / 2);
    const clamped = Math.min(8, Math.max(1, newScale));
    const ratio = clamped / lb.scale;
    lb.tx = ox - (ox - lb.tx) * ratio;
    lb.ty = oy - (oy - lb.ty) * ratio;
    lb.scale = clamped;
    if (lb.scale <= 1.001) {
      lb.scale = 1;
      lb.tx = 0;
      lb.ty = 0;
    } else {
      clampPan();
    }
    applyZoomTransform(true);
  }

  function zoomByStep(direction) {
    const rect = lbStage.getBoundingClientRect();
    const cx = rect.left + rect.width / 2;
    const cy = rect.top + rect.height / 2;
    zoomAt(lb.scale * (direction > 0 ? 1.28 : 1 / 1.28), cx, cy);
  }

  function slideshowSeconds() {
    const prefs = (state.config && state.config.preferences) || {};
    return Math.min(60, Math.max(2, Number(prefs.slideshow_seconds) || 5));
  }

  function updateSlideshowButton() {
    const use = lbSlideshow.querySelector('use');
    if (use) use.setAttribute('href', lb.slideshow ? '#i-pause' : '#i-play');
    lbSlideshow.classList.toggle('active', lb.slideshow);
    lbSlideshow.setAttribute('aria-pressed', lb.slideshow ? 'true' : 'false');
    lbSlideshow.title = lb.slideshow ? 'Detener presentación (P)' : 'Presentación automática (P)';
  }

  function stopSlideshow() {
    lb.slideshow = false;
    clearTimeout(lb.slideshowTimer);
    lb.slideshowTimer = 0;
    updateSlideshowButton();
  }

  function slideshowAdvance() {
    if (lb.items.length === 0) return;
    lb.index = lb.index + 1 >= lb.items.length ? 0 : lb.index + 1;
    showLightboxPhoto();
  }

  function scheduleSlideshow() {
    clearTimeout(lb.slideshowTimer);
    lb.slideshowTimer = 0;
    if (!lb.slideshow || !lb.open) return;
    // Los vídeos avanzan al terminar (evento ended), no por temporizador.
    if (lbIsVideo()) return;
    lb.slideshowTimer = setTimeout(() => {
      if (!lb.open || !lb.slideshow) return;
      slideshowAdvance();
    }, slideshowSeconds() * 1000);
  }

  function toggleSlideshow() {
    if (!lb.open) return;
    if (lb.slideshow) {
      stopSlideshow();
      return;
    }
    lb.slideshow = true;
    updateSlideshowButton();
    scheduleSlideshow();
    if (lbIsVideo()) lbVideo.play().catch(() => {});
  }

  function showLightboxControls() {
    if (!lb.open) return;
    lightbox.classList.remove('controls-hidden');
    clearTimeout(lb.hideTimer);
    if (modalStack.length > 0 || lb.infoOpen) return;
    lb.hideTimer = setTimeout(() => {
      if (lb.open && modalStack.length === 0 && !lb.infoOpen && !lb.pan) {
        lightbox.classList.add('controls-hidden');
      }
    }, 2000);
  }

  function setLightboxInfo(open) {
    lb.infoOpen = Boolean(open);
    lbInfo.classList.toggle('hidden', !lb.infoOpen);
    lbInfoBtn.setAttribute('aria-pressed', lb.infoOpen ? 'true' : 'false');
    if (lb.infoOpen) {
      lightbox.classList.remove('controls-hidden');
      clearTimeout(lb.hideTimer);
    } else if (lb.open) {
      showLightboxControls();
    }
  }

  function mediaCountText(count) {
    return `${count} ${count === 1 ? 'elemento' : 'elementos'}`;
  }

  function formatBytes(bytes) {
    const value = Number(bytes);
    if (!Number.isFinite(value) || value < 0) return '—';
    if (value < 1024) return `${value} B`;
    const units = ['KB', 'MB', 'GB', 'TB'];
    let size = value / 1024;
    let unit = 0;
    while (size >= 1024 && unit < units.length - 1) {
      size /= 1024;
      unit += 1;
    }
    return `${size.toFixed(size >= 10 ? 1 : 2)} ${units[unit]}`;
  }

  function formatTimestamp(seconds) {
    if (!Number.isFinite(seconds)) return '—';
    try {
      return new Intl.DateTimeFormat('es-ES', { dateStyle: 'long', timeStyle: 'medium' }).format(new Date(seconds * 1000));
    } catch {
      return new Date(seconds * 1000).toLocaleString();
    }
  }

  function infoSections(photo) {
    return [
      [
        'Archivo',
        [
          ['Nombre', photo.filename],
          ['Tipo', photo.kind === 'video' ? 'Vídeo' : 'Imagen'],
          ['Formato', String(photo.format || '').toUpperCase() || '—'],
          ['Tamaño', formatBytes(photo.size_bytes)],
          ['Dimensiones', `${photo.width} × ${photo.height} px`],
          ['Aspecto', Number(photo.aspect_ratio || 0).toFixed(2)],
          ...(photo.kind === 'video' && photo.duration_ms
            ? [['Duración', formatVideoDuration(photo.duration_ms / 1000)]]
            : []),
          ...(photo.kind === 'video' && photo.video_codec
            ? [['Vídeo', String(photo.video_codec).toUpperCase()]]
            : []),
          ...(photo.kind === 'video' && photo.audio_codec
            ? [['Audio', String(photo.audio_codec).toUpperCase()]]
            : []),
        ],
      ],
      [
        'Fechas',
        [
          [
            'Captura',
            `${formatTimestamp(photo.taken_at)}${photo.has_exif_date ? '' : ' (fecha de archivo)'}`,
          ],
          ['Modificado', formatTimestamp((photo.modified_ms || 0) / 1000)],
        ],
      ],
      [
        'Ubicación',
        [
          ['Carpeta', photo.folder],
          ['Ruta completa', photo.path],
        ],
      ],
    ];
  }

  // Secciones de información, plegables y con filas compactas.
  function infoDetails(photo, { marks = false } = {}) {
    const list = h('div', { class: 'lb-info-list' });
    for (const [index, [title, rows]] of infoSections(photo).entries()) {
      const sectionEl = h('details', { class: 'lb-info-section', open: index === 0 });
      sectionEl.appendChild(h('summary', {}, title));
      for (const [label, value] of rows) {
        sectionEl.appendChild(
          h(
            'div',
            { class: 'lb-info-row' },
            h('dt', {}, label),
            h('dd', {}, String(value ?? '—'))
          )
        );
      }
      list.appendChild(sectionEl);
    }
    if (marks) {
      const mark = markFor(photo.path);
      const parts = [];
      if (mark.favorite) parts.push('Favorita');
      if (mark.rating > 0) parts.push(`★${mark.rating}`);
      if (mark.tags.length > 0) parts.push(mark.tags.join(', '));
      list.appendChild(
        h(
          'details',
          { class: 'lb-info-section', open: true },
          h('summary', {}, 'Marcadores'),
          h(
            'div',
            { class: 'lb-info-row' },
            h('dt', {}, 'Estado'),
            h('dd', {}, parts.length ? parts.join(' · ') : 'Sin marcar')
          )
        )
      );
    }
    return list;
  }

  // Personas detectadas en la foto, como chips dentro del panel.
  function renderPeopleChips(photo) {
    const container = h('div', { class: 'face-chips' });
    api(`/api/faces/photo?path=${encodeURIComponent(photo.path)}`)
      .then((data) => {
        if (!container.isConnected) return;
        clear(container);
        const people = data.people || [];
        const faces = data.faces || [];
        if (faces.length === 0) {
          container.appendChild(
            h('span', { class: 'settings-hint' }, 'Sin caras analizadas.')
          );
          return;
        }
        for (const person of people) {
          container.appendChild(
            h(
              'button',
              {
                class: 'face-chip-sm',
                type: 'button',
                title: `Ver fotos de ${person}`,
                onclick: () => {
                  closeLightbox();
                  navigate({ kind: 'face', person });
                },
              },
              icon('face'),
              h('span', {}, person)
            )
          );
        }
        const unnamed = faces.filter((face) => !face.person).length;
        if (unnamed > 0) {
          container.appendChild(
            h('span', { class: 'face-chip-sm muted' }, `${unnamed} sin nombre`)
          );
        }
      })
      .catch((error) => {
        if (!container.isConnected) return;
        clear(container);
        container.appendChild(h('span', { class: 'settings-hint' }, error.message));
      });
    return container;
  }

  function renderLightboxInfo(photo) {
    clear(lbInfoList);
    const details = infoDetails(photo);
    while (details.firstChild) lbInfoList.appendChild(details.firstChild);
    lbInfoList.appendChild(renderMarksEditor(photo));
  }

  // Información sola, sin abrir la foto en el visor.
  function openInfoModal(photo) {
    let entry = null;
    entry = openModal({
      title: 'Información',
      description: photo.filename,
      body: infoDetails(photo, { marks: true }),
      footer: [
        h(
          'button',
          { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() },
          'Cerrar'
        ),
      ],
    });
  }

  for (let value = 1; value <= 5; value += 1) {
    lbStars.appendChild(
      h(
        'button',
        {
          class: 'mark-star',
          type: 'button',
          title: `${value} ${value === 1 ? 'estrella' : 'estrellas'}`,
          'aria-label': `${value} estrellas`,
          onclick: () => {
            const photo = lb.items[lb.index];
            if (!photo) return;
            const mark = markFor(photo.path);
            saveMark(photo.path, {
              ...mark,
              rating: mark.rating === value ? 0 : value,
            });
          },
        },
        icon('star')
      )
    );
  }

  function updateMarksBar(photo) {
    const mark = markFor(photo.path);
    [...lbStars.children].forEach((star, index) => {
      star.classList.toggle('active', mark.rating >= index + 1);
    });
  }

  function updateFavoriteButton(photo) {
    const mark = markFor(photo.path);
    lbFavorite.classList.toggle('active', mark.favorite);
    lbFavorite.setAttribute('aria-pressed', mark.favorite ? 'true' : 'false');
    lbFavorite.title = mark.favorite ? 'Quitar de favoritas' : 'Marcar como favorita';
  }

  function renderMarksEditor(photo) {
    const favoriteBtn = h(
      'button',
      {
        class: 'mark-action',
        type: 'button',
        title: 'Favorita',
        onclick: () => {
          const current = markFor(photo.path);
          saveMark(photo.path, { ...current, favorite: !current.favorite });
        },
      },
      icon('heart')
    );
    if (markFor(photo.path).favorite) favoriteBtn.classList.add('active');

    const stars = h('div', { class: 'mark-stars' });
    const rating = markFor(photo.path).rating;
    for (let value = 1; value <= 5; value += 1) {
      const star = h(
        'button',
        {
          class: `mark-star${rating >= value ? ' active' : ''}`,
          type: 'button',
          title: `${value} ${value === 1 ? 'estrella' : 'estrellas'}`,
          'aria-label': `${value} estrellas`,
          onclick: () => {
            const current = markFor(photo.path);
            saveMark(photo.path, {
              ...current,
              rating: current.rating === value ? 0 : value,
            });
          },
        },
        icon('star')
      );
      stars.appendChild(star);
    }

    const chips = h('div', { class: 'mark-tags' });
    for (const tag of markFor(photo.path).tags) {
      chips.appendChild(
        h(
          'span',
          { class: 'mark-tag' },
          tag,
          h(
            'button',
            {
              type: 'button',
              title: `Quitar ${tag}`,
              onclick: () => {
                const current = markFor(photo.path);
                saveMark(photo.path, {
                  ...current,
                  tags: current.tags.filter((item) => item !== tag),
                });
              },
            },
            icon('close')
          )
        )
      );
    }
    const input = h('input', {
      class: 'input mark-tag-input',
      type: 'text',
      maxlength: 40,
      placeholder: 'Añadir etiqueta y pulsar Enter',
    });
    // Sugerencias: etiquetas conocidas que aún no lleva la foto, sin
    // reemplazar el campo libre de siempre.
    const currentTags = new Set(markFor(photo.path).tags.map((tag) => tag.toLowerCase()));
    const known = new Map();
    for (const tag of state.knownTags) known.set(tag.toLowerCase(), tag);
    for (const mark of state.marks.values()) {
      for (const tag of mark.tags || []) known.set(tag.toLowerCase(), tag);
    }
    const suggestions = h('div', { class: 'tag-suggestions' });
    for (const [key, tag] of known) {
      if (currentTags.has(key)) continue;
      suggestions.appendChild(
        h(
          'button',
          {
            class: 'tag-suggestion',
            type: 'button',
            onclick: () => {
              const current = markFor(photo.path);
              saveMark(photo.path, { ...current, tags: [...current.tags, tag] });
            },
          },
          `+ ${tag}`
        )
      );
    }
    input.addEventListener('keydown', async (event) => {
      if (event.key !== 'Enter') return;
      event.preventDefault();
      const value = input.value.trim();
      if (!value) return;
      const current = markFor(photo.path);
      const saved = await saveMark(photo.path, { ...current, tags: [...current.tags, value] });
      if (saved) lbInfoList.querySelector('.mark-tag-input')?.focus();
    });

    return h(
      'div',
      { class: 'lb-marks' },
      h(
        'div',
        { class: 'lb-info-row' },
        h('dt', {}, 'Marcadores'),
        h('dd', {}, h('div', { class: 'mark-actions' }, favoriteBtn, stars))
      ),
      h('div', { class: 'lb-info-row' }, h('dt', {}, 'Etiquetas'), h('dd', {}, chips, input, suggestions)),
      h('div', { class: 'lb-info-row' }, h('dt', {}, 'Personas'), h('dd', {}, renderPeopleChips(photo)))
    );
  }

  function lbIsVideo() {
    const photo = lb.items[lb.index];
    return !!photo && photo.kind === 'video';
  }

  function stopVideo() {
    const video = lbVideo;
    if (!video) return;
    resetVideoLoading();
    if (!video.paused) video.pause();
    video.removeAttribute('src');
    video.load();
  }

  function toggleVideoPlayback() {
    const video = lbVideo;
    if (!video || !lb.open || !lbIsVideo()) return;
    if (video.paused) {
      video.play().catch(() => {});
    } else {
      video.pause();
    }
  }

  function loadLightboxImage(path, photo) {
    lbImage.removeAttribute('src');
    lbImage.onload = () => {
      if (lb.currentPath !== path) return;
      lbImage.classList.add('ready');
      syncFaceOverlay();
    };
    lbImage.onerror = () => {
      if (lb.currentPath !== path) return;
      lbImage.classList.remove('ready');
      lbImage.removeAttribute('src');
      lbErrorText.textContent = `No se pudo cargar «${photo.filename}». Puede que el archivo ya no exista o no sea una imagen válida.`;
      lbError.classList.remove('hidden');
    };
    lbImage.src = photoUrl(photo);
  }

  function updateRotateButtons() {
    const photo = lb.items[lb.index];
    const rotatable =
      !!photo &&
      photo.kind !== 'video' &&
      ROTATABLE_FORMATS.has(String(photo.format || '').toLowerCase());
    lbRotateLeft.disabled = !rotatable || lb.rotating;
    lbRotateRight.disabled = !rotatable || lb.rotating;
    // La presentación automática no aplica a vídeos, igual que el giro.
    lbSlideshow.disabled = lbIsVideo();
  }

  // Gira la foto y guarda la orientación en su EXIF original para que otras
  // aplicaciones la muestren igual. La imagen se recarga con la nueva versión.
  // Gira la foto y guarda la orientación en su EXIF. Se usa igual desde el
  // visor y desde los botones de las esquinas de cada tarjeta.
  // Marca un archivo como cambiado por la propia app: el vigilante enviará su
  // evento, pero la vista ya está actualizada y no debe recargarse entera.
  function rememberSelfChange(path) {
    state.selfChanges.set(path, Date.now() + 6000);
  }

  async function rotatePhoto(photo, clockwise) {
    rememberSelfChange(photo.path);
    const response = await api('/api/photo/orientation', {
      method: 'POST',
      body: { path: photo.path, direction: clockwise ? 'cw' : 'ccw' },
    });
    photo.modified_ms = response.modified_ms;
    photo.orientation = response.orientation;
    if (response.swapped) {
      const width = photo.width;
      photo.width = photo.height;
      photo.height = width;
      photo.aspect_ratio = photo.height > 0 ? photo.width / photo.height : 1;
    }
    refreshCardThumbnail(photo, response.swapped);
    return response;
  }

  async function rotateLightbox(clockwise) {
    if (!lb.open || lb.rotating) return;
    const photo = lb.items[lb.index];
    if (!photo || photo.kind === 'video') return;
    lb.rotating = true;
    updateRotateButtons();
    try {
      await rotatePhoto(photo, clockwise);
      showLightboxPhoto();
      toast('Orientación guardada en la foto.', 'success');
    } catch (error) {
      toast(error.message, 'error', 5200);
    } finally {
      lb.rotating = false;
      updateRotateButtons();
    }
  }


  // -------------------------------------------------------------------------
  // Editor de fotos y vídeo
  // -------------------------------------------------------------------------

  const EDITABLE_IMAGE_FORMATS = new Set(['jpg', 'jpeg', 'jfif', 'png', 'webp', 'tif', 'tiff']);
  const EDITABLE_VIDEO_FORMATS = new Set(['mp4', 'm4v', 'mov', 'webm', 'mkv', 'avi', 'ogv', 'ogg']);
  // Lado mayor de la copia de trabajo del editor: suficiente para ver el
  // resultado y ajustar el recorte sin ocupar cientos de MB en memoria.
  const EDITOR_PREVIEW_MAX = 1400;
  const CROP_MIN = 0.02;

  function editFormat(photo) {
    return String((photo && photo.format) || '').toLowerCase();
  }

  function editSupport(photo) {
    if (!photo) return { ok: false, reason: 'No hay ningún elemento abierto.' };
    const format = editFormat(photo);
    if (photo.kind === 'video') {
      if (!EDITABLE_VIDEO_FORMATS.has(format)) {
        return {
          ok: false,
          reason: `El editor de vídeo admite MP4, M4V, MOV, WebM, MKV, AVI, OGV y OGG; este archivo es ${format.toUpperCase() || 'desconocido'}.`,
        };
      }
      if (!state.capabilities.video_edit) {
        return { ok: false, reason: 'La edición de vídeo necesita ffmpeg y ffprobe disponibles.' };
      }
      if (!photo.duration_ms) return { ok: false, reason: 'No se pudo leer la duración del vídeo.' };
      return { ok: true };
    }
    if (!EDITABLE_IMAGE_FORMATS.has(format)) {
      return {
        ok: false,
        reason: `El editor de fotos admite JPEG, PNG, WebP y TIFF; este archivo es ${format.toUpperCase() || 'desconocido'}.`,
      };
    }
    return { ok: true };
  }

  function updateEditButton() {
    if (!lbEditBtn) return;
    const support = editSupport(lb.items[lb.index]);
    lbEditBtn.disabled = !support.ok;
    lbEditBtn.title = support.ok ? 'Editar (E)' : support.reason;
  }

  function openEditor(photo) {
    const support = editSupport(photo);
    if (!support.ok) {
      toast(support.reason, 'info', 4600);
      return;
    }
    if (photo.kind === 'video') openVideoEditor(photo);
    else openPhotoEditor(photo);
  }

  function clamp01(value) {
    return Math.min(1, Math.max(0, value));
  }

  function isFullCrop(crop) {
    return crop.x < 1e-4 && crop.y < 1e-4 && crop.w > 1 - 1e-4 && crop.h > 1 - 1e-4;
  }

  function formatClock(seconds) {
    const value = Math.max(0, Number(seconds) || 0);
    const minutes = Math.floor(value / 60);
    const rest = value - minutes * 60;
    return `${minutes}:${rest.toFixed(1).padStart(4, '0')}`;
  }

  // La miniatura y el Lightbox usan `modified_ms` como versión: al cambiarlo
  // se piden la miniatura y la imagen nuevas.
  function refreshCardThumbnail(photo, relayout = false) {
    const entry = state.gridSections.find((item) => item.cards.has(photo.path));
    if (!entry) return;
    const card = entry.cards.get(photo.path);
    const img = card && card.querySelector('img');
    if (img) {
      img.classList.remove('loaded');
      card.classList.remove('card-broken');
      img.dataset.thumbSrc = thumbUrl(photo);
      img.removeAttribute('src');
      delete img.dataset.thumbObserved;
      if (!state.thumbsPaused) loadCardThumb(img);
    }
    if (relayout) layoutSection(entry);
  }

  function applyEditedMetadata(photo, data, relayout) {
    if (!photo || !data) return;
    rememberSelfChange(photo.path);
    if (typeof data.modified_ms === 'number') photo.modified_ms = data.modified_ms;
    if (data.width && data.height) {
      photo.width = data.width;
      photo.height = data.height;
      photo.aspect_ratio = data.width / data.height;
    }
    if (typeof data.taken_at === 'number' && data.taken_at > 0) {
      photo.taken_at = data.taken_at;
      const date = new Date(data.taken_at * 1000);
      photo.date = `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`;
      photo.has_exif_date = true;
    }
    if (typeof data.size_bytes === 'number') photo.size_bytes = data.size_bytes;
    if (typeof data.orientation === 'number') photo.orientation = data.orientation;
    if ('duration_ms' in data) photo.duration_ms = data.duration_ms;
    state.photoByPath.set(photo.path, photo);
    refreshCardThumbnail(photo, relayout);
  }

  // Ajustes de color con la misma fórmula que aplica el servidor.
  function adjustCanvasColors(context, canvas, brightness, contrast, saturation) {
    const frame = context.getImageData(0, 0, canvas.width, canvas.height);
    const pixels = frame.data;
    for (let index = 0; index < pixels.length; index += 4) {
      let r = (pixels[index] / 255) * brightness;
      let g = (pixels[index + 1] / 255) * brightness;
      let b = (pixels[index + 2] / 255) * brightness;
      r = (r - 0.5) * contrast + 0.5;
      g = (g - 0.5) * contrast + 0.5;
      b = (b - 0.5) * contrast + 0.5;
      const luma = 0.2126 * r + 0.7152 * g + 0.0722 * b;
      r = luma + (r - luma) * saturation;
      g = luma + (g - luma) * saturation;
      b = luma + (b - luma) * saturation;
      pixels[index] = Math.round(Math.min(1, Math.max(0, r)) * 255);
      pixels[index + 1] = Math.round(Math.min(1, Math.max(0, g)) * 255);
      pixels[index + 2] = Math.round(Math.min(1, Math.max(0, b)) * 255);
    }
    context.putImageData(frame, 0, 0);
  }

  function drawCropOverlay(context, canvas, crop) {
    const width = canvas.width;
    const height = canvas.height;
    const x = Math.round(crop.x * width);
    const y = Math.round(crop.y * height);
    const w = Math.round(crop.w * width);
    const h = Math.round(crop.h * height);
    context.save();
    context.fillStyle = 'rgba(0, 0, 0, 0.52)';
    context.fillRect(0, 0, width, y);
    context.fillRect(0, y + h, width, height - y - h);
    context.fillRect(0, y, x, h);
    context.fillRect(x + w, y, width - x - w, h);
    context.strokeStyle = 'rgba(255, 255, 255, 0.92)';
    context.lineWidth = Math.max(1.5, width / 700);
    context.strokeRect(x + 0.5, y + 0.5, Math.max(1, w - 1), Math.max(1, h - 1));
    context.strokeStyle = 'rgba(255, 255, 255, 0.28)';
    context.beginPath();
    for (const fraction of [1 / 3, 2 / 3]) {
      context.moveTo(x + w * fraction, y);
      context.lineTo(x + w * fraction, y + h);
      context.moveTo(x, y + h * fraction);
      context.lineTo(x + w, y + h * fraction);
    }
    context.stroke();
    const handle = Math.max(8, width / 90);
    context.fillStyle = '#ffffff';
    for (const [cx, cy] of [
      [x, y],
      [x + w, y],
      [x, y + h],
      [x + w, y + h],
    ]) {
      context.fillRect(cx - handle / 2, cy - handle / 2, handle, handle);
    }
    context.restore();
  }

  function openPhotoEditor(photo) {
    let entry = null;
    let loaded = false;
    let saving = false;
    let baseCanvas = null;
    let transformedCanvas = null;
    let frame = 0;
    let drag = null;

    const freshEdit = () => ({
      turns: 0,
      flipH: false,
      flipV: false,
      crop: { x: 0, y: 0, w: 1, h: 1 },
      brightness: 1,
      contrast: 1,
      saturation: 1,
    });
    let edit = freshEdit();
    const history = [];
    let historyIndex = -1;

    const canvas = h('canvas', { class: 'editor-canvas', 'aria-label': 'Vista previa de la edición' });
    const context = canvas.getContext('2d');
    const status = h('p', { class: 'editor-status', role: 'status' });
    const image = new Image();
    image.decoding = 'async';

    const snapshot = () => JSON.parse(JSON.stringify(edit));
    function pushHistory() {
      history.splice(historyIndex + 1);
      history.push(snapshot());
      if (history.length > 120) history.shift();
      historyIndex = history.length - 1;
      syncHistoryButtons();
    }
    function syncHistoryButtons() {
      undoBtn.disabled = historyIndex <= 0;
      redoBtn.disabled = historyIndex >= history.length - 1;
    }
    function restoreHistory(index) {
      if (index < 0 || index >= history.length) return;
      historyIndex = index;
      edit = JSON.parse(JSON.stringify(history[index]));
      syncHistoryButtons();
      syncControls();
      scheduleRender();
    }

    const undoBtn = h('button', { class: 'icon-btn editor-btn', type: 'button', title: 'Deshacer', 'aria-label': 'Deshacer', onclick: () => restoreHistory(historyIndex - 1) }, icon('undo'));
    const redoBtn = h('button', { class: 'icon-btn editor-btn', type: 'button', title: 'Rehacer', 'aria-label': 'Rehacer', onclick: () => restoreHistory(historyIndex + 1) }, icon('redo'));
    const saveBtn = h('button', { class: 'btn btn-primary', type: 'button', disabled: true }, icon('check'), h('span', {}, 'Guardar cambios'));
    const cancelBtn = h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry && entry.close() }, 'Cancelar');

    const controls = {};
    function slider(key, label, min, max, step) {
      const input = h('input', { class: 'editor-slider', type: 'range', min, max, step, value: edit[key], 'aria-label': label });
      const value = h('span', { class: 'editor-slider-value' }, `${Math.round(edit[key] * 100)}%`);
      input.addEventListener('input', () => {
        edit[key] = Number(input.value);
        value.textContent = `${Math.round(edit[key] * 100)}%`;
        scheduleRender();
      });
      input.addEventListener('change', pushHistory);
      controls[key] = { input, value };
      return h('label', { class: 'editor-slider-row' }, h('span', { class: 'editor-slider-label' }, label), input, value);
    }
    function syncControls() {
      for (const key of ['brightness', 'contrast', 'saturation']) {
        const control = controls[key];
        if (!control) continue;
        control.input.value = String(edit[key]);
        control.value.textContent = `${Math.round(edit[key] * 100)}%`;
      }
    }

    function transformButton(iconName, label, action) {
      return h('button', {
        class: 'icon-btn editor-btn',
        type: 'button',
        title: label,
        'aria-label': label,
        onclick: () => {
          action();
          pushHistory();
          scheduleRender();
        },
      }, icon(iconName));
    }

    function scheduleRender() {
      if (frame) return;
      frame = requestAnimationFrame(() => {
        frame = 0;
        render();
      });
    }

    function render() {
      if (!loaded) return;
      const swap = edit.turns % 2 === 1;
      const outWidth = swap ? baseCanvas.height : baseCanvas.width;
      const outHeight = swap ? baseCanvas.width : baseCanvas.height;
      if (!transformedCanvas) transformedCanvas = document.createElement('canvas');
      transformedCanvas.width = outWidth;
      transformedCanvas.height = outHeight;
      const transformed = transformedCanvas.getContext('2d');
      transformed.save();
      transformed.translate(outWidth / 2, outHeight / 2);
      transformed.rotate((edit.turns * Math.PI) / 2);
      transformed.scale(edit.flipH ? -1 : 1, edit.flipV ? -1 : 1);
      transformed.drawImage(baseCanvas, -baseCanvas.width / 2, -baseCanvas.height / 2);
      transformed.restore();

      canvas.width = outWidth;
      canvas.height = outHeight;
      context.drawImage(transformedCanvas, 0, 0);
      const adjusting =
        Math.abs(edit.brightness - 1) > 1e-6 ||
        Math.abs(edit.contrast - 1) > 1e-6 ||
        Math.abs(edit.saturation - 1) > 1e-6;
      if (adjusting) {
        adjustCanvasColors(context, canvas, edit.brightness, edit.contrast, edit.saturation);
      }
      drawCropOverlay(context, canvas, edit.crop);
    }

    function canvasPoint(event) {
      const rect = canvas.getBoundingClientRect();
      return {
        x: ((event.clientX - rect.left) / Math.max(1, rect.width)) * canvas.width,
        y: ((event.clientY - rect.top) / Math.max(1, rect.height)) * canvas.height,
      };
    }

    function cropHandleAt(point) {
      const x = edit.crop.x * canvas.width;
      const y = edit.crop.y * canvas.height;
      const w = edit.crop.w * canvas.width;
      const h = edit.crop.h * canvas.height;
      const threshold = Math.max(10, canvas.width / 70);
      for (const [name, cx, cy] of [
        ['nw', x, y],
        ['ne', x + w, y],
        ['sw', x, y + h],
        ['se', x + w, y + h],
      ]) {
        if (Math.hypot(point.x - cx, point.y - cy) <= threshold) return name;
      }
      return null;
    }

    canvas.addEventListener('pointerdown', (event) => {
      if (!loaded || saving || event.button !== 0) return;
      const point = canvasPoint(event);
      const handle = cropHandleAt(point);
      const x = edit.crop.x * canvas.width;
      const y = edit.crop.y * canvas.height;
      const w = edit.crop.w * canvas.width;
      const h = edit.crop.h * canvas.height;
      const inside = point.x >= x && point.x <= x + w && point.y >= y && point.y <= y + h;
      if (!handle && !inside) return;
      drag = { mode: handle || 'move', start: point, crop: { ...edit.crop }, changed: false };
      try {
        canvas.setPointerCapture(event.pointerId);
      } catch {
        /* los eventos sintéticos no tienen captura de puntero */
      }
      event.preventDefault();
    });

    canvas.addEventListener('pointermove', (event) => {
      if (!drag) {
        if (loaded) {
          const handle = cropHandleAt(canvasPoint(event));
          canvas.style.cursor = handle
            ? handle === 'nw' || handle === 'se'
              ? 'nwse-resize'
              : 'nesw-resize'
            : 'move';
        }
        return;
      }
      const point = canvasPoint(event);
      const dx = (point.x - drag.start.x) / Math.max(1, canvas.width);
      const dy = (point.y - drag.start.y) / Math.max(1, canvas.height);
      if (drag.mode === 'move') {
        edit.crop.x = Math.min(1 - edit.crop.w, Math.max(0, drag.crop.x + dx));
        edit.crop.y = Math.min(1 - edit.crop.h, Math.max(0, drag.crop.y + dy));
      } else {
        const right = drag.crop.x + drag.crop.w;
        const bottom = drag.crop.y + drag.crop.h;
        let x0 = drag.crop.x;
        let y0 = drag.crop.y;
        let x1 = right;
        let y1 = bottom;
        if (drag.mode.includes('w')) x0 = Math.min(right - CROP_MIN, Math.max(0, drag.crop.x + dx));
        if (drag.mode.includes('e')) x1 = Math.max(x0 + CROP_MIN, Math.min(1, right + dx));
        if (drag.mode.includes('n')) y0 = Math.min(bottom - CROP_MIN, Math.max(0, drag.crop.y + dy));
        if (drag.mode.includes('s')) y1 = Math.max(y0 + CROP_MIN, Math.min(1, bottom + dy));
        edit.crop = { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
      }
      drag.changed = true;
      scheduleRender();
    });

    function endCropDrag() {
      if (!drag) return;
      const changed = drag.changed;
      drag = null;
      if (changed) pushHistory();
    }
    canvas.addEventListener('pointerup', endCropDrag);
    canvas.addEventListener('pointercancel', endCropDrag);

    image.onload = () => {
      loaded = true;
      const naturalWidth = image.naturalWidth || image.width;
      const naturalHeight = image.naturalHeight || image.height;
      const scale = Math.min(1, EDITOR_PREVIEW_MAX / Math.max(naturalWidth, naturalHeight));
      baseCanvas = document.createElement('canvas');
      baseCanvas.width = Math.max(1, Math.round(naturalWidth * scale));
      baseCanvas.height = Math.max(1, Math.round(naturalHeight * scale));
      baseCanvas.getContext('2d').drawImage(image, 0, 0, baseCanvas.width, baseCanvas.height);
      history.length = 0;
      history.push(snapshot());
      historyIndex = 0;
      syncHistoryButtons();
      saveBtn.disabled = false;
      status.textContent = `${naturalWidth} × ${naturalHeight} px · vista previa al ${Math.round(scale * 100)}%`;
      render();
    };
    image.onerror = () => {
      status.textContent = 'No se pudo cargar la imagen para editarla.';
    };
    image.src = photoUrl(photo);

    saveBtn.addEventListener('click', async () => {
      if (saving || !loaded) return;
      saving = true;
      entry.busy = true;
      saveBtn.disabled = true;
      cancelBtn.disabled = true;
      status.textContent = 'Guardando la foto editada…';
      try {
        const payload = {
          crop: isFullCrop(edit.crop)
            ? null
            : { x: edit.crop.x, y: edit.crop.y, width: edit.crop.w, height: edit.crop.h },
          quarter_turns: edit.turns,
          flip_h: edit.flipH,
          flip_v: edit.flipV,
          brightness: edit.brightness,
          contrast: edit.contrast,
          saturation: edit.saturation,
        };
        const response = await api('/api/photo/edit', {
          method: 'POST',
          body: { path: photo.path, edit: payload },
        });
        entry.busy = false;
        entry.close();
        applyEditedMetadata(photo, response, true);
        if (lb.open) showLightboxPhoto();
        toast('Foto guardada.', 'success');
      } catch (error) {
        status.textContent = error.message;
        toast(error.message, 'error', 5200);
      } finally {
        saving = false;
        entry.busy = false;
        if (!entry.closed) {
          saveBtn.disabled = false;
          cancelBtn.disabled = false;
        }
      }
    });

    const shell = h(
      'div',
      { class: 'editor-shell' },
      h('div', { class: 'editor-canvas-area' }, canvas),
      h(
        'div',
        { class: 'editor-sidebar' },
        h(
          'div',
          { class: 'editor-group' },
          h('h3', {}, 'Transformar'),
          h(
            'div',
            { class: 'editor-buttons' },
            transformButton('rotate-left', 'Girar a la izquierda', () => {
              edit.turns = (edit.turns + 3) % 4;
            }),
            transformButton('rotate-right', 'Girar a la derecha', () => {
              edit.turns = (edit.turns + 1) % 4;
            }),
            transformButton('flip-h', 'Voltear horizontalmente', () => {
              edit.flipH = !edit.flipH;
            }),
            transformButton('flip-v', 'Voltear verticalmente', () => {
              edit.flipV = !edit.flipV;
            }),
            h('button', {
              class: 'icon-btn editor-btn',
              type: 'button',
              title: 'Restablecer la edición',
              'aria-label': 'Restablecer la edición',
              onclick: () => {
                edit = freshEdit();
                pushHistory();
                syncControls();
                scheduleRender();
              },
            }, icon('refresh'))
          )
        ),
        h(
          'div',
          { class: 'editor-group' },
          h('h3', {}, 'Recorte'),
          h('p', { class: 'editor-hint' }, 'Arrastra las esquinas del marco sobre la imagen; también puedes mover el marco completo.')
        ),
        h(
          'div',
          { class: 'editor-group' },
          h('h3', {}, 'Ajustes'),
          slider('brightness', 'Brillo', 0.25, 2, 0.01),
          slider('contrast', 'Contraste', 0.25, 2, 0.01),
          slider('saturation', 'Saturación', 0, 2, 0.01)
        ),
        h('div', { class: 'editor-group' }, h('h3', {}, 'Historial'), h('div', { class: 'editor-buttons' }, undoBtn, redoBtn))
      )
    );

    entry = openModal({
      title: `Editar «${photo.filename}»`,
      description: 'Los cambios se aplican sobre el archivo original al guardar.',
      wide: true,
      body: [shell, status],
      footer: [cancelBtn, saveBtn],
      onClose: () => {
        if (frame) cancelAnimationFrame(frame);
      },
    });
    syncHistoryButtons();
  }

  function openVideoEditor(photo) {
    let entry = null;
    let saving = false;
    let controller = null;
    let drag = null;
    const duration = Math.max(0.1, (Number(photo.duration_ms) || 0) / 1000);
    let turns = 0;
    let flipH = false;
    let flipV = false;
    let mute = false;
    const crop = { x: 0, y: 0, w: 1, h: 1 };

    const video = h('video', {
      class: 'video-editor-video',
      src: photoUrl(photo),
      controls: true,
      playsinline: true,
      preload: 'metadata',
    });
    const cropRect = h('div', { class: 'video-crop-rect' });
    for (const handleName of ['nw', 'ne', 'sw', 'se']) {
      cropRect.appendChild(h('span', { class: `video-crop-handle ${handleName}`, dataset: { handle: handleName } }));
    }
    const overlay = h('div', { class: 'video-crop-overlay', title: 'Arrastra para recortar el encuadre' }, cropRect);
    const preview = h('div', { class: 'video-editor-preview' }, video, overlay);
    if (photo.width && photo.height) {
      const ratio = photo.width / photo.height;
      preview.style.aspectRatio = `${photo.width} / ${photo.height}`;
      // Sin esto, max-height rompería la proporción y el marco de recorte
      // incluiría las bandas negras del vídeo.
      preview.style.width = `min(100%, ${(ratio * 58).toFixed(3)}vh)`;
    }

    function updateCropRect() {
      cropRect.style.left = `${crop.x * 100}%`;
      cropRect.style.top = `${crop.y * 100}%`;
      cropRect.style.width = `${crop.w * 100}%`;
      cropRect.style.height = `${crop.h * 100}%`;
    }

    const startLabel = h('span', { class: 'editor-time' }, formatClock(0));
    const endLabel = h('span', { class: 'editor-time' }, formatClock(duration));
    const startInput = h('input', { class: 'editor-slider', type: 'range', min: 0, max: Math.max(0.1, duration - 0.1), step: 0.1, value: 0, 'aria-label': 'Inicio del recorte' });
    const endInput = h('input', { class: 'editor-slider', type: 'range', min: 0.1, max: duration, step: 0.1, value: duration, 'aria-label': 'Fin del recorte' });
    startInput.addEventListener('input', () => {
      let value = Number(startInput.value);
      if (value > Number(endInput.value) - 0.1) {
        value = Math.max(0, Number(endInput.value) - 0.1);
        startInput.value = String(value);
      }
      startLabel.textContent = formatClock(value);
      if (Number.isFinite(video.duration)) video.currentTime = Math.min(value, video.duration);
    });
    endInput.addEventListener('input', () => {
      let value = Number(endInput.value);
      if (value < Number(startInput.value) + 0.1) {
        value = Math.min(duration, Number(startInput.value) + 0.1);
        endInput.value = String(value);
      }
      endLabel.textContent = formatClock(value);
      if (Number.isFinite(video.duration)) video.currentTime = Math.max(0, Math.min(value - 0.2, video.duration));
    });

    const summary = h('p', { class: 'editor-hint' }, 'Sin cambios de orientación ni sonido.');
    function updateSummary() {
      const parts = [];
      if (turns % 4 !== 0) parts.push(`Giro ${turns % 4 === 1 ? '90°' : turns % 4 === 2 ? '180°' : '270°'}`);
      if (flipH) parts.push('Volteado horizontal');
      if (flipV) parts.push('Volteado vertical');
      if (mute) parts.push('Sin sonido');
      summary.textContent = parts.length ? parts.join(' · ') : 'Sin cambios de orientación ni sonido.';
    }

    function toggleButton(iconName, label, get, set) {
      const button = h('button', {
        class: 'icon-btn editor-btn',
        type: 'button',
        title: label,
        'aria-label': label,
        'aria-pressed': get() ? 'true' : 'false',
      }, icon(iconName));
      button.classList.toggle('active', get());
      button.addEventListener('click', () => {
        set();
        const active = get();
        button.setAttribute('aria-pressed', active ? 'true' : 'false');
        button.classList.toggle('active', active);
        updateSummary();
      });
      return button;
    }

    const transformGroup = h(
      'div',
      { class: 'editor-group' },
      h('h3', {}, 'Orientación y sonido'),
      h(
        'div',
        { class: 'editor-buttons' },
        h('button', {
          class: 'icon-btn editor-btn',
          type: 'button',
          title: 'Girar a la izquierda',
          'aria-label': 'Girar a la izquierda',
          onclick: () => {
            turns = (turns + 3) % 4;
            updateSummary();
          },
        }, icon('rotate-left')),
        h('button', {
          class: 'icon-btn editor-btn',
          type: 'button',
          title: 'Girar a la derecha',
          'aria-label': 'Girar a la derecha',
          onclick: () => {
            turns = (turns + 1) % 4;
            updateSummary();
          },
        }, icon('rotate-right')),
        toggleButton('flip-h', 'Voltear horizontalmente', () => flipH, () => {
          flipH = !flipH;
        }),
        toggleButton('flip-v', 'Voltear verticalmente', () => flipV, () => {
          flipV = !flipV;
        }),
        toggleButton('mute', 'Silenciar el vídeo', () => mute, () => {
          mute = !mute;
        })
      ),
      summary
    );

    const progressFill = h('span');
    const progressBar = h('div', { class: 'editor-progress-bar' }, progressFill);
    const progressText = h('p', { class: 'editor-progress-text' }, '');
    const progress = h('div', { class: 'editor-progress hidden' }, progressBar, progressText);

    const saveBtn = h('button', { class: 'btn btn-primary', type: 'button' }, icon('check'), h('span', {}, 'Guardar cambios'));
    const cancelBtn = h('button', {
      class: 'btn btn-glass',
      type: 'button',
      onclick: () => {
        if (saving && controller) controller.abort();
        else if (entry) entry.close();
      },
    }, 'Cancelar');

    overlay.addEventListener('pointerdown', (event) => {
      if (saving) return;
      const handle = event.target.dataset && event.target.dataset.handle;
      const rect = overlay.getBoundingClientRect();
      const point = {
        x: clamp01((event.clientX - rect.left) / Math.max(1, rect.width)),
        y: clamp01((event.clientY - rect.top) / Math.max(1, rect.height)),
      };
      const inside = point.x >= crop.x && point.x <= crop.x + crop.w && point.y >= crop.y && point.y <= crop.y + crop.h;
      if (!handle && !inside) return;
      drag = { mode: handle || 'move', start: point, crop: { ...crop } };
      try {
        overlay.setPointerCapture(event.pointerId);
      } catch {
        /* los eventos sintéticos no tienen captura de puntero */
      }
      event.preventDefault();
    });
    overlay.addEventListener('pointermove', (event) => {
      if (!drag) return;
      const rect = overlay.getBoundingClientRect();
      const point = {
        x: clamp01((event.clientX - rect.left) / Math.max(1, rect.width)),
        y: clamp01((event.clientY - rect.top) / Math.max(1, rect.height)),
      };
      const dx = point.x - drag.start.x;
      const dy = point.y - drag.start.y;
      const min = 0.05;
      if (drag.mode === 'move') {
        crop.x = Math.min(1 - crop.w, Math.max(0, drag.crop.x + dx));
        crop.y = Math.min(1 - crop.h, Math.max(0, drag.crop.y + dy));
      } else {
        const right = drag.crop.x + drag.crop.w;
        const bottom = drag.crop.y + drag.crop.h;
        let x0 = drag.crop.x;
        let y0 = drag.crop.y;
        let x1 = right;
        let y1 = bottom;
        if (drag.mode.includes('w')) x0 = Math.min(right - min, Math.max(0, drag.crop.x + dx));
        if (drag.mode.includes('e')) x1 = Math.max(x0 + min, Math.min(1, right + dx));
        if (drag.mode.includes('n')) y0 = Math.min(bottom - min, Math.max(0, drag.crop.y + dy));
        if (drag.mode.includes('s')) y1 = Math.max(y0 + min, Math.min(1, bottom + dy));
        crop.x = x0;
        crop.y = y0;
        crop.w = x1 - x0;
        crop.h = y1 - y0;
      }
      updateCropRect();
    });
    overlay.addEventListener('pointerup', () => {
      drag = null;
    });
    overlay.addEventListener('pointercancel', () => {
      drag = null;
    });

    async function saveVideo() {
      if (saving) return;
      const startMs = Math.round(Number(startInput.value) * 1000);
      const endMs = Math.round(Number(endInput.value) * 1000);
      const payload = {
        path: photo.path,
        edit: {
          start_ms: startMs,
          end_ms: endMs,
          quarter_turns: turns % 4,
          flip_h: flipH,
          flip_v: flipV,
          crop: isFullCrop(crop) ? null : { x: crop.x, y: crop.y, width: crop.w, height: crop.h },
          mute,
        },
      };
      const changed =
        startMs > 0 || endMs < Math.round(duration * 1000) - 1 || turns % 4 !== 0 || flipH || flipV || !isFullCrop(crop) || mute;
      if (!changed) {
        toast('No hay cambios que guardar.', 'info');
        return;
      }

      saving = true;
      entry.busy = true;
      saveBtn.disabled = true;
      video.pause();
      cancelBtn.textContent = 'Cancelar edición';
      progress.classList.remove('hidden');
      progressFill.style.width = '0%';
      progressText.textContent = 'Preparando la edición…';
      controller = new AbortController();
      try {
        const response = await fetch('/api/video/edit', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(payload),
          signal: controller.signal,
        });
        if (!response.ok) {
          const text = await response.text().catch(() => '');
          let message = `Error ${response.status}`;
          try {
            const parsed = JSON.parse(text);
            if (parsed && parsed.error) message = parsed.error;
          } catch {
            if (text.trim()) message = text.trim().slice(0, 300);
          }
          throw new Error(message);
        }
        const reader = response.body.getReader();
        const decoder = new TextDecoder();
        let buffer = '';
        let final = null;
        while (true) {
          const { value, done } = await reader.read();
          if (done) break;
          buffer += decoder.decode(value, { stream: true });
          let newline;
          while ((newline = buffer.indexOf('\n')) >= 0) {
            const line = buffer.slice(0, newline).trim();
            buffer = buffer.slice(newline + 1);
            if (!line) continue;
            let event;
            try {
              event = JSON.parse(line);
            } catch {
              continue;
            }
            if (typeof event.progress === 'number') {
              const percent = Math.round(event.progress * 100);
              progressFill.style.width = `${percent}%`;
              progressText.textContent = `Editando vídeo… ${percent}%`;
            } else if (event.done && event.result) {
              final = event;
            } else if (event.done === false || event.error) {
              final = { error: event.error || 'La edición del vídeo falló.' };
            } else if (event.cancelled) {
              final = { cancelled: true };
            }
          }
        }
        if (!final) final = { error: 'La edición terminó sin respuesta del servidor.' };
        if (final.error) throw new Error(final.error);
        if (final.cancelled) {
          toast('Edición de vídeo cancelada.', 'info');
        } else {
          applyEditedMetadata(photo, final.result, true);
          entry.busy = false;
          entry.close();
          if (lb.open) showLightboxPhoto();
          toast('Vídeo guardado.', 'success');
        }
      } catch (error) {
        if (error && error.name === 'AbortError') {
          toast('Edición de vídeo cancelada.', 'info');
        } else {
          progressText.textContent = error.message;
          toast(error.message, 'error', 5200);
        }
      } finally {
        saving = false;
        controller = null;
        entry.busy = false;
        if (!entry.closed) {
          saveBtn.disabled = false;
          cancelBtn.textContent = 'Cancelar';
          progress.classList.add('hidden');
        }
      }
    }
    saveBtn.addEventListener('click', saveVideo);

    updateCropRect();
    updateSummary();

    entry = openModal({
      title: `Editar vídeo «${photo.filename}»`,
      description: 'La edición se hace con ffmpeg y sustituye el archivo original al terminar.',
      wide: true,
      body: [
        h(
          'div',
          { class: 'editor-shell' },
          h('div', { class: 'editor-video-area' }, preview),
          h(
            'div',
            { class: 'editor-sidebar' },
            h(
              'div',
              { class: 'editor-group' },
              h('h3', {}, 'Recorte de duración'),
              h('label', { class: 'editor-slider-row' }, h('span', { class: 'editor-slider-label' }, 'Inicio'), startInput, startLabel),
              h('label', { class: 'editor-slider-row' }, h('span', { class: 'editor-slider-label' }, 'Fin'), endInput, endLabel)
            ),
            h(
              'div',
              { class: 'editor-group' },
              h('h3', {}, 'Encuadre'),
              h('p', { class: 'editor-hint' }, 'Arrastra las esquinas del marco sobre el vídeo para recortar el encuadre.')
            ),
            transformGroup
          )
        ),
        progress,
      ],
      footer: [cancelBtn, saveBtn],
      onClose: () => {
        if (controller) controller.abort();
        video.pause();
        video.removeAttribute('src');
        video.load();
      },
    });
  }

  function showLightboxPhoto() {
    const photo = lb.items[lb.index];
    if (!photo) {
      closeLightbox();
      return;
    }
    const path = photo.path;
    lb.currentPath = path;
    resetLightboxZoom(false);
    lbError.classList.add('hidden');
    const isVideo = photo.kind === 'video';
    if (isVideo && lb.slideshow) stopSlideshow();
    lbImage.classList.add('hidden');
    lbVideo.classList.add('hidden');
    lbImage.removeAttribute('src');
    lbImage.onload = null;
    lbImage.onerror = null;
    clear(lbFaces);
    lbFaces.classList.add('hidden');
    lbImage.classList.remove('ready');
    stopVideo();
    if (!isVideo) {
      lbImage.classList.remove('hidden');
      lbImage.alt = photo.filename;
      loadLightboxImage(path, photo);
      renderFaceBoxes(photo);
    } else {
      clear(lbFaces);
      lbFaces.classList.add('hidden');
      const video = lbVideo;
      video.removeAttribute('hidden');
      video.src = photoUrl(photo);
      // Se reutiliza la miniatura ya cacheada de la cuadrícula: generar otro
      // póster a 640 px hace esperar de más con vídeos largos.
      video.poster = thumbUrl(photo);
      // En vídeos largos no se fuerza la reproducción: se abre al instante
      // con el póster y los controles, y carga cuando el usuario pulsa play.
      const longVideo = (Number(photo.duration_ms) || 0) >= 10 * 60 * 1000;
      video.preload = longVideo ? 'metadata' : 'auto';
      if (longVideo) {
        hideVideoLoading();
      } else {
        // Aviso mientras se llena el búfer inicial, con tope para que el
        // indicador no se quede girando indefinidamente.
        lbVideoLoading.classList.remove('hidden');
        clearTimeout(videoLoadingTimer);
        videoLoadingTimer = setTimeout(hideVideoLoading, 8000);
      }
      video.load();
      scheduleVideoStallCheck(path);
      if (!longVideo) video.play().catch(() => {});
      video.classList.remove('hidden');
    }

    lbFilename.textContent = photo.filename;
    lbCounter.textContent = `${lb.index + 1} / ${lb.items.length}`;
    lbPrev.disabled = lb.index <= 0;
    lbNext.disabled = lb.index >= lb.items.length - 1;
    renderLightboxInfo(photo);
    updateRotateButtons();
    updateFaceBoxesButton();
    updateEditButton();
    updateFavoriteButton(photo);
    updateMarksBar(photo);
    lbCoverBtn.classList.toggle('hidden', state.view.kind !== 'album' || !state.currentAlbum);
    if (lb.slideshow) scheduleSlideshow();

    for (const offset of [-1, 1]) {
      const neighbor = lb.items[lb.index + offset];
      if (neighbor && neighbor.kind !== 'video') {
        const preload = new Image();
        preload.src = photoUrl(neighbor);
      }
    }
    showLightboxControls();
  }

  function openLightboxItems(items, index) {
    if (!Array.isArray(items) || index < 0 || index >= items.length) return;
    lb.items = items.slice();
    lb.index = index;
    lb.open = true;
    lb.previousFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    // Pausa las miniaturas pendientes y cancela sus peticiones para que la
    // foto del visor no quede encolada detrás de cientos de miniaturas.
    pauseCardThumbs();
    // No se usa window.stop(): cancelaría también la conexión persistente
    // de eventos. Las miniaturas pendientes ya se pausan arriba y la
    // respuesta NDJSON de la vista se cancela con su AbortController.
    lightbox.classList.remove('hidden', 'controls-hidden');
    document.body.classList.add('lightbox-open');
    setLightboxInfo(false);
    showLightboxPhoto();
    requestAnimationFrame(() => {
      lightbox.classList.add('is-open');
      lightbox.focus({ preventScroll: true });
    });
  }

  function openLightbox(path) {
    const index = state.photos.findIndex((photo) => photo.path === path);
    if (index < 0) return;
    openLightboxItems(state.photos, index);
  }

  function closeLightbox() {
    if (!lb.open) return;
    stopSlideshow();
    lb.open = false;
    lb.items = [];
    lb.currentPath = null;
    clearTimeout(lb.hideTimer);
    clearTimeout(lb.zoomTimer);
    clearTimeout(lb.resetTimer);
    lb.pan = null;
    lbStage.classList.remove('is-panning', 'can-pan', 'is-zooming', 'is-resetting');
    lbImage.removeAttribute('src');
    lbImage.onload = null;
    lbImage.onerror = null;
    stopVideo();
    lightbox.classList.remove('is-open', 'controls-hidden');
    lightbox.classList.add('hidden');
    document.body.classList.remove('lightbox-open');
    setLightboxInfo(false);
    if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
    if (lb.previousFocus && lb.previousFocus.isConnected) lb.previousFocus.focus({ preventScroll: true });
    lb.previousFocus = null;
    resumeCardThumbs();
  }

  function stepLightbox(delta) {
    if (!lb.open) return;
    const nextIndex = lb.index + delta;
    if (nextIndex < 0 || nextIndex >= lb.items.length) return;
    lb.index = nextIndex;
    showLightboxPhoto();
  }

  function toggleFullscreen() {
    if (document.fullscreenElement) {
      document.exitFullscreen().catch(() => {});
    } else {
      const target = lightbox;
      if (target.requestFullscreen) target.requestFullscreen().catch(() => toast('No se pudo activar la pantalla completa.', 'error'));
    }
  }

  async function trashLightboxPhoto() {
    if (!lb.open) return;
    const photo = lb.items[lb.index];
    if (!photo) return;
    const ok = await confirmDialog({
      title: '¿Mover a la papelera?',
      message: `Se moverá «${photo.filename}» a la papelera del sistema. Si pertenece a algún álbum, su referencia se conservará como ruta faltante.`,
      confirmLabel: 'Mover a papelera',
      danger: true,
    });
    if (!ok) return;
    const oldIndex = lb.index;
    try {
      const response = await api('/api/trash', { method: 'POST', body: { items: [photoRef(photo)] } });
      const result = response.results && response.results[0];
      if (!result || !result.ok) {
        toast((result && result.error) || 'No se pudo mover la foto a la papelera.', 'error', 5000);
        return;
      }
      toast('Foto movida a la papelera.', 'success');
      await refreshAlbums();
      await loadView();
      if (!lb.open) return;
      lb.items = state.photos.slice();
      if (lb.items.length === 0) {
        closeLightbox();
        return;
      }
      lb.index = Math.min(oldIndex, lb.items.length - 1);
      showLightboxPhoto();
    } catch (error) {
      toast(error.message, 'error');
    }
  }

  for (const event of ['canplay', 'playing', 'error', 'loadeddata']) {
    lbVideo.addEventListener(event, hideVideoLoading);
  }

  lbVideo.addEventListener('play', () => {
    if (!lb.open) return;
    scheduleVideoStallCheck(lb.currentPath);
  });

  lbVideoPrepare.addEventListener('click', prepareCurrentVideo);

  lbVideo.addEventListener('ended', () => {
    if (!lb.open || !lb.slideshow) return;
    slideshowAdvance();
  });

  lbVideo.addEventListener('error', () => {
    if (!lb.open || !lbIsVideo()) return;
    const photo = lb.items[lb.index];
    if (!photo) return;
    // El navegador no puede interpretar el vídeo: se muestra el flujo de
    // error estándar del visor en su lugar.
    const path = photo.path;
    lbImage.classList.remove('hidden');
    lbImage.removeAttribute('src');
    lbImage.alt = photo.filename;
    lbError.classList.add('hidden');
    lbImage.onload = () => {
      if (lb.currentPath !== path) return;
      lbImage.classList.add('ready');
    };
    lbImage.onerror = () => {
      if (lb.currentPath !== path) return;
      lbImage.classList.remove('ready');
      lbImage.removeAttribute('src');
      lbErrorText.textContent = `No se pudo cargar «${photo.filename}». Puede que el archivo ya no exista o no sea una imagen válida.`;
      lbError.classList.remove('hidden');
    };
    lbImage.src = photoUrl(photo);
  });

  async function rotateCardPhoto(photo, clockwise, ...buttons) {
    if (state.selecting) return;
    for (const button of buttons) button.disabled = true;
    try {
      await rotatePhoto(photo, clockwise);
      toast('Orientación guardada en la foto.', 'success');
    } catch (error) {
      toast(error.message, 'error', 5200);
    } finally {
      for (const button of buttons) button.disabled = false;
    }
  }

  async function trashPhoto(photo) {
    const ok = await confirmDialog({
      title: '¿Mover a la papelera?',
      message: `Se moverá «${photo.filename}» a la papelera del sistema.`,
      confirmLabel: 'Mover a papelera',
      danger: true,
    });
    if (!ok) return;
    try {
      const response = await api('/api/trash', {
        method: 'POST',
        body: { items: [photoRef(photo)] },
      });
      const result = response.results && response.results[0];
      if (!result || !result.ok) {
        toast((result && result.error) || 'No se pudo mover a la papelera.', 'error');
        return;
      }
      toast('Foto movida a la papelera.', 'success');
      await refreshAlbums();
      await loadView();
    } catch (error) {
      toast(error.message, 'error');
    }
  }

  async function copyText(text) {
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
        toast('Ruta copiada.', 'success');
        return;
      }
    } catch {
      /* se intenta el método clásico */
    }
    const area = h('textarea', { style: { position: 'fixed', opacity: '0' } });
    area.value = text;
    document.body.appendChild(area);
    area.select();
    try {
      document.execCommand('copy');
      toast('Ruta copiada.', 'success');
    } catch {
      toast('No se pudo copiar la ruta.', 'error');
    }
    area.remove();
  }

  // -------------------------------------------------------------------------
  // Menú contextual propio (sustituye al del navegador)
  // -------------------------------------------------------------------------

  const contextMenu = h('div', { class: 'context-menu hidden', role: 'menu' });
  document.body.appendChild(contextMenu);

  function hideContextMenu() {
    contextMenu.classList.add('hidden');
    clear(contextMenu);
  }

  function showContextMenu(x, y, items) {
    clear(contextMenu);
    for (const item of items) {
      if (!item) continue;
      if (item.separator) {
        contextMenu.appendChild(h('div', { class: 'context-menu-sep' }));
        continue;
      }
      if (Array.isArray(item.submenu) && item.submenu.length > 0) {
        const submenu = h('div', { class: 'context-submenu hidden', role: 'menu' });
        for (const sub of item.submenu) {
          submenu.appendChild(
            h(
              'button',
              {
                class: 'context-menu-item',
                type: 'button',
                role: 'menuitem',
                onclick: async () => {
                  hideContextMenu();
                  await sub.action();
                },
              },
              icon(sub.icon),
              h('span', {}, sub.label)
            )
          );
        }
        let open = false;
        const setOpen = (value) => {
          open = value;
          if (open) {
            const rect = wrapper.getBoundingClientRect();
            submenu.classList.toggle('flip', rect.right + 220 > window.innerWidth);
          }
          submenu.classList.toggle('hidden', !open);
          trigger.setAttribute('aria-expanded', String(open));
        };
        const trigger = h(
          'button',
          {
            class: 'context-menu-item context-menu-trigger',
            type: 'button',
            role: 'menuitem',
            'aria-haspopup': 'true',
            'aria-expanded': 'false',
            onclick: (event) => {
              event.stopPropagation();
              setOpen(!open);
            },
          },
          icon(item.icon),
          h('span', {}, item.label),
          icon('chevron-right', 'icon context-menu-arrow')
        );
        const wrapper = h('div', { class: 'context-menu-sub' }, trigger, submenu);
        wrapper.addEventListener('mouseenter', () => setOpen(true));
        wrapper.addEventListener('mouseleave', () => setOpen(false));
        contextMenu.appendChild(wrapper);
        continue;
      }
      contextMenu.appendChild(
        h(
          'button',
          {
            class: 'context-menu-item',
            type: 'button',
            role: 'menuitem',
            onclick: async () => {
              hideContextMenu();
              await item.action();
            },
          },
          icon(item.icon),
          h('span', {}, item.label)
        )
      );
    }
    contextMenu.classList.remove('hidden');
    const rect = contextMenu.getBoundingClientRect();
    contextMenu.style.left = `${Math.max(8, Math.min(x, window.innerWidth - rect.width - 8))}px`;
    contextMenu.style.top = `${Math.max(8, Math.min(y, window.innerHeight - rect.height - 8))}px`;
  }

  async function pinView(target) {
    const view = normalizeView(target);
    if (sameView(view, state.config && state.config.default_view)) {
      toast('Esa vista ya es la predeterminada.', 'info');
      return;
    }
    try {
      const response = await api('/api/config/default-view', { method: 'PUT', body: view });
      applyConfigPayload(response);
      toast('Vista fijada como predeterminada al abrir la aplicación.', 'success');
    } catch (error) {
      updatePinned();
      toast(error.message, 'error');
    }
  }

  function markMenuItem(photo) {
    const mark = markFor(photo.path);
    return {
      icon: 'heart',
      label: mark.favorite ? 'Quitar de favoritas' : 'Marcar como favorita',
      action: () => saveMark(photo.path, { ...mark, favorite: !mark.favorite }),
    };
  }

  function rotateMenuItems(photo, rotate) {
    if (photo.kind === 'video') return [];
    if (!ROTATABLE_FORMATS.has(String(photo.format || '').toLowerCase())) return [];
    return [
      { icon: 'rotate-left', label: 'Girar a la izquierda', action: () => rotate(false) },
      { icon: 'rotate-right', label: 'Girar a la derecha', action: () => rotate(true) },
    ];
  }

  function personPhotoMenuItem(photo) {
    if (state.view.kind !== 'face') return [];
    return [
      {
        icon: 'face',
        label: `Quitar de «${state.view.person}»`,
        action: () => removePhotoFromPerson(photo),
      },
    ];
  }

  function sendToPersonMenuItem(photos) {
    if (state.view.kind !== 'face-group') return [];
    const people = state.faces.people || [];
    if (people.length === 0) return [];
    return [
      {
        icon: 'face',
        label: 'Enviar a',
        submenu: people.map((person) => ({
          icon: 'face',
          label: person.name,
          action: () => sendClusterPhotosTo(photos.map((photo) => photo.path), person.name),
        })),
      },
    ];
  }

  function photoContextItems(photo) {
    return [
      { icon: 'photos', label: 'Abrir en el visor', action: () => openLightbox(photo.path) },
      { icon: 'edit', label: 'Editar…', action: () => openEditor(photo) },
      { icon: 'info', label: 'Información', action: () => openInfoModal(photo) },
      { separator: true },
      markMenuItem(photo),
      ...rotateMenuItems(photo, (clockwise) => rotateCardPhoto(photo, clockwise)),
      { separator: true },
      ...personPhotoMenuItem(photo),
      ...sendToPersonMenuItem([photo]),
      { icon: 'album', label: 'Añadir a álbum…', action: () => openAddToAlbumModal([photo]) },
      { icon: 'trash', label: 'Mover a papelera', action: () => trashPhoto(photo) },
      { icon: 'copy', label: 'Copiar ruta', action: () => copyText(photo.path) },
    ];
  }

  function lightboxContextItems(photo) {
    return [
      { icon: 'edit', label: 'Editar…', action: () => openEditor(photo) },
      {
        icon: 'info',
        label: lb.infoOpen ? 'Ocultar información' : 'Mostrar información',
        action: () => setLightboxInfo(!lb.infoOpen),
      },
      { separator: true },
      markMenuItem(photo),
      ...rotateMenuItems(photo, (clockwise) => rotateLightbox(clockwise)),
      { separator: true },
      ...personPhotoMenuItem(photo),
      ...sendToPersonMenuItem([photo]),
      { icon: 'album', label: 'Añadir a álbum…', action: () => openAddToAlbumModal([photo]) },
      { icon: 'trash', label: 'Mover a papelera', action: () => trashLightboxPhoto() },
      { icon: 'copy', label: 'Copiar ruta', action: () => copyText(photo.path) },
    ];
  }

  function albumContextItems(album, inView = false) {
    const items = [];
    if (inView) {
      items.push({
        icon: 'plus',
        label: 'Añadir fotos…',
        action: () => openAddPhotosPicker(album.id, album.name),
      });
    } else {
      items.push({
        icon: 'album',
        label: 'Abrir álbum',
        action: () => navigate({ kind: 'album', album_id: album.id }),
      });
    }
    items.push(
      { icon: 'edit', label: 'Renombrar…', action: () => openRenameAlbumModal(album) },
      {
        icon: 'pin',
        label: 'Fijar como vista predeterminada',
        action: () => pinView({ kind: 'album', album_id: album.id }),
      }
    );
    if (inView) {
      items.push({
        icon: 'album',
        label: 'Elegir portada…',
        action: () => coverBtn.click(),
      });
    }
    items.push(
      { separator: true },
      {
        icon: 'trash',
        label: 'Eliminar álbum',
        action: async () => {
          const deleted = await deleteAlbum(album);
          if (deleted && state.view.kind === 'albums') await loadView();
        },
      }
    );
    return items;
  }

  function folderContextItems(folder, { explorer = false, removable = false } = {}) {
    const items = [];
    if (explorer) {
      items.push({
        icon: 'photos',
        label: 'Ver fotos',
        action: () => {
          state.browsePath = folder.path;
          state.browsePhotos = true;
          loadView();
        },
      });
    }
    items.push(
      {
        icon: 'folder',
        label: 'Abrir carpeta',
        action: () => navigate({ kind: 'folder', path: folder.path }),
      },
      {
        icon: 'pin',
        label: 'Fijar como vista predeterminada',
        action: () => pinView({ kind: 'folder', path: folder.path }),
      },
      { icon: 'copy', label: 'Copiar ruta', action: () => copyText(folder.path) }
    );
    if (removable) {
      items.push(
        { separator: true },
        {
          icon: 'close',
          label: 'Quitar de la biblioteca',
          action: () => removeFolder(folder.path),
        }
      );
    }
    return items;
  }

  function tagContextItems(name, count) {
    return [
      { icon: 'tag', label: 'Abrir etiqueta', action: () => navigate({ kind: 'tag', tag: name }) },
      { icon: 'edit', label: 'Renombrar…', action: () => openRenameTagModal(name) },
      { separator: true },
      {
        icon: 'trash',
        label: 'Eliminar etiqueta',
        action: () => deleteTag({ name, count }),
      },
    ];
  }

  function missingContextItems(card) {
    const path = card.querySelector('.missing-path')?.title || '';
    return [
      { icon: 'copy', label: 'Copiar ruta', action: () => copyText(path) },
      { separator: true },
      {
        icon: 'close',
        label: 'Quitar del álbum',
        action: () => card.querySelector('.missing-remove')?.click(),
      },
    ];
  }

  document.addEventListener('contextmenu', (event) => {
    event.preventDefault();
    hideContextMenu();
    const target = event.target;
    const card = target.closest('.photo-card');
    if (card) {
      const photo =
        state.photoByPath.get(card.dataset.path) ||
        lb.items.find((item) => item.path === card.dataset.path);
      if (photo) showContextMenu(event.clientX, event.clientY, photoContextItems(photo));
      return;
    }
    if (target.closest('#lightbox')) {
      if (lb.open && lb.items[lb.index]) {
        showContextMenu(event.clientX, event.clientY, lightboxContextItems(lb.items[lb.index]));
      }
      return;
    }
    const albumCard = target.closest('.album-card[data-album-id]');
    if (albumCard) {
      const album = findAlbumSummary(albumCard.dataset.albumId);
      if (album) showContextMenu(event.clientX, event.clientY, albumContextItems(album));
      return;
    }
    const faceCard = target.closest('.face-card, .face-chip');
    if (faceCard) {
      const group = state.faceGroups.find((item) => item.key === faceCard.dataset.faceKey);
      if (group) showContextMenu(event.clientX, event.clientY, faceContextItems(group));
      return;
    }
    const tagItem = target.closest('.tag-item');
    if (tagItem) {
      const name = tagItem.querySelector('.tag-button-name')?.textContent;
      const count = Number(tagItem.querySelector('.tag-button-count')?.textContent || 0);
      if (name) showContextMenu(event.clientX, event.clientY, tagContextItems(name, count));
      return;
    }
    const folderCard = target.closest('.folder-card');
    if (folderCard) {
      const path = folderCard.title;
      if (path) {
        showContextMenu(
          event.clientX,
          event.clientY,
          folderContextItems({ path }, { explorer: true })
        );
      }
      return;
    }
    const folderRow = target.closest('.folder-node-row');
    if (folderRow) {
      const path = folderRow.querySelector('.nav-item')?.title;
      if (path) {
        showContextMenu(
          event.clientX,
          event.clientY,
          folderContextItems({ path }, { removable: !!folderRow.querySelector('.row-action') })
        );
      }
      return;
    }
    const missing = target.closest('.missing-card');
    if (missing) {
      showContextMenu(event.clientX, event.clientY, missingContextItems(missing));
      return;
    }
    if (state.view.kind === 'album' && state.currentAlbum && target.closest('#main')) {
      showContextMenu(
        event.clientX,
        event.clientY,
        albumContextItems(state.currentAlbum, true)
      );
    }
  });
  document.addEventListener('pointerdown', (event) => {
    if (!event.target.closest('.context-menu')) hideContextMenu();
  });
  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') hideContextMenu();
  });
  window.addEventListener('blur', hideContextMenu);
  window.addEventListener('resize', hideContextMenu);
  mainEl.addEventListener('scroll', hideContextMenu, { passive: true, capture: true });
  mainEl.addEventListener(
    'scroll',
    () => {
      if (timelineEntries.length === 0 || timelineScrollFrame) return;
      timelineScrollFrame = requestAnimationFrame(() => {
        timelineScrollFrame = 0;
        let active = timelineEntries[0];
        for (const item of timelineEntries) {
          if (item.entry.section.getBoundingClientRect().top <= 140) active = item;
          else break;
        }
        for (const item of timelineEntries) item.tick.classList.toggle('active', item === active);
      });
    },
    { passive: true }
  );

  // Eventos del lightbox
  $('lb-close').addEventListener('click', closeLightbox);
  lbPrev.addEventListener('click', () => stepLightbox(-1));
  lbNext.addEventListener('click', () => stepLightbox(1));
  $('lb-zoom-in').addEventListener('click', () => {
    if (!lbIsVideo()) zoomByStep(1);
  });
  $('lb-zoom-out').addEventListener('click', () => {
    if (!lbIsVideo()) zoomByStep(-1);
  });
  $('lb-fit').addEventListener('click', () => {
    if (!lbIsVideo()) resetLightboxZoom(true);
  });
  lbZoomLevel.addEventListener('click', () => {
    if (!lbIsVideo()) resetLightboxZoom(true);
  });
  lbInfoBtn.addEventListener('click', () => setLightboxInfo(!lb.infoOpen));
  lbFacesBtn.addEventListener('click', toggleFaceBoxes);
  lbEditBtn.addEventListener('click', () => openEditor(lb.items[lb.index]));
  lbSlideshow.addEventListener('click', toggleSlideshow);
  $('lb-tags-btn').addEventListener('click', () => setLightboxInfo(true));
  async function setAlbumCover(path) {
    if (state.view.kind !== 'album') return;
    try {
      const response = await api(
        `/api/albums/${encodeURIComponent(state.view.album_id)}/cover`,
        { method: 'PUT', body: { path } }
      );
      upsertAlbumSummary(response.album);
      state.currentAlbum = response.album;
      updateHeaderActions();
      toast(
        path ? 'Portada del álbum actualizada.' : 'Portada automática restaurada.',
        'success'
      );
    } catch (error) {
      toast(error.message, 'error', 5200);
    }
  }

  async function openFaceCoverPicker(name) {
    let members;
    try {
      const data = await api(`/api/faces/person/faces?name=${encodeURIComponent(name)}`);
      members = data.faces || [];
    } catch (error) {
      toast(error.message, 'error');
      return;
    }
    if (members.length === 0) {
      toast('Esa persona no tiene caras disponibles.', 'info');
      return;
    }
    let entry = null;
    const current = (state.faces.people || []).find((person) => person.name === name)?.cover;
    const grid = h('div', { class: 'picker-grid' });
    for (const member of members) {
      const selected =
        current && current.path === member.path && current.index === member.index;
      const avatar = h('img', {
        src: `/api/face/avatar?path=${encodeURIComponent(member.path)}&index=${member.index}&v=${member.mtime}`,
        alt: '',
        loading: 'lazy',
        decoding: 'async',
      });
      // El CSS del selector oculta la imagen hasta que termina de cargar.
      avatar.addEventListener('load', () => avatar.classList.add('loaded'));
      const item = h(
        'button',
        {
          class: `picker-item${selected ? ' selected' : ''}`,
          type: 'button',
          title: basename(member.path),
          onclick: async () => {
            try {
              await api('/api/faces/person/cover', {
                method: 'PUT',
                body: { name, path: member.path, index: member.index },
              });
              entry.close();
              await refreshFaces();
              await loadView();
              toast('Foto de la persona actualizada.', 'success');
            } catch (error) {
              toast(error.message, 'error', 5200);
            }
          },
        },
        avatar
      );
      grid.appendChild(item);
    }
    const footer = [
      h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
    ];
    if (current) {
      footer.unshift(
        h(
          'button',
          {
            class: 'btn btn-glass',
            type: 'button',
            onclick: async () => {
              try {
                await api(`/api/faces/person/cover?name=${encodeURIComponent(name)}`, {
                  method: 'DELETE',
                });
                entry.close();
                await refreshFaces();
                await loadView();
                toast('Foto automática restaurada.', 'success');
              } catch (error) {
                toast(error.message, 'error', 5200);
              }
            },
          },
          'Restaurar automática'
        )
      );
    }
    entry = openModal({
      title: `Foto de «${name}»`,
      description: 'Elige la cara que se mostrará como avatar de la persona.',
      wide: true,
      body: grid,
      footer,
    });
  }

  faceCoverBtn.addEventListener('click', () => {
    if (state.view.kind === 'face') openFaceCoverPicker(state.view.person);
  });

  async function removePhotoFromPerson(photo) {
    if (state.view.kind !== 'face') return;
    const name = state.view.person;
    try {
      await api('/api/faces/person/photo', {
        method: 'DELETE',
        body: { name, path: photo.path },
      });
      await refreshFaces();
      await loadView();
      if (lb.open) {
        lb.items = state.photos.slice();
        if (lb.items.length === 0) {
          closeLightbox();
        } else {
          lb.index = Math.min(lb.index, lb.items.length - 1);
          showLightboxPhoto();
        }
      }
      toast(`Foto quitada de «${name}».`, 'success');
    } catch (error) {
      toast(error.message, 'error', 5200);
    }
  }

  lbCoverBtn.addEventListener('click', () => {
    const photo = lb.items[lb.index];
    if (photo) setAlbumCover(photo.path);
  });
  clearCoverBtn.addEventListener('click', () => setAlbumCover(null));
  coverBtn.addEventListener('click', () => {
    if (state.view.kind !== 'album' || !state.currentAlbum) return;
    let entry = null;
    const currentCover = state.currentAlbum.manual_cover;
    const grid = h('div', { class: 'picker-grid' });
    for (const photo of state.photos) {
      const item = h(
        'button',
        {
          class: `picker-item${photo.path === currentCover ? ' selected' : ''}`,
          type: 'button',
          title: photo.filename,
          onclick: async () => {
            await setAlbumCover(photo.path);
            entry.close();
          },
        },
        h('img', {
          src: thumbUrl(photo, 240),
          alt: photo.filename,
          loading: 'lazy',
          decoding: 'async',
        })
      );
      const img = item.querySelector('img');
      img.addEventListener('load', () => img.classList.add('loaded'));
      grid.appendChild(item);
    }
    entry = openModal({
      title: 'Portada del álbum',
      description: 'Elige la foto que se mostrará en la tarjeta del álbum.',
      wide: true,
      body: grid,
      footer: [
        h('button', { class: 'btn btn-glass', type: 'button', onclick: () => entry.close() }, 'Cancelar'),
      ],
    });
  });
  lbFavorite.addEventListener('click', () => {
    const photo = lb.items[lb.index];
    if (!photo) return;
    const mark = markFor(photo.path);
    saveMark(photo.path, { ...mark, favorite: !mark.favorite });
  });
  lbRotateLeft.addEventListener('click', () => rotateLightbox(false));
  lbRotateRight.addEventListener('click', () => rotateLightbox(true));
  $('lb-info-close').addEventListener('click', () => setLightboxInfo(false));
  lbFullscreenBtn.addEventListener('click', toggleFullscreen);
  lbTrashBtn.addEventListener('click', trashLightboxPhoto);

  lbStage.addEventListener(
    'wheel',
    (event) => {
      if (!lb.open) return;
      if (lbIsVideo()) return;
      event.preventDefault();
      const delta = event.deltaMode === 1 ? event.deltaY * 16 : event.deltaY;
      const factor = Math.exp(-delta * 0.0016);
      zoomAt(lb.scale * factor, event.clientX, event.clientY);
      showLightboxControls();
    },
    { passive: false }
  );

  lbStage.addEventListener('dblclick', (event) => {
    if (!lb.open) return;
    if (lbIsVideo()) return;
    if (lb.scale > 1.01) resetLightboxZoom(true);
    else zoomAt(2.5, event.clientX, event.clientY);
    showLightboxControls();
  });

  lbStage.addEventListener('pointerdown', (event) => {
    if (!lb.open || event.button !== 0 || lb.scale <= 1.001) return;
    if (lbIsVideo()) return;
    lb.pan = {
      id: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      startTx: lb.tx,
      startTy: lb.ty,
    };
    try {
      lbStage.setPointerCapture(event.pointerId);
    } catch {
      /* ignore */
    }
    lbStage.classList.add('is-panning');
    lightbox.classList.remove('controls-hidden');
    clearTimeout(lb.hideTimer);
  });

  lbStage.addEventListener('pointermove', (event) => {
    if (!lb.pan || lb.pan.id !== event.pointerId) return;
    lb.tx = lb.pan.startTx + (event.clientX - lb.pan.startX);
    lb.ty = lb.pan.startTy + (event.clientY - lb.pan.startY);
    clampPan();
    applyZoomTransform(false);
  });

  function endPan(event) {
    if (!lb.pan || (event && lb.pan.id !== event.pointerId)) return;
    try {
      if (event && lbStage.hasPointerCapture(event.pointerId)) lbStage.releasePointerCapture(event.pointerId);
    } catch {
      /* ignore */
    }
    lb.pan = null;
    lbStage.classList.remove('is-panning');
    showLightboxControls();
  }
  lbStage.addEventListener('pointerup', endPan);
  lbStage.addEventListener('pointercancel', endPan);

  lightbox.addEventListener('pointermove', showLightboxControls);
  lightbox.addEventListener('pointerdown', showLightboxControls);
  lightbox.addEventListener('pointerenter', showLightboxControls);
  lbTop.addEventListener('pointermove', showLightboxControls);
  lbBottom.addEventListener('pointermove', showLightboxControls);

  // -------------------------------------------------------------------------
  // Teclado global
  // -------------------------------------------------------------------------

  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      if (modalStack.length > 0) {
        event.preventDefault();
        const top = modalStack[modalStack.length - 1];
        if (!top.busy) top.close();
        return;
      }
      if (lb.open) {
        event.preventDefault();
        if (lb.infoOpen) setLightboxInfo(false);
        else closeLightbox();
        return;
      }
      if (state.selecting) {
        event.preventDefault();
        exitSelection();
        return;
      }
      if (document.body.classList.contains('sidebar-open')) closeSidebar();
      return;
    }

    if (modalStack.length > 0) return;

    const target = event.target;
    const isTyping =
      target instanceof HTMLElement &&
      (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.tagName === 'SELECT' || target.isContentEditable);
    if (isTyping) return;

    if (lb.open) {
      if (event.ctrlKey || event.metaKey || event.altKey) return;
      switch (event.key) {
        case 'ArrowLeft':
          event.preventDefault();
          stepLightbox(-1);
          showLightboxControls();
          return;
        case 'ArrowRight':
          event.preventDefault();
          stepLightbox(1);
          showLightboxControls();
          return;
        case 'f':
        case 'F':
          event.preventDefault();
          toggleFullscreen();
          showLightboxControls();
          return;
        case 'i':
        case 'I':
          event.preventDefault();
          setLightboxInfo(!lb.infoOpen);
          showLightboxControls();
          return;
        case 'e':
        case 'E':
          event.preventDefault();
          openEditor(lb.items[lb.index]);
          showLightboxControls();
          return;
        case 'p':
        case 'P':
          event.preventDefault();
          toggleSlideshow();
          showLightboxControls();
          return;
        case 'Delete':
          event.preventDefault();
          trashLightboxPhoto();
          return;
        case '+':
        case '=':
          event.preventDefault();
          if (!lbIsVideo()) zoomByStep(1);
          showLightboxControls();
          return;
        case '-':
          event.preventDefault();
          if (!lbIsVideo()) zoomByStep(-1);
          showLightboxControls();
          return;
        case '0':
          event.preventDefault();
          if (!lbIsVideo()) resetLightboxZoom(true);
          showLightboxControls();
          return;
        case ' ':
          if (lbIsVideo()) {
            event.preventDefault();
            toggleVideoPlayback();
            showLightboxControls();
          }
          return;
        default:
          showLightboxControls();
          return;
      }
    }

    if (state.selecting && event.key === 'Delete' && state.selection.size > 0) {
      event.preventDefault();
      trashSelected();
    }
  });

  // -------------------------------------------------------------------------
  // Eventos de la interfaz
  // -------------------------------------------------------------------------

  $('menu-btn').addEventListener('click', () => document.body.classList.toggle('sidebar-open'));
  $('sidebar-backdrop').addEventListener('click', closeSidebar);
  $('brand-btn').addEventListener('click', () => navigate({ kind: 'all' }));
  $('nav-all').addEventListener('click', () => navigate({ kind: 'all' }));
  $('nav-favorites').addEventListener('click', () => navigate({ kind: 'favorites' }));
  $('nav-tags').addEventListener('click', () => navigate({ kind: 'tags' }));
  navFaces.addEventListener('click', () => navigate({ kind: 'faces' }));
  searchInput.addEventListener('input', () => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => runSearch(searchInput.value), 220);
  });
  searchInput.addEventListener('focus', () => {
    if (searchInput.value.trim().length >= 2) runSearch(searchInput.value);
  });
  searchInput.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      hideSearchResults();
      searchInput.blur();
      return;
    }
    if (event.key === 'ArrowDown') {
      const first = searchResults.querySelector('button');
      if (first) {
        event.preventDefault();
        first.focus();
      }
      return;
    }
    if (event.key === 'Enter') {
      const query = searchInput.value.trim();
      if (query.length < 2) return;
      event.preventDefault();
      hideSearchResults();
      navigate({ kind: 'search', query });
    }
  });
  document.addEventListener('pointerdown', (event) => {
    if (!event.target.closest('.topbar-search')) hideSearchResults();
  });
  $('faces-detect-cancel').addEventListener('click', cancelFaceDetection);
  $('locks-btn').addEventListener('click', openLocksModal);

  async function createTagFromInput() {
    const input = $('tag-create-input');
    const button = $('tag-create-btn');
    const name = input.value.trim();
    if (!name || button.disabled) return;
    const existing = state.knownTags.find(
      (known) => known.toLowerCase() === name.toLowerCase()
    );
    if (existing) {
      toast(`La etiqueta «${existing}» ya existe.`, 'info');
      input.select();
      return;
    }
    button.disabled = true;
    try {
      const data = await api('/api/tags', { method: 'PUT', body: { name } });
      state.knownTags = (data.tags || []).map((item) => item.name);
      input.value = '';
      await loadView();
      toast('Etiqueta creada.', 'success');
    } catch (error) {
      toast(error.message, 'error', 5200);
    } finally {
      button.disabled = false;
    }
  }

  $('tag-create-btn').addEventListener('click', createTagFromInput);
  $('tag-create-input').addEventListener('keydown', (event) => {
    if (event.key === 'Enter') {
      event.preventDefault();
      createTagFromInput();
    }
  });

  async function createAlbumFromInput() {
    const input = $('album-create-input');
    const button = $('album-create-btn');
    const name = input.value.trim();
    if (!name || button.disabled) return;
    button.disabled = true;
    try {
      await api('/api/albums', { method: 'POST', body: { name } });
      input.value = '';
      await refreshAlbums();
      await loadView();
      toast('Álbum creado.', 'success');
    } catch (error) {
      toast(error.message, 'error', 5200);
    } finally {
      button.disabled = false;
    }
  }

  $('album-create-btn').addEventListener('click', createAlbumFromInput);
  $('album-create-input').addEventListener('keydown', (event) => {
    if (event.key === 'Enter') {
      event.preventDefault();
      createAlbumFromInput();
    }
  });
  $('refresh-btn').addEventListener('click', refreshAll);
  $('add-folder-main-btn').addEventListener('click', () => openAddFolderModal());
  $('back-btn').addEventListener('click', () => navigate({ kind: 'albums' }));
  $('shortcuts-btn').addEventListener('click', () => openShortcutsModal());
  $('settings-btn').addEventListener('click', () => {
    closeSidebar();
    openSettingsModal();
  });
  $('add-folder-btn').addEventListener('click', openAddFolderModal);
  $('new-album-btn').addEventListener('click', openNewAlbumModal);
  $('rename-album-btn').addEventListener('click', () => {
    if (state.currentAlbum) openRenameAlbumModal(state.currentAlbum);
  });
  $('delete-album-btn').addEventListener('click', deleteCurrentAlbum);
  $('add-photos-btn').addEventListener('click', () => {
    if (state.view.kind === 'album') {
      const album = state.currentAlbum || findAlbumSummary(state.view.album_id);
      openAddPhotosPicker(state.view.album_id, album ? album.name : 'Álbum');
    }
  });

  pinViewBtn.addEventListener('click', () => pinView(state.view));

  selectModeBtn.addEventListener('click', () => {
    if (state.selecting) exitSelection();
    else {
      if (state.photos.length === 0) return;
      state.selecting = true;
      updateSelectionUI();
      updateHeaderActions();
    }
  });

  async function changeViewMode(mode) {
    const next = normalizeViewMode(mode);
    if (next === state.viewMode) return;
    const previous = state.viewMode;
    state.viewMode = next;
    updateViewModeUI();
    if (state.photos.length > 0) {
      if (state.streaming) {
        layoutGallery();
        updateMoreIndicator();
      } else {
        renderContent();
      }
    }
    try {
      const response = await api('/api/config/view-mode', {
        method: 'PUT',
        body: { view_mode: next },
      });
      if (response && response.config) {
        state.config = response.config;
        if (response.resolved_default_view) state.resolvedDefaultView = response.resolved_default_view;
      }
    } catch (error) {
      state.viewMode = previous;
      updateViewModeUI();
      if (state.photos.length > 0) {
        if (state.streaming) {
          layoutGallery();
          updateMoreIndicator();
        } else {
          renderContent();
        }
      }
      toast(error.message, 'error');
    }
  }

  for (const btn of document.querySelectorAll('.view-mode-btn')) {
    btn.addEventListener('click', () => changeViewMode(btn.dataset.viewMode));
  }

  selectionClear.addEventListener('click', exitSelection);
  selectionAddAlbum.addEventListener('click', () => openAddToAlbumModal(selectedPhotos()));
  selectionRemoveAlbum.addEventListener('click', removeSelectedFromAlbum);
  selectionTrash.addEventListener('click', trashSelected);
  selectionTag.addEventListener('click', openBatchTagModal);
  selectionSendPerson.addEventListener('click', openSendToPersonModal);
  selectionStars.addEventListener('click', openBatchStarsModal);
  selectionRotateLeft.addEventListener('click', () => rotateSelection(false));
  selectionRotateRight.addEventListener('click', () => rotateSelection(true));

  // -------------------------------------------------------------------------
  // Arranque
  // -------------------------------------------------------------------------

  // Navegación por teclado en la cuadrícula: sirve para fotos, carpetas,
  // etiquetas, álbumes y personas. Flechas o h/j/k/l mueven el foco; Enter
  // abre el elemento y, en las fotos, espacio selecciona, f marca favorito
  // y e abre el editor.
  const KEYBOARD_ITEMS =
    '#gallery .photo-card, #gallery .album-card, #gallery .folder-card, #gallery .tag-button, #gallery .face-chip';
  document.addEventListener('keydown', (event) => {
    if (event.defaultPrevented) return;
    if (lb.open || modalStack.length > 0) return;
    const target = event.target;
    const typing =
      target instanceof HTMLElement &&
      (target.tagName === 'INPUT' ||
        target.tagName === 'TEXTAREA' ||
        target.tagName === 'SELECT' ||
        target.isContentEditable);
    if (typing) return;

    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
      event.preventDefault();
      searchInput.focus();
      searchInput.select();
      return;
    }
    if (event.ctrlKey || event.metaKey || event.altKey) return;

    const items = [...document.querySelectorAll(KEYBOARD_ITEMS)];
    if (items.length === 0) return;
    const active = document.activeElement;
    const index = active instanceof HTMLElement ? items.indexOf(active) : -1;

    const focusItem = (next) => {
      const item = items[Math.max(0, Math.min(items.length - 1, next))];
      if (!item) return;
      item.focus({ preventScroll: true });
      item.scrollIntoView({ block: 'nearest' });
    };

    const key = event.key;
    const forward = key === 'ArrowRight' || key === 'ArrowDown' || key === 'j' || key === 'l';
    const backward = key === 'ArrowLeft' || key === 'ArrowUp' || key === 'k' || key === 'h';
    if (forward || backward) {
      event.preventDefault();
      focusItem(index < 0 ? 0 : index + (forward ? 1 : -1));
      return;
    }
    if (key === 'Home') {
      event.preventDefault();
      focusItem(0);
      return;
    }
    if (key === 'End') {
      event.preventDefault();
      focusItem(items.length - 1);
      return;
    }
    if (index < 0) return;
    const item = items[index];
    const photoCard = item.closest('.photo-card');
    if (photoCard) {
      const photo = state.photoByPath.get(photoCard.dataset.path);
      if (!photo) return;
      if (key === 'Enter') {
        event.preventDefault();
        openLightbox(photo.path);
      } else if (key === ' ') {
        event.preventDefault();
        toggleSelect(photo.path);
      } else if (key === 'f') {
        event.preventDefault();
        const mark = markFor(photo.path);
        saveMark(photo.path, { ...mark, favorite: !mark.favorite });
      } else if (key === 'e') {
        event.preventDefault();
        openEditor(photo);
      }
      return;
    }
    // Tarjetas y botones (carpetas, etiquetas, álbumes, personas): Enter abre.
    // En los botones nativos Enter y espacio ya funcionan solos.
    const isButton = item.tagName === 'BUTTON';
    if (!isButton && (key === 'Enter' || key === ' ')) {
      event.preventDefault();
      item.click();
    }
  });

  async function init() {
    try {
      const boot = await api('/api/bootstrap');
      state.config = boot.config;
      state.viewMode = normalizeViewMode(boot.config && boot.config.view_mode);
      applyPreferencesFromConfig();
      updateViewModeUI();
      state.resolvedDefaultView = boot.resolved_default_view;
      state.defaultViewWarning = boot.default_view_warning || null;
      state.startupWarnings = boot.warnings || [];
      state.capabilities = boot.capabilities || state.capabilities;
      state.appInfo = boot.app || state.appInfo;
      state.marks = new Map(Object.entries(boot.marks || {}));
      state.knownTags = boot.known_tags || [];
      state.albums = boot.albums || [];
      await refreshFaces();
      await refreshFolders();
      renderSidebar();
      navigate(normalizeView(boot.resolved_default_view || { kind: 'all' }));
      connectEvents();
    } catch (error) {
      showLoading(false);
      state.scanWarnings = [error.message];
      renderBanners();
      renderEmpty('error', error.message);
      toast(error.message, 'error', 6000);
    }
  }

  init();
})();
