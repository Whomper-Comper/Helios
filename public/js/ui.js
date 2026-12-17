(() => {
  const data = window.HVN_MOCK_DATA;
  const favorites = new Set(JSON.parse(localStorage.getItem('hvn_favorites') || '[]'));
  let trackedHandle = localStorage.getItem('hvn_tracked_handle') || '';

  const sortState = {
    players: { key: 'rank', dir: 'asc' },
    nations: { key: 'rank', dir: 'asc' }
  };

  function saveFavorites() {
    localStorage.setItem('hvn_favorites', JSON.stringify([...favorites]));
  }

  function formatDelta(val) {
    if (val > 0) return `<span class="val-pos">+${val}</span>`;
    if (val < 0) return `<span class="val-neg">${val}</span>`;
    return `<span class="val-zero">0</span>`;
  }

  function tierBadge(tier) {
    const cls = tier === 'S' ? 'badge-tier-s' : tier === 'A' ? 'badge-tier-a' : 'badge-tier-b';
    return `<span class="badge ${cls}">${tier}</span>`;
  }

  const ROUTES = {
    '/': { panel: 'home', title: 'HvN Elo — Unofficial Human vs Nation Tracker' },
    '/players': { panel: 'players', title: 'Player Leaderboard — HvN Elo' },
    '/nations': { panel: 'nations', title: 'Nation Standings — HvN Elo' },
    '/matches': { panel: 'matches', title: 'Recent Matches — HvN Elo' },
    '/legal': { panel: 'legal', title: 'Legal & Disclaimer — HvN Elo' }
  };

  function normalizePath(path) {
    if (!path || path === '/index.html') return '/';
    return path.replace(/\/+$/, '') || '/';
  }

  function updateActiveNav(path) {
    document.querySelectorAll('.header-nav .nav-link').forEach(link => {
      link.classList.toggle('active', link.dataset.route === path);
    });
  }

  function renderRoute(path) {
    const normalized = normalizePath(path);
    const route = ROUTES[normalized];
    document.querySelectorAll('.tab-panel').forEach(p => p.classList.remove('active'));
    if (route) {
      const target = document.getElementById('panel-' + route.panel);
      if (target) target.classList.add('active');
      document.title = route.title;
      updateActiveNav(normalized);
    } else {
      const notFound = document.getElementById('panel-not-found');
      const pathEl = document.getElementById('not-found-path');
      if (pathEl) pathEl.textContent = normalized;
      if (notFound) notFound.classList.add('active');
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

  function renderPlayers() {
    const tbody = document.getElementById('players-tbody');
    const region = document.getElementById('player-region-filter').value;
    const { key, dir } = sortState.players;

    const rows = data.players
      .filter(p => region === 'ALL' || p.region === region)
      .sort((a, b) => {
        const av = a[key];
        const bv = b[key];
        if (typeof av === 'number' && typeof bv === 'number') {
          return dir === 'asc' ? av - bv : bv - av;
        }
        return dir === 'asc'
          ? String(av).localeCompare(String(bv))
          : String(bv).localeCompare(String(av));
      });

    tbody.innerHTML = rows.map((p, idx) => {
      const isFav = favorites.has(p.id);
      const isTracked = trackedHandle && p.name.toLowerCase() === trackedHandle.toLowerCase();
      return `
        <tr class="animated-row ${isFav ? 'is-favorited' : ''} ${isTracked ? 'is-tracked' : ''}" style="animation-delay:${idx * 25}ms" data-type="player" data-id="${p.id}">
          <td class="td-center"><button class="fav-btn ${isFav ? 'favorited' : ''}" data-fav="${p.id}" title="Favorite">★</button></td>
          <td class="td-center">#${p.rank}</td>
          <td class="td-left"><strong>${p.name}</strong></td>
          <td class="td-left col-divider">${p.nation}</td>
          <td class="td-center col-divider">${tierBadge(p.tier)}</td>
          <td class="td-right col-divider">${p.rating.toLocaleString()}</td>
          <td class="td-right col-divider">${formatDelta(p.delta)}</td>
          <td class="td-right col-divider">${p.wins}-${p.losses}</td>
          <td class="td-right col-divider">${p.winRate.toFixed(1)}%</td>
          <td class="td-center col-divider"><span class="badge">${p.region}</span></td>
        </tr>
      `;
    }).join('');
  }

  function renderNations() {
    const tbody = document.getElementById('nations-tbody');
    const { key, dir } = sortState.nations;

    const rows = [...data.nations].sort((a, b) => {
      const av = a[key];
      const bv = b[key];
      if (typeof av === 'number' && typeof bv === 'number') {
        return dir === 'asc' ? av - bv : bv - av;
      }
      return dir === 'asc'
        ? String(av).localeCompare(String(bv))
        : String(bv).localeCompare(String(av));
    });

    tbody.innerHTML = rows.map((n, idx) => {
      const isFav = favorites.has(n.id);
      return `
        <tr class="animated-row ${isFav ? 'is-favorited' : ''}" style="animation-delay:${idx * 25}ms" data-type="nation" data-id="${n.id}">
          <td class="td-center"><button class="fav-btn ${isFav ? 'favorited' : ''}" data-fav="${n.id}" title="Favorite">★</button></td>
          <td class="td-center">#${n.rank}</td>
          <td class="td-left"><strong>${n.name}</strong> <span class="badge">${n.tag}</span></td>
          <td class="td-right col-divider">${n.avgRating.toLocaleString()}</td>
          <td class="td-right col-divider">${formatDelta(n.delta)}</td>
          <td class="td-right col-divider">${n.activePlayers}</td>
          <td class="td-right col-divider">${n.wins}-${n.losses}</td>
          <td class="td-right col-divider">${n.winRate.toFixed(1)}%</td>
        </tr>
      `;
    }).join('');
  }

  function renderMatches() {
    const tbody = document.getElementById('matches-tbody');
    tbody.innerHTML = data.matches.map((m, idx) => `
      <tr class="animated-row" style="animation-delay:${idx * 25}ms">
        <td class="td-left"><span class="badge">${m.id.toUpperCase()}</span></td>
        <td class="td-left col-divider"><strong>${m.map}</strong></td>
        <td class="td-center col-divider">${m.mode}</td>
        <td class="td-left col-divider val-pos">${m.winner}</td>
        <td class="td-left col-divider">${m.runnerUp}</td>
        <td class="td-right col-divider">${m.duration}</td>
        <td class="td-right col-divider">${m.ratingSwing}</td>
        <td class="td-right col-divider">${m.ended}</td>
      </tr>
    `).join('');
  }

  // Sorting
  document.querySelectorAll('thead th.sortable').forEach(th => {
    th.addEventListener('click', () => {
      const table = th.dataset.table;
      const key = th.dataset.key;
      const state = sortState[table];
      if (!state) return;
      if (state.key === key) {
        state.dir = state.dir === 'asc' ? 'desc' : 'asc';
      } else {
        state.key = key;
        state.dir = key === 'rank' || key === 'name' ? 'asc' : 'desc';
      }
      th.closest('tr').querySelectorAll('th').forEach(h => h.classList.remove('sorted-asc', 'sorted-desc'));
      th.classList.add(state.dir === 'asc' ? 'sorted-asc' : 'sorted-desc');
      if (table === 'players') renderPlayers();
      if (table === 'nations') renderNations();
    });
  });

  // Favorite toggle + Row double-click modal
  document.addEventListener('click', e => {
    const favBtn = e.target.closest('.fav-btn');
    if (!favBtn) return;
    e.stopPropagation();
    const id = favBtn.dataset.fav;
    if (favorites.has(id)) favorites.delete(id);
    else favorites.add(id);
    saveFavorites();
    renderPlayers();
    renderNations();
  });

  const modalOverlay = document.getElementById('detail-modal-overlay');
  const modalTitle = document.getElementById('modal-title');
  const modalSummary = document.getElementById('modal-summary');
  const modalBody = document.getElementById('modal-body');

  function openModal(type, id) {
    if (type === 'player') {
      const p = data.players.find(item => item.id === id);
      if (!p) return;
      modalTitle.textContent = `${p.name} — ${p.nation}`;
      modalSummary.innerHTML = `
        <span>Rank: <strong>#${p.rank}</strong></span>
        <span>Preview Rating: <strong>${p.rating}</strong></span>
        <span>Record: <strong>${p.wins}W-${p.losses}L (${p.winRate.toFixed(1)}%)</strong></span>
        <span>Streak: <strong>${p.streak}</strong></span>
      `;
      modalBody.innerHTML = `
        <div class="status-bar info">Phase 1 Preview: Match history charts and live Elo calculations will be connected in Phase 2.</div>
        <p style="color:var(--text-muted);font-size:13px;">Region: <strong>${p.region}</strong> · Tier: <strong>${p.tier}</strong> · Recent Delta: ${formatDelta(p.delta)}</p>
      `;
    } else if (type === 'nation') {
      const n = data.nations.find(item => item.id === id);
      if (!n) return;
      modalTitle.textContent = `${n.name} [${n.tag}]`;
      modalSummary.innerHTML = `
        <span>Rank: <strong>#${n.rank}</strong></span>
        <span>Avg Rating: <strong>${n.avgRating}</strong></span>
        <span>Active Players: <strong>${n.activePlayers}</strong></span>
        <span>Win Rate: <strong>${n.winRate.toFixed(1)}%</strong></span>
      `;
      modalBody.innerHTML = `
        <div class="status-bar info">Phase 1 Preview: Nation-level aggregates are mocked until Phase 2 ingestion is enabled.</div>
        <p style="color:var(--text-muted);font-size:13px;">Combined Record: <strong>${n.wins}W-${n.losses}L</strong> · Recent Delta: ${formatDelta(n.delta)}</p>
      `;
    }
    modalOverlay.classList.remove('hidden');
    document.body.style.overflow = 'hidden';
  }

  function closeModal() {
    modalOverlay.classList.add('hidden');
    document.body.style.overflow = '';
  }

  document.addEventListener('dblclick', e => {
    const tr = e.target.closest('tbody tr[data-id]');
    if (!tr) return;
    openModal(tr.dataset.type, tr.dataset.id);
  });

  // On touch / coarse-pointer devices, single tap opens the detail modal
  const isTouchDevice = window.matchMedia('(pointer: coarse)').matches;
  if (isTouchDevice) {
    document.addEventListener('click', e => {
      if (e.target.closest('.fav-btn')) return;
      const tr = e.target.closest('tbody tr[data-id]');
      if (!tr) return;
      openModal(tr.dataset.type, tr.dataset.id);
    });
    document.querySelectorAll('.table-hint').forEach(el => {
      el.textContent = el.textContent
        .replace('Double-click', 'Tap')
        .replace(' · Press Ctrl+F to filter', ' · Swipe table horizontally');
    });
  }

  document.getElementById('modal-close').addEventListener('click', closeModal);
  modalOverlay.addEventListener('click', e => { if (e.target === modalOverlay) closeModal(); });

  // Tracked handle input
  const profileInput = document.getElementById('profile-input');
  const profileSaveBtn = document.getElementById('profile-save-btn');
  profileInput.value = trackedHandle;
  profileSaveBtn.addEventListener('click', () => {
    trackedHandle = profileInput.value.trim();
    localStorage.setItem('hvn_tracked_handle', trackedHandle);
    renderPlayers();
  });

  // Region filter & refresh buttons
  document.getElementById('player-region-filter').addEventListener('change', renderPlayers);
  document.querySelectorAll('.refresh-btn').forEach(btn => {
    btn.addEventListener('click', () => {
      renderPlayers();
      renderNations();
      renderMatches();
    });
  });

  // Ctrl+F Search Overlay + Live Row Dim/Highlight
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
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'f') { e.preventDefault(); openSearch(); }
    if (e.key === 'Escape') { closeSearch(); closeModal(); }
  });

  input.addEventListener('input', e => {
    const q = e.target.value.trim().toLowerCase();
    if (!q) { clearSearch(); return; }
    const tbody = document.querySelector('.tab-panel.active tbody');
    if (!tbody) return;
    let first = null;
    tbody.querySelectorAll('tr').forEach(tr => {
      const hit = tr.textContent.toLowerCase().includes(q);
      tr.classList.toggle('search-highlight', hit);
      tr.classList.toggle('search-dim', !hit);
      if (hit && !first) first = tr;
    });
    if (first) first.scrollIntoView({ behavior: 'smooth', block: 'center' });
  });

  // Cookie / Local Storage Notice
  const cookieBanner = document.getElementById('cookie-banner');
  const cookieAcceptBtn = document.getElementById('cookie-accept-btn');
  const cookiePrefsBtn = document.getElementById('cookie-prefs-btn');
  const clearStorageBtn = document.getElementById('clear-storage-btn');

  if (!localStorage.getItem('hvn_cookie_notice_ack')) {
    cookieBanner.classList.remove('hidden');
  }

  cookieAcceptBtn.addEventListener('click', () => {
    localStorage.setItem('hvn_cookie_notice_ack', '1');
    cookieBanner.classList.add('hidden');
  });

  cookiePrefsBtn.addEventListener('click', () => {
    cookieBanner.classList.remove('hidden');
  });

  if (clearStorageBtn) {
    clearStorageBtn.addEventListener('click', () => {
      localStorage.removeItem('hvn_favorites');
      localStorage.removeItem('hvn_tracked_handle');
      localStorage.removeItem('hvn_cookie_notice_ack');
      favorites.clear();
      trackedHandle = '';
      profileInput.value = '';
      renderPlayers();
      renderNations();
      cookieBanner.classList.remove('hidden');
    });
  }

  // Initial render + route resolution
  renderPlayers();
  renderNations();
  renderMatches();
  renderRoute(window.location.pathname);
})();
