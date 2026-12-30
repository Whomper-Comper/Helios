(() => {
  const PAGE_SIZE = 50;
  const favorites = new Set(JSON.parse(localStorage.getItem('hvn_favorites') || '[]'));
  let trackedHandle = localStorage.getItem('hvn_tracked_handle') || '';

  const state = {
    health: null,
    players: {
      role: 'overall',
      items: [],
      total: 0,
      offset: 0,
      limit: PAGE_SIZE,
      sort: 'rating',
      dir: 'desc',
      region: 'ALL',
      q: '',
      starredOnly: false,
      lastSyncAt: null,
      eloVersion: 'hvn-elo-v2.1',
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
      q: '',
      lastSyncAt: null,
      eloVersion: 'hvn-elo-v2.1',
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
      eloVersion: 'hvn-elo-v2.1',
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
      starredOnly: false,
      minClanPlayers: 11,
      clanActiveDays: 30,
      lastSyncAt: null,
      eloVersion: 'hvn-elo-v2.1',
      loading: false,
      loaded: false,
      error: null
    },
    matches: {
      items: [],
      total: 0,
      offset: 0,
      limit: PAGE_SIZE,
      q: '',
      difficulty: 'ALL',
      winner: 'ALL',
      lastSyncAt: null,
      eloVersion: 'hvn-elo-v2.1',
      loading: false,
      loaded: false,
      error: null
    },
    insights: null,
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

  function notifyPage(name, detail) {
    window.dispatchEvent(new CustomEvent(name, { detail }));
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

  // ── Health, Top-Bar Live Sync Popover & Hero Stats ──────────────
  function renderHealth() {
    const h = state.health;
    if (!h) return;

    const isBackfill = h.ingest_mode === 'backfill';
    const rel = formatRelativeTime(h.last_sync_at);
    const shortRel = rel === 'just now' ? 'now' : rel.replace(' ago', '');

    const topDot = document.getElementById('topbar-sync-dot');
    const topLabel = document.getElementById('topbar-sync-label');
    if (topDot) topDot.classList.toggle('backfill', isBackfill);
    if (topLabel) {
      topLabel.textContent = isBackfill ? `Backfill · ${shortRel}` : `Live · ${shortRel}`;
    }

    const popMode = document.getElementById('sync-pop-mode');
    const popTime = document.getElementById('sync-pop-time');
    const popCursor = document.getElementById('sync-pop-cursor');
    const popMatches = document.getElementById('sync-pop-matches');
    const popPlayers = document.getElementById('sync-pop-players');
    const popClans = document.getElementById('sync-pop-clans');
    const popElo = document.getElementById('sync-pop-elo');
    if (popMode) popMode.textContent = isBackfill ? 'backfill' : (h.ingest_mode || 'live');
    if (popTime) popTime.textContent = rel;
    if (popCursor) popCursor.textContent = h.backfill_cursor ? h.backfill_cursor.slice(0, 10) : 'caught up';
    if (popMatches) popMatches.textContent = formatInt(h.tracked_matches);
    if (popPlayers) popPlayers.textContent = formatInt(h.tracked_players);
    if (popClans) popClans.textContent = formatInt(h.tracked_nations);
    const eloVer = h.elo_version || 'hvn-elo-v2.1';
    if (popElo) popElo.textContent = eloVer;
    document.querySelectorAll('[data-elo-version]').forEach(el => {
      el.textContent = eloVer;
    });

    const statMatches = document.getElementById('stat-matches');
    const statPlayers = document.getElementById('stat-players');
    const statNations = document.getElementById('stat-nations');
    const statElo = document.getElementById('stat-elo');
    if (statMatches) statMatches.textContent = formatInt(h.tracked_matches);
    if (statPlayers) statPlayers.textContent = formatInt(h.tracked_players);
    if (statNations) statNations.textContent = formatInt(h.tracked_nations);
    if (statElo) statElo.textContent = eloVer;

    const cardPlayers = document.getElementById('card-players-meta');
    const cardNations = document.getElementById('card-nations-meta');
    const cardClans = document.getElementById('card-clans-meta');
    const cardMatches = document.getElementById('card-matches-meta');
    const footerBadge = document.getElementById('footer-sync-badge');

    if (cardPlayers) cardPlayers.textContent = `${formatInt(h.tracked_players)} ranked players`;
    if (cardNations) {
      cardNations.textContent = h.tracked_ai_nations > 0
        ? `${formatInt(h.tracked_ai_nations)} ranked AI nations`
        : 'AI Nations by difficulty tier';
    }
    if (cardClans) cardClans.textContent = `${formatInt(h.tracked_nations)} active clans`;
    if (cardMatches) cardMatches.textContent = `${formatInt(h.tracked_matches)} indexed HvN matches`;
    if (footerBadge) {
      const customNote = footerBadge.dataset.customNote;
      footerBadge.textContent = customNote
        ? `${customNote} · Synced ${rel}`
        : `Synced ${rel} · HvN Elo (${eloVer})`;
    }
  }

  async function loadInsights() {
    try {
      const data = await fetchJson('/api/insights');
      state.insights = data;
      renderInsights();
    } catch (err) {
      console.warn('Insights check failed:', err);
    }
  }

  function renderInsights() {
    const d = state.insights;
    if (!d) return;
    const balText = document.getElementById('ins-balance-text');
    const fillH = document.getElementById('ins-balance-humans');
    const fillN = document.getElementById('ins-balance-nations');
    if (balText) {
      balText.textContent = `Humans ${Number(d.humansWinRate || 0).toFixed(1)}% (${formatInt(d.humansWins)}) · Nations ${Number(d.nationsWinRate || 0).toFixed(1)}% (${formatInt(d.nationsWins)})`;
    }
    if (fillH) fillH.style.width = `${Math.max(2, Math.min(98, d.humansWinRate || 50))}%`;
    if (fillN) fillN.style.width = `${Math.max(2, Math.min(98, d.nationsWinRate || 50))}%`;

    const chips = document.getElementById('ins-chips');
    if (!chips) return;
    const items = [
      {
        label: '7d Top Climber',
        val: d.topClimber7d ? `${d.topClimber7d.name} (${d.topClimber7d.netDelta >= 0 ? '+' : ''}${d.topClimber7d.netDelta.toFixed(1)})` : '—',
        action: d.topClimber7d ? () => openModal('player', d.topClimber7d.externalId, true) : null,
      },
      {
        label: 'Hottest Streak',
        val: d.hottestStreak ? `${d.hottestStreak.name} (W${d.hottestStreak.streak})` : '—',
        action: d.hottestStreak ? () => openModal('player', d.hottestStreak.externalId, true) : null,
      },
      {
        label: 'Most Played',
        val: d.mostPlayedMap ? `${d.mostPlayedMap.map} (${formatInt(d.mostPlayedMap.matches)})` : '—',
        action: d.mostPlayedMap ? () => openModal('aimap', d.mostPlayedMap.id, true) : null,
      },
      {
        label: 'Hardest Map',
        val: d.hardestMap ? `${d.hardestMap.map} (${d.hardestMap.aiWinRate.toFixed(1)}% AI)` : '—',
        action: d.hardestMap ? () => openModal('aimap', d.hardestMap.id, true) : null,
      },
    ];
    chips.innerHTML = items.map((it, idx) =>
      `<button type="button" class="insight-chip" data-ins-idx="${idx}" ${it.action ? '' : 'disabled'}>
        <span class="insight-label">${escapeHtml(it.label)}</span>
        <strong>${escapeHtml(it.val)}</strong>
      </button>`
    ).join('');
    chips.querySelectorAll('.insight-chip').forEach(btn => {
      const idx = Number(btn.dataset.insIdx);
      const act = items[idx] && items[idx].action;
      if (act) btn.addEventListener('click', act);
    });
  }

  async function loadHealth() {
    try {
      state.health = await fetchJson('/api/health');
      renderHealth();
    } catch (err) {
      const topLabel = document.getElementById('topbar-sync-label');
      if (topLabel) topLabel.textContent = 'Offline';
      console.warn('Health check failed:', err);
    }
  }

  // ── Players Table & Role Sub-Ladders ────────────────────────────
  const ROLE_LABELS = {
    overall: 'players',
    slayer: 'Slayers (30d)',
    feeder: 'Feeders (30d)',
    'rail-eco': 'Rail/Eco Architects (30d)'
  };

  const OVERALL_THEAD_HTML = `
    <tr>
      <th class="th-center" style="width:44px">★</th>
      <th class="sortable th-center" data-table="players" data-key="rank" style="width:68px">Rank</th>
      <th class="sortable th-left" data-table="players" data-key="name">Player</th>
      <th class="sortable th-left col-divider" data-table="players" data-key="nation">Clan</th>
      <th class="th-center col-divider" style="width:72px">Tier</th>
      <th class="sortable th-right col-divider sorted-desc" data-table="players" data-key="rating" style="width:105px">Rating</th>
      <th class="sortable th-right col-divider" data-table="players" data-key="delta" style="width:88px">Delta</th>
      <th class="sortable th-right col-divider" data-table="players" data-key="wins" style="width:100px">W-L</th>
      <th class="sortable th-right col-divider" data-table="players" data-key="winRate" style="width:95px">Win %</th>
      <th class="th-center col-divider" style="width:80px">Streak</th>
    </tr>
  `;

  const ROLE_THEAD_HTML = `
    <tr>
      <th class="th-center" style="width:44px">★</th>
      <th class="th-center" style="width:68px">Rank</th>
      <th class="th-left">Player</th>
      <th class="th-left col-divider">Clan</th>
      <th class="th-center col-divider" style="width:72px">Tier</th>
      <th class="th-right col-divider" style="width:115px">Role Rating</th>
      <th class="th-right col-divider" style="width:110px">Avg Score</th>
      <th class="th-right col-divider" style="width:110px">30d Games</th>
    </tr>
  `;

  function bindPlayerHeaderSort() {
    document.querySelectorAll('#players-thead th.sortable').forEach(th => {
      th.addEventListener('click', () => {
        const key = th.dataset.key;
        const target = state.players;
        if (target.sort === key) {
          target.dir = target.dir === 'asc' ? 'desc' : 'asc';
        } else {
          target.sort = key;
          target.dir = key === 'rank' || key === 'name' ? 'asc' : 'desc';
        }
        target.offset = 0;
        th.closest('tr').querySelectorAll('th').forEach(h => h.classList.remove('sorted-asc', 'sorted-desc'));
        th.classList.add(target.dir === 'asc' ? 'sorted-asc' : 'sorted-desc');
        loadPlayers();
      });
    });
  }

  function renderPlayers() {
    const tbody = document.getElementById('players-tbody');
    const meta = document.getElementById('players-meta');
    const pState = state.players;
    const isRoleSub = pState.role !== 'overall';
    const colSpan = isRoleSub ? 8 : 10;

    if (meta && pState.loaded) {
      const syncText = pState.lastSyncAt ? `Last synced: ${formatRelativeTime(pState.lastSyncAt)}` : 'Syncing…';
      const label = ROLE_LABELS[pState.role] || 'players';
      meta.textContent = `${formatInt(pState.total)} ${label} · ${syncText} · ${pState.eloVersion}`;
    }

    if (pState.loading && !pState.items.length) {
      renderSkeletonRows(tbody, colSpan, 10);
      return;
    }

    if (!pState.items.length) {
      const emptyMsg = isRoleSub
        ? 'No players qualify for this 30-day role sub-ladder yet (requires 5+ full-telemetry matches).'
        : 'No players match your current filter.';
      tbody.innerHTML = `<tr class="table-status-row"><td colspan="${colSpan}">${emptyMsg}</td></tr>`;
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
      if (isRoleSub) {
        return `
          <tr class="animated-row ${isFav ? 'is-favorited' : ''} ${isTracked ? 'is-tracked' : ''}" style="animation-delay:${Math.min(idx, 20) * 18}ms" data-type="player" data-id="${escapeHtml(p.externalId)}">
            <td class="td-center"><button class="fav-btn ${isFav ? 'favorited' : ''}" data-fav="${escapeHtml(favKey)}" title="Favorite">★</button></td>
            <td class="td-center">#${p.rank.toLocaleString()}</td>
            <td class="td-left"><strong>${escapeHtml(p.name)}</strong></td>
            <td class="td-left col-divider">${nationBadge}</td>
            <td class="td-center col-divider">${tierBadge(p.tier)}</td>
            <td class="td-right col-divider">${formatRating(p.rating)}</td>
            <td class="td-right col-divider">${Number(p.avgRoleScore || 0).toFixed(2)}</td>
            <td class="td-right col-divider">${formatInt(p.gamesPlayed)}</td>
          </tr>
        `;
      }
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
      limit: String(pState.limit),
      offset: String(pState.offset)
    });
    if (pState.role === 'overall') {
      params.set('sort', pState.sort);
      params.set('dir', pState.dir);
      if (pState.region && pState.region !== 'ALL') params.set('region', pState.region);
      if (pState.starredOnly) {
        const ids = [...favorites]
          .filter(k => k.startsWith('p:') || !k.startsWith('n:'))
          .map(k => k.replace(/^p:/, ''));
        params.set('ids', ids.join(','));
      }
    }
    if (pState.q) params.set('q', pState.q);

    const endpoint = pState.role === 'overall'
      ? `/api/players?${params.toString()}`
      : `/api/leaderboard/${encodeURIComponent(pState.role)}?${params.toString()}`;

    try {
      const data = await fetchJson(endpoint);
      if (reqId !== playersReqId) return;
      pState.items = data.items || [];
      pState.total = data.total || 0;
      pState.lastSyncAt = data.lastSyncAt || null;
      pState.eloVersion = data.eloVersion || 'hvn-elo-v2.1';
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

  document.querySelectorAll('[data-role-tab]').forEach(btn => {
    btn.addEventListener('click', () => {
      const role = btn.dataset.roleTab || 'overall';
      if (state.players.role === role) return;
      state.players.role = role;
      state.players.offset = 0;
      state.players.items = [];
      state.players.loaded = false;
      document.querySelectorAll('[data-role-tab]').forEach(b => {
        const active = b.dataset.roleTab === role;
        b.classList.toggle('active', active);
        b.setAttribute('aria-selected', active ? 'true' : 'false');
      });
      const thead = document.getElementById('players-thead');
      if (thead) {
        thead.innerHTML = role === 'overall' ? OVERALL_THEAD_HTML : ROLE_THEAD_HTML;
        if (role === 'overall') bindPlayerHeaderSort();
      }
      loadPlayers();
    });
  });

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
    if (nState.q) params.set('q', nState.q);

    try {
      const data = await fetchJson(`/api/nations?${params.toString()}`);
      if (reqId !== nationsReqId) return;
      nState.items = data.items || [];
      nState.total = data.total || 0;
      nState.lastSyncAt = data.lastSyncAt || null;
      nState.eloVersion = data.eloVersion || 'hvn-elo-v2.1';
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
      aState.eloVersion = data.eloVersion || 'hvn-elo-v2.1';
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
    if (cState.starredOnly) {
      const ids = [...favorites]
        .filter(k => k.startsWith('n:') || !k.startsWith('p:'))
        .map(k => k.replace(/^n:/, ''));
      params.set('ids', ids.join(','));
    }

    try {
      const data = await fetchJson(`/api/clans?${params.toString()}`);
      if (reqId !== clansReqId) return;
      cState.items = data.items || [];
      cState.total = data.total || 0;
      if (data.minClanPlayers) cState.minClanPlayers = data.minClanPlayers;
      if (data.clanActiveDays != null) cState.clanActiveDays = data.clanActiveDays;
      cState.lastSyncAt = data.lastSyncAt || null;
      cState.eloVersion = data.eloVersion || 'hvn-elo-v2.1';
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
        <tr class="animated-row" style="animation-delay:${Math.min(idx, 20) * 18}ms" data-type="match" data-id="${escapeHtml(m.externalId)}">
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
    if (mState.q) params.set('q', mState.q);
    if (mState.difficulty && mState.difficulty !== 'ALL') params.set('difficulty', mState.difficulty);
    if (mState.winner && mState.winner !== 'ALL') params.set('winner', mState.winner);

    try {
      const data = await fetchJson(`/api/matches?${params.toString()}`);
      if (reqId !== matchesReqId) return;
      mState.items = data.items || [];
      mState.total = data.total || 0;
      mState.lastSyncAt = data.lastSyncAt || null;
      mState.eloVersion = data.eloVersion || 'hvn-elo-v2.1';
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

  function themeColors() {
    const cs = getComputedStyle(document.documentElement);
    const v = (name, fallback) => cs.getPropertyValue(name).trim() || fallback;
    return {
      accent: v('--accent-blue', '#74ebd5'),
      accent2: v('--accent-purp', '#9face6'),
      green: v('--green', '#34d399'),
      red: v('--red', '#f87171'),
      muted: v('--text-muted', '#8f9bb3'),
      modalBg: v('--modal-bg', '#0b0d17'),
      text: v('--text', '#e8ecf8'),
      border: v('--border', 'rgba(159, 172, 230, 0.2)'),
    };
  }

  function hexAlphaFromCss(color, alpha) {
    const m = /^#([0-9a-f]{6})$/i.exec(String(color || '').trim());
    if (!m) return `rgba(116, 235, 213, ${alpha})`;
    const n = parseInt(m[1], 16);
    return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${alpha})`;
  }

  function renderPlayerChart(canvas, history) {
    if (!canvas || typeof window.Chart === 'undefined' || !history || history.length === 0) return null;
    const tc = themeColors();
    const ctx = canvas.getContext('2d');
    const gradient = ctx.createLinearGradient(0, 0, 0, 210);
    gradient.addColorStop(0, hexAlphaFromCss(tc.accent, 0.34));
    gradient.addColorStop(1, hexAlphaFromCss(tc.accent, 0.02));

    const labels = history.map((pt, i) => formatShortDate(pt.recordedAt) || `#${i + 1}`);
    const values = history.map(pt => Number(pt.rating));

    return new window.Chart(ctx, {
      type: 'line',
      data: {
        labels,
        datasets: [{
          label: 'Rating',
          data: values,
          borderColor: tc.accent,
          backgroundColor: gradient,
          borderWidth: 2,
          fill: true,
          tension: 0.25,
          pointRadius: history.length > 40 ? 0 : 2.5,
          pointHoverRadius: 5,
          pointBackgroundColor: tc.accent
        }]
      },
      options: {
        responsive: true,
        maintainAspectRatio: false,
        interaction: { mode: 'index', intersect: false },
        plugins: {
          legend: { display: false },
          tooltip: {
            backgroundColor: tc.modalBg,
            borderColor: tc.border,
            borderWidth: 1,
            titleColor: tc.text,
            bodyColor: tc.accent,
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
          x: { ticks: { color: tc.muted, maxTicksLimit: 7, font: { size: 11 } }, grid: { color: tc.border } },
          y: { ticks: { color: tc.muted, font: { size: 11 } }, grid: { color: tc.border } }
        }
      }
    });
  }

  function renderMatchSwingChart(canvas, participants) {
    if (!canvas || typeof window.Chart === 'undefined' || !participants || !participants.length) return;
    const rated = participants.filter(p => p.rated && p.delta != null);
    if (!rated.length) return;
    const tc = themeColors();
    const ctx = canvas.getContext('2d');
    const labels = rated.map(p => p.name.length > 16 ? `${p.name.slice(0, 15)}…` : p.name);
    const data = rated.map(p => Number(p.delta));

    state.modal.chart = new window.Chart(ctx, {
      type: 'bar',
      data: {
        labels,
        datasets: [{
          label: 'Elo Delta',
          data,
          backgroundColor: data.map(v => v >= 0 ? hexAlphaFromCss(tc.green, 0.72) : hexAlphaFromCss(tc.red, 0.72)),
          borderColor: data.map(v => v >= 0 ? tc.green : tc.red),
          borderWidth: 1,
          borderRadius: 4,
        }]
      },
      options: {
        indexAxis: 'y',
        responsive: true,
        maintainAspectRatio: false,
        plugins: {
          legend: { display: false },
          tooltip: {
            backgroundColor: tc.modalBg,
            borderColor: tc.border,
            borderWidth: 1,
            titleColor: tc.text,
            bodyColor: tc.text,
            callbacks: {
              label: item => `${Number(item.raw) >= 0 ? '+' : ''}${Number(item.raw).toFixed(1)} Elo`
            }
          }
        },
        scales: {
          x: { ticks: { color: tc.muted, font: { size: 11 } }, grid: { color: tc.border } },
          y: { ticks: { color: tc.text, font: { size: 11 } }, grid: { display: false } }
        }
      }
    });
  }

  function renderCompareChart(canvas, histA, nameA, histB, nameB) {
    if (!canvas || typeof window.Chart === 'undefined') return;
    const tc = themeColors();
    const maxLen = Math.max(histA.length, histB.length);
    if (maxLen === 0) return;
    const labels = Array.from({ length: maxLen }, (_, i) => `#${i + 1}`);
    const pointRadius = maxLen > 40 ? 0 : 1.5;
    state.modal.chart = new window.Chart(canvas.getContext('2d'), {
      type: 'line',
      data: {
        labels,
        datasets: [
          { label: nameA, data: histA.map(p => Number(p.rating)), borderColor: tc.accent, borderWidth: 2, tension: 0.25, pointRadius },
          { label: nameB, data: histB.map(p => Number(p.rating)), borderColor: tc.accent2, borderWidth: 2, tension: 0.25, pointRadius },
        ]
      },
      options: {
        responsive: true,
        maintainAspectRatio: false,
        plugins: { legend: { labels: { color: tc.text } } },
        scales: {
          x: { ticks: { color: tc.muted, maxTicksLimit: 8 }, grid: { color: tc.border } },
          y: { ticks: { color: tc.muted }, grid: { color: tc.border } }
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
    if (modalCopyBtn) delete modalCopyBtn.dataset.sharePath;

    const normalizedId = String(id || '').trim();
    if (!normalizedId) return;

    const wasOpen = state.modal.open;
    state.modal.open = true;
    state.modal.type = type;
    state.modal.id = normalizedId;
    const MODAL_SEGMENTS = { nation: 'nations', clan: 'clans', aimap: 'ai-maps', match: 'matches', player: 'players' };
    const segment = MODAL_SEGMENTS[type] || 'players';
    // Details opened from the account page close back to it.
    if (window.location.pathname === '/me') state.modal.returnPath = '/me';
    else if (!wasOpen || state.modal.returnPath !== '/me') state.modal.returnPath = `/${segment}`;
    const targetPath = `/${segment}/${encodeURIComponent(normalizedId)}`;
    if (pushUrl && window.location.pathname !== targetPath) {
      window.history.pushState({ path: targetPath }, '', targetPath);
    }

    modalTitle.textContent = type === 'match'
      ? `Loading Match ${normalizedId.slice(0, 10)}…`
      : type === 'aimap'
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
        if (modalCopyBtn) {
          modalCopyBtn.dataset.sharePath = (detail.account && detail.account.slug)
            ? '/u/' + encodeURIComponent(detail.account.slug)
            : '/players/' + encodeURIComponent(p.externalId);
        }
        const history = detail.ratingHistory || [];
        const recent = detail.recentMatches || [];
        const badges = detail.roleBadges || [];
        document.title = `${p.name} — Player Profile — HvN Elo`;
        modalTitle.textContent = `${p.name} · ${p.nation}`;
        const clanLink = clanTagButton(p.nation);
        const badgesHtml = badges.length
          ? `<div class="role-badge-strip">${badges.map(b => `<span class="badge badge-tier-a">${escapeHtml(b.label)} #${b.rank} (${formatRating(b.rating)})</span>`).join('')}</div>`
          : '';
        modalSummary.innerHTML = `
          <span>Rank: <strong>#${p.rank.toLocaleString()}</strong></span>
          ${clanLink ? `<span>Clan: ${clanLink}</span>` : ''}
          <span>Rating: <strong>${formatRating(p.rating)}</strong> (${tierBadge(p.tier)})</span>
          <span>Record: <strong>${p.wins}W-${p.losses}L (${Number(p.winRate || 0).toFixed(1)}%)</strong></span>
          <span>Streak: <strong>${streakBadge(p.streak)}</strong></span>
          <span>Delta: ${formatDelta(p.delta)}</span>
          ${badgesHtml}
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
                    <th class="th-right mobile-hide">Rating</th>
                    <th class="th-right">Delta</th>
                    <th class="th-right">Ended</th>
                  </tr>
                </thead>
                <tbody>
                  ${recent.map(m => {
                    const modeTag = m.eloMode === 'full'
                      ? '<span class="badge badge-mode-full" title="Full replay telemetry">full</span>'
                      : '<span class="badge badge-mode-lite" title="Summary lite telemetry">lite</span>';
                    const offsetTag = m.lobbyOffset
                      ? ` <span style="color:var(--text-dim);font-size:11px" title="Daily lobby difficulty offset">(${m.lobbyOffset >= 0 ? '+' : ''}${Number(m.lobbyOffset).toFixed(1)})</span>`
                      : '';
                    return `
                    <tr class="clickable-row" data-open-match="${escapeHtml(m.externalId)}">
                      <td class="td-left"><strong>${escapeHtml(m.map)}</strong> <span class="mobile-hide" style="color:var(--text-dim)">(${escapeHtml(m.mode)})</span> ${modeTag}</td>
                      <td class="td-center">${escapeHtml(m.difficulty)}${offsetTag}</td>
                      <td class="td-center ${m.won ? 'val-pos' : 'val-neg'}">${m.won ? 'WIN' : 'LOSS'}</td>
                      <td class="td-right mobile-hide">${formatRating(m.ratingAfter)}</td>
                      <td class="td-right">${formatDelta(m.delta)}</td>
                      <td class="td-right" title="${escapeHtml(m.endedAt)}">${formatRelativeTime(m.endedAt)}</td>
                    </tr>
                  `;
                  }).join('')}
                </tbody>
              </table>
            </div>
          `
          : '<div class="status-bar info">No recent match history recorded for this player yet.</div>';

        modalBody.innerHTML = `
          <div class="chart-card">
            <div class="chart-card-header">
              <strong>Rating Progression</strong>
              <span>${history.length} match points · ${escapeHtml(detail.eloVersion || 'hvn-elo-v2.1')}</span>
            </div>
            ${history.length > 0
              ? '<div class="chart-wrap"><canvas id="modal-trend-chart"></canvas></div>'
              : '<p style="color:var(--text-muted);font-size:12px;">Not enough matches to plot rating history yet.</p>'}
          </div>
          ${matchesHtml}
        `;
        state.modal.chart = renderPlayerChart(document.getElementById('modal-trend-chart'), history);
        notifyPage('hvn:player-opened', { player: p, account: detail.account || null, summary: modalSummary, body: modalBody });
        modalBody.querySelectorAll('tr[data-open-match]').forEach(row => {
          row.addEventListener('click', () => openModal('match', row.dataset.openMatch, true));
        });
      } else if (type === 'match') {
        const detail = await fetchJson(`/api/matches/${encodeURIComponent(normalizedId)}`);
        if (reqId !== modalReqId) return;
        const m = detail.match;
        const s = detail.summary || {};
        const parts = detail.participants || [];
        const shortId = (m.externalId || String(m.id)).slice(0, 12);
        document.title = `${m.map} (${shortId}) — Match — HvN Elo`;
        modalTitle.textContent = `${m.map} · ${m.difficulty} (${m.mode})`;
        const resLabel = m.humansWon ? '<span class="val-pos">✓ HUMANS WIN</span>' : '<span class="val-neg">✕ NATIONS WIN</span>';
        const modeBadge = m.eloMode === 'full'
          ? '<span class="badge badge-mode-full">v2-full</span>'
          : '<span class="badge badge-mode-lite">v2-lite</span>';
        const offsetSpan = m.lobbyOffset != null
          ? `<span>Lobby Offset: <strong>${m.lobbyOffset >= 0 ? '+' : ''}${Number(m.lobbyOffset).toFixed(1)}</strong></span>`
          : '';
        modalSummary.innerHTML = `
          <span>ID: <code>${escapeHtml(shortId)}</code></span>
          <span>Result: <strong>${resLabel}</strong></span>
          <span>Mode: ${modeBadge}</span>
          ${offsetSpan}
          <span>Duration: <strong>${formatDuration(m.durationSecs)}</strong></span>
          <span>Players: <strong>${parts.length}</strong></span>
          ${s.avgRatingBefore != null ? `<span>Avg Rating: <strong>${formatRating(s.avgRatingBefore)}</strong></span>` : ''}
          ${s.rated ? `<span>Elo Exchanged: <strong>${Number(s.totalEloExchanged || 0).toFixed(1)}</strong></span>` : '<span><span class="badge badge-unranked">Unrated</span></span>'}
        `;

        const chartSection = s.rated && parts.some(p => p.delta != null)
          ? `
            <div class="chart-card">
              <div class="chart-card-header">
                <strong>Elo Gained / Lost</strong>
                <span>${escapeHtml(detail.eloVersion || 'hvn-elo-v2.1')}</span>
              </div>
              <div class="chart-wrap" style="height:${Math.max(160, Math.min(340, parts.length * 26))}px">
                <canvas id="modal-match-chart"></canvas>
              </div>
            </div>
          `
          : `<div class="status-bar info">${escapeHtml(s.unratedReason || 'Unrated match — no Elo deltas applied.')}</div>`;

        const scoreboardHtml = parts.length
          ? `
            <div class="modal-section-title">Match Scoreboard (${parts.length})</div>
            <div class="modal-mini-table-wrap">
              <table class="modal-mini-table">
                <thead>
                  <tr>
                    <th class="th-center">#</th>
                    <th class="th-left">Player</th>
                    <th class="th-left">Clan</th>
                    <th class="th-center mobile-hide">Outcome</th>
                    <th class="th-right">Final Tiles</th>
                    <th class="th-right mobile-hide">Before → After</th>
                    <th class="th-right">Elo Δ</th>
                  </tr>
                </thead>
                <tbody>
                  ${parts.map(p => `
                    <tr class="clickable-row" data-open-player="${escapeHtml(p.externalId)}">
                      <td class="td-center">${p.placement ? `#${p.placement}` : '—'}</td>
                      <td class="td-left"><strong>${escapeHtml(p.name)}</strong>${p.killedAtTick ? ` <span style="color:var(--text-dim);font-size:10px" title="Eliminated at tick ${p.killedAtTick}">☠</span>` : ''}</td>
                      <td class="td-left">${p.clanTag ? clanTagButton(p.clanTag) : '<span style="color:var(--text-dim)">—</span>'}</td>
                      <td class="td-center mobile-hide ${p.won ? 'val-pos' : 'val-neg'}">${p.won ? '✓ W' : '✕ L'}</td>
                      <td class="td-right">${p.finalTiles != null ? formatInt(p.finalTiles) : '—'}</td>
                      <td class="td-right mono-text mobile-hide">${p.rated ? `${formatRating(p.ratingBefore)} → ${formatRating(p.ratingAfter)}` : '—'}</td>
                      <td class="td-right">${p.rated ? formatDelta(p.delta) : '<span class="val-zero">Unrated</span>'}</td>
                    </tr>
                  `).join('')}
                </tbody>
              </table>
            </div>
          `
          : '<div class="status-bar info">No human participant rows found for this match.</div>';

        modalBody.innerHTML = `${chartSection}${scoreboardHtml}`;
        renderMatchSwingChart(document.getElementById('modal-match-chart'), parts);
        modalBody.querySelectorAll('tr[data-open-player]').forEach(row => {
          row.addEventListener('click', e => {
            if (e.target.closest('.clan-tag-link')) return;
            openModal('player', row.dataset.openPlayer, true);
          });
        });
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
                    <th class="th-center mobile-hide">Mode</th>
                    <th class="th-center">Result</th>
                    <th class="th-right">Duration</th>
                    <th class="th-right">Ended</th>
                  </tr>
                </thead>
                <tbody>
                  ${recent.map(m => `
                    <tr class="clickable-row" data-open-match="${escapeHtml(m.externalId)}">
                      <td class="td-left"><strong>${escapeHtml(m.map)}</strong></td>
                      <td class="td-center mobile-hide">${escapeHtml(m.mode)}</td>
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
        modalBody.querySelectorAll('tr[data-open-match]').forEach(row => {
          row.addEventListener('click', () => openModal('match', row.dataset.openMatch, true));
        });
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
                    <th class="th-left mobile-hide">Mode</th>
                    <th class="th-center">Result</th>
                    <th class="th-left">Humans</th>
                    <th class="th-right">Duration</th>
                    <th class="th-right">Ended</th>
                  </tr>
                </thead>
                <tbody>
                  ${recent.map(m => `
                    <tr class="clickable-row" data-open-match="${escapeHtml(m.externalId)}">
                      <td class="td-left mobile-hide">${escapeHtml(m.mode)}</td>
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
        modalBody.querySelectorAll('tr[data-open-match]').forEach(row => {
          row.addEventListener('click', () => openModal('match', row.dataset.openMatch, true));
        });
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
                    <th class="th-right mobile-hide">W-L</th>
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
                      <td class="td-right mobile-hide">${p.wins}-${p.losses}</td>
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
              <span>Top ${Math.min(10, roster.length)} players · ${escapeHtml(detail.eloVersion || 'hvn-elo-v2.1')}</span>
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
    if (updateUrl && /^\/(?:(?:players|nations|clans|ai-maps|matches|u)\/|@)[^/]+/.test(window.location.pathname)) {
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
      const url = modalCopyBtn.dataset.sharePath
        ? (window.location.origin + modalCopyBtn.dataset.sharePath)
        : window.location.href;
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
    '/replay': { panel: 'replay', title: 'Replay Engine Progress — HvN Elo' },
    '/me': { panel: 'me', title: 'My Account — HvN Elo' },
    '/legal': { panel: 'legal', title: 'Legal & Disclaimer — HvN Elo' },
    '/cookies': { panel: 'cookies', title: 'Cookies & Storage — HvN Elo' },
    '/admin': { panel: 'admin', title: 'Admin & Theme Studio — HvN Elo' }
  };

  function normalizePath(path) {
    if (!path || path === '/index.html') return '/';
    return path.replace(/\/+$/, '') || '/';
  }

  function updateActiveNav(path) {
    document.querySelectorAll('.header-nav .nav-link').forEach(link => {
      const isCurrent = link.dataset.route === path;
      link.classList.toggle('active', isCurrent);
      if (isCurrent) {
        link.setAttribute('aria-current', 'page');
        // Keep the active tab visible when the nav scrolls sideways on phones.
        const nav = link.parentElement;
        nav.scrollLeft = link.offsetLeft - nav.offsetLeft - (nav.clientWidth - link.offsetWidth) / 2;
      } else {
        link.removeAttribute('aria-current');
      }
    });
  }

  function activatePanel(panelId) {
    document.querySelectorAll('.tab-panel').forEach(p => p.classList.remove('active'));
    const target = document.getElementById('panel-' + panelId);
    if (target) target.classList.add('active');
  }

  function renderRoute(path) {
    const normalized = normalizePath(path);
    const vanityMatch = normalized.match(/^\/(?:u\/|@)([^/]+)$/);
    const playerMatch = normalized.match(/^\/players\/([^/]+)$/);
    const nationMatch = normalized.match(/^\/nations\/([^/]+)$/);
    const clanMatch = normalized.match(/^\/clans\/([^/]+)$/);
    const aiMapMatch = normalized.match(/^\/ai-maps\/([^/]+)$/);
    const matchDetailMatch = normalized.match(/^\/matches\/([^/]+)$/);

    if (vanityMatch) {
      activatePanel('players');
      updateActiveNav('/players');
      if (!state.players.loaded) loadPlayers();
      openModal('player', decodeURIComponent(vanityMatch[1]), false);
      clearSearch();
      return;
    }

    if (matchDetailMatch) {
      activatePanel('matches');
      updateActiveNav('/matches');
      if (!state.matches.loaded) loadMatches();
      openModal('match', decodeURIComponent(matchDetailMatch[1]), false);
      clearSearch();
      return;
    }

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
      if (route.panel === 'replay') loadReplayStatus();
      syncReplayAutoRefresh(route.panel === 'replay');
      window.dispatchEvent(new CustomEvent('hvn:route', { detail: { path: normalized, panel: route.panel } }));
    } else {
      syncReplayAutoRefresh(false);
      activatePanel('not-found');
      const pathEl = document.getElementById('not-found-path');
      if (pathEl) pathEl.textContent = normalized;
      document.title = '404 Not Found — HvN Elo';
      updateActiveNav('');
      window.dispatchEvent(new CustomEvent('hvn:route', { detail: { path: normalized, panel: 'not-found' } }));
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
    notifyPage('hvn:star-changed', { key: id, starred: favorites.has(id) });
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

  // Unless the screen is wide, the handle tracker moves from the header to the Players panel,
  // the only place it affects, so the sticky header stays short.
  const handleGroup = profileInput.closest('.inline-input-group');
  const handleHome = handleGroup.nextElementSibling;
  const playersControls = document.querySelector('#panel-players .panel-controls');
  const smallScreen = window.matchMedia('(max-width: 1440px)');
  function placeHandleGroup() {
    if (smallScreen.matches) playersControls.append(handleGroup);
    else handleHome.before(handleGroup);
  }
  placeHandleGroup();
  smallScreen.addEventListener('change', placeHandleGroup);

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
  wireTableSearch('nations-search-input', null, state.nations, loadNations);
  wireTableSearch('ai-maps-search-input', 'ai-maps-search-clear', state.aiMaps, loadAiMaps);
  wireTableSearch('matches-search-input', 'matches-search-clear', state.matches, loadMatches);

  // Matches dropdown filters
  const matchDiffSel = document.getElementById('matches-difficulty-filter');
  const matchWinSel = document.getElementById('matches-winner-filter');
  if (matchDiffSel) {
    matchDiffSel.addEventListener('change', e => {
      state.matches.difficulty = e.target.value;
      state.matches.offset = 0;
      loadMatches();
    });
  }
  if (matchWinSel) {
    matchWinSel.addEventListener('change', e => {
      state.matches.winner = e.target.value;
      state.matches.offset = 0;
      loadMatches();
    });
  }

  // Starred-only toggles (Players & Clans)
  const playersStarBtn = document.getElementById('players-starred-btn');
  if (playersStarBtn) {
    playersStarBtn.addEventListener('click', () => {
      state.players.starredOnly = !state.players.starredOnly;
      state.players.offset = 0;
      playersStarBtn.setAttribute('aria-pressed', state.players.starredOnly ? 'true' : 'false');
      loadPlayers();
    });
  }
  const clansStarBtn = document.getElementById('clans-starred-btn');
  if (clansStarBtn) {
    clansStarBtn.addEventListener('click', () => {
      state.clans.starredOnly = !state.clans.starredOnly;
      state.clans.offset = 0;
      clansStarBtn.setAttribute('aria-pressed', state.clans.starredOnly ? 'true' : 'false');
      loadClans();
    });
  }

  // Side-by-side Player Compare Modal
  async function openCompareModal(defaultA = '', defaultB = '') {
    destroyModalChart();
    if (modalCopyBtn) delete modalCopyBtn.dataset.sharePath;
    state.modal.open = true;
    state.modal.type = 'compare';
    modalTitle.textContent = 'Compare Two Players';
    modalSummary.innerHTML = 'Compare rating curves, records, and shared Humans vs Nations lobbies.';
    modalBody.innerHTML = `
      <div class="compare-picker-row">
        <input type="text" id="cmp-input-a" class="compact-input" style="flex:1;min-width:140px" placeholder="Player A ID or handle" value="${escapeHtml(defaultA)}" />
        <input type="text" id="cmp-input-b" class="compact-input" style="flex:1;min-width:140px" placeholder="Player B ID or handle" value="${escapeHtml(defaultB)}" />
        <button type="button" id="cmp-run-btn" class="btn-hero btn-hero-primary admin-btn-sm">Compare</button>
      </div>
      <div id="cmp-output" class="panel-meta">Enter two player IDs (or pick from search) and click Compare.</div>
    `;
    if (!detailDialog.open) detailDialog.showModal();

    const runCompare = async () => {
      const out = document.getElementById('cmp-output');
      const a = (document.getElementById('cmp-input-a').value || '').trim();
      const b = (document.getElementById('cmp-input-b').value || '').trim();
      if (!a || !b) { out.textContent = 'Enter both players to compare.'; return; }
      out.textContent = 'Loading comparison…';
      try {
        const data = await fetchJson(`/api/compare?a=${encodeURIComponent(a)}&b=${encodeURIComponent(b)}`);
        const pa = data.playerA.player;
        const pb = data.playerB.player;
        const sh = data.shared;
        destroyModalChart();
        out.innerHTML = `
          <div class="compare-grid" style="margin-bottom:12px">
            <div class="compare-card">
              <h4>${escapeHtml(pa.name)} ${tierBadge(pa.tier)}</h4>
              <div class="compare-stat-row"><span>Rank</span><strong>#${pa.rank.toLocaleString()}</strong></div>
              <div class="compare-stat-row"><span>Rating</span><strong>${formatRating(pa.rating)}</strong></div>
              <div class="compare-stat-row"><span>Record</span><strong>${pa.wins}W-${pa.losses}L (${pa.winRate.toFixed(1)}%)</strong></div>
              <div class="compare-stat-row"><span>Shared Avg Δ</span><strong>${formatDelta(sh.aAvgDeltaShared)}</strong></div>
            </div>
            <div class="compare-card">
              <h4>${escapeHtml(pb.name)} ${tierBadge(pb.tier)}</h4>
              <div class="compare-stat-row"><span>Rank</span><strong>#${pb.rank.toLocaleString()}</strong></div>
              <div class="compare-stat-row"><span>Rating</span><strong>${formatRating(pb.rating)}</strong></div>
              <div class="compare-stat-row"><span>Record</span><strong>${pb.wins}W-${pb.losses}L (${pb.winRate.toFixed(1)}%)</strong></div>
              <div class="compare-stat-row"><span>Shared Avg Δ</span><strong>${formatDelta(sh.bAvgDeltaShared)}</strong></div>
            </div>
          </div>
          <div class="status-bar info" style="margin-bottom:12px">
            Shared lobbies: <strong>${sh.sharedMatchesCount}</strong> (${sh.sharedWins}W-${sh.sharedLosses}L · ${sh.sharedWinRate.toFixed(1)}% win rate)
          </div>
          <div class="chart-card">
            <div class="chart-card-header"><strong>Rating Progression Overlay</strong></div>
            <div class="chart-wrap"><canvas id="modal-compare-chart"></canvas></div>
          </div>
        `;
        renderCompareChart(document.getElementById('modal-compare-chart'), data.playerA.ratingHistory || [], pa.name, data.playerB.ratingHistory || [], pb.name);
      } catch (err) {
        out.innerHTML = `<div class="status-bar error">${escapeHtml(err.message)}</div>`;
      }
    };
    const btn = document.getElementById('cmp-run-btn');
    if (btn) btn.addEventListener('click', runCompare);
    if (defaultA && defaultB) runCompare();
  }

  const playersCompareBtn = document.getElementById('players-compare-btn');
  if (playersCompareBtn) {
    playersCompareBtn.addEventListener('click', () => {
      const firstTwo = state.players.items.slice(0, 2);
      openCompareModal(firstTwo[0] ? firstTwo[0].externalId : '', firstTwo[1] ? firstTwo[1].externalId : '');
    });
  }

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
      else if (target === 'replay') loadReplayStatus();
      else {
        loadPlayers();
        loadNations();
        loadClans();
        loadMatches();
      }
    });
  });

  // ── Replay Engine Progress (/replay) ────────────────────────────
  let replayReqId = 0;
  let replayTimer = null;
  let replayPrevSample = null;

  function syncReplayAutoRefresh(isOnReplay) {
    if (replayTimer) {
      clearInterval(replayTimer);
      replayTimer = null;
    }
    const toggle = document.getElementById('replay-auto-refresh');
    if (isOnReplay && toggle && toggle.checked) {
      replayTimer = setInterval(() => {
        if (document.getElementById('panel-replay')?.classList.contains('active')) {
          loadReplayStatus();
        }
      }, 15000);
    }
  }

  document.getElementById('replay-auto-refresh')?.addEventListener('change', () => {
    syncReplayAutoRefresh(document.getElementById('panel-replay')?.classList.contains('active'));
  });

  function renderReplayStatus(data) {
    const total = Number(data.totalMatches || 0);
    const verified = Number(data.verified || 0);
    const pending = Number(data.pending || 0);
    const desync = Number(data.desync || 0);
    const unsupported = Number(data.unsupported || 0);
    const failed = Number(data.failed || 0);
    const pct = total > 0 ? Number(data.telemetryCoveragePct || 0) : 0;

    const setText = (id, val) => {
      const el = document.getElementById(id);
      if (el) el.textContent = val;
    };
    const fmtNum = n => Number(n || 0).toLocaleString();
    setText('rp-verified', fmtNum(verified));
    setText('rp-pending', fmtNum(pending));
    setText('rp-coverage', `${pct.toFixed(2)}%`);
    setText('rp-desync', `${Number(data.desyncRatePct || 0).toFixed(2)}%`);
    setText('rp-unsupported', fmtNum(unsupported));
    setText('rp-failed', fmtNum(failed));
    setText('rp-features', fmtNum(Number(data.playerFeaturesRows || 0)));
    setText('rp-modes', `${fmtNum(Number(data.fullModeMatches || 0))} / ${fmtNum(Number(data.liteModeMatches || 0))}`);
    const leasedCount = Number(data.leasedCount || 0);
    const leasedSuffix = leasedCount > 0 ? ` · ${fmtNum(leasedCount)} in-flight` : '';
    setText('replay-meta', `${fmtNum(verified)} of ${fmtNum(total)} matches verified${leasedSuffix} · Updated ${formatRelativeTime(data.serverTime)}`);

    const bar = document.getElementById('replay-progressbar');
    if (bar) bar.setAttribute('aria-valuenow', String(Math.round(pct)));
    const w = n => (total > 0 ? `${Math.min(100, (n * 100) / total).toFixed(2)}%` : '0%');
    const setW = (id, n) => {
      const el = document.getElementById(id);
      if (el) el.style.width = w(n);
    };
    setW('rp-bar-verified', verified);
    setW('rp-bar-desync', desync);
    setW('rp-bar-failed', failed);
    setW('rp-bar-unsupported', unsupported);

    const rateNote = document.getElementById('rp-rate-note');
    if (rateNote) {
      const nowMs = Date.parse(data.serverTime || '') || Date.now();
      const aggRate = Number(data.aggregateMatchesPerMin || 0);
      let extra = '';
      if (aggRate > 0) {
        const etaMins = pending > 0 ? Math.round(pending / aggRate) : 0;
        extra = ` · Cluster rate: ${aggRate.toFixed(1)} matches/min${etaMins > 0 ? ` · Est. remaining: ~${etaMins}m` : ''}`;
      } else if (replayPrevSample && nowMs > replayPrevSample.ms) {
        const dv = verified - replayPrevSample.verified;
        const dm = (nowMs - replayPrevSample.ms) / 60000;
        if (dv > 0 && dm > 0.05) {
          const perMin = dv / dm;
          const etaMins = pending > 0 ? Math.round(pending / perMin) : 0;
          extra = ` · Live rate: ${perMin.toFixed(1)} matches/min${etaMins > 0 ? ` · Est. remaining: ~${etaMins}m` : ''}`;
        }
      }
      replayPrevSample = { ms: nowMs, verified };
      rateNote.textContent = `Green = Verified · Gold = Desync · Red = Failed · Lavender = Unsupported${extra}`;
    }

    const workers = Array.isArray(data.activeWorkers) ? data.activeWorkers : [];
    const activeWorkerCount = workers.filter(wk => String(wk.status || '').toLowerCase() === 'active').length;
    setText('rp-workers-meta', `${activeWorkerCount} active · ${workers.length} registered`);
    const wBody = document.getElementById('replay-workers-tbody');
    if (wBody) {
      if (!workers.length) {
        wBody.innerHTML = '<tr><td colspan="9" class="td-center" style="color:var(--text-muted)">No connected replay workers reported yet.</td></tr>';
      } else {
        wBody.innerHTML = workers.map(wk => {
          const rawStatus = String(wk.status || 'offline').toLowerCase();
          const safeStatus = rawStatus.replace(/[^a-z0-9_]/g, '') || 'offline';
          const label = wk.label || 'worker';
          const platform = wk.platform ? String(wk.platform) : '';
          const workerHtml = platform
            ? `<strong>${escapeHtml(label)}</strong><div style="font-size:11px;color:var(--text-muted)">${escapeHtml(platform)}</div>`
            : `<strong>${escapeHtml(label)}</strong>`;
          const mode = wk.mode || '—';
          const rate = Number(wk.matchesPerMin || 0);
          const commitShort = wk.currentCommit ? String(wk.currentCommit).slice(0, 10) : '';
          const mapName = wk.currentMap ? String(wk.currentMap) : '';
          const commitMapHtml = (commitShort || mapName)
            ? `${commitShort ? `<code>${escapeHtml(commitShort)}</code>` : ''}${commitShort && mapName ? ' · ' : ''}${mapName ? escapeHtml(mapName) : ''}`
            : '—';
          return `<tr>
            <td class="td-left">${workerHtml}</td>
            <td class="td-center col-divider">${escapeHtml(mode)}</td>
            <td class="td-center col-divider"><span class="badge badge-status-${escapeHtml(safeStatus)}">${escapeHtml(rawStatus)}</span></td>
            <td class="td-right col-divider">${fmtNum(wk.concurrency)}</td>
            <td class="td-right col-divider">${fmtNum(wk.activeLeases)}</td>
            <td class="td-right col-divider">${rate > 0 ? `${rate.toFixed(1)}/min` : '—'}</td>
            <td class="td-right col-divider">${fmtNum(wk.verifiedCount)} / ${fmtNum(wk.desyncCount)}</td>
            <td class="td-left col-divider">${commitMapHtml}</td>
            <td class="td-right col-divider">${wk.lastHeartbeatAt ? escapeHtml(formatRelativeTime(wk.lastHeartbeatAt)) : '—'}</td>
          </tr>`;
        }).join('');
      }
    }

    const commits = Array.isArray(data.commits) ? data.commits : [];
    setText('rp-commits-meta', `${commits.length} tracked commit${commits.length === 1 ? '' : 's'}`);
    const cBody = document.getElementById('replay-commits-tbody');
    if (cBody) {
      if (!commits.length) {
        cBody.innerHTML = '<tr><td colspan="6" class="td-center" style="color:var(--text-muted)">No engine commits recorded yet.</td></tr>';
      } else {
        cBody.innerHTML = commits.map(c => {
          const shortHash = String(c.gitCommit || '').slice(0, 12);
          const safeStatus = String(c.status || 'PENDING').replace(/[^A-Za-z0-9_]/g, '');
          return `<tr>
            <td class="td-left"><code>${escapeHtml(shortHash)}</code></td>
            <td class="td-center col-divider"><span class="badge badge-status-${escapeHtml(safeStatus)}">${escapeHtml(c.status || 'PENDING')}</span></td>
            <td class="td-right col-divider">${fmtNum(c.totalMatches)}</td>
            <td class="td-right col-divider">${fmtNum(c.verifiedMatches)}</td>
            <td class="td-right col-divider">${fmtNum(c.pendingMatches)}</td>
            <td class="td-right col-divider">${c.builtAt ? escapeHtml(formatRelativeTime(c.builtAt)) : '—'}</td>
          </tr>`;
        }).join('');
      }
    }

    const recent = Array.isArray(data.recentProcessed) ? data.recentProcessed : [];
    const rBody = document.getElementById('replay-recent-tbody');
    if (rBody) {
      if (!recent.length) {
        rBody.innerHTML = '<tr><td colspan="7" class="td-center" style="color:var(--text-muted)">No matches processed yet — worker is currently working through the queue.</td></tr>';
      } else {
        rBody.innerHTML = recent.map(m => {
          const shortHash = m.gitCommit ? String(m.gitCommit).slice(0, 10) : '—';
          const safeStatus = String(m.telemetryStatus || 'pending').replace(/[^A-Za-z0-9_]/g, '');
          const modeCls = m.eloMode === 'full' ? 'badge-mode-full' : 'badge-mode-lite';
          return `<tr data-type="match" data-id="${escapeHtml(m.externalId)}" style="cursor:pointer">
            <td class="td-left"><code>${escapeHtml(m.externalId)}</code></td>
            <td class="td-left col-divider">${escapeHtml(m.map)}</td>
            <td class="td-center col-divider">${escapeHtml(m.difficulty)}</td>
            <td class="td-center col-divider"><span class="badge badge-status-${escapeHtml(safeStatus)}">${escapeHtml(m.telemetryStatus)}</span></td>
            <td class="td-center col-divider"><span class="badge ${modeCls}">${escapeHtml(m.eloMode)}</span></td>
            <td class="td-left col-divider"><code>${escapeHtml(shortHash)}</code></td>
            <td class="td-right col-divider">${escapeHtml(formatRelativeTime(m.endedAt))}</td>
          </tr>`;
        }).join('');
      }
    }
  }

  async function loadReplayStatus() {
    const reqId = ++replayReqId;
    setStatusError('replay-status', null);
    setRefreshSpinning('replay', true);
    try {
      const data = await fetchJson('/api/replay/status');
      if (reqId !== replayReqId) return;
      renderReplayStatus(data);
    } catch (err) {
      if (reqId !== replayReqId) return;
      setStatusError('replay-status', `Could not load replay engine status: ${err.message}`, loadReplayStatus);
    } finally {
      if (reqId === replayReqId) setRefreshSpinning('replay', false);
    }
  }

  // ── Command Palette Overlay (/ or Ctrl+K) + Live Jump Search ────
  const overlay = document.getElementById('search-overlay');
  const input = document.getElementById('search-input');
  const resultsBox = document.getElementById('search-results');

  function clearSearch() {
    document.querySelectorAll('tbody tr.search-dim, tbody tr.search-highlight')
      .forEach(tr => tr.classList.remove('search-dim', 'search-highlight'));
  }
  function openSearch() {
    overlay.classList.remove('hidden');
    input.value = '';
    if (resultsBox) { resultsBox.innerHTML = ''; resultsBox.classList.add('hidden'); }
    input.focus();
    clearSearch();
  }
  function closeSearch() { overlay.classList.add('hidden'); clearSearch(); }

  document.getElementById('search-pill').addEventListener('click', openSearch);
  document.getElementById('search-close').addEventListener('click', closeSearch);
  overlay.addEventListener('click', e => { if (e.target === overlay) closeSearch(); });

  document.addEventListener('keydown', e => {
    const tag = (e.target && e.target.tagName) || '';
    const isEditable = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || (e.target && e.target.isContentEditable);
    if (
      ((e.key === '/' && !e.ctrlKey && !e.metaKey && !e.altKey && !isEditable) ||
       ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k')) &&
      !detailDialog.open
    ) {
      e.preventDefault();
      openSearch();
    }
    if (e.key === 'Escape') {
      closeSearch();
    }
  });

  let paletteTimer = null;
  input.addEventListener('input', e => {
    const q = e.target.value.trim();
    const ql = q.toLowerCase();
    if (!ql) {
      clearSearch();
      if (resultsBox) { resultsBox.innerHTML = ''; resultsBox.classList.add('hidden'); }
      return;
    }
    const tbody = document.querySelector('.tab-panel.active tbody');
    if (tbody) {
      let first = null;
      tbody.querySelectorAll('tr').forEach(tr => {
        if (tr.classList.contains('table-status-row')) return;
        const hit = tr.textContent.toLowerCase().includes(ql);
        tr.classList.toggle('search-highlight', hit);
        tr.classList.toggle('search-dim', !hit);
        if (hit && !first) first = tr;
      });
      if (first) first.scrollIntoView({ behavior: 'smooth', block: 'center' });
    }
    clearTimeout(paletteTimer);
    if (resultsBox && q.length >= 2) {
      paletteTimer = setTimeout(async () => {
        try {
          const [pData, cData] = await Promise.all([
            fetchJson(`/api/players?q=${encodeURIComponent(q)}&limit=5`),
            fetchJson(`/api/clans?q=${encodeURIComponent(q)}&limit=4`),
          ]);
          const chunks = [];
          if (pData.items && pData.items.length) {
            chunks.push('<div class="search-result-group">Players</div>');
            chunks.push(...pData.items.map(p =>
              `<button type="button" class="search-result-item" data-jump-type="player" data-jump-id="${escapeHtml(p.externalId)}">
                <span><strong>${escapeHtml(p.name)}</strong> ${p.nation && p.nation !== 'Independent' ? `<span class="badge">${escapeHtml(p.nation)}</span>` : ''}</span>
                <span class="mono-text">#${p.rank} · ${formatRating(p.rating)}</span>
              </button>`
            ));
          }
          if (cData.items && cData.items.length) {
            chunks.push('<div class="search-result-group">Clans</div>');
            chunks.push(...cData.items.map(c =>
              `<button type="button" class="search-result-item" data-jump-type="clan" data-jump-id="${escapeHtml(c.tag)}">
                <span><strong>[${escapeHtml(c.tag)}]</strong></span>
                <span class="mono-text">${c.activePlayers} active · ${formatRating(c.avgRating)}</span>
              </button>`
            ));
          }
          if (chunks.length) {
            resultsBox.innerHTML = chunks.join('');
            resultsBox.classList.remove('hidden');
            resultsBox.querySelectorAll('.search-result-item').forEach(btn => {
              btn.addEventListener('click', () => {
                closeSearch();
                openModal(btn.dataset.jumpType, btn.dataset.jumpId, true);
              });
            });
          } else {
            resultsBox.innerHTML = '<div class="search-result-group">No matching players or clans</div>';
            resultsBox.classList.remove('hidden');
          }
        } catch (_) {
          // ignore transient search errors
        }
      }, 220);
    }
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
  window.syncBgToggleUiExternal = enabled => {
    bgFxEnabled = Boolean(enabled);
    syncBgToggleUi(bgFxEnabled);
  };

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
      notifyPage('hvn:background-changed', { enabled: bgFxEnabled });
    });
  }

  const themeModeBtn = document.getElementById('theme-mode-btn');
  if (themeModeBtn) {
    themeModeBtn.addEventListener('click', () => {
      if (window.hvnTheme && typeof window.hvnTheme.toggleUserScheme === 'function') {
        window.hvnTheme.toggleUserScheme();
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
      localStorage.removeItem('hvn_theme_scheme');
      favorites.clear();
      trackedHandle = '';
      profileInput.value = '';
      bgFxEnabled = true;
      syncBgToggleUi(true);
      if (typeof window.setAmbientBgEnabled === 'function') {
        window.setAmbientBgEnabled(true);
      }
      if (window.hvnTheme && typeof window.hvnTheme.clearUserScheme === 'function') {
        window.hvnTheme.clearUserScheme();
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

  // ── Shared with account.js ──────────────────────────────────────
  window.hvnUi = {
    escapeHtml,
    formatInt,
    formatRating,
    formatDelta,
    formatRelativeTime,
    tierBadge,
    streakBadge,
    openModal,
    openCompareModal,
    renderPlayerChart,
    getFavorites: () => [...favorites],
    setFavorites(keys) {
      favorites.clear();
      keys.forEach(key => favorites.add(key));
      saveFavorites();
      if (state.players.loaded) renderPlayers();
      if (state.clans.loaded) renderClans();
    },
    setBackground(enabled) {
      if (enabled === bgFxEnabled) return;
      localStorage.setItem('hvn_bg_fx', enabled ? 'on' : 'off');
      window.syncBgToggleUiExternal(enabled);
      if (typeof window.setAmbientBgEnabled === 'function') window.setAmbientBgEnabled(enabled);
    },
    reloadPlayers() {
      if (state.players.loaded) loadPlayers();
      if (state.matches.loaded) loadMatches();
    }
  };

  // ── Initial Boot & Periodic Health Refresh ──────────────────────
  loadHealth();
  loadInsights();
  renderRoute(window.location.pathname);
  // Background tabs skip polling; a fresh health check runs when the tab returns.
  setInterval(() => {
    if (!document.hidden) loadHealth();
  }, 15000);
  setInterval(() => {
    if (!document.hidden) loadInsights();
  }, 60000);
  setInterval(() => {
    if (!document.hidden) tickLiveRelativeTimes();
  }, 1000);
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) loadHealth();
  });
})();
