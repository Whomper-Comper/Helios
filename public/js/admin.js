// Admin & Theme Studio controller for /admin (8 sections, dual Dark/Light profiles,
// visual 36+10 Font Browser, 13 Button Palettes, 10 shapes x 7 variants, deep layout/motion).
(() => {
  const loginView = document.getElementById('admin-login-view');
  const studioView = document.getElementById('admin-studio-view');
  const loginForm = document.getElementById('admin-login-form');
  const loginAlert = document.getElementById('admin-login-alert');
  const usernameInput = document.getElementById('admin-username');
  const passwordInput = document.getElementById('admin-password');
  const pwToggle = document.getElementById('admin-pw-toggle');
  const loginSubmit = document.getElementById('admin-login-submit');
  const logoutBtn = document.getElementById('admin-logout-btn');
  const sessionMeta = document.getElementById('admin-session-meta');
  const dirtyPill = document.getElementById('admin-dirty-pill');
  const feedbackEl = document.getElementById('admin-feedback');
  const previewBar = document.getElementById('admin-preview-bar');

  if (!loginView || !studioView || !window.hvnTheme) return;

  const COLOR_GROUPS = [
    {
      title: 'Backgrounds & Cards',
      desc: 'Controls surfaces for the active Dark/Light editing profile.',
      icon: 'layers',
      fields: [
        ['surfaceBar', 'Top & Bottom Bars', 'Header navigation bar and footer strip'],
        ['cardBg', 'Cards & Tables', 'Leaderboard tables, panels, and overview cards'],
        ['cardBgHover', 'Hovered Row / Card', 'Highlight color when hovering a row or card'],
        ['modalBg', 'Popups & Menus', 'Match scoreboards, profiles, and search palette'],
        ['bgColor', 'Page Base Background', 'Used in Solid, Gradient, Grid, and Theme-Shader modes'],
      ],
    },
    {
      title: 'Buttons (Active Mode)',
      desc: 'Fine-tune button fills, text, and borders independently per mode.',
      icon: 'smart_button',
      fields: [
        ['btnPrimaryBg', 'Main Button (Start)', 'Left/main fill of primary CTAs'],
        ['btnPrimaryBgEnd', 'Main Button (End)', 'Gradient end of primary CTAs'],
        ['btnPrimaryText', 'Main Button Text', 'Label color on primary buttons'],
        ['btnSecondaryBg', 'Secondary Button Fill', 'Background of secondary buttons'],
        ['btnSecondaryText', 'Secondary Button Text', 'Label color on secondary buttons'],
        ['btnSecondaryBorder', 'Secondary Button Border', 'Crisp edge outline around secondary buttons'],
      ],
    },
    {
      title: 'Text & Highlights',
      desc: 'Controls readability and accent colors for active items.',
      icon: 'format_color_text',
      fields: [
        ['text', 'Main Text', 'Headings, player names, ratings, and titles'],
        ['textMuted', 'Secondary Text', 'Subtitles, column labels, and descriptions'],
        ['textDim', 'Subtle Hints', 'Footnotes, table hints, and muted placeholders'],
        ['accentPrimary', 'Main Highlight', 'Active nav tab, links, icons, and focus ring'],
        ['accentSecondary', 'Secondary Highlight', 'Extra glows, secondary icons, and accents'],
      ],
    },
    {
      title: 'Borders & Match Status',
      desc: 'Controls outlines, wins/losses, and badges.',
      icon: 'border_style',
      fields: [
        ['borderColor', 'Outline / Border Tint', 'Hairline edges around cards, bars, and rows'],
        ['green', 'Win / Positive / Online', '+Delta ratings, wins, and live sync dot'],
        ['red', 'Loss / Negative / Error', '-Delta ratings, losses, and error alerts'],
        ['gold', 'Gold / S-Tier / Notice', 'Favorites star, S-tier badge, and canary tag'],
      ],
      hasBorderOpacity: true,
    },
  ];

  const HOUR_LABELS = [
    [0, 'Dark Blue'], [3, 'Black'], [6, 'Blue'], [9, 'Light Green'],
    [12, 'Yellow'], [15, 'Golden Orange'], [18, 'Red'], [21, 'Purple'], [24, 'Dark Blue'],
  ];

  const MAX_HISTORY = 40;
  let savedConfig = window.hvnTheme.getDefaultConfig();
  let draftConfig = window.hvnTheme.getDefaultConfig();
  let defaultConfig = window.hvnTheme.getDefaultConfig();
  let editingScheme = 'dark'; // 'dark' | 'light'
  let activeFontSlot = 'heading'; // 'heading' | 'body' | 'mono'
  let activeFontCat = 'all';
  let activeFontSearch = '';
  let activeMood = 'all';
  let csrfToken = '';
  let undoStack = [];
  let redoStack = [];
  let isAuthenticated = false;
  let controlsBuilt = false;
  let currentPath = window.location.pathname;
  let feedbackTimer = null;

  function activeColors() {
    if (!draftConfig.darkColors) draftConfig.darkColors = clone(defaultConfig.darkColors);
    if (!draftConfig.lightColors) draftConfig.lightColors = clone(defaultConfig.lightColors);
    return editingScheme === 'light' ? draftConfig.lightColors : draftConfig.darkColors;
  }

  function syncLegacyColorsMirror() {
    draftConfig.colors = clone(draftConfig.colorScheme === 'light' ? draftConfig.lightColors : draftConfig.darkColors);
  }

  function escapeHtml(val) {
    return String(val ?? '').replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');
  }
  function clone(obj) { return JSON.parse(JSON.stringify(obj)); }

  function showFeedback(message, kind = 'success') {
    if (!feedbackEl) return;
    clearTimeout(feedbackTimer);
    feedbackEl.textContent = message;
    feedbackEl.className = `admin-msg ${kind}`;
    feedbackTimer = setTimeout(() => feedbackEl.classList.add('hidden'), 4800);
  }
  function showLoginAlert(message) {
    if (!loginAlert) return;
    if (!message) { loginAlert.classList.add('hidden'); loginAlert.textContent = ''; return; }
    loginAlert.textContent = message;
    loginAlert.classList.remove('hidden');
  }

  function isDirty() {
    return JSON.stringify(draftConfig) !== JSON.stringify(savedConfig);
  }
  function pushUndoSnapshot() {
    const snap = JSON.stringify(draftConfig);
    if (undoStack.length && undoStack[undoStack.length - 1] === snap) return;
    undoStack.push(snap);
    if (undoStack.length > MAX_HISTORY) undoStack.shift();
    redoStack = [];
    syncUndoRedoUi();
  }
  function syncUndoRedoUi() {
    const uBtn = document.getElementById('admin-undo-btn');
    const rBtn = document.getElementById('admin-redo-btn');
    if (uBtn) uBtn.disabled = undoStack.length === 0;
    if (rBtn) rBtn.disabled = redoStack.length === 0;
  }
  function doUndo() {
    if (!undoStack.length) return;
    redoStack.push(JSON.stringify(draftConfig));
    draftConfig = JSON.parse(undoStack.pop());
    syncInputsFromDraft();
    applyDraft({ forceBgMode: true });
    syncUndoRedoUi();
  }
  function doRedo() {
    if (!redoStack.length) return;
    undoStack.push(JSON.stringify(draftConfig));
    draftConfig = JSON.parse(redoStack.pop());
    syncInputsFromDraft();
    applyDraft({ forceBgMode: true });
    syncUndoRedoUi();
  }

  function collectDiff(a, b, prefix = '', out = []) {
    if (a === b) return out;
    if (Array.isArray(a) || Array.isArray(b)) {
      if (JSON.stringify(a) !== JSON.stringify(b)) out.push(`${prefix}: ${(a || []).length} → ${(b || []).length} item(s)`);
      return out;
    }
    if (a && b && typeof a === 'object' && typeof b === 'object') {
      const keys = new Set([...Object.keys(a), ...Object.keys(b)]);
      for (const k of keys) collectDiff(a[k], b[k], prefix ? `${prefix}.${k}` : k, out);
      return out;
    }
    out.push(`${prefix}: ${String(a)} → ${String(b)}`);
    return out;
  }

  function updateDirtyState() {
    const dirty = isDirty();
    if (dirtyPill) {
      dirtyPill.textContent = dirty ? 'Unsaved Preview' : 'Published';
      dirtyPill.className = `admin-status-pill ${dirty ? 'dirty' : 'saved'}`;
    }
    const diffs = collectDiff(savedConfig, draftConfig).filter(d => !d.startsWith('colors.'));
    const diffCount = document.getElementById('admin-diff-count');
    const diffList = document.getElementById('admin-diff-list');
    if (diffCount) diffCount.textContent = String(diffs.length);
    if (diffList) {
      diffList.innerHTML = diffs.length
        ? diffs.slice(0, 45).map(d => `<div class="diff-item">${escapeHtml(d)}</div>`).join('')
        : 'No unsaved changes.';
    }
    const onAdmin = currentPath.replace(/\/+$/, '') === '/admin';
    if (previewBar) previewBar.classList.toggle('hidden', !(isAuthenticated && dirty && !onAdmin));
  }

  // ── Contrast Checks ─────────────────────────────────────────────
  function parseHexRgb(hex) {
    const m = /^#([0-9a-f]{6})$/i.exec(String(hex || '').trim());
    if (!m) return null;
    const n = parseInt(m[1], 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
  }
  function relLum([r, g, b]) {
    const ch = [r, g, b].map(v => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); });
    return 0.2126 * ch[0] + 0.7152 * ch[1] + 0.0722 * ch[2];
  }
  function contrastRatio(fgHex, bgHex) {
    const fg = parseHexRgb(fgHex), bg = parseHexRgb(bgHex);
    if (!fg || !bg) return 1;
    const l1 = relLum(fg), l2 = relLum(bg);
    return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
  }
  function renderContrastChecks() {
    const grid = document.getElementById('admin-contrast-grid');
    if (!grid) return;
    const c = activeColors();
    const pairs = [
      { label: 'Main Text', fg: c.text, bg: c.cardBg },
      { label: 'Secondary Text', fg: c.textMuted, bg: c.cardBg },
      { label: 'Primary Button', fg: c.btnPrimaryText, bg: c.btnPrimaryBg },
      { label: 'Secondary Button', fg: c.btnSecondaryText, bg: c.btnSecondaryBg },
      { label: 'Highlight on Card', fg: c.accentPrimary, bg: c.cardBg },
    ];
    grid.innerHTML = pairs.map(p => {
      const ratio = contrastRatio(p.fg, p.bg);
      const cls = ratio >= 4.5 ? 'contrast-pass' : ratio >= 3.0 ? 'contrast-warn' : 'contrast-fail';
      const icon = ratio >= 4.5 ? '✓' : ratio >= 3.0 ? '!' : '✕';
      return `<div class="contrast-chip">
        <span class="contrast-sample" style="color:${escapeHtml(p.fg)};background:${escapeHtml(p.bg)}">Aa</span>
        <span class="contrast-label">${escapeHtml(p.label)}</span>
        <span class="contrast-score ${cls}">${icon} ${ratio.toFixed(1)}:1</span>
      </div>`;
    }).join('');
  }

  function describeHour(h) {
    const val = Number(h) || 0, whole = Math.floor(val), mins = Math.round((val - whole) * 60);
    let nearest = HOUR_LABELS[0][1], bestDiff = 99;
    for (const [a, lbl] of HOUR_LABELS) {
      const d = Math.abs(val - a);
      if (d < bestDiff) { bestDiff = d; nearest = lbl; }
    }
    return `${whole}:${String(mins).padStart(2, '0')} (${nearest})`;
  }

  function syncEditingSchemeUi() {
    document.querySelectorAll('#admin-mode-bar .mode-pill').forEach(btn => {
      btn.classList.toggle('active', btn.dataset.editScheme === editingScheme);
    });
    const prevBtn = document.getElementById('preview-scheme-toggle-btn');
    if (prevBtn) prevBtn.textContent = editingScheme === 'light' ? 'Light View' : 'Dark View';
  }

  function switchEditingScheme(scheme) {
    editingScheme = scheme === 'light' ? 'light' : 'dark';
    syncEditingSchemeUi();
    syncColorInputsForActiveMode();
    renderButtonPalettes();
    applyDraft({ forceBgMode: false });
  }

  function applyDraft(options) {
    syncLegacyColorsMirror();
    window.hvnTheme.applyConfig(draftConfig, {
      preview: isDirty(),
      forceBgMode: Boolean(options && options.forceBgMode),
      forceScheme: editingScheme,
    });
    renderContrastChecks();
    highlightSelections();
    updateDirtyState();
  }

  function highlightSelections() {
    document.querySelectorAll('#admin-preset-grid .preset-card').forEach(btn => btn.classList.toggle('active', btn.dataset.preset === draftConfig.presetName));
    document.querySelectorAll('#admin-button-shapes .style-picker-card').forEach(btn => btn.classList.toggle('active', btn.dataset.shape === draftConfig.layout.buttonStyle));
    document.querySelectorAll('#admin-button-variants .style-picker-card').forEach(btn => btn.classList.toggle('active', btn.dataset.variant === draftConfig.layout.buttonVariant));
    const t = draftConfig.typography;
    setText('active-font-summary', `Heading: ${t.fontHeading} · Body: ${t.fontBody} · Mono: ${t.fontMono}`);
    const sh = document.getElementById('specimen-heading-text');
    const sb = document.getElementById('specimen-body-text');
    const sm = document.getElementById('specimen-mono-text');
    if (sh) sh.style.fontFamily = `'${t.fontHeading}', system-ui, sans-serif`;
    if (sb) sb.style.fontFamily = `'${t.fontBody}', system-ui, sans-serif`;
    if (sm) sm.style.fontFamily = t.fontMono === 'UI Monospace' ? 'ui-monospace, monospace' : `'${t.fontMono}', ui-monospace, monospace`;
  }

  // ── Visual Font Browser ─────────────────────────────────────────
  function renderFontBrowser() {
    const grid = document.getElementById('admin-font-browser');
    if (!grid) return;
    const isMono = activeFontSlot === 'mono';
    const source = isMono ? window.hvnTheme.MONO_FONT_CATALOG : window.hvnTheme.FONT_CATALOG;
    const catBar = document.getElementById('font-cat-filters');
    if (catBar) catBar.classList.toggle('hidden', isMono);

    const search = activeFontSearch.trim().toLowerCase();
    const list = source.filter(f => {
      if (!isMono && activeFontCat !== 'all' && f.cat !== activeFontCat) return false;
      if (search && !f.name.toLowerCase().includes(search)) return false;
      return true;
    });

    window.hvnTheme.loadPreviewFontBatch(list.map(f => f.name));
    const specimen = (document.getElementById('font-specimen-input')?.value || 'HvN Elo 1,642.5').slice(0, 48);
    const current = activeFontSlot === 'heading' ? draftConfig.typography.fontHeading
      : activeFontSlot === 'body' ? draftConfig.typography.fontBody
      : draftConfig.typography.fontMono;

    grid.innerHTML = list.length
      ? list.map(f => {
        const fam = f.name === 'System UI' ? 'system-ui, sans-serif'
          : f.name === 'UI Monospace' ? 'ui-monospace, monospace'
          : `'${f.name}', ${isMono ? 'monospace' : 'sans-serif'}`;
        return `<button type="button" class="font-preview-card ${f.name === current ? 'active' : ''}" data-pick-font="${escapeHtml(f.name)}">
          <div class="font-preview-meta">
            <span>${escapeHtml(f.name)}</span>
            <span class="font-preview-cat">${escapeHtml(f.cat)}</span>
          </div>
          <div class="font-preview-sample" style="font-family:${fam}">${escapeHtml(specimen)}</div>
        </button>`;
      }).join('')
      : '<span class="panel-meta">No fonts match your search.</span>';
  }

  function renderPalettesGrid() {
    const grid = document.getElementById('admin-palette-grid');
    if (!grid) return;
    const list = window.hvnTheme.PALETTES.filter(p => activeMood === 'all' || p.mood === activeMood);
    grid.innerHTML = list.map(p => {
      const d = p.dark, l = p.light;
      return `<button type="button" class="palette-card" data-palette-id="${escapeHtml(p.id)}">
        <div class="palette-dual-strips">
          <div class="palette-strip palette-strip-sm" title="Dark profile">
            <span style="background:${escapeHtml(d.cardBg)}"></span>
            <span style="background:${escapeHtml(d.accentPrimary)}"></span>
            <span style="background:${escapeHtml(d.accentSecondary)}"></span>
            <span style="background:${escapeHtml(d.text)}"></span>
          </div>
          <div class="palette-strip palette-strip-sm" title="Light profile">
            <span style="background:${escapeHtml(l.cardBg)}"></span>
            <span style="background:${escapeHtml(l.accentPrimary)}"></span>
            <span style="background:${escapeHtml(l.accentSecondary)}"></span>
            <span style="background:${escapeHtml(l.text)}"></span>
          </div>
        </div>
        <div class="palette-name">${escapeHtml(p.name)}</div>
        <div class="palette-mood">${escapeHtml(p.mood)} · Dark + Light</div>
      </button>`;
    }).join('');
  }

  function renderButtonPalettes() {
    const grid = document.getElementById('admin-button-palettes');
    if (!grid) return;
    const fallback = activeColors();
    grid.innerHTML = window.hvnTheme.BUTTON_PALETTES.map(bp => {
      const tok = bp[editingScheme] || fallback;
      const grad = `linear-gradient(${draftConfig.layout.btnGradientAngle || 135}deg, ${tok.btnPrimaryBg}, ${tok.btnPrimaryBgEnd})`;
      return `<button type="button" class="btn-palette-card" data-btn-palette="${escapeHtml(bp.id)}">
        <div class="btn-palette-demo-row">
          <span class="btn-pal-chip" style="background:${grad};color:${escapeHtml(tok.btnPrimaryText)}">Main</span>
          <span class="btn-pal-chip" style="background:${escapeHtml(tok.btnSecondaryBg)};color:${escapeHtml(tok.btnSecondaryText)};border-color:${escapeHtml(tok.btnSecondaryBorder || tok.btnPrimaryBg)}">Alt</span>
        </div>
        <span class="style-picker-label">${escapeHtml(bp.label)}</span>
      </button>`;
    }).join('');
  }

  function renderSavedPalettes() {
    const box = document.getElementById('admin-saved-palettes');
    if (!box) return;
    const list = Array.isArray(draftConfig.savedPalettes) ? draftConfig.savedPalettes : [];
    if (!list.length) {
      box.innerHTML = '<span class="panel-meta">No custom dual-mode palettes saved yet.</span>';
      return;
    }
    box.innerHTML = list.map(p => {
      const d = p.dark || p.colors || {};
      const l = p.light || p.colors || {};
      return `<div class="saved-pal-card">
        <div class="palette-dual-strips">
          <div class="palette-strip palette-strip-sm"><span style="background:${escapeHtml(d.cardBg)}"></span><span style="background:${escapeHtml(d.accentPrimary)}"></span><span style="background:${escapeHtml(d.accentSecondary)}"></span></div>
          <div class="palette-strip palette-strip-sm"><span style="background:${escapeHtml(l.cardBg)}"></span><span style="background:${escapeHtml(l.accentPrimary)}"></span><span style="background:${escapeHtml(l.accentSecondary)}"></span></div>
        </div>
        <div class="palette-name">${escapeHtml(p.name)}</div>
        <div class="saved-pal-actions">
          <button type="button" class="page-btn" data-apply-saved="${escapeHtml(p.id)}">Apply</button>
          <button type="button" class="page-btn" data-delete-saved="${escapeHtml(p.id)}">Delete</button>
        </div>
      </div>`;
    }).join('');
  }

  function renderAssetsUi(assets) {
    for (const [slug, key, fallbackLabel] of [['header-logo', 'headerLogo', 'Default Shield'], ['hero-emblem', 'heroEmblem', 'Default Emblem'], ['favicon', 'favicon', 'None']]) {
      const meta = assets && assets[key];
      const box = document.getElementById(`preview-slot-${slug}`);
      const metaEl = document.getElementById(`meta-slot-${slug}`);
      if (box) box.innerHTML = meta && meta.url ? `<img src="${escapeHtml(meta.url)}" alt="${escapeHtml(slug)} preview" />` : `<span class="panel-meta">${escapeHtml(fallbackLabel)}</span>`;
      if (metaEl) metaEl.textContent = meta ? `${meta.width}×${meta.height} PNG · ${(meta.byteSize / 1024).toFixed(1)} KB` : 'Using default';
    }
    window.hvnTheme.applyAssets(assets);
  }

  function renderAuditLog(entries) {
    const tbody = document.getElementById('admin-audit-tbody');
    if (!tbody) return;
    if (!entries || !entries.length) {
      tbody.innerHTML = '<tr><td colspan="5" class="td-center" style="color:var(--text-muted)">No audit entries yet.</td></tr>';
      return;
    }
    tbody.innerHTML = entries.map(e => `
      <tr>
        <td class="td-left mono-text" style="white-space:nowrap">${escapeHtml(new Date(e.createdAt).toLocaleString())}</td>
        <td class="td-left">${escapeHtml(e.actor)}</td>
        <td class="td-left"><span class="badge">${escapeHtml(e.action)}</span></td>
        <td class="td-left">${escapeHtml(e.detail)}</td>
        <td class="td-right mono-text">${escapeHtml(e.clientHint)}</td>
      </tr>`).join('');
  }

  function syncColorInputsForActiveMode() {
    const c = activeColors();
    for (const group of COLOR_GROUPS) {
      for (const [key] of group.fields) {
        setVal(`cfg-color-${key}`, c[key]);
        setVal(`cfg-hex-${key}`, c[key]);
      }
    }
    setVal('cfg-border-opacity', c.borderOpacity);
    setText('val-border-opacity', `${Math.round(c.borderOpacity * 100)}%`);
    const bg = draftConfig.background;
    if (editingScheme === 'light') {
      setVal('cfg-shader-base', bg.shaderLightBase);
      setVal('cfg-shader-a', bg.shaderLightA);
      setVal('cfg-shader-b', bg.shaderLightB);
    } else {
      setVal('cfg-shader-base', bg.shaderDarkBase);
      setVal('cfg-shader-a', bg.shaderDarkA);
      setVal('cfg-shader-b', bg.shaderDarkB);
    }
  }

  function buildControlsOnce() {
    if (controlsBuilt) return;
    controlsBuilt = true;

    // Editing mode pills & quick preview toggle
    document.querySelectorAll('#admin-mode-bar .mode-pill').forEach(btn => {
      btn.addEventListener('click', () => switchEditingScheme(btn.dataset.editScheme));
    });
    document.getElementById('preview-scheme-toggle-btn')?.addEventListener('click', () => {
      switchEditingScheme(editingScheme === 'light' ? 'dark' : 'light');
    });
    document.getElementById('admin-derive-mode-btn')?.addEventListener('click', () => {
      const target = editingScheme === 'light' ? 'dark' : 'light';
      pushUndoSnapshot();
      const derived = window.hvnTheme.deriveOppositePalette(activeColors(), target);
      if (target === 'light') draftConfig.lightColors = derived;
      else draftConfig.darkColors = derived;
      draftConfig.presetName = 'custom';
      switchEditingScheme(target);
      showFeedback(`Auto-derived ${target} mode palette from ${editingScheme === 'light' ? 'dark' : 'light'} accents.`, 'success');
    });

    // 14 Dual-Mode Themes
    const presetGrid = document.getElementById('admin-preset-grid');
    if (presetGrid) {
      presetGrid.innerHTML = window.hvnTheme.PRESETS.map(p => {
        const d = p.patch.darkColors, l = p.patch.lightColors;
        return `<button type="button" class="preset-card" data-preset="${escapeHtml(p.id)}">
          <div class="preset-swatches">
            <span class="preset-dot" style="background:${escapeHtml(d.cardBg)}" title="Dark"></span>
            <span class="preset-dot" style="background:${escapeHtml(d.accentPrimary)}"></span>
            <span class="preset-dot" style="background:${escapeHtml(l.cardBg)}" title="Light"></span>
            <span class="preset-dot" style="background:${escapeHtml(l.accentPrimary)}"></span>
          </div>
          <div class="preset-name">${escapeHtml(p.label)}</div>
          <div class="preset-desc">${escapeHtml(p.desc)}</div>
        </button>`;
      }).join('');
      presetGrid.addEventListener('click', e => {
        const card = e.target.closest('.preset-card');
        if (!card) return;
        const preset = window.hvnTheme.PRESETS.find(p => p.id === card.dataset.preset);
        if (!preset) return;
        pushUndoSnapshot();
        const keepBg = document.getElementById('cfg-keep-bg-on-preset')?.checked !== false;
        const currentBg = clone(draftConfig.background);
        const currentSaved = clone(draftConfig.savedPalettes || []);
        draftConfig = window.hvnTheme.mergeConfig(draftConfig, preset.patch);
        draftConfig.savedPalettes = currentSaved;
        if (keepBg) draftConfig.background = currentBg;
        syncInputsFromDraft();
        applyDraft();
      });
    }

    // 14 Dual-Mode Palettes + Mood Filters
    renderPalettesGrid();
    document.getElementById('palette-mood-filters')?.addEventListener('click', e => {
      const chip = e.target.closest('.mood-chip');
      if (!chip) return;
      activeMood = chip.dataset.mood || 'all';
      document.querySelectorAll('#palette-mood-filters .mood-chip').forEach(c => c.classList.toggle('active', c === chip));
      renderPalettesGrid();
    });
    document.getElementById('admin-palette-grid')?.addEventListener('click', e => {
      const card = e.target.closest('.palette-card');
      if (!card) return;
      const pal = window.hvnTheme.PALETTES.find(p => p.id === card.dataset.paletteId);
      if (!pal) return;
      pushUndoSnapshot();
      draftConfig.darkColors = clone(pal.dark);
      draftConfig.lightColors = clone(pal.light);
      draftConfig.presetName = 'custom';
      syncColorInputsForActiveMode();
      renderButtonPalettes();
      applyDraft();
    });

    // Dual Seed-Color Generator
    const seedColor = document.getElementById('seed-color-input');
    const seedHex = document.getElementById('seed-hex-input');
    if (seedColor && seedHex) {
      seedColor.addEventListener('input', () => { seedHex.value = seedColor.value.toLowerCase(); });
      seedHex.addEventListener('input', () => { if (/^#[0-9a-f]{6}$/i.test(seedHex.value.trim())) seedColor.value = seedHex.value.trim(); });
    }
    document.getElementById('seed-generate-btn')?.addEventListener('click', () => {
      const hex = (seedHex && seedHex.value.trim()) || '#38bdf8';
      if (!/^#[0-9a-f]{6}$/i.test(hex)) { showFeedback('Enter a valid 6-digit seed hex color.', 'error'); return; }
      const harmony = document.getElementById('seed-harmony-select')?.value || 'analogous';
      pushUndoSnapshot();
      const pair = window.hvnTheme.generateDualPaletteFromSeed(hex, harmony);
      draftConfig.darkColors = pair.dark;
      draftConfig.lightColors = pair.light;
      draftConfig.presetName = 'custom';
      syncColorInputsForActiveMode();
      renderButtonPalettes();
      applyDraft();
      showFeedback(`Generated paired Dark & Light ${harmony} palettes from ${hex}.`, 'success');
    });

    // Saved Dual-Mode Palettes
    document.getElementById('save-palette-btn')?.addEventListener('click', () => {
      const nameInput = document.getElementById('save-palette-name');
      const name = ((nameInput && nameInput.value) || '').trim() || `Custom ${(draftConfig.savedPalettes?.length || 0) + 1}`;
      if (!Array.isArray(draftConfig.savedPalettes)) draftConfig.savedPalettes = [];
      if (draftConfig.savedPalettes.length >= 12) { showFeedback('Maximum of 12 saved palettes reached.', 'error'); return; }
      pushUndoSnapshot();
      draftConfig.savedPalettes.push({
        id: `pal-${Date.now().toString(36)}`,
        name: name.slice(0, 40),
        colorScheme: editingScheme,
        colors: clone(activeColors()),
        dark: clone(draftConfig.darkColors),
        light: clone(draftConfig.lightColors),
      });
      if (nameInput) nameInput.value = '';
      renderSavedPalettes();
      updateDirtyState();
      showFeedback(`Saved dual-mode palette "${name}". Click Save & Publish to persist.`, 'success');
    });
    document.getElementById('admin-saved-palettes')?.addEventListener('click', e => {
      const applyBtn = e.target.closest('[data-apply-saved]');
      const delBtn = e.target.closest('[data-delete-saved]');
      if (applyBtn) {
        const found = (draftConfig.savedPalettes || []).find(p => p.id === applyBtn.dataset.applySaved);
        if (!found) return;
        pushUndoSnapshot();
        draftConfig.darkColors = clone(found.dark || found.colors);
        draftConfig.lightColors = clone(found.light || found.colors);
        draftConfig.presetName = 'custom';
        syncColorInputsForActiveMode();
        renderButtonPalettes();
        applyDraft();
      } else if (delBtn) {
        pushUndoSnapshot();
        draftConfig.savedPalettes = (draftConfig.savedPalettes || []).filter(p => p.id !== delBtn.dataset.deleteSaved);
        renderSavedPalettes();
        updateDirtyState();
      }
    });

    // 21 Fine-Grained Color Pickers (editing active Dark or Light profile)
    const groupsContainer = document.getElementById('admin-color-groups');
    if (groupsContainer) {
      groupsContainer.innerHTML = COLOR_GROUPS.map(g => {
        const rows = g.fields.map(([key, label, hint]) => `
          <div class="color-item">
            <div class="color-item-info">
              <label for="cfg-color-${key}" class="color-item-name">${escapeHtml(label)}</label>
              <span class="color-item-hint">${escapeHtml(hint)}</span>
            </div>
            <div class="color-control">
              <label class="color-swatch-wrap" for="cfg-color-${key}">
                <input type="color" id="cfg-color-${key}" class="color-picker-native" data-color-key="${key}" />
              </label>
              <input type="text" id="cfg-hex-${key}" class="color-hex-input" data-hex-key="${key}" maxlength="7" spellcheck="false" />
              <button type="button" class="color-reset-btn" data-reset-color="${key}" title="Reset ${escapeHtml(label)}">
                <span class="material-symbols-outlined" style="font-size:15px" aria-hidden="true">undo</span>
              </button>
            </div>
          </div>`).join('');
        const opRow = g.hasBorderOpacity ? `
          <div class="slider-row" style="margin-top:8px">
            <div class="slider-row-head"><span>Border Visibility</span><strong id="val-border-opacity">16%</strong></div>
            <input type="range" id="cfg-border-opacity" min="0.02" max="0.85" step="0.01" />
          </div>` : '';
        return `<div class="sleek-card admin-section">
          <h3><span class="material-symbols-outlined" style="font-size:18px;color:var(--accent-blue)" aria-hidden="true">${escapeHtml(g.icon)}</span> ${escapeHtml(g.title)}</h3>
          <p class="admin-section-desc">${escapeHtml(g.desc)}</p>
          <div class="color-list">${rows}</div>
          ${opRow}
        </div>`;
      }).join('');

      groupsContainer.addEventListener('click', e => {
        const resetBtn = e.target.closest('.color-reset-btn');
        if (!resetBtn) return;
        const key = resetBtn.dataset.resetColor;
        const defPal = editingScheme === 'light' ? defaultConfig.lightColors : defaultConfig.darkColors;
        if (!key || !defPal[key]) return;
        pushUndoSnapshot();
        activeColors()[key] = defPal[key];
        draftConfig.presetName = 'custom';
        setVal(`cfg-color-${key}`, defPal[key]);
        setVal(`cfg-hex-${key}`, defPal[key]);
        applyDraft();
      });
      groupsContainer.addEventListener('input', e => {
        const ck = e.target.dataset.colorKey, hk = e.target.dataset.hexKey;
        if (ck) {
          activeColors()[ck] = e.target.value.toLowerCase();
          draftConfig.presetName = 'custom';
          const hx = document.getElementById(`cfg-hex-${ck}`);
          if (hx) { hx.value = e.target.value.toLowerCase(); hx.classList.remove('invalid'); }
          applyDraft();
        } else if (hk) {
          const val = e.target.value.trim().toLowerCase();
          const valid = /^#[0-9a-f]{6}$/.test(val);
          e.target.classList.toggle('invalid', val.length > 0 && !valid);
          if (valid) { activeColors()[hk] = val; draftConfig.presetName = 'custom'; setVal(`cfg-color-${hk}`, val); applyDraft(); }
        }
      });
      document.getElementById('cfg-border-opacity')?.addEventListener('input', e => {
        const v = Number(e.target.value);
        activeColors().borderOpacity = v;
        draftConfig.presetName = 'custom';
        setText('val-border-opacity', `${Math.round(v * 100)}%`);
        applyDraft();
      });
    }

    // Typography Pairings & Visual Font Browser
    const pairRow = document.getElementById('admin-font-pairings');
    if (pairRow) {
      pairRow.innerHTML = window.hvnTheme.FONT_PAIRINGS.map(fp =>
        `<button type="button" class="page-btn" data-pairing="${escapeHtml(fp.id)}">${escapeHtml(fp.label)}</button>`
      ).join('');
      pairRow.addEventListener('click', e => {
        const btn = e.target.closest('[data-pairing]');
        if (!btn) return;
        const fp = window.hvnTheme.FONT_PAIRINGS.find(x => x.id === btn.dataset.pairing);
        if (!fp) return;
        pushUndoSnapshot();
        draftConfig.typography.fontHeading = fp.heading;
        draftConfig.typography.fontBody = fp.body;
        draftConfig.typography.fontMono = fp.mono;
        renderFontBrowser();
        applyDraft();
      });
    }
    document.getElementById('font-slot-tabs')?.addEventListener('click', e => {
      const chip = e.target.closest('[data-font-slot]');
      if (!chip) return;
      activeFontSlot = chip.dataset.fontSlot;
      document.querySelectorAll('#font-slot-tabs .mood-chip').forEach(c => c.classList.toggle('active', c === chip));
      renderFontBrowser();
    });
    document.getElementById('font-cat-filters')?.addEventListener('click', e => {
      const chip = e.target.closest('[data-font-cat]');
      if (!chip) return;
      activeFontCat = chip.dataset.fontCat;
      document.querySelectorAll('#font-cat-filters .mood-chip').forEach(c => c.classList.toggle('active', c === chip));
      renderFontBrowser();
    });
    document.getElementById('font-search-input')?.addEventListener('input', e => { activeFontSearch = e.target.value; renderFontBrowser(); });
    document.getElementById('font-specimen-input')?.addEventListener('input', () => renderFontBrowser());
    document.getElementById('admin-font-browser')?.addEventListener('click', e => {
      const card = e.target.closest('[data-pick-font]');
      if (!card) return;
      pushUndoSnapshot();
      const name = card.dataset.pickFont;
      if (activeFontSlot === 'heading') draftConfig.typography.fontHeading = name;
      else if (activeFontSlot === 'body') draftConfig.typography.fontBody = name;
      else draftConfig.typography.fontMono = name;
      renderFontBrowser();
      applyDraft();
    });

    bindRange('cfg-font-scale', 'val-font-scale', v => `${Math.round(v * 100)}%`, v => { draftConfig.typography.fontScale = v; });
    bindRange('cfg-heading-weight', 'val-heading-weight', v => `${Math.round(v)}`, v => { draftConfig.typography.headingWeight = Math.round(v); });
    bindRange('cfg-heading-tracking', 'val-heading-tracking', v => `${Number(v).toFixed(3)}em`, v => { draftConfig.typography.headingTracking = v; });
    bindRange('cfg-line-height', 'val-line-height', v => Number(v).toFixed(2), v => { draftConfig.typography.lineHeight = v; });
    bindValue('cfg-heading-transform', 'change', v => { draftConfig.typography.headingTransform = v; });
    bindCheck('cfg-mono-ratings', c => { draftConfig.typography.monoRatings = c; });

    // 13 Dedicated Button Palettes
    renderButtonPalettes();
    document.getElementById('admin-button-palettes')?.addEventListener('click', e => {
      const card = e.target.closest('[data-btn-palette]');
      if (!card) return;
      const bp = window.hvnTheme.BUTTON_PALETTES.find(x => x.id === card.dataset.btnPalette);
      if (!bp) return;
      pushUndoSnapshot();
      const both = document.getElementById('cfg-btn-pal-both-modes')?.checked !== false;
      const matchTheme = (pal) => ({
        btnPrimaryBg: pal.accentPrimary,
        btnPrimaryBgEnd: pal.accentSecondary,
        btnPrimaryText: relLum(parseHexRgb(pal.accentPrimary) || [0, 0, 0]) > 0.34 ? '#0b0d17' : '#ffffff',
        btnSecondaryBg: pal.cardBg,
        btnSecondaryText: pal.text,
        btnSecondaryBorder: pal.borderColor,
      });
      if (both || editingScheme === 'dark') {
        Object.assign(draftConfig.darkColors, bp.dark || matchTheme(draftConfig.darkColors));
      }
      if (both || editingScheme === 'light') {
        Object.assign(draftConfig.lightColors, bp.light || matchTheme(draftConfig.lightColors));
      }
      draftConfig.presetName = 'custom';
      syncColorInputsForActiveMode();
      applyDraft();
    });

    // 10 Button Shapes
    const shapeGrid = document.getElementById('admin-button-shapes');
    if (shapeGrid) {
      const styles = {
        pill: 'border-radius:999px',
        rounded: 'border-radius:8px',
        squircle: 'border-radius:14px',
        'soft-square': 'border-radius:5px',
        square: 'border-radius:0',
        chamfer: 'clip-path:polygon(8px 0,calc(100% - 8px) 0,100% 8px,100% calc(100% - 8px),calc(100% - 8px) 100%,8px 100%,0 calc(100% - 8px),0 8px)',
        notched: 'clip-path:polygon(9px 0,100% 0,100% calc(100% - 9px),calc(100% - 9px) 100%,0 100%,0 9px)',
        skew: 'border-radius:3px;transform:skewX(-9deg)',
        leaf: 'border-radius:16px 3px 16px 3px',
        bracket: 'border-radius:2px;border-left:3px solid var(--text);border-right:3px solid var(--text)',
      };
      shapeGrid.innerHTML = window.hvnTheme.BUTTON_SHAPES.map(s => `
        <button type="button" class="style-picker-card" data-shape="${escapeHtml(s.id)}">
          <span class="style-demo-btn" style="${styles[s.id] || ''}">Button</span>
          <span class="style-picker-label">${escapeHtml(s.label)}</span>
        </button>`).join('');
      shapeGrid.addEventListener('click', e => {
        const card = e.target.closest('[data-shape]');
        if (!card) return;
        pushUndoSnapshot();
        draftConfig.layout.buttonStyle = card.dataset.shape;
        applyDraft();
      });
    }

    // 7 Button Surface Variants
    const varGrid = document.getElementById('admin-button-variants');
    if (varGrid) {
      const styles = {
        gradient: '',
        solid: 'background:var(--btn-primary-bg)',
        outline: 'background:transparent;color:var(--btn-primary-bg);border:2px solid var(--btn-primary-bg)',
        soft: 'background:var(--accent-soft-h);color:var(--accent-blue);border:1px solid var(--accent-border-active)',
        glass: 'background:rgba(116,235,213,0.2);color:var(--text);border:1px solid rgba(116,235,213,0.5)',
        neon: 'background:var(--card-bg);color:var(--btn-primary-bg);border:1.5px solid var(--btn-primary-bg);box-shadow:0 0 10px var(--accent-soft-h)',
        'hard-shadow': 'border:2px solid var(--text);box-shadow:3px 3px 0 var(--text)',
      };
      varGrid.innerHTML = window.hvnTheme.BUTTON_VARIANTS.map(v => `
        <button type="button" class="style-picker-card" data-variant="${escapeHtml(v.id)}">
          <span class="style-demo-btn" style="border-radius:var(--radius-btn);${styles[v.id] || ''}">Action</span>
          <span class="style-picker-label">${escapeHtml(v.label)}</span>
        </button>`).join('');
      varGrid.addEventListener('click', e => {
        const card = e.target.closest('[data-variant]');
        if (!card) return;
        pushUndoSnapshot();
        draftConfig.layout.buttonVariant = card.dataset.variant;
        applyDraft();
      });
    }

    // Extended Button Controls
    bindValue('cfg-button-size', 'change', v => { draftConfig.layout.buttonSize = v; });
    bindValue('cfg-button-hover', 'change', v => { draftConfig.layout.buttonHoverEffect = v; });
    bindRange('cfg-btn-angle', 'val-btn-angle', v => `${Math.round(v)}°`, v => { draftConfig.layout.btnGradientAngle = Math.round(v); renderButtonPalettes(); });
    bindRange('cfg-btn-border-w', 'val-btn-border-w', v => `${Math.round(v)}px`, v => { draftConfig.layout.buttonBorderWidthPx = Math.round(v); });
    bindRange('cfg-btn-weight', 'val-btn-weight', v => `${Math.round(v)}`, v => { draftConfig.layout.buttonFontWeight = Math.round(v); });
    bindCheck('cfg-btn-uppercase', c => { draftConfig.layout.buttonUppercase = c; });

    // Default Visitor Color Scheme + Layout, Surfaces, Tables & Modules
    bindValue('cfg-color-scheme', 'change', v => { draftConfig.colorScheme = v; });
    bindValue('cfg-card-style', 'change', v => { draftConfig.layout.cardStyle = v; });
    bindValue('cfg-header-style', 'change', v => { draftConfig.layout.headerStyle = v; });
    bindValue('cfg-nav-style', 'change', v => { draftConfig.layout.navStyle = v; });
    bindValue('cfg-hero-layout', 'change', v => { draftConfig.layout.heroLayout = v; });
    bindValue('cfg-hero-title-style', 'change', v => { draftConfig.layout.heroTitleStyle = v; });
    bindValue('cfg-density', 'change', v => { draftConfig.layout.density = v; });
    bindRange('cfg-max-width', 'val-max-width', v => `${Math.round(v)}px`, v => {
      draftConfig.layout.maxWidthPx = Math.round(v);
      setChecked('cfg-full-width', false);
    });
    bindCheck('cfg-full-width', c => {
      draftConfig.layout.maxWidthPx = c ? 0 : 1400;
      setText('val-max-width', c ? 'Full Width' : '1400px');
    });
    bindRange('cfg-radius', 'val-radius', v => `${v}px`, v => { draftConfig.layout.radius = Math.round(v); });
    bindRange('cfg-radius-sm', 'val-radius-sm', v => `${v}px`, v => { draftConfig.layout.radiusSm = Math.round(v); });
    bindRange('cfg-border-width', 'val-border-width', v => `${v}px`, v => { draftConfig.layout.borderWidthPx = Math.round(v); });
    bindRange('cfg-card-opacity', 'val-card-opacity', v => `${Math.round(v * 100)}%`, v => { draftConfig.layout.cardGlassOpacity = v; });
    bindRange('cfg-card-blur', 'val-card-blur', v => `${v}px`, v => { draftConfig.layout.cardBlurPx = Math.round(v); });
    bindCheck('cfg-table-striped', c => { draftConfig.layout.tableStriped = c; });
    bindCheck('cfg-table-dividers', c => { draftConfig.layout.tableColDividers = c; });
    bindCheck('cfg-table-hover-bar', c => { draftConfig.layout.tableHoverBar = c; });
    bindCheck('cfg-show-emblem', c => { draftConfig.layout.showHeroEmblem = c; });
    bindCheck('cfg-show-stats-strip', c => { draftConfig.layout.showStatsStrip = c; });
    bindCheck('cfg-show-feature-cards', c => { draftConfig.layout.showFeatureCards = c; });
    bindCheck('cfg-show-insights-strip', c => { draftConfig.layout.showInsightsStrip = c; });

    // Glow & Motion
    document.getElementById('admin-glow-presets')?.addEventListener('click', e => {
      const btn = e.target.closest('[data-glow-preset]');
      if (!btn) return;
      const p = window.hvnTheme.GLOW_PRESETS[btn.dataset.glowPreset];
      if (!p) return;
      pushUndoSnapshot();
      draftConfig.glow = { ...draftConfig.glow, ...clone(p) };
      syncInputsFromDraft();
      applyDraft();
    });
    bindCheck('cfg-glow-enabled', c => { draftConfig.glow.enabled = c; });
    bindValue('cfg-glow-color-mode', 'change', v => { draftConfig.glow.colorMode = v; });
    document.getElementById('cfg-glow-custom-color')?.addEventListener('input', e => {
      draftConfig.glow.customColor = e.target.value.toLowerCase();
      setVal('cfg-glow-custom-hex', e.target.value.toLowerCase());
      applyDraft();
    });
    document.getElementById('cfg-glow-custom-hex')?.addEventListener('input', e => {
      const val = e.target.value.trim().toLowerCase();
      if (/^#[0-9a-f]{6}$/.test(val)) { draftConfig.glow.customColor = val; setVal('cfg-glow-custom-color', val); applyDraft(); }
    });
    bindRange('cfg-glow-intensity', 'val-glow-intensity', v => `${Math.round(v * 100)}%`, v => { draftConfig.glow.intensity = v; });
    bindRange('cfg-glow-spread', 'val-glow-spread', v => `${Math.round(v)}px`, v => { draftConfig.glow.spreadPx = Math.round(v); });
    bindRange('cfg-glow-hero', 'val-glow-hero', v => `${Math.round(v * 100)}%`, v => { draftConfig.glow.heroGlow = v; });
    bindRange('cfg-glow-card', 'val-glow-card', v => `${Math.round(v * 100)}%`, v => { draftConfig.glow.cardHoverGlow = v; });
    bindRange('cfg-glow-btn', 'val-glow-btn', v => `${Math.round(v * 100)}%`, v => { draftConfig.glow.buttonGlow = v; });
    bindRange('cfg-glow-nav', 'val-glow-nav', v => `${Math.round(v * 100)}%`, v => { draftConfig.glow.navGlow = v; });
    bindRange('cfg-shadow-intensity', 'val-shadow-intensity', v => `${Math.round(v * 100)}%`, v => { draftConfig.glow.shadowIntensity = v; });
    bindValue('cfg-motion-level', 'change', v => { draftConfig.motion.level = v; });
    bindValue('cfg-emblem-anim', 'change', v => { draftConfig.motion.emblemAnimation = v; });
    bindValue('cfg-card-lift', 'change', v => { draftConfig.motion.cardHoverLift = v; });
    bindCheck('cfg-row-anim', c => { draftConfig.motion.rowAnimations = c; });

    // Background & Shader
    bindValue('cfg-bg-mode', 'change', v => { draftConfig.background.mode = v; }, true);
    bindValue('cfg-shader-pal-mode', 'change', v => { draftConfig.background.shaderPaletteMode = v; });
    [['cfg-shader-base', 'Base'], ['cfg-shader-a', 'A'], ['cfg-shader-b', 'B']].forEach(([id, suffix]) => {
      document.getElementById(id)?.addEventListener('input', e => {
        const key = (editingScheme === 'light' ? 'shaderLight' : 'shaderDark') + suffix;
        draftConfig.background[key] = e.target.value.toLowerCase();
        applyDraft();
      });
    });
    bindValue('cfg-tod-mode', 'change', v => { draftConfig.background.todMode = v; });
    bindRange('cfg-fixed-hour', 'val-fixed-hour', describeHour, v => {
      draftConfig.background.fixedHour = v;
      draftConfig.background.todMode = 'fixed';
      setVal('cfg-tod-mode', 'fixed');
    });
    bindCheck('cfg-geminify', c => { draftConfig.background.geminifyEnabled = c; });
    bindRange('cfg-swirl', 'val-swirl', v => Number(v).toFixed(2), v => { draftConfig.background.swirlStrength = v; });
    bindRange('cfg-brightness', 'val-brightness', v => `${Math.round(v * 100)}%`, v => { draftConfig.background.brightness = v; });
    bindRange('cfg-bg-angle', 'val-bg-angle', v => `${Math.round(v)}°`, v => { draftConfig.background.gradientAngle = Math.round(v); });
    bindRange('cfg-time-scale', 'val-time-scale', v => `${v.toFixed(2)}×`, v => { draftConfig.background.timeScale = v; });
    bindRange('cfg-pixel-size', 'val-pixel-size', v => `${v.toFixed(1)}px`, v => { draftConfig.background.pixelSize = v; });
    bindRange('cfg-scanlines', 'val-scanlines', v => v.toFixed(2), v => { draftConfig.background.scanlines = v; });
    bindRange('cfg-vignette', 'val-vignette', v => v.toFixed(2), v => { draftConfig.background.vignette = v; });
    document.getElementById('admin-test-geminify-btn')?.addEventListener('click', () => { if (typeof window.triggerGeminifyBg === 'function') window.triggerGeminifyBg(); });

    // Branding & Banner
    bindRange('cfg-logo-height', 'val-logo-height', v => `${Math.round(v)}px`, v => { draftConfig.layout.headerLogoHeightPx = Math.round(v); });
    bindRange('cfg-emblem-size', 'val-emblem-size', v => `${Math.round(v)}px`, v => { draftConfig.layout.heroEmblemSizePx = Math.round(v); });
    bindValue('cfg-logo-shape', 'change', v => { draftConfig.layout.logoShape = v; });
    bindValue('cfg-hero-subtitle', 'input', v => { draftConfig.branding.heroSubtitle = v; });
    bindValue('cfg-footer-note', 'input', v => { draftConfig.branding.footerNote = v; });
    bindCheck('cfg-canary-badge', c => { draftConfig.testing.canaryBadge = c; });
    bindCheck('cfg-allow-visitor-themes', c => { draftConfig.testing.allowVisitorThemes = c; });
    bindCheck('cfg-ann-enabled', c => { draftConfig.branding.announcementEnabled = c; });
    bindValue('cfg-ann-tone', 'change', v => { draftConfig.branding.announcementTone = v; });
    bindValue('cfg-ann-text', 'input', v => { draftConfig.branding.announcementText = v; });
    bindValue('cfg-ann-link', 'input', v => { draftConfig.branding.announcementLink = v; });
    bindCheck('cfg-ann-dismissible', c => { draftConfig.branding.announcementDismissible = c; });

    // Logo Uploaders
    ['header-logo', 'hero-emblem', 'favicon'].forEach(slot => {
      const fileInput = document.getElementById(`file-slot-${slot}`);
      const card = document.querySelector(`.asset-slot-card[data-slot="${slot}"]`);
      document.querySelector(`[data-upload-slot="${slot}"]`)?.addEventListener('click', () => fileInput?.click());
      fileInput?.addEventListener('change', async () => {
        const f = fileInput.files && fileInput.files[0];
        if (f) await uploadAssetFile(slot, f);
        fileInput.value = '';
      });
      document.querySelector(`[data-delete-slot="${slot}"]`)?.addEventListener('click', async () => {
        try {
          const res = await apiJson(`/api/admin/assets/${slot}`, { method: 'DELETE' });
          renderAssetsUi(res.assets);
          showFeedback(`Restored default for ${slot}.`, 'success');
        } catch (err) { showFeedback(`Delete failed: ${err.message}`, 'error'); }
      });
      if (card) {
        card.addEventListener('dragover', e => { e.preventDefault(); card.classList.add('drag-over'); });
        card.addEventListener('dragleave', () => card.classList.remove('drag-over'));
        card.addEventListener('drop', async e => {
          e.preventDefault(); card.classList.remove('drag-over');
          const f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
          if (f) await uploadAssetFile(slot, f);
        });
      }
    });

    // Sidebar Tabs (lazily load font preview subsets on Typography open)
    document.querySelectorAll('.admin-nav-btn').forEach(btn => {
      btn.addEventListener('click', () => {
        const target = btn.dataset.adminTab;
        document.querySelectorAll('.admin-nav-btn').forEach(b => b.setAttribute('aria-selected', b === btn ? 'true' : 'false'));
        document.querySelectorAll('.admin-tab-pane').forEach(pane => pane.classList.toggle('active', pane.id === `admin-tab-${target}`));
        if (target === 'typography') renderFontBrowser();
        if (target === 'accounts') loadAccounts();
      });
    });
    document.getElementById('admin-accounts-tbody')?.addEventListener('click', onAccountAction);

    document.getElementById('admin-revoke-sessions-btn')?.addEventListener('click', async () => {
      try {
        const data = await apiJson('/api/admin/sessions/revoke-all', { method: 'POST' });
        setText('sec-active-sessions', String(data.activeSessions ?? 1));
        showFeedback(`Revoked ${data.revoked} other admin session(s).`, 'success');
        await refreshDiagnostics();
      } catch (err) { showFeedback(`Session revoke failed: ${err.message}`, 'error'); }
    });
  }

  async function uploadAssetFile(slot, file) {
    const allowed = ['image/png', 'image/jpeg', 'image/webp', 'image/gif'];
    if (file.type && !allowed.includes(file.type)) { showFeedback('Only PNG, JPEG, WebP, and GIF images are allowed (SVG blocked).', 'error'); return; }
    try {
      const buf = await file.arrayBuffer();
      const res = await fetch(`/api/admin/assets/${slot}`, {
        method: 'POST', credentials: 'same-origin',
        headers: { 'Content-Type': 'application/octet-stream', 'X-CSRF-Token': csrfToken, Accept: 'application/json' },
        body: buf,
      });
      const data = await res.json().catch(() => null);
      if (!res.ok) throw new Error((data && data.error) || `Upload failed (${res.status})`);
      renderAssetsUi(data.assets);
      const fmtLabel = data.asset.contentType === 'image/webp' ? 'animated WebP' : 'PNG';
      showFeedback(`Uploaded and sanitized ${slot} (${data.asset.width}×${data.asset.height} ${fmtLabel}).`, 'success');
    } catch (err) { showFeedback(`Upload rejected: ${err.message}`, 'error'); }
  }

  function bindValue(id, ev, setter, forceBg = false) {
    document.getElementById(id)?.addEventListener(ev, e => { setter(e.target.value); applyDraft({ forceBgMode: forceBg }); });
  }
  function bindRange(id, lblId, fmt, setter) {
    document.getElementById(id)?.addEventListener('input', e => {
      const v = Number(e.target.value); setter(v); setText(lblId, fmt(v)); applyDraft();
    });
  }
  function bindCheck(id, setter) {
    document.getElementById(id)?.addEventListener('change', e => { pushUndoSnapshot(); setter(Boolean(e.target.checked)); applyDraft(); });
  }
  function setVal(id, v) { const el = document.getElementById(id); if (el) el.value = v; }
  function setChecked(id, c) { const el = document.getElementById(id); if (el) el.checked = Boolean(c); }
  function setText(id, t) { const el = document.getElementById(id); if (el) el.textContent = t; }

  function syncInputsFromDraft() {
    syncEditingSchemeUi();
    syncColorInputsForActiveMode();

    const g = draftConfig.glow;
    setChecked('cfg-glow-enabled', g.enabled);
    setVal('cfg-glow-color-mode', g.colorMode);
    setVal('cfg-glow-custom-color', g.customColor);
    setVal('cfg-glow-custom-hex', g.customColor);
    setVal('cfg-glow-intensity', g.intensity); setText('val-glow-intensity', `${Math.round(g.intensity * 100)}%`);
    setVal('cfg-glow-spread', g.spreadPx); setText('val-glow-spread', `${Math.round(g.spreadPx)}px`);
    setVal('cfg-glow-hero', g.heroGlow); setText('val-glow-hero', `${Math.round(g.heroGlow * 100)}%`);
    setVal('cfg-glow-card', g.cardHoverGlow); setText('val-glow-card', `${Math.round(g.cardHoverGlow * 100)}%`);
    setVal('cfg-glow-btn', g.buttonGlow); setText('val-glow-btn', `${Math.round(g.buttonGlow * 100)}%`);
    setVal('cfg-glow-nav', g.navGlow); setText('val-glow-nav', `${Math.round(g.navGlow * 100)}%`);
    setVal('cfg-shadow-intensity', g.shadowIntensity); setText('val-shadow-intensity', `${Math.round(g.shadowIntensity * 100)}%`);

    const t = draftConfig.typography;
    setVal('cfg-font-scale', t.fontScale); setText('val-font-scale', `${Math.round(t.fontScale * 100)}%`);
    setVal('cfg-heading-weight', t.headingWeight); setText('val-heading-weight', String(t.headingWeight));
    setVal('cfg-heading-tracking', t.headingTracking); setText('val-heading-tracking', `${Number(t.headingTracking).toFixed(3)}em`);
    setVal('cfg-line-height', t.lineHeight); setText('val-line-height', Number(t.lineHeight).toFixed(2));
    setVal('cfg-heading-transform', t.headingTransform);
    setChecked('cfg-mono-ratings', t.monoRatings);

    const l = draftConfig.layout;
    setVal('cfg-color-scheme', draftConfig.colorScheme);
    setVal('cfg-button-size', l.buttonSize);
    setVal('cfg-button-hover', l.buttonHoverEffect);
    setVal('cfg-btn-angle', l.btnGradientAngle); setText('val-btn-angle', `${l.btnGradientAngle}°`);
    setVal('cfg-btn-border-w', l.buttonBorderWidthPx); setText('val-btn-border-w', `${l.buttonBorderWidthPx}px`);
    setVal('cfg-btn-weight', l.buttonFontWeight); setText('val-btn-weight', String(l.buttonFontWeight));
    setChecked('cfg-btn-uppercase', l.buttonUppercase);
    setVal('cfg-card-style', l.cardStyle);
    setVal('cfg-header-style', l.headerStyle);
    setVal('cfg-nav-style', l.navStyle);
    setVal('cfg-hero-layout', l.heroLayout);
    setVal('cfg-hero-title-style', l.heroTitleStyle);
    setVal('cfg-density', l.density);
    setChecked('cfg-full-width', l.maxWidthPx === 0);
    setVal('cfg-max-width', l.maxWidthPx === 0 ? 1400 : l.maxWidthPx);
    setText('val-max-width', l.maxWidthPx === 0 ? 'Full Width' : `${l.maxWidthPx}px`);
    setVal('cfg-radius', l.radius); setText('val-radius', `${l.radius}px`);
    setVal('cfg-radius-sm', l.radiusSm); setText('val-radius-sm', `${l.radiusSm}px`);
    setVal('cfg-border-width', l.borderWidthPx); setText('val-border-width', `${l.borderWidthPx}px`);
    setVal('cfg-card-opacity', l.cardGlassOpacity); setText('val-card-opacity', `${Math.round(l.cardGlassOpacity * 100)}%`);
    setVal('cfg-card-blur', l.cardBlurPx); setText('val-card-blur', `${l.cardBlurPx}px`);
    setChecked('cfg-table-striped', l.tableStriped);
    setChecked('cfg-table-dividers', l.tableColDividers !== false);
    setChecked('cfg-table-hover-bar', l.tableHoverBar);
    setChecked('cfg-show-emblem', l.showHeroEmblem);
    setChecked('cfg-show-stats-strip', l.showStatsStrip !== false);
    setChecked('cfg-show-feature-cards', l.showFeatureCards !== false);
    setChecked('cfg-show-insights-strip', l.showInsightsStrip !== false);
    setVal('cfg-logo-height', l.headerLogoHeightPx); setText('val-logo-height', `${l.headerLogoHeightPx}px`);
    setVal('cfg-emblem-size', l.heroEmblemSizePx); setText('val-emblem-size', `${l.heroEmblemSizePx}px`);
    setVal('cfg-logo-shape', l.logoShape);

    const m = draftConfig.motion;
    setVal('cfg-motion-level', m.level);
    setVal('cfg-emblem-anim', m.emblemAnimation);
    setVal('cfg-card-lift', m.cardHoverLift);
    setChecked('cfg-row-anim', m.rowAnimations !== false);

    const bg = draftConfig.background;
    setVal('cfg-bg-mode', bg.mode);
    setVal('cfg-shader-pal-mode', bg.shaderPaletteMode);
    setVal('cfg-tod-mode', bg.todMode);
    setVal('cfg-fixed-hour', bg.fixedHour); setText('val-fixed-hour', describeHour(bg.fixedHour));
    setChecked('cfg-geminify', bg.geminifyEnabled);
    setVal('cfg-swirl', bg.swirlStrength); setText('val-swirl', Number(bg.swirlStrength).toFixed(2));
    setVal('cfg-brightness', bg.brightness); setText('val-brightness', `${Math.round(bg.brightness * 100)}%`);
    setVal('cfg-bg-angle', bg.gradientAngle); setText('val-bg-angle', `${bg.gradientAngle}°`);
    setVal('cfg-time-scale', bg.timeScale); setText('val-time-scale', `${Number(bg.timeScale).toFixed(2)}×`);
    setVal('cfg-pixel-size', bg.pixelSize); setText('val-pixel-size', `${Number(bg.pixelSize).toFixed(1)}px`);
    setVal('cfg-scanlines', bg.scanlines); setText('val-scanlines', Number(bg.scanlines).toFixed(2));
    setVal('cfg-vignette', bg.vignette); setText('val-vignette', Number(bg.vignette).toFixed(2));

    const b = draftConfig.branding;
    setVal('cfg-hero-subtitle', b.heroSubtitle);
    setVal('cfg-footer-note', b.footerNote);
    setChecked('cfg-canary-badge', draftConfig.testing.canaryBadge);
    setChecked('cfg-allow-visitor-themes', draftConfig.testing.allowVisitorThemes);
    setChecked('cfg-ann-enabled', b.announcementEnabled);
    setVal('cfg-ann-tone', b.announcementTone);
    setVal('cfg-ann-text', b.announcementText);
    setVal('cfg-ann-link', b.announcementLink || '');
    setChecked('cfg-ann-dismissible', b.announcementDismissible !== false);

    renderButtonPalettes();
    renderSavedPalettes();
    renderContrastChecks();
    highlightSelections();
    updateDirtyState();
  }

  function renderDiagnostics(diag) {
    if (!diag) return;
    setText('sec-active-sessions', String(diag.activeSessions ?? 0));
    setText('sec-retry-queue', String(diag.retryQueueSize ?? 0));
    const grid = document.getElementById('admin-diag-grid');
    if (!grid) return;
    const rows = [
      ['Database', diag.dbOk ? 'Healthy' : 'Error'],
      ['Ingest Mode', diag.ingestMode || '—'],
      ['Players', Number(diag.trackedPlayers || 0).toLocaleString()],
      ['Clans', Number(diag.trackedNations || 0).toLocaleString()],
      ['Matches', Number(diag.trackedMatches || 0).toLocaleString()],
      ['Cache Keys', String(diag.cacheEntries ?? 0)],
      ['Elo Formula', diag.eloVersion || '—'],
      ['Min Team Size', String(diag.minTeamSize ?? '—')],
      ['Min Duration', `${diag.minDurationSecs ?? '—'}s`],
      ['Clan Min Active', String(diag.minClanPlayers ?? '—')],
      ['Clan Window', `${diag.clanActiveDays ?? '—'}d`],
      ['K-Factors', `${diag.kPlacement} / ${diag.kNormal}`],
    ];
    grid.innerHTML = rows.map(([k, v]) => `<div class="diag-stat"><div class="diag-stat-label">${escapeHtml(k)}</div><div class="diag-stat-value">${escapeHtml(v)}</div></div>`).join('');
  }

  async function apiJson(url, options = {}) {
    const method = (options.method || 'GET').toUpperCase();
    const isMut = method !== 'GET' && method !== 'HEAD';
    const res = await fetch(url, {
      credentials: 'same-origin',
      headers: {
        Accept: 'application/json',
        ...(options.body ? { 'Content-Type': 'application/json' } : {}),
        ...(isMut && csrfToken ? { 'X-CSRF-Token': csrfToken } : {}),
        ...(options.headers || {}),
      },
      ...options,
    });
    const data = await res.json().catch(() => null);
    if (!res.ok) { const err = new Error((data && data.error) || `Request failed (${res.status})`); err.status = res.status; throw err; }
    return data;
  }

  async function loadAccounts() {
    const meta = document.getElementById('admin-accounts-meta');
    const tbody = document.getElementById('admin-accounts-tbody');
    try {
      const data = await apiJson('/api/admin/accounts');
      meta.textContent = !data.enabled
        ? 'Sign-in is off. Set OPENFRONT_IDENTITY_AUDIENCE in .env and restart to turn it on.'
        : `Accounts: ${data.total.toLocaleString()}. The 100 with the newest bios or links are shown.`;
      tbody.innerHTML = data.items.length
        ? data.items.map(a => {
          const bioParts = [];
          if (a.bio) bioParts.push(`<div>${escapeHtml(a.bio)}</div>`);
          if (a.slug) bioParts.push(`<div class="panel-meta"><code>/u/${escapeHtml(a.slug)}</code></div>`);
          else if (a.hasSlug) bioParts.push('<div class="panel-meta">[custom slug hidden]</div>');
          if (Array.isArray(a.links) && a.links.length) {
            bioParts.push(`<div class="panel-meta">${a.links.map(l => `${escapeHtml(l.label || l.site)}: ${escapeHtml(l.display || l.handle)}`).join(' · ')}</div>`);
          }
          const latestUpdate = [a.bioUpdatedAt, a.linksUpdatedAt]
            .filter(Boolean)
            .sort((x, y) => (Date.parse(y) || 0) - (Date.parse(x) || 0))[0];
          const hasAnyLinks = Boolean(a.slug || a.hasSlug || (a.links && a.links.length));
          return `
          <tr>
            <td class="td-left"><strong>${escapeHtml(a.name || a.publicId || 'Anonymous')}</strong>${a.locked ? ' <span class="badge badge-status-paused">locked</span>' : ''}</td>
            <td class="td-left account-bio-cell">${bioParts.length ? bioParts.join('') : '<span style="color:var(--text-muted)">None</span>'}</td>
            <td class="td-left mobile-hide">${latestUpdate ? escapeHtml(new Date(latestUpdate).toLocaleString()) : '—'}</td>
            <td class="td-right account-actions-cell">
              <button type="button" class="page-btn" data-account-id="${a.id}" data-account-action="clear-bio" ${a.bio ? '' : 'disabled'}>Clear bio</button>
              <button type="button" class="page-btn" data-account-id="${a.id}" data-account-action="clear-links" ${hasAnyLinks ? '' : 'disabled'}>Clear links</button>
              <button type="button" class="page-btn" data-account-id="${a.id}" data-account-action="${a.locked ? 'unlock' : 'lock'}">${a.locked ? 'Unlock' : 'Lock'} editing</button>
            </td>
          </tr>`;
        }).join('')
        : '<tr><td colspan="4" class="td-center" style="color:var(--text-muted)">No accounts yet.</td></tr>';
    } catch (err) {
      meta.textContent = `Could not load accounts: ${err.message}`;
    }
  }

  async function onAccountAction(event) {
    const btn = event.target.closest('[data-account-action]');
    if (!btn) return;
    const { accountId, accountAction } = btn.dataset;
    btn.disabled = true;
    try {
      if (accountAction === 'clear-bio') {
        await apiJson(`/api/admin/accounts/${accountId}/clear-bio`, { method: 'POST' });
      } else if (accountAction === 'clear-links') {
        await apiJson(`/api/admin/accounts/${accountId}/clear-links`, { method: 'POST' });
      } else {
        await apiJson(`/api/admin/accounts/${accountId}/lock`, { method: 'PUT', body: JSON.stringify({ locked: accountAction === 'lock' }) });
      }
      await loadAccounts();
      await refreshDiagnostics();
    } catch (err) {
      btn.disabled = false;
      showFeedback(`Account change failed: ${err.message}`, 'error');
    }
  }

  async function refreshDiagnostics() {
    const data = await apiJson('/api/admin/config');
    renderDiagnostics(data.diagnostics);
    renderAuditLog(data.recentAudit);
    if (data.assets) renderAssetsUi(data.assets);
  }

  async function loadAdminData() {
    const data = await apiJson('/api/admin/config');
    defaultConfig = window.hvnTheme.sanitizeConfig(data.defaultConfig || window.hvnTheme.getDefaultConfig());
    savedConfig = window.hvnTheme.sanitizeConfig(data.config || {});
    draftConfig = clone(savedConfig);
    editingScheme = savedConfig.colorScheme === 'light' ? 'light' : 'dark';
    if (data.session && data.session.csrfToken) csrfToken = data.session.csrfToken;
    window.hvnTheme.setUpdatedAt(data.updatedAt || null);
    isAuthenticated = true;

    buildControlsOnce();
    syncInputsFromDraft();
    renderDiagnostics(data.diagnostics);
    renderAuditLog(data.recentAudit);
    if (data.assets) renderAssetsUi(data.assets);
    if (sessionMeta && data.session) {
      const updated = data.updatedAt ? `Last published: ${new Date(data.updatedAt).toLocaleString()}` : 'Using default preset';
      sessionMeta.textContent = `Signed in as ${data.session.username} · ${updated}`;
    }
    loginView.classList.add('hidden');
    studioView.classList.remove('hidden');
    syncUndoRedoUi();
    updateDirtyState();
  }

  async function checkSessionAndEnter() {
    try {
      const sess = await apiJson('/api/admin/session');
      if (sess.csrfToken) csrfToken = sess.csrfToken;
      if (!sess.configured) {
        isAuthenticated = false; studioView.classList.add('hidden'); loginView.classList.remove('hidden');
        showLoginAlert('Admin credentials are not set yet. Add ADMIN_USERNAME and ADMIN_PASSWORD to .env and restart.');
        return;
      }
      if (sess.authenticated) { showLoginAlert(''); await loadAdminData(); }
      else { isAuthenticated = false; studioView.classList.add('hidden'); loginView.classList.remove('hidden'); showLoginAlert(''); }
    } catch (err) {
      studioView.classList.add('hidden'); loginView.classList.remove('hidden'); showLoginAlert(err.message);
    }
  }

  async function saveDraft() {
    syncLegacyColorsMirror();
    try {
      const data = await apiJson('/api/admin/config', { method: 'PUT', body: JSON.stringify(draftConfig) });
      savedConfig = window.hvnTheme.sanitizeConfig(data.config || {});
      draftConfig = clone(savedConfig);
      undoStack = []; redoStack = [];
      window.hvnTheme.setUpdatedAt(data.updatedAt || null);
      if (data.assets) renderAssetsUi(data.assets);
      syncInputsFromDraft();
      applyDraft({ forceBgMode: false });
      syncUndoRedoUi();
      showFeedback('Saved and published both Dark & Light profiles for all visitors.', 'success');
      if (sessionMeta && data.updatedAt) {
        const prefix = sessionMeta.textContent.split(' · ')[0];
        sessionMeta.textContent = `${prefix} · Last published: ${new Date(data.updatedAt).toLocaleString()}`;
      }
      await refreshDiagnostics();
    } catch (err) {
      if (err.status === 401) await checkSessionAndEnter();
      showFeedback(`Save failed: ${err.message}`, 'error');
    }
  }

  function discardDraft() {
    pushUndoSnapshot();
    draftConfig = clone(savedConfig);
    syncInputsFromDraft();
    applyDraft({ forceBgMode: true });
    showFeedback('Reverted unsaved preview changes.', 'success');
  }

  // Auth form wiring
  pwToggle?.addEventListener('click', () => {
    const showing = passwordInput.type === 'text';
    passwordInput.type = showing ? 'password' : 'text';
    pwToggle.setAttribute('aria-pressed', showing ? 'false' : 'true');
    const icon = pwToggle.querySelector('.material-symbols-outlined');
    if (icon) icon.textContent = showing ? 'visibility' : 'visibility_off';
  });
  loginForm?.addEventListener('submit', async e => {
    e.preventDefault(); showLoginAlert('');
    const username = (usernameInput.value || '').trim(), password = passwordInput.value || '';
    if (!username || !password) { showLoginAlert('Enter both username and password.'); return; }
    loginSubmit.disabled = true;
    try {
      const res = await apiJson('/api/admin/login', { method: 'POST', body: JSON.stringify({ username, password }) });
      if (res.csrfToken) csrfToken = res.csrfToken;
      passwordInput.value = '';
      await loadAdminData();
    } catch (err) { showLoginAlert(err.message); }
    finally { loginSubmit.disabled = false; }
  });
  logoutBtn?.addEventListener('click', async () => {
    try { await apiJson('/api/admin/logout', { method: 'POST' }); } catch (_) { /* ignore */ }
    isAuthenticated = false; csrfToken = '';
    draftConfig = clone(savedConfig);
    applyDraft({ forceBgMode: false });
    studioView.classList.add('hidden'); loginView.classList.remove('hidden');
    updateDirtyState();
  });

  // Toolbar bindings
  document.getElementById('admin-save-btn')?.addEventListener('click', saveDraft);
  document.getElementById('admin-discard-btn')?.addEventListener('click', discardDraft);
  document.getElementById('admin-undo-btn')?.addEventListener('click', doUndo);
  document.getElementById('admin-redo-btn')?.addEventListener('click', doRedo);
  document.getElementById('preview-bar-save')?.addEventListener('click', saveDraft);
  document.getElementById('preview-bar-discard')?.addEventListener('click', discardDraft);
  document.getElementById('admin-reset-btn')?.addEventListener('click', async () => {
    try {
      const data = await apiJson('/api/admin/config/reset', { method: 'POST' });
      savedConfig = window.hvnTheme.sanitizeConfig(data.config || {});
      draftConfig = clone(savedConfig);
      undoStack = []; redoStack = [];
      window.hvnTheme.setUpdatedAt(null);
      syncInputsFromDraft(); applyDraft({ forceBgMode: true }); syncUndoRedoUi();
      showFeedback('Reset to default Midnight Glass dual-mode theme.', 'success');
      await refreshDiagnostics();
    } catch (err) { showFeedback(`Reset failed: ${err.message}`, 'error'); }
  });
  document.getElementById('admin-export-btn')?.addEventListener('click', () => {
    const blob = new Blob([JSON.stringify(draftConfig, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a'); a.href = url; a.download = `hvn-theme-${draftConfig.presetName || 'custom'}.json`; a.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    showFeedback('Exported dual-mode theme configuration as JSON.', 'success');
  });
  const importBtn = document.getElementById('admin-import-btn');
  const importFile = document.getElementById('admin-import-file');
  if (importBtn && importFile) {
    importBtn.addEventListener('click', () => importFile.click());
    importFile.addEventListener('change', async e => {
      const file = e.target.files && e.target.files[0];
      if (!file) return;
      try {
        if (file.size > 65_536) throw new Error('Theme JSON must be 64 KB or smaller.');
        const parsed = JSON.parse(await file.text());
        pushUndoSnapshot();
        draftConfig = window.hvnTheme.sanitizeConfig(parsed);
        syncInputsFromDraft(); applyDraft({ forceBgMode: true });
        showFeedback('Imported theme JSON into preview. Click Save & Publish to persist.', 'success');
      } catch (err) { showFeedback(`Invalid JSON file: ${err.message}`, 'error'); }
      finally { importFile.value = ''; }
    });
  }
  document.getElementById('admin-clear-cache-btn')?.addEventListener('click', async () => {
    try {
      const data = await apiJson('/api/admin/cache/clear', { method: 'POST' });
      showFeedback(`Cleared ${data.clearedEntries} cached API responses.`, 'success');
      await refreshDiagnostics();
    } catch (err) { showFeedback(`Cache clear failed: ${err.message}`, 'error'); }
  });
  document.getElementById('admin-refresh-diag-btn')?.addEventListener('click', async () => {
    try { await refreshDiagnostics(); showFeedback('Diagnostics & audit log refreshed.', 'success'); }
    catch (err) { showFeedback(`Refresh failed: ${err.message}`, 'error'); }
  });

  document.addEventListener('keydown', e => {
    if (!isAuthenticated || currentPath.replace(/\/+$/, '') !== '/admin') return;
    const tag = (e.target && e.target.tagName) || '';
    if (tag === 'INPUT' || tag === 'TEXTAREA') return;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'z') { e.preventDefault(); if (e.shiftKey) doRedo(); else doUndo(); }
    else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'y') { e.preventDefault(); doRedo(); }
  });

  window.addEventListener('hvn:route', e => {
    currentPath = (e.detail && e.detail.path) || window.location.pathname;
    if (e.detail && e.detail.panel === 'admin') {
      if (!isAuthenticated) checkSessionAndEnter(); else updateDirtyState();
    } else updateDirtyState();
  });

  if (window.location.pathname.replace(/\/+$/, '') === '/admin') checkSessionAndEnter();
})();
