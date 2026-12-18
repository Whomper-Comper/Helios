(() => {
  const PAGE_SIZE = 50;
  const favorites = new Set(JSON.parse(localStorage.getItem('hvn_favorites') || '[]'));
  let trackedHandle = localStorage.getItem('hvn_tracked_handle') || '';

  const state = {
    health: null,
    players: {
      items: [],
      total: 0,
      offset: 0,
      limit: PAGE_SIZE,
      sort: 'rating',
      dir: 'desc',
      region: 'ALL',
      q: '',
      lastSyncAt: null,
      eloVersion: 'hvn-teammate-v1',
      loading: false,
      loaded: false,
      error: null
    },
    nations: {
      items: [],
      total: 0,
      offset: 0,
      limit: PAGE_SIZE,
      sort: 'rating',
      dir: 'desc',
      lastSyncAt: null,
      eloVersion: 'hvn-teammate-v1',
      loading: false,
      loaded: false,
      error: null
    },
    aiMaps: {
      items: [],
      total: 0,
      offset: 0,
      limit: PAGE_SIZE,
      sort: 'rank',
      dir: 'asc',
      q: '',
      lastSyncAt: null,
      eloVersion: 'hvn-teammate-v1',
      loading: false,
      loaded: false,
      error: null
    },
    clans: {
      items: [],
      total: 0,
      offset: 0,
      limit: PAGE_SIZE,
      sort: 'avgRating',
      dir: 'desc',
      q: '',
      minClanPlayers: 11,
      clanActiveDays: 30,
      lastSyncAt: null,
      eloVersion: 'hvn-teammate-v1',
      loading: false,
      loaded: false,
      error: null
    },
    matches: {
      items: [],
      total: 0,
      offset: 0,
      limit: PAGE_SIZE,
      lastSyncAt: null,
      eloVersion: 'hvn-teammate-v1',
      loading: false,
      loaded: false,
      error: null
    },
    modal: {
      open: false,
      type: null,
      id: null,
      returnPath: '/players',
      chart: null
    }
  };

  // ── Formatting & Sanitization Helpers ───────────────────────────
  function escapeHtml(value) {
    return String(value ?? '')
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;')
      .replace(/'/g, '&#39;');
  }

  function saveFavorites() {
    localStorage.setItem('hvn_favorites', JSON.stringify([...favorites]));
  }

  function formatInt(val) {
    const n = Number(val);
    if (!Number.isFinite(n)) return '—';
    return Math.round(n).toLocaleString();
  }

  function formatRating(val) {
    const n = Number(val);
    if (!Number.isFinite(n)) return '—';
    return n.toLocaleString(undefined, { minimumFractionDigits: 1, maximumFractionDigits: 1 });
  }

  function formatDelta(val) {
    const n = Number(val);
    if (!Number.isFinite(n) || Math.abs(n) < 0.05) return '<span class="val-zero">0.0</span>';
    if (n > 0) return `<span class="val-pos">+${n.toFixed(1)}</span>`;
    return `<span class="val-neg">${n.toFixed(1)}</span>`;
  }

  function formatDuration(secs) {
    const total = Math.max(0, Math.round(Number(secs) || 0));
    const h = Math.floor(total / 3600);
    const m = Math.floor((total % 3600) / 60);
    const s = total % 60;
    if (h > 0) return `${h}h ${String(m).padStart(2, '0')}m`;
    return `${m}m ${String(s).padStart(2, '0')}s`;
  }

  function formatRelativeTime(iso) {
    if (!iso) return 'pending';
    const ts = Date.parse(iso);
    if (Number.isNaN(ts)) return iso;
    const diffSec = Math.max(0, Math.floor((Date.now() - ts) / 1000));
    if (diffSec < 10) return 'just now';
    if (diffSec < 60) return `${diffSec}s ago`;
    const diffMin = Math.floor(diffSec / 60);
    if (diffMin < 60) return `${diffMin}m ago`;
    const diffHr = Math.floor(diffMin / 60);
    if (diffHr < 24) return `${diffHr}h ago`;
    const diffDay = Math.floor(diffHr / 24);
    if (diffDay < 30) return `${diffDay}d ago`;
    return new Date(ts).toLocaleDateString();
  }

  function formatShortDate(iso) {
    const ts = Date.parse(iso || '');
    if (Number.isNaN(ts)) return '';
    const d = new Date(ts);
    return d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
  }

  function tierBadge(tier) {
    const t = String(tier || 'C').toUpperCase();
    const cls =
      t === 'S' ? 'badge-tier-s' :
      t === 'A' ? 'badge-tier-a' :
      t === 'B' ? 'badge-tier-b' : 'badge-tier-c';
    return `<span class="badge ${cls}">${escapeHtml(t)}</span>`;
  }

  function clanTagButton(tag) {
    const clean = String(tag || '').trim();
    if (!clean || clean === 'Independent') return '';
    const safe = escapeHtml(clean);
    return `<button type="button" class="clan-tag-link" data-clan-tag="${safe}" aria-label="View clan ${safe}" title="View clan ${safe}">${safe}</button>`;
  }

  function unrankedClanText(minPlayers) {
    const min = Number(minPlayers) || 11;
    return `Unranked (fewer than ${min} active players)`;
  }

  function streakBadge(streak) {
    const s = String(streak || '—');
    if (s.startsWith('W')) return `<span class="val-pos">${escapeHtml(s)}</span>`;
    if (s.startsWith('L')) return `<span class="val-neg">${escapeHtml(s)}</span>`;
    return `<span class="val-zero">${escapeHtml(s)}</span>`;
  }

  async function fetchJson(url) {
    const res = await fetch(url, { headers: { Accept: 'application/json' } });
    if (!res.ok) {
      let msg = `Request failed (${res.status})`;
      try {
        const body = await res.json();
        if (body && body.error) msg = body.error;
      } catch (_) {
        // ignore JSON parse errors on non-JSON responses
      }
      const err = new Error(msg);
      err.status = res.status;
      throw err;
    }
    return res.json();
  }

  // ── Skeleton & Error Helpers ────────────────────────────────────
  function renderSkeletonRows(tbody, colCount, rowCount = 8) {
    const widths = ['32%', '60%', '78%', '54%', '46%', '64%', '48%', '58%', '44%', '40%'];
    let html = '';
    for (let r = 0; r < rowCount; r++) {
      html += '<tr class="table-status-row">';
      for (let c = 0; c < colCount; c++) {
        const w = widths[(r + c) % widths.length];
        html += `<td><div class="skeleton-bar" style="width:${w};margin:0 auto"></div></td>`;
      }
      html += '</tr>';
    }
    tbody.innerHTML = html;
  }

  function setStatusError(elId, message, onRetry) {
    const el = document.getElementById(elId);
    if (!el) return;
    if (!message) {
      el.classList.add('hidden');
      el.innerHTML = '';
      return;
    }
    el.classList.remove('hidden');
    el.innerHTML = `
      <div class="status-bar-row">
        <span>${escapeHtml(message)}</span>
        <button type="button" class="page-btn retry-btn">Retry</button>
      </div>
    `;
    const btn = el.querySelector('.retry-btn');
    if (btn && onRetry) btn.addEventListener('click', onRetry);
  }

  function setRefreshSpinning(key, spinning) {
    const btn = document.querySelector(`.refresh-btn[data-refresh="${key}"]`);
    if (btn) btn.classList.toggle('spinning', Boolean(spinning));
  }

  function renderPagination(containerId, pageState, onChange) {
    const el = document.getElementById(containerId);
    if (!el) return;
    const { total, offset, limit, items, loading } = pageState;
    if (!total) {
      el.innerHTML = '<span>0 entries</span><div class="pagination-actions"></div>';
      return;
    }
    const start = offset + 1;
    const end = Math.min(offset + items.length, total);
    const page = Math.floor(offset / limit) + 1;
    const totalPages = Math.max(1, Math.ceil(total / limit));
    const hasPrev = offset > 0;
    const hasNext = offset + limit < total;

    el.innerHTML = `
      <span>Showing <strong>${start.toLocaleString()}–${end.toLocaleString()}</strong> of <strong>${total.toLocaleString()}</strong> (Page ${page.toLocaleString()} / ${totalPages.toLocaleString()})</span>
      <div class="pagination-actions">
        <button type="button" class="page-btn" data-page="prev" ${!hasPrev || loading ? 'disabled' : ''}>Prev</button>
        <button type="button" class="page-btn" data-page="next" ${!hasNext || loading ? 'disabled' : ''}>Next</button>
      </div>
    `;
    const prevBtn = el.querySelector('[data-page="prev"]');
    const nextBtn = el.querySelector('[data-page="next"]');
    if (prevBtn) {
      prevBtn.addEventListener('click', () => {
        if (pageState.offset > 0) onChange(Math.max(0, pageState.offset - pageState.limit));
      });
    }
    if (nextBtn) {
      nextBtn.addEventListener('click', () => {
        if (pageState.offset + pageState.limit < pageState.total) onChange(pageState.offset + pageState.limit);
      });
    }
  }

  // ── Health & Hero Live Stats ────────────────────────────────────
  function renderHealth() {
    const h = state.health;
    if (!h) return;

    const dot = document.getElementById('hero-sync-dot');
    const syncText = document.getElementById('hero-sync-text');
    const isBackfill = h.ingest_mode === 'backfill';
    if (dot) dot.classList.toggle('backfill', isBackfill);
    if (syncText) {
      const rel = formatRelativeTime(h.last_sync_at);
      if (isBackfill) {
        const cursor = h.backfill_cursor ? h.backfill_cursor.slice(0, 10) : 'Nov 2026';
        syncText.textContent = `Backfilling HvN History (${cursor}) · Synced ${rel}`;
      } else {
        syncText.textContent = `Live HvN Feed · Synced ${rel}`;
      }
    }

    const statMatches = document.getElementById('stat-matches');
    const statPlayers = document.getElementById('stat-players');
    const statNations = document.getElementById('stat-nations');
    const statElo = document.getElementById('stat-elo');
    if (statMatches) statMatches.textContent = formatInt(h.tracked_matches);
    if (statPlayers) statPlayers.textContent = formatInt(h.tracked_players);
    if (statNations) statNations.textContent = formatInt(h.tracked_nations);
    if (statElo) statElo.textContent = h.elo_version || 'hvn-teammate-v1';

    const cardPlayers = document.getElementById('card-players-meta');
    const cardNations = document.getElementById('card-nations-meta');
    const cardClans = document.getElementById('card-clans-meta');
    const cardMatches = document.getElementById('card-matches-meta');
    const cardSync = document.getElementById('card-sync-meta');
    const footerBadge = document.getElementById('footer-sync-badge');
    const syncedRel = formatRelativeTime(h.last_sync_at);

    if (cardPlayers) cardPlayers.textContent = `${formatInt(h.tracked_players)} ranked players`;
    if (cardNations) cardNations.textContent = 'AI Nations by difficulty tier';
    if (cardClans) cardClans.textContent = `${formatInt(h.tracked_nations)} active clans`;
    if (cardMatches) cardMatches.textContent = `${formatInt(h.tracked_matches)} indexed HvN matches`;
    if (cardSync) {
      cardSync.textContent = isBackfill
        ? `Mode: Backfill (${(h.backfill_cursor || '').slice(0, 10) || 'active'}) · Synced ${syncedRel}`
        : `Mode: Live · Last synced ${syncedRel}`;
    }
    if (footerBadge) {
      footerBadge.textContent = `Synced ${syncedRel} · HvN Elo (${h.elo_version || 'hvn-teammate-v1'})`;
    }
  }

  async function loadHealth() {
    try {
      state.health = await fetchJson('/api/health');
      renderHealth();
    } catch (err) {
      const syncText = document.getElementById('hero-sync-text');
      if (syncText) syncText.textContent = 'Live feed unreachable — retrying…';
      console.warn('Health check failed:', err);
    }
  }

  // ── Players Table ───────────────────────────────────────────────
  function renderPlayers() {
    const tbody = document.getElementById('players-tbody');
    const meta = document.getElementById('players-meta');
    const pState = state.players;

    if (meta && pState.loaded) {
      const syncText = pState.lastSyncAt ? `Last synced: ${formatRelativeTime(pState.lastSyncAt)}` : 'Syncing…';
      meta.textContent = `${formatInt(pState.total)} players · ${syncText} · ${pState.eloVersion}`;
    }

    if (pState.loading && !pState.items.length) {
      renderSkeletonRows(tbody, 10, 10);
      return;
    }

    if (!pState.items.length) {
      tbody.innerHTML = '<tr class="table-status-row"><td colspan="10">No players match your current filter.</td></tr>';
      renderPagination('players-pagination', pState, offset => {
        pState.offset = offset;
        loadPlayers();
      });
      return;
    }

    tbody.innerHTML = pState.items.map((p, idx) => {
      const favKey = `p:${p.externalId}`;
      const isFav = favorites.has(favKey) || favorites.has(p.externalId);
      const isTracked = trackedHandle && p.name.toLowerCase() === trackedHandle.toLowerCase();
      const nationBadge = p.nation && p.nation !== 'Independent'
        ? clanTagButton(p.nation)
        : '<span style="color:var(--text-dim)">Independent</span>';
      return `
        <tr class="animated-row ${isFav ? 'is-favorited' : ''} ${isTracked ? 'is-tracked' : ''}" style="animation-delay:${Math.min(idx, 20) * 18}ms" data-type="player" data-id="${escapeHtml(p.externalId)}">
          <td class="td-center"><button class="fav-btn ${isFav ? 'favorited' : ''}" data-fav="${escapeHtml(favKey)}" title="Favorite">★</button></td>
          <td class="td-center">#${p.rank.toLocaleString()}</td>
          <td class="td-left"><strong>${escapeHtml(p.name)}</strong></td>
          <td class="td-left col-divider">${nationBadge}</td>
          <td class="td-center col-divider">${tierBadge(p.tier)}</td>
          <td class="td-right col-divider">${formatRating(p.rating)}</td>
          <td class="td-right col-divider">${formatDelta(p.delta)}</td>
          <td class="td-right col-divider">${p.wins}-${p.losses}</td>
          <td class="td-right col-divider">${Number(p.winRate || 0).toFixed(1)}%</td>
          <td class="td-center col-divider">${streakBadge(p.streak)}</td>
        </tr>
      `;
    }).join('');

    renderPagination('players-pagination', pState, offset => {
      pState.offset = offset;
      loadPlayers();
    });
  }

  let playersReqId = 0;
  async function loadPlayers() {
    const reqId = ++playersReqId;
    const pState = state.players;
    pState.loading = true;
    pState.error = null;
    setStatusError('players-status', null);
    setRefreshSpinning('players', true);
    if (!pState.items.length) renderPlayers();

    const params = new URLSearchParams({
      sort: pState.sort,
      dir: pState.dir,
      limit: String(pState.limit),
      offset: String(pState.offset)
    });
    if (pState.region && pState.region !== 'ALL') params.set('region', pState.region);
    if (pState.q) params.set('q', pState.q);

    try {
      const data = await fetchJson(`/api/players?${params.toString()}`);
      if (reqId !== playersReqId) return;
      pState.items = data.items || [];
      pState.total = data.total || 0;
      pState.lastSyncAt = data.lastSyncAt || null;
      pState.eloVersion = data.eloVersion || 'hvn-teammate-v1';
      pState.loaded = true;
    } catch (err) {
      if (reqId !== playersReqId) return;
      pState.error = err.message || 'Failed to load players.';
      setStatusError('players-status', `Could not load player rankings: ${pState.error}`, loadPlayers);
    } finally {
      if (reqId === playersReqId) {
        pState.loading = false;
        setRefreshSpinning('players', false);
        renderPlayers();
      }
    }
  }

  // ── Nations Table (AI Nations) ──────────────────────────────────
  function renderNations() {
    const tbody = document.getElementById('nations-tbody');
    const meta = document.getElementById('nations-meta');
    const nState = state.nations;

    if (meta && nState.loaded) {
      const syncText = nState.lastSyncAt ? `Last synced: ${formatRelativeTime(nState.lastSyncAt)}` : 'Syncing…';
      meta.textContent = `${formatInt(nState.total)} AI nation tiers · ${syncText} · ${nState.eloVersion}`;
    }

    if (nState.loading && !nState.items.length) {
      renderSkeletonRows(tbody, 7, 5);
      return;
    }

    if (!nState.items.length) {
      tbody.innerHTML = '<tr class="table-status-row"><td colspan="7">No AI nation match data indexed yet.</td></tr>';
      renderPagination('nations-pagination', nState, offset => {
        nState.offset = offset;
        loadNations();
      });
      return;
    }

    tbody.innerHTML = nState.items.map((n, idx) => `
      <tr class="animated-row" style="animation-delay:${Math.min(idx, 20) * 18}ms" data-type="nation" data-id="${escapeHtml(n.tag)}">
        <td class="td-center">#${n.rank.toLocaleString()}</td>
        <td class="td-left"><strong>${escapeHtml(n.name)}</strong> <span class="badge">${escapeHtml(n.tag)}</span></td>
        <td class="td-right col-divider">${formatRating(n.rating)}</td>
        <td class="td-right col-divider">${formatInt(n.matches)}</td>
        <td class="td-right col-divider">${n.wins}-${n.losses}</td>
        <td class="td-right col-divider">${Number(n.winRate || 0).toFixed(1)}%</td>
        <td class="td-right col-divider">${formatDuration(n.avgDurationSecs)}</td>
      </tr>
    `).join('');

    renderPagination('nations-pagination', nState, offset => {
      nState.offset = offset;
      loadNations();
    });
  }

  let nationsReqId = 0;
  async function loadNations() {
    const reqId = ++nationsReqId;
    const nState = state.nations;
    nState.loading = true;
    nState.error = null;
    setStatusError('nations-status', null);
    setRefreshSpinning('nations', true);
    if (!nState.items.length) renderNations();

    const params = new URLSearchParams({
      sort: nState.sort,
      dir: nState.dir,
      limit: String(nState.limit),
      offset: String(nState.offset)
    });

    try {
      const data = await fetchJson(`/api/nations?${params.toString()}`);
      if (reqId !== nationsReqId) return;
      nState.items = data.items || [];
      nState.total = data.total || 0;
      nState.lastSyncAt = data.lastSyncAt || null;
      nState.eloVersion = data.eloVersion || 'hvn-teammate-v1';
      nState.loaded = true;
    } catch (err) {
      if (reqId !== nationsReqId) return;
      nState.error = err.message || 'Failed to load nations.';
      setStatusError('nations-status', `Could not load nation standings: ${nState.error}`, loadNations);
    } finally {
      if (reqId === nationsReqId) {
        nState.loading = false;
        setRefreshSpinning('nations', false);
        renderNations();
      }
    }
  }

  // ── AI by Map Table ─────────────────────────────────────────────
  function renderAiMaps() {
    const tbody = document.getElementById('ai-maps-tbody');
    const meta = document.getElementById('ai-maps-meta');
    const aState = state.aiMaps;
    if (!tbody) return;

    if (meta && aState.loaded) {
      const syncText = aState.lastSyncAt ? `Last synced: ${formatRelativeTime(aState.lastSyncAt)}` : 'Syncing…';
      meta.textContent = `${formatInt(aState.total)} map + difficulty groups · ${syncText}`;
    }

    if (aState.loading && !aState.items.length) {
      renderSkeletonRows(tbody, 7, 8);
      return;
    }

    if (!aState.items.length) {
      const emptyText = aState.q
        ? `No maps found for '${escapeHtml(aState.q)}'.`
        : 'No AI nation match data indexed yet.';
      tbody.innerHTML = `<tr class="table-status-row"><td colspan="7">${emptyText}</td></tr>`;
      renderPagination('ai-maps-pagination', aState, offset => {
        aState.offset = offset;
        loadAiMaps();
      });
      return;
    }

    tbody.innerHTML = aState.items.map((m, idx) => `
      <tr class="animated-row" style="animation-delay:${Math.min(idx, 20) * 18}ms" data-type="aimap" data-id="${escapeHtml(m.id)}">
        <td class="td-center">#${m.rank.toLocaleString()}</td>
        <td class="td-left"><strong>${escapeHtml(m.map)}</strong></td>
        <td class="td-center col-divider"><span class="badge">${escapeHtml(m.difficulty)}</span></td>
        <td class="td-right col-divider">${formatInt(m.matches)}</td>
        <td class="td-right col-divider">${m.wins}-${m.losses}</td>
        <td class="td-right col-divider">${Number(m.winRate || 0).toFixed(1)}%</td>
        <td class="td-right col-divider">${formatDuration(m.avgDurationSecs)}</td>
      </tr>
    `).join('');

    renderPagination('ai-maps-pagination', aState, offset => {
      aState.offset = offset;
      loadAiMaps();
    });
  }

  let aiMapsReqId = 0;
  async function loadAiMaps() {
    const reqId = ++aiMapsReqId;
    const aState = state.aiMaps;
    aState.loading = true;
    aState.error = null;
    setStatusError('ai-maps-status', null);
    setRefreshSpinning('aiMaps', true);
    if (!aState.items.length) renderAiMaps();

    const params = new URLSearchParams({
      sort: aState.sort,
      dir: aState.dir,
      limit: String(aState.limit),
      offset: String(aState.offset)
    });
    if (aState.q) params.set('q', aState.q);

    try {
      const data = await fetchJson(`/api/ai-maps?${params.toString()}`);
      if (reqId !== aiMapsReqId) return;
      aState.items = data.items || [];
      aState.total = data.total || 0;
      aState.lastSyncAt = data.lastSyncAt || null;
      aState.eloVersion = data.eloVersion || 'hvn-teammate-v1';
      aState.loaded = true;
    } catch (err) {
      if (reqId !== aiMapsReqId) return;
      aState.error = err.message || 'Failed to load AI standings by map.';
      setStatusError('ai-maps-status', `Could not load AI standings by map: ${aState.error}`, loadAiMaps);
    } finally {
      if (reqId === aiMapsReqId) {
        aState.loading = false;
        setRefreshSpinning('aiMaps', false);
        renderAiMaps();
      }
    }
  }

  // ── Clans Table ─────────────────────────────────────────────────
  function renderClans() {
    const tbody = document.getElementById('clans-tbody');
    const meta = document.getElementById('clans-meta');
    const cState = state.clans;

    if (meta && cState.loaded) {
      const syncText = cState.lastSyncAt ? `Last synced: ${formatRelativeTime(cState.lastSyncAt)}` : 'Syncing…';
      const noun = cState.q ? 'matching ranked clans' : 'ranked clans';
      meta.textContent = `${formatInt(cState.total)} ${noun} · ${syncText} · ${cState.eloVersion}`;
    }
    const note = document.getElementById('clans-threshold-note');
    if (note) {
      const days = Number(cState.clanActiveDays) || 0;
      const activeWindow = days > 0 ? ` (played in the last ${days} days)` : '';
      note.textContent = `Only clans with ${cState.minClanPlayers}+ active players${activeWindow} are ranked.`;
    }

    if (cState.loading && !cState.items.length) {
      renderSkeletonRows(tbody, 8, 10);
      return;
    }

    if (!cState.items.length) {
      const emptyText = cState.q
        ? `No ranked clans found for '${escapeHtml(cState.q)}'. Clans need ${cState.minClanPlayers}+ active players to appear on the leaderboard.`
        : 'No ranked clans yet. Clans need ' + cState.minClanPlayers + '+ active players to appear on the leaderboard.';
      tbody.innerHTML = `<tr class="table-status-row"><td colspan="8">${emptyText}</td></tr>`;
      renderPagination('clans-pagination', cState, offset => {
        cState.offset = offset;
        loadClans();
      });
      return;
    }

    tbody.innerHTML = cState.items.map((c, idx) => {
      const favKey = `n:${c.tag}`;
      const isFav = favorites.has(favKey) || favorites.has(c.tag);
      return `
        <tr class="animated-row ${isFav ? 'is-favorited' : ''}" style="animation-delay:${Math.min(idx, 20) * 18}ms" data-type="clan" data-id="${escapeHtml(c.tag)}">
          <td class="td-center"><button class="fav-btn ${isFav ? 'favorited' : ''}" data-fav="${escapeHtml(favKey)}" title="Favorite">★</button></td>
          <td class="td-center">${c.rank != null ? `#${c.rank.toLocaleString()}` : '—'}</td>
          <td class="td-left"><strong>${escapeHtml(c.name)}</strong> <span class="badge">${escapeHtml(c.tag)}</span></td>
          <td class="td-right col-divider">${formatRating(c.avgRating)}</td>
          <td class="td-right col-divider">${formatDelta(c.delta)}</td>
          <td class="td-right col-divider">${formatInt(c.activePlayers)}</td>
          <td class="td-right col-divider">${c.wins}-${c.losses}</td>
          <td class="td-right col-divider">${Number(c.winRate || 0).toFixed(1)}%</td>
        </tr>
      `;
    }).join('');

    renderPagination('clans-pagination', cState, offset => {
      cState.offset = offset;
      loadClans();
    });
  }

  let clansReqId = 0;
  async function loadClans() {
    const reqId = ++clansReqId;
    const cState = state.clans;
    cState.loading = true;
    cState.error = null;
    setStatusError('clans-status', null);
    setRefreshSpinning('clans', true);
    if (!cState.items.length) renderClans();

    const params = new URLSearchParams({
      sort: cState.sort,
      dir: cState.dir,
      limit: String(cState.limit),
      offset: String(cState.offset)
    });
    if (cState.q) params.set('q', cState.q);

    try {
      const data = await fetchJson(`/api/clans?${params.toString()}`);
      if (reqId !== clansReqId) return;
      cState.items = data.items || [];
      cState.total = data.total || 0;
      if (data.minClanPlayers) cState.minClanPlayers = data.minClanPlayers;
      if (data.clanActiveDays != null) cState.clanActiveDays = data.clanActiveDays;
      cState.lastSyncAt = data.lastSyncAt || null;
      cState.eloVersion = data.eloVersion || 'hvn-teammate-v1';
      cState.loaded = true;
    } catch (err) {
      if (reqId !== clansReqId) return;
      cState.error = err.message || 'Failed to load clans.';
      setStatusError('clans-status', `Could not load clan standings: ${cState.error}`, loadClans);
    } finally {
      if (reqId === clansReqId) {
        cState.loading = false;
        setRefreshSpinning('clans', false);
        renderClans();
      }
    }
  }

  // ── Matches Table ───────────────────────────────────────────────
  function renderMatches() {
    const tbody = document.getElementById('matches-tbody');
    const meta = document.getElementById('matches-meta');
    const mState = state.matches;

    if (meta && mState.loaded) {
      const syncText = mState.lastSyncAt ? `Last synced: ${formatRelativeTime(mState.lastSyncAt)}` : 'Syncing…';
      meta.textContent = `${formatInt(mState.total)} matches · ${syncText} · ${mState.eloVersion}`;
    }

    if (mState.loading && !mState.items.length) {
      renderSkeletonRows(tbody, 8, 10);
      return;
    }

    if (!mState.items.length) {
      tbody.innerHTML = '<tr class="table-status-row"><td colspan="8">No HvN matches indexed yet.</td></tr>';
      renderPagination('matches-pagination', mState, offset => {
        mState.offset = offset;
        loadMatches();
      });
      return;
    }

    tbody.innerHTML = mState.items.map((m, idx) => {
      const winnerCls = m.humansWon ? 'val-pos' : 'val-neg';
      const shortId = (m.externalId || String(m.id)).slice(0, 10);
      return `
        <tr class="animated-row" style="animation-delay:${Math.min(idx, 20) * 18}ms">
          <td class="td-left"><span class="badge" title="${escapeHtml(m.externalId)}">${escapeHtml(shortId)}</span></td>
          <td class="td-left col-divider"><strong>${escapeHtml(m.map)}</strong></td>
          <td class="td-center col-divider">${escapeHtml(m.mode)}</td>
          <td class="td-left col-divider ${winnerCls}">${escapeHtml(m.winner)}</td>
          <td class="td-left col-divider">${escapeHtml(m.runnerUp)}</td>
          <td class="td-right col-divider">${formatDuration(m.durationSecs)}</td>
          <td class="td-right col-divider">${escapeHtml(m.ratingSwing || '—')}</td>
          <td class="td-right col-divider" title="${escapeHtml(m.endedAt)}" data-rel-iso="${escapeHtml(m.endedAt)}">${formatRelativeTime(m.endedAt)}</td>
        </tr>
      `;
    }).join('');

    renderPagination('matches-pagination', mState, offset => {
      mState.offset = offset;
      loadMatches();
    });
  }

  let matchesReqId = 0;
  async function loadMatches() {
    const reqId = ++matchesReqId;
    const mState = state.matches;
    mState.loading = true;
    mState.error = null;
    setStatusError('matches-status', null);
    setRefreshSpinning('matches', true);
    if (!mState.items.length) renderMatches();

    const params = new URLSearchParams({
      limit: String(mState.limit),
      offset: String(mState.offset)
    });

    try {
      const data = await fetchJson(`/api/matches?${params.toString()}`);
      if (reqId !== matchesReqId) return;
      mState.items = data.items || [];
      mState.total = data.total || 0;
      mState.lastSyncAt = data.lastSyncAt || null;
      mState.eloVersion = data.eloVersion || 'hvn-teammate-v1';
      mState.loaded = true;
    } catch (err) {
      if (reqId !== matchesReqId) return;
      mState.error = err.message || 'Failed to load matches.';
      setStatusError('matches-status', `Could not load recent matches: ${mState.error}`, loadMatches);
    } finally {
      if (reqId === matchesReqId) {
        mState.loading = false;
        setRefreshSpinning('matches', false);
        renderMatches();
      }
    }
  }

  // ── Detail Modal, Charts & Deep Links ───────────────────────────
  const detailDialog = document.getElementById('detail-modal');
  const modalTitle = document.getElementById('modal-title');
  const modalSummary = document.getElementById('modal-summary');
  const modalBody = document.getElementById('modal-body');
  const modalCopyBtn = document.getElementById('modal-copy-link');

  function destroyModalChart() {
    if (state.modal.chart) {
      state.modal.chart.destroy();
      state.modal.chart = null;
    }
  }

  function renderPlayerChart(canvas, history) {
    if (!canvas || typeof window.Chart === 'undefined' || !history || history.length === 0) return;
    const ctx = canvas.getContext('2d');
    const gradient = ctx.createLinearGradient(0, 0, 0, 210);
    gradient.addColorStop(0, 'rgba(116, 235, 213, 0.34)');
    gradient.addColorStop(1, 'rgba(116, 235, 213, 0.01)');

    const labels = history.map((pt, i) => formatShortDate(pt.recordedAt) || `#${i + 1}`);
    const values = history.map(pt => Number(pt.rating));

    state.modal.chart = new window.Chart(ctx, {
      type: 'line',
      data: {
        labels,
        datasets: [{
          label: 'Rating',
          data: values,
          borderColor: '#74ebd5',
          backgroundColor: gradient,
          borderWidth: 2,
          fill: true,
          tension: 0.25,
          pointRadius: history.length > 40 ? 0 : 2.5,
          pointHoverRadius: 5,
          pointBackgroundColor: '#74ebd5'
        }]
      },
      options: {
        responsive: true,
        maintainAspectRatio: false,
        interaction: { mode: 'index', intersect: false },
        plugins: {
          legend: { display: false },
          tooltip: {
            backgroundColor: 'rgba(11, 13, 23, 0.94)',
            borderColor: 'rgba(116, 235, 213, 0.35)',
            borderWidth: 1,
            titleColor: '#e8ecf8',
            bodyColor: '#74ebd5',
            callbacks: {
              label: item => {
                const pt = history[item.dataIndex];
                const d = pt ? Number(pt.delta) : 0;
                const sign = d > 0 ? '+' : '';
                return `Rating: ${Number(item.raw).toFixed(1)} (${sign}${d.toFixed(1)})`;
              }
            }
          }
        },
        scales: {
          x: {
            ticks: { color: '#8f9bb3', maxTicksLimit: 7, font: { size: 11 } },
            grid: { color: 'rgba(159, 172, 230, 0.08)' }
          },
          y: {
            ticks: { color: '#8f9bb3', font: { size: 11 } },
            grid: { color: 'rgba(159, 172, 230, 0.1)' }
          }
        }
      }
    });
  }

  function renderNationChart(canvas, roster) {
    if (!canvas || typeof window.Chart === 'undefined' || !roster || roster.length === 0) return;
    const top = roster.slice(0, 10);
    const ctx = canvas.getContext('2d');

    state.modal.chart = new window.Chart(ctx, {
      type: 'bar',
      data: {
        labels: top.map(p => p.name.length > 14 ? `${p.name.slice(0, 13)}…` : p.name),
        datasets: [{
          label: 'Rating',
          data: top.map(p => Number(p.rating)),
          backgroundColor: 'rgba(159, 172, 230, 0.45)',
          borderColor: '#74ebd5',
          borderWidth: 1,
          borderRadius: 6
        }]
      },
      options: {
        responsive: true,
        maintainAspectRatio: false,
        plugins: {
          legend: { display: false },
          tooltip: {
            backgroundColor: 'rgba(11, 13, 23, 0.94)',
            borderColor: 'rgba(116, 235, 213, 0.35)',
            borderWidth: 1,
            titleColor: '#e8ecf8',
            bodyColor: '#74ebd5',
            callbacks: {
              label: item => {
                const p = top[item.dataIndex];
                return `Rating: ${Number(item.raw).toFixed(1)} · ${p.wins}W-${p.losses}L`;
              }
            }
          }
        },
        scales: {
          x: {
            ticks: { color: '#8f9bb3', font: { size: 11 } },
            grid: { display: false }
          },
          y: {
            ticks: { color: '#8f9bb3', font: { size: 11 } },
            grid: { color: 'rgba(159, 172, 230, 0.1)' }
          }
        }
      }
    });
  }

  let modalReqId = 0;
  async function openModal(type, id, pushUrl = true) {
    const reqId = ++modalReqId;
    destroyModalChart();

    const normalizedId = String(id || '').trim();
    if (!normalizedId) return;

    state.modal.open = true;
    state.modal.type = type;
    state.modal.id = normalizedId;
    const MODAL_SEGMENTS = { nation: 'nations', clan: 'clans', aimap: 'ai-maps', player: 'players' };
    const segment = MODAL_SEGMENTS[type] || 'players';
    state.modal.returnPath = `/${segment}`;
    const targetPath = `/${segment}/${encodeURIComponent(normalizedId)}`;
    if (pushUrl && window.location.pathname !== targetPath) {
      window.history.pushState({ path: targetPath }, '', targetPath);
    }

    modalTitle.textContent = type === 'aimap'
      ? `Loading ${normalizedId.replace('::', ' · ')}…`
      : type === 'nation'
      ? `Loading AI Nation [${normalizedId}]…`
      : type === 'clan'
        ? `Loading Clan [${normalizedId}]…`
        : 'Loading Player Profile…';
    modalSummary.innerHTML = '<div class="skeleton-bar" style="width:260px"></div>';
    modalBody.innerHTML = `
      <div class="chart-card">
        <div class="skeleton-bar" style="width:40%;margin-bottom:12px"></div>
        <div class="skeleton-bar" style="height:180px;width:100%"></div>
      </div>
    `;
    if (!detailDialog.open) {
      detailDialog.showModal();
    }

    try {
      if (type === 'player') {
        const detail = await fetchJson(`/api/players/${encodeURIComponent(normalizedId)}`);
        if (reqId !== modalReqId) return;
        const p = detail.player;
        const history = detail.ratingHistory || [];
        const recent = detail.recentMatches || [];
        document.title = `${p.name} — Player Profile — HvN Elo`;
        modalTitle.textContent = `${p.name} · ${p.nation}`;
        const clanLink = clanTagButton(p.nation);
        modalSummary.innerHTML = `
          <span>Rank: <strong>#${p.rank.toLocaleString()}</strong></span>
          ${clanLink ? `<span>Clan: ${clanLink}</span>` : ''}
          <span>Rating: <strong>${formatRating(p.rating)}</strong> (${tierBadge(p.tier)})</span>
          <span>Record: <strong>${p.wins}W-${p.losses}L (${Number(p.winRate || 0).toFixed(1)}%)</strong></span>
          <span>Streak: <strong>${streakBadge(p.streak)}</strong></span>
          <span>Delta: ${formatDelta(p.delta)}</span>
        `;

        const matchesHtml = recent.length
          ? `
            <div class="modal-section-title">Recent Matches (${recent.length})</div>
            <div class="modal-mini-table-wrap">
              <table class="modal-mini-table">
                <thead>
                  <tr>
                    <th class="th-left">Map</th>
                    <th class="th-center">Difficulty</th>
                    <th class="th-center">Result</th>
                    <th class="th-right">Rating</th>
                    <th class="th-right">Delta</th>
                    <th class="th-right">Ended</th>
                  </tr>
                </thead>
                <tbody>
                  ${recent.map(m => `
                    <tr>
                      <td class="td-left"><strong>${escapeHtml(m.map)}</strong> <span style="color:var(--text-dim)">(${escapeHtml(m.mode)})</span></td>
                      <td class="td-center">${escapeHtml(m.difficulty)}</td>
                      <td class="td-center ${m.won ? 'val-pos' : 'val-neg'}">${m.won ? 'WIN' : 'LOSS'}</td>
                      <td class="td-right">${formatRating(m.ratingAfter)}</td>
                      <td class="td-right">${formatDelta(m.delta)}</td>
                      <td class="td-right" title="${escapeHtml(m.endedAt)}">${formatRelativeTime(m.endedAt)}</td>
                    </tr>
                  `).join('')}
                </tbody>
              </table>
            </div>
          `
          : '<div class="status-bar info">No recent match history recorded for this player yet.</div>';

        modalBody.innerHTML = `
          <div class="chart-card">
            <div class="chart-card-header">
              <strong>Rating Progression</strong>
              <span>${history.length} match points · ${escapeHtml(detail.eloVersion || 'hvn-teammate-v1')}</span>
            </div>
            ${history.length > 0
              ? '<div class="chart-wrap"><canvas id="modal-trend-chart"></canvas></div>'
              : '<p style="color:var(--text-muted);font-size:12px;">Not enough matches to plot rating history yet.</p>'}
          </div>
          ${matchesHtml}
        `;
        renderPlayerChart(document.getElementById('modal-trend-chart'), history);
      } else if (type === 'nation') {
        const detail = await fetchJson(`/api/nations/${encodeURIComponent(normalizedId)}`);
        if (reqId !== modalReqId) return;
        const n = detail.nation;
        const recent = detail.recentMatches || [];
        document.title = `${n.name} — Nation — HvN Elo`;
        modalTitle.textContent = `${n.name}`;
        modalSummary.innerHTML = `
          <span>Rank: <strong>#${n.rank.toLocaleString()}</strong></span>
          <span>Benchmark: <strong>${formatRating(n.rating)}</strong></span>
          <span>Matches: <strong>${formatInt(n.matches)}</strong></span>
          <span>Record: <strong>${n.wins}W-${n.losses}L (${Number(n.winRate || 0).toFixed(1)}%)</strong></span>
          <span>Avg Duration: <strong>${formatDuration(n.avgDurationSecs)}</strong></span>
        `;

        const matchesHtml = recent.length
          ? `
            <div class="modal-section-title">Recent Matches (${recent.length})</div>
            <div class="modal-mini-table-wrap">
              <table class="modal-mini-table">
                <thead>
                  <tr>
                    <th class="th-left">Map</th>
                    <th class="th-center">Mode</th>
                    <th class="th-center">Result</th>
                    <th class="th-right">Duration</th>
                    <th class="th-right">Ended</th>
                  </tr>
                </thead>
                <tbody>
                  ${recent.map(m => `
                    <tr>
                      <td class="td-left"><strong>${escapeHtml(m.map)}</strong></td>
                      <td class="td-center">${escapeHtml(m.mode)}</td>
                      <td class="td-center ${!m.humansWon ? 'val-pos' : 'val-neg'}">${!m.humansWon ? 'NATIONS WIN' : 'HUMANS WIN'}</td>
                      <td class="td-right">${formatDuration(m.durationSecs)}</td>
                      <td class="td-right" title="${escapeHtml(m.endedAt)}" data-rel-iso="${escapeHtml(m.endedAt)}">${formatRelativeTime(m.endedAt)}</td>
                    </tr>
                  `).join('')}
                </tbody>
              </table>
            </div>
          `
          : '<div class="status-bar info">No recent matches recorded for this AI nation tier yet.</div>';

        modalBody.innerHTML = matchesHtml;
      } else if (type === 'aimap') {
        const detail = await fetchJson(`/api/ai-maps/${encodeURIComponent(normalizedId)}`);
        if (reqId !== modalReqId) return;
        const g = detail.group;
        const recent = detail.recentMatches || [];
        document.title = `${g.map} (${g.difficulty}) — AI by Map — HvN Elo`;
        modalTitle.textContent = `AI Nations · ${g.map} (${g.difficulty})`;
        modalSummary.innerHTML = `
          <span>Rank: <strong>#${g.rank.toLocaleString()}</strong></span>
          <span>Matches: <strong>${formatInt(g.matches)}</strong></span>
          <span>AI record: <strong>${g.wins}W-${g.losses}L (${Number(g.winRate || 0).toFixed(1)}%)</strong></span>
          <span>Avg Duration: <strong>${formatDuration(g.avgDurationSecs)}</strong></span>
        `;
        modalBody.innerHTML = recent.length
          ? `
            <div class="modal-section-title">Recent Matches (${recent.length})</div>
            <div class="modal-mini-table-wrap">
              <table class="modal-mini-table">
                <thead>
                  <tr>
                    <th class="th-left">Mode</th>
                    <th class="th-center">Result</th>
                    <th class="th-left">Humans</th>
                    <th class="th-right">Duration</th>
                    <th class="th-right">Ended</th>
                  </tr>
                </thead>
                <tbody>
                  ${recent.map(m => `
                    <tr>
                      <td class="td-left">${escapeHtml(m.mode)}</td>
                      <td class="td-center ${!m.humansWon ? 'val-pos' : 'val-neg'}">${!m.humansWon ? 'NATIONS WIN' : 'HUMANS WIN'}</td>
                      <td class="td-left">${escapeHtml(m.humansWon ? m.winner : m.runnerUp)}</td>
                      <td class="td-right">${formatDuration(m.durationSecs)}</td>
                      <td class="td-right" title="${escapeHtml(m.endedAt)}" data-rel-iso="${escapeHtml(m.endedAt)}">${formatRelativeTime(m.endedAt)}</td>
                    </tr>
                  `).join('')}
                </tbody>
              </table>
            </div>
          `
          : '<div class="status-bar info">No recent matches recorded for this map and difficulty yet.</div>';
      } else if (type === 'clan') {
        const detail = await fetchJson(`/api/clans/${encodeURIComponent(normalizedId)}`);
        if (reqId !== modalReqId) return;
        const c = detail.clan;
        const roster = detail.topRoster || [];
        document.title = `${c.name} [${c.tag}] — Clan — HvN Elo`;
        modalTitle.textContent = `${c.name} [${c.tag}]`;
        const rankHtml = c.isRanked && c.rank != null
          ? `<span>Rank: <strong>#${c.rank.toLocaleString()}</strong></span>`
          : `<span><span class="badge badge-unranked">${escapeHtml(unrankedClanText(detail.minClanPlayers))}</span></span>`;
        modalSummary.innerHTML = `
          ${rankHtml}
          <span>Avg Rating: <strong>${formatRating(c.avgRating)}</strong></span>
          <span>Active players: <strong>${formatInt(c.activePlayers)}</strong>${c.members != null && c.members !== c.activePlayers ? ` of ${formatInt(c.members)}` : ''}</span>
          <span>Record: <strong>${c.wins}W-${c.losses}L (${Number(c.winRate || 0).toFixed(1)}%)</strong></span>
          <span>Delta: ${formatDelta(c.delta)}</span>
        `;

        const rosterHtml = roster.length
          ? `
            <div class="modal-section-title">Top Roster (${roster.length})</div>
            <div class="modal-mini-table-wrap">
              <table class="modal-mini-table">
                <thead>
                  <tr>
                    <th class="th-center">Global</th>
                    <th class="th-left">Player</th>
                    <th class="th-center">Tier</th>
                    <th class="th-right">Rating</th>
                    <th class="th-right">W-L</th>
                    <th class="th-right">Win %</th>
                  </tr>
                </thead>
                <tbody>
                  ${roster.map(p => `
                    <tr class="clickable-row" data-open-player="${escapeHtml(p.externalId)}">
                      <td class="td-center">#${p.rank.toLocaleString()}</td>
                      <td class="td-left"><strong>${escapeHtml(p.name)}</strong></td>
                      <td class="td-center">${tierBadge(p.tier)}</td>
                      <td class="td-right">${formatRating(p.rating)}</td>
                      <td class="td-right">${p.wins}-${p.losses}</td>
                      <td class="td-right">${Number(p.winRate || 0).toFixed(1)}%</td>
                    </tr>
                  `).join('')}
                </tbody>
              </table>
            </div>
          `
          : '<div class="status-bar info">No active roster members recorded for this clan.</div>';

        modalBody.innerHTML = `
          <div class="chart-card">
            <div class="chart-card-header">
              <strong>Top Roster Ratings</strong>
              <span>Top ${Math.min(10, roster.length)} players · ${escapeHtml(detail.eloVersion || 'hvn-teammate-v1')}</span>
            </div>
            ${roster.length > 0
              ? '<div class="chart-wrap"><canvas id="modal-trend-chart"></canvas></div>'
              : '<p style="color:var(--text-muted);font-size:12px;">No roster rating data available.</p>'}
          </div>
          ${rosterHtml}
        `;
        renderNationChart(document.getElementById('modal-trend-chart'), roster);

        modalBody.querySelectorAll('tr[data-open-player]').forEach(row => {
          row.addEventListener('click', () => {
            openModal('player', row.dataset.openPlayer, true);
          });
        });
      }
    } catch (err) {
      if (reqId !== modalReqId) return;
      modalTitle.textContent = err.status === 404 ? 'Not Found' : 'Error Loading Details';
      modalSummary.innerHTML = '';
      modalBody.innerHTML = `
        <div class="status-bar error">
          <div class="status-bar-row">
            <span>${escapeHtml(err.message || 'Could not load details.')}</span>
            <button type="button" class="page-btn" id="modal-retry-btn">Retry</button>
          </div>
        </div>
      `;
      const retryBtn = document.getElementById('modal-retry-btn');
      if (retryBtn) retryBtn.addEventListener('click', () => openModal(type, normalizedId, false));
    }
  }

  function closeModal(updateUrl = true) {
    if (!state.modal.open && !detailDialog.open) return;
    modalReqId++;
    destroyModalChart();
    const returnPath = state.modal.returnPath || '/players';
    state.modal.open = false;
    state.modal.type = null;
    state.modal.id = null;
    if (detailDialog.open) {
      detailDialog.close();
    }
    if (updateUrl && /^\/(players|nations|clans|ai-maps)\/[^/]+/.test(window.location.pathname)) {
      window.navigateTo(returnPath, true);
    }
  }

  detailDialog.addEventListener('close', () => {
    detailDialog.returnValue = '';
    if (state.modal.open) {
      closeModal(true);
    }
  });

  if (!('closedBy' in HTMLDialogElement.prototype)) {
    const outsideDialog = (e, dialog) => {
      const r = dialog.getBoundingClientRect();
      return e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
    };
    let pressedOutside = false;
    detailDialog.addEventListener('pointerdown', e => {
      pressedOutside = outsideDialog(e, detailDialog);
    });
    detailDialog.addEventListener('pointerup', e => {
      if (pressedOutside && outsideDialog(e, detailDialog)) {
        closeModal(true);
      }
      pressedOutside = false;
    });
  }

  if (modalCopyBtn) {
    modalCopyBtn.addEventListener('click', async () => {
      const url = window.location.href;
      try {
        if (navigator.clipboard && navigator.clipboard.writeText) {
          await navigator.clipboard.writeText(url);
        } else {
          const tmp = document.createElement('input');
          tmp.value = url;
          document.body.appendChild(tmp);
          tmp.select();
          document.execCommand('copy');
          document.body.removeChild(tmp);
        }
        modalCopyBtn.textContent = 'Copied!';
        setTimeout(() => { modalCopyBtn.textContent = 'Copy Share Link'; }, 1600);
      } catch (_) {
        modalCopyBtn.textContent = 'Copy Failed';
        setTimeout(() => { modalCopyBtn.textContent = 'Copy Share Link'; }, 1600);
      }
    });
  }

  // ── Client-Side Path Routing & Deep Links ───────────────────────
  const ROUTES = {
    '/': { panel: 'home', title: 'HvN Elo — Unofficial Human vs Nation Tracker' },
    '/players': { panel: 'players', title: 'Player Leaderboard — HvN Elo' },
    '/nations': { panel: 'nations', title: 'Nation Standings — HvN Elo' },
    '/ai-maps': { panel: 'ai-maps', title: 'AI Nations by Map — HvN Elo' },
    '/clans': { panel: 'clans', title: 'Clan Standings — HvN Elo' },
    '/matches': { panel: 'matches', title: 'Recent Matches — HvN Elo' },
    '/legal': { panel: 'legal', title: 'Legal & Disclaimer — HvN Elo' },
    '/cookies': { panel: 'cookies', title: 'Cookies & Storage — HvN Elo' }
  };

  function normalizePath(path) {
    if (!path || path === '/index.html') return '/';
    return path.replace(/\/+$/, '') || '/';
  }

  function updateActiveNav(path) {
    document.querySelectorAll('.header-nav .nav-link').forEach(link => {
      const isCurrent = link.dataset.route === path;
      link.classList.toggle('active', isCurrent);
      if (isCurrent) link.setAttribute('aria-current', 'page');
      else link.removeAttribute('aria-current');
    });
  }

  function activatePanel(panelId) {
    document.querySelectorAll('.tab-panel').forEach(p => p.classList.remove('active'));
    const target = document.getElementById('panel-' + panelId);
    if (target) target.classList.add('active');
  }

  function renderRoute(path) {
    const normalized = normalizePath(path);
    const playerMatch = normalized.match(/^\/players\/([^/]+)$/);
    const nationMatch = normalized.match(/^\/nations\/([^/]+)$/);
    const clanMatch = normalized.match(/^\/clans\/([^/]+)$/);
    const aiMapMatch = normalized.match(/^\/ai-maps\/([^/]+)$/);

    if (aiMapMatch) {
      activatePanel('ai-maps');
      updateActiveNav('/ai-maps');
      if (!state.aiMaps.loaded) loadAiMaps();
      openModal('aimap', decodeURIComponent(aiMapMatch[1]), false);
      clearSearch();
      return;
    }

    if (playerMatch) {
      activatePanel('players');
      updateActiveNav('/players');
      if (!state.players.loaded) loadPlayers();
      openModal('player', decodeURIComponent(playerMatch[1]), false);
      clearSearch();
      return;
    }

    if (nationMatch) {
      activatePanel('nations');
      updateActiveNav('/nations');
      if (!state.nations.loaded) loadNations();
      openModal('nation', decodeURIComponent(nationMatch[1]), false);
      clearSearch();
      return;
    }

    if (clanMatch) {
      activatePanel('clans');
      updateActiveNav('/clans');
      if (!state.clans.loaded) loadClans();
      openModal('clan', decodeURIComponent(clanMatch[1]), false);
      clearSearch();
      return;
    }

    closeModal(false);
    const route = ROUTES[normalized];
    if (route) {
      activatePanel(route.panel);
      document.title = route.title;
      updateActiveNav(normalized);
      if (route.panel === 'players' && !state.players.loaded) loadPlayers();
      if (route.panel === 'nations' && !state.nations.loaded) loadNations();
      if (route.panel === 'clans' && !state.clans.loaded) loadClans();
      if (route.panel === 'ai-maps' && !state.aiMaps.loaded) loadAiMaps();
      if (route.panel === 'matches' && !state.matches.loaded) loadMatches();
    } else {
      activatePanel('not-found');
      const pathEl = document.getElementById('not-found-path');
      if (pathEl) pathEl.textContent = normalized;
      document.title = '404 Not Found — HvN Elo';
      updateActiveNav('');
    }
    clearSearch();
    window.scrollTo({ top: 0, behavior: 'instant' });
  }

  window.navigateTo = function navigateTo(path, push = true) {
    const normalized = normalizePath(path);
    if (push && window.location.pathname !== normalized) {
      window.history.pushState({ path: normalized }, '', normalized);
    }
    renderRoute(normalized);
  };

  document.addEventListener('click', e => {
    const routeEl = e.target.closest('[data-route]');
    if (!routeEl) return;
    if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) return;
    e.preventDefault();
    window.navigateTo(routeEl.dataset.route, true);
  });

  window.addEventListener('popstate', () => {
    renderRoute(window.location.pathname);
  });

  // ── Sorting, Filters, Refresh & Favorites ───────────────────────
  document.querySelectorAll('thead th.sortable').forEach(th => {
    th.addEventListener('click', () => {
      const table = th.dataset.table;
      const key = th.dataset.key;
      const target = state[table];
      if (!target) return;
      if (target.sort === key) {
        target.dir = target.dir === 'asc' ? 'desc' : 'asc';
      } else {
        target.sort = key;
        target.dir = key === 'rank' || key === 'name' || key === 'map' ? 'asc' : 'desc';
      }
      target.offset = 0;
      th.closest('tr').querySelectorAll('th').forEach(h => h.classList.remove('sorted-asc', 'sorted-desc'));
      th.classList.add(target.dir === 'asc' ? 'sorted-asc' : 'sorted-desc');
      if (table === 'players') loadPlayers();
      if (table === 'nations') loadNations();
      if (table === 'clans') loadClans();
      if (table === 'aiMaps') loadAiMaps();
    });
  });

  document.addEventListener('click', e => {
    const favBtn = e.target.closest('.fav-btn');
    if (!favBtn) return;
    e.stopPropagation();
    const id = favBtn.dataset.fav;
    if (favorites.has(id)) favorites.delete(id);
    else favorites.add(id);
    saveFavorites();
    if (state.players.loaded) renderPlayers();
    if (state.clans.loaded) renderClans();
  });

  // Clickable clan tags → clan detail (never opens the player row underneath).
  document.addEventListener('click', e => {
    const tagBtn = e.target.closest('.clan-tag-link');
    if (!tagBtn) return;
    e.preventDefault();
    e.stopPropagation();
    const tag = tagBtn.dataset.clanTag;
    if (tag) openModal('clan', tag, true);
  });

  document.addEventListener('click', e => {
    if (e.target.closest('.fav-btn, .clan-tag-link, a, button')) return;
    const tr = e.target.closest('tbody tr[data-id]');
    if (!tr) return;
    openModal(tr.dataset.type, tr.dataset.id, true);
  });

  document.getElementById('modal-close').addEventListener('click', () => closeModal(true));

  // Tracked handle input
  const profileInput = document.getElementById('profile-input');
  const profileSaveBtn = document.getElementById('profile-save-btn');
  profileInput.value = trackedHandle;
  profileSaveBtn.addEventListener('click', () => {
    trackedHandle = profileInput.value.trim();
    localStorage.setItem('hvn_tracked_handle', trackedHandle);
    if (state.players.loaded) renderPlayers();
  });

  // Server-side Players search & region filter
  const playersSearchInput = document.getElementById('players-search-input');
  let searchDebounce = null;
  if (playersSearchInput) {
    playersSearchInput.addEventListener('input', e => {
      clearTimeout(searchDebounce);
      const val = e.target.value.trim();
      searchDebounce = setTimeout(() => {
        state.players.q = val;
        state.players.offset = 0;
        loadPlayers();
      }, 260);
    });
  }

  // Server-side table search with × clear + Esc, same debounce as Players.
  function wireTableSearch(inputId, clearId, tableState, load) {
    const input = document.getElementById(inputId);
    const clearBtn = document.getElementById(clearId);
    let debounce = null;
    function apply(val) {
      clearTimeout(debounce);
      if (clearBtn) clearBtn.classList.toggle('hidden', !val);
      if (val === tableState.q) return;
      tableState.q = val;
      tableState.offset = 0; // keep sort column/direction, reset to page 1
      load();
    }
    if (input) {
      input.addEventListener('input', e => {
        clearTimeout(debounce);
        const val = e.target.value.trim();
        if (clearBtn) clearBtn.classList.toggle('hidden', !e.target.value);
        debounce = setTimeout(() => apply(val), 260);
      });
      input.addEventListener('keydown', e => {
        if (e.key === 'Escape' && input.value) {
          e.preventDefault();
          e.stopPropagation();
          input.value = '';
          apply('');
        }
      });
    }
    if (clearBtn) {
      clearBtn.addEventListener('click', () => {
        if (input) {
          input.value = '';
          input.focus();
        }
        apply('');
      });
    }
  }
  wireTableSearch('clans-search-input', 'clans-search-clear', state.clans, loadClans);
  wireTableSearch('ai-maps-search-input', 'ai-maps-search-clear', state.aiMaps, loadAiMaps);

  // Optional region filter (the ingester only stores GLOBAL today, so the
  // control is not rendered; this keeps working if it is added back).
  const regionSelect = document.getElementById('player-region-filter');
  if (regionSelect) {
    regionSelect.addEventListener('change', e => {
      state.players.region = e.target.value;
      state.players.offset = 0;
      loadPlayers();
    });
  }

  document.querySelectorAll('.refresh-btn').forEach(btn => {
    btn.addEventListener('click', () => {
      const target = btn.dataset.refresh;
      loadHealth();
      if (target === 'players') loadPlayers();
      else if (target === 'nations') loadNations();
      else if (target === 'clans') loadClans();
      else if (target === 'aiMaps') loadAiMaps();
      else if (target === 'matches') loadMatches();
      else {
        loadPlayers();
        loadNations();
        loadClans();
        loadMatches();
      }
    });
  });

  // ── Quick Filter Overlay (/) + Live Row Dim/Highlight ───────────
  const overlay = document.getElementById('search-overlay');
  const input = document.getElementById('search-input');

  function clearSearch() {
    document.querySelectorAll('tbody tr.search-dim, tbody tr.search-highlight')
      .forEach(tr => tr.classList.remove('search-dim', 'search-highlight'));
  }
  function openSearch() { overlay.classList.remove('hidden'); input.value = ''; input.focus(); clearSearch(); }
  function closeSearch() { overlay.classList.add('hidden'); clearSearch(); }

  document.getElementById('search-pill').addEventListener('click', openSearch);
  document.getElementById('search-close').addEventListener('click', closeSearch);
  overlay.addEventListener('click', e => { if (e.target === overlay) closeSearch(); });

  document.addEventListener('keydown', e => {
    const tag = (e.target && e.target.tagName) || '';
    const isEditable = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || (e.target && e.target.isContentEditable);
    if (e.key === '/' && !e.ctrlKey && !e.metaKey && !e.altKey && !isEditable && !detailDialog.open) {
      e.preventDefault();
      openSearch();
    }
    if (e.key === 'Escape') {
      closeSearch();
    }
  });

  input.addEventListener('input', e => {
    const q = e.target.value.trim().toLowerCase();
    if (!q) { clearSearch(); return; }
    const tbody = document.querySelector('.tab-panel.active tbody');
    if (!tbody) return;
    let first = null;
    tbody.querySelectorAll('tr').forEach(tr => {
      if (tr.classList.contains('table-status-row')) return;
      const hit = tr.textContent.toLowerCase().includes(q);
      tr.classList.toggle('search-highlight', hit);
      tr.classList.toggle('search-dim', !hit);
      if (hit && !first) first = tr;
    });
    if (first) first.scrollIntoView({ behavior: 'smooth', block: 'center' });
  });

  // ── Background FX Toggle & Local Storage Preferences ────────────
  const bgToggleBtn = document.getElementById('bg-toggle-btn');
  const bgToggleLabel = document.getElementById('bg-toggle-label');
  const bgToggleIcon = bgToggleBtn ? bgToggleBtn.querySelector('.material-symbols-outlined') : null;

  function syncBgToggleUi(enabled) {
    if (!bgToggleBtn) return;
    bgToggleBtn.setAttribute('aria-pressed', enabled ? 'true' : 'false');
    if (bgToggleLabel) bgToggleLabel.textContent = enabled ? 'BG: Shader' : 'BG: Solid';
    if (bgToggleIcon) bgToggleIcon.textContent = enabled ? 'blur_on' : 'blur_off';
  }

  let bgFxEnabled = localStorage.getItem('hvn_bg_fx') !== 'off';
  syncBgToggleUi(bgFxEnabled);

  if (bgToggleBtn) {
    bgToggleBtn.addEventListener('click', () => {
      bgFxEnabled = !bgFxEnabled;
      localStorage.setItem('hvn_bg_fx', bgFxEnabled ? 'on' : 'off');
      syncBgToggleUi(bgFxEnabled);
      if (typeof window.setAmbientBgEnabled === 'function') {
        window.setAmbientBgEnabled(bgFxEnabled);
      }
    });
  }

  const clearStorageBtn = document.getElementById('clear-storage-btn');
  const clearStorageStatus = document.getElementById('clear-storage-status');

  if (clearStorageBtn) {
    clearStorageBtn.addEventListener('click', () => {
      localStorage.removeItem('hvn_favorites');
      localStorage.removeItem('hvn_tracked_handle');
      localStorage.removeItem('hvn_bg_fx');
      favorites.clear();
      trackedHandle = '';
      profileInput.value = '';
      bgFxEnabled = true;
      syncBgToggleUi(true);
      if (typeof window.setAmbientBgEnabled === 'function') {
        window.setAmbientBgEnabled(true);
      }
      if (state.players.loaded) renderPlayers();
      if (state.nations.loaded) renderNations();
      if (clearStorageStatus) {
        clearStorageStatus.textContent = 'Local preferences cleared.';
        setTimeout(() => { clearStorageStatus.textContent = ''; }, 2500);
      }
    });
  }

  // ── Live 1s Relative-Time Ticker ─────────────────────────────────
  function tickLiveRelativeTimes() {
    if (state.health) renderHealth();

    if (state.players.loaded) {
      const meta = document.getElementById('players-meta');
      if (meta) {
        const syncText = state.players.lastSyncAt ? `Last synced: ${formatRelativeTime(state.players.lastSyncAt)}` : 'Syncing…';
        meta.textContent = `${formatInt(state.players.total)} players · ${syncText} · ${state.players.eloVersion}`;
      }
    }
    if (state.nations.loaded) {
      const meta = document.getElementById('nations-meta');
      if (meta) {
        const syncText = state.nations.lastSyncAt ? `Last synced: ${formatRelativeTime(state.nations.lastSyncAt)}` : 'Syncing…';
        meta.textContent = `${formatInt(state.nations.total)} AI nation tiers · ${syncText} · ${state.nations.eloVersion}`;
      }
    }
    if (state.clans.loaded) {
      const meta = document.getElementById('clans-meta');
      if (meta) {
        const syncText = state.clans.lastSyncAt ? `Last synced: ${formatRelativeTime(state.clans.lastSyncAt)}` : 'Syncing…';
        meta.textContent = `${formatInt(state.clans.total)} active clans · ${syncText} · ${state.clans.eloVersion}`;
      }
    }
    if (state.matches.loaded) {
      const meta = document.getElementById('matches-meta');
      if (meta) {
        const syncText = state.matches.lastSyncAt ? `Last synced: ${formatRelativeTime(state.matches.lastSyncAt)}` : 'Syncing…';
        meta.textContent = `${formatInt(state.matches.total)} matches · ${syncText} · ${state.matches.eloVersion}`;
      }
    }

    document.querySelectorAll('[data-rel-iso]').forEach(el => {
      const iso = el.getAttribute('data-rel-iso');
      if (iso) el.textContent = formatRelativeTime(iso);
    });
  }

  // ── Initial Boot & Periodic Health Refresh ──────────────────────
  loadHealth();
  renderRoute(window.location.pathname);
  // Background tabs skip polling; a fresh health check runs when the tab returns.
  setInterval(() => {
    if (!document.hidden) loadHealth();
  }, 15000);
  setInterval(() => {
    if (!document.hidden) tickLiveRelativeTimes();
  }, 1000);
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) loadHealth();
  });
})();
