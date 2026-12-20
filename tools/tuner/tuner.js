'use strict';

(() => {
  const token = document.querySelector('meta[name="tuner-token"]')?.content || '';
  const role = document.querySelector('meta[name="tuner-role"]')?.content || 'host';
  const canEdit = document.querySelector('meta[name="tuner-can-edit"]')?.content !== 'false';

  const WEIGHT_FIELDS = [
    { key: 'weightCombat', env: 'ELO_WEIGHT_COMBAT', label: 'Combat (attacks sent/recv)', min: 0, max: 1, step: 0.01, color: '#38bdf8' },
    { key: 'weightConquests', env: 'ELO_WEIGHT_CONQUESTS', label: 'Conquests (nations/bots/kills)', min: 0, max: 1, step: 0.01, color: '#f87171' },
    { key: 'weightTerritory', env: 'ELO_WEIGHT_TERRITORY', label: 'Territory (tiles/troops)', min: 0, max: 1, step: 0.01, color: '#34d399' },
    { key: 'weightEconomy', env: 'ELO_WEIGHT_ECONOMY', label: 'Economy (gold earned)', min: 0, max: 1, step: 0.01, color: '#fbbf24' },
    { key: 'weightAssets', env: 'ELO_WEIGHT_ASSETS', label: 'Assets (built/destroyed)', min: 0, max: 1, step: 0.01, color: '#a78bfa' },
  ];

  const FILTER_FIELDS = [
    { key: 'minTeamSize', env: 'ELO_MIN_TEAM_SIZE', label: 'Min Active Humans', min: 2, max: 30, step: 1 },
    { key: 'minDurationSecs', env: 'ELO_MIN_DURATION_SECS', label: 'Min Duration (secs)', min: 0, max: 1800, step: 10 },
    { key: 'minClanPlayers', env: 'MIN_CLAN_PLAYERS', label: 'Min Clan Active Players', min: 1, max: 50, step: 1 },
    { key: 'clanActiveDays', env: 'CLAN_ACTIVE_DAYS', label: 'Clan Active Days (0 = all)', min: 0, max: 365, step: 1 },
  ];

  const PENALTY_FIELDS = [
    { key: 'maxStatRatio', env: 'ELO_MAX_STAT_RATIO', label: 'Max Stat Ratio Cap', min: 1, max: 10, step: 0.1 },
    { key: 'duelExponent', env: 'ELO_DUEL_EXPONENT', label: 'Duel Exponent', min: 0.2, max: 5, step: 0.1 },
    { key: 'earlyDeathThresholdPct', env: 'ELO_EARLY_DEATH_THRESHOLD_PCT', label: 'Early-Death Threshold', min: 0, max: 1, step: 0.01 },
    { key: 'earlyDeathMultiplier', env: 'ELO_EARLY_DEATH_MULTIPLIER', label: 'Early-Death Multiplier', min: 0.1, max: 1.5, step: 0.01 },
    { key: 'betrayalPenaltyPer', env: 'ELO_BETRAYAL_PENALTY_PER', label: 'Betrayal Penalty / Each', min: 0, max: 0.5, step: 0.01 },
    { key: 'betrayalPenaltyCap', env: 'ELO_BETRAYAL_PENALTY_CAP', label: 'Betrayal Penalty Cap', min: 0, max: 1, step: 0.01 },
  ];

  const RATING_FIELDS = [
    { key: 'initialRating', env: 'ELO_INITIAL_RATING', label: 'Initial Rating', min: 500, max: 2500, step: 50 },
    { key: 'initialRd', env: 'ELO_INITIAL_RD', label: 'Initial RD', min: 50, max: 600, step: 10 },
    { key: 'minRating', env: 'ELO_MIN_RATING', label: 'Rating Floor', min: 0, max: 1200, step: 25 },
    { key: 'placementGames', env: 'ELO_PLACEMENT_GAMES', label: 'Placement Games', min: 0, max: 100, step: 1 },
    { key: 'kPlacement', env: 'ELO_K_PLACEMENT', label: 'Placement K-Factor', min: 0, max: 100, step: 1 },
    { key: 'kNormal', env: 'ELO_K_NORMAL', label: 'Normal K-Factor', min: 0, max: 80, step: 1 },
  ];

  const ALL_NUMERIC = [...WEIGHT_FIELDS, ...FILTER_FIELDS, ...PENALTY_FIELDS, ...RATING_FIELDS];

  let state = null;
  let draftElo = null;
  let lastDiff = null;
  let activeSubtab = 'top-players';

  function clone(v) { return JSON.parse(JSON.stringify(v)); }

  function setStatus(msg, tone = 'info') {
    const el = document.getElementById('status-banner');
    if (!el) return;
    el.hidden = false;
    el.className = `status-banner ${tone}`;
    el.textContent = msg;
  }

  async function apiFetch(url, options = {}) {
    const headers = Object.assign({ 'X-Tuner-Token': token, Accept: 'application/json' }, options.headers || {});
    if (options.body && !headers['Content-Type']) headers['Content-Type'] = 'application/json';
    const res = await fetch(url, Object.assign({}, options, { headers }));
    const data = await res.json().catch(() => null);
    if (!res.ok) throw new Error((data && data.error) || `Request failed (${res.status})`);
    return data;
  }

  function syncSliderVisual(slider) {
    slider.style.setProperty('--attr-min', slider.min || 0);
    slider.style.setProperty('--attr-max', slider.max || 100);
    slider.style.setProperty('--control-value', slider.value);
    slider.setAttribute('aria-valuetext', slider.value);
  }

  function updateWeightBar() {
    const bar = document.getElementById('weight-bar');
    const legend = document.getElementById('weight-legend');
    if (!bar || !legend || !draftElo) return;
    const sum = WEIGHT_FIELDS.reduce((acc, f) => acc + Math.max(0, Number(draftElo[f.key]) || 0), 0);
    bar.replaceChildren();
    legend.replaceChildren();
    for (const f of WEIGHT_FIELDS) {
      const val = Math.max(0, Number(draftElo[f.key]) || 0);
      const pct = sum > 0 ? (val / sum) * 100 : 0;
      const seg = document.createElement('div');
      seg.className = 'weight-seg';
      seg.style.width = `${pct.toFixed(2)}%`;
      seg.style.background = f.color;
      bar.appendChild(seg);

      const item = document.createElement('span');
      const dot = document.createElement('span');
      dot.className = 'weight-dot';
      dot.style.background = f.color;
      item.appendChild(dot);
      item.append(`${f.env.replace('ELO_WEIGHT_', '')}: ${pct.toFixed(1)}%`);
      legend.appendChild(item);
    }
  }

  function buildControlGroup(containerId, fields) {
    const host = document.getElementById(containerId);
    if (!host) return;
    host.replaceChildren();
    for (const f of fields) {
      const wrap = document.createElement('div');
      wrap.className = 'control-item';
      const head = document.createElement('div');
      head.className = 'control-head';
      const lbl = document.createElement('label');
      lbl.htmlFor = `rng-${f.key}`;
      lbl.textContent = f.label;
      const tag = document.createElement('small');
      tag.textContent = f.env;
      head.append(lbl, tag);

      const row = document.createElement('div');
      row.className = 'control-row';
      const rng = document.createElement('input');
      rng.type = 'range';
      rng.id = `rng-${f.key}`;
      rng.min = String(f.min);
      rng.max = String(f.max);
      rng.step = String(f.step);

      const num = document.createElement('input');
      num.type = 'number';
      num.id = `num-${f.key}`;
      num.step = String(f.step);
      num.setAttribute('aria-label', `${f.label} value`);

      const onVal = raw => {
        const v = Number(raw);
        if (!Number.isFinite(v)) return;
        draftElo[f.key] = v;
        rng.value = String(Math.min(f.max, Math.max(f.min, v)));
        num.value = String(v);
        syncSliderVisual(rng);
        updateWeightBar();
        syncSummaryEnvInputs();
      };
      rng.addEventListener('input', () => onVal(rng.value));
      num.addEventListener('input', () => onVal(num.value));

      row.append(rng, num);
      wrap.append(head, row);
      host.appendChild(wrap);
    }

    if (containerId === 'controls-filters') {
      const label = document.createElement('label');
      label.className = 'check-row';
      const chk = document.createElement('input');
      chk.type = 'checkbox';
      chk.id = 'chk-skipModdedRules';
      chk.addEventListener('change', () => { draftElo.skipModdedRules = chk.checked; });
      label.append(chk, 'Skip modded-rules games (ELO_SKIP_MODDED_RULES)');
      host.appendChild(label);
    }
  }

  function syncEloInputsFromDraft() {
    for (const f of ALL_NUMERIC) {
      const rng = document.getElementById(`rng-${f.key}`);
      const num = document.getElementById(`num-${f.key}`);
      const val = Number(draftElo[f.key]);
      if (rng) { rng.value = String(Math.min(f.max, Math.max(f.min, val))); syncSliderVisual(rng); }
      if (num) num.value = String(val);
    }
    const chk = document.getElementById('chk-skipModdedRules');
    if (chk) chk.checked = Boolean(draftElo.skipModdedRules);
    updateWeightBar();
    syncSummaryEnvInputs();
  }

  function syncSummaryEnvInputs() {
    if (!draftElo) return;
    const set = (id, v) => { const el = document.getElementById(id); if (el && v !== undefined) el.value = String(v); };
    set('env-ELO_VERSION', draftElo.eloVersion);
    set('env-MIN_CLAN_PLAYERS', draftElo.minClanPlayers);
    set('env-CLAN_ACTIVE_DAYS', draftElo.clanActiveDays);
  }

  function populateEnvInputs(values) {
    for (const [k, v] of Object.entries(values)) {
      const el = document.getElementById(`env-${k}`);
      if (el) el.value = v;
    }
    const sec = state.secretStatus || {};
    const line = document.getElementById('secret-status-line');
    if (line) {
      if (!sec.adminPasswordSet) line.textContent = 'Password status: unset (/admin login disabled until set)';
      else if (sec.adminPasswordMode === 'sha256') line.textContent = 'Password status: configured (ADMIN_PASSWORD_SHA256)';
      else line.textContent = 'Password status: configured (plaintext ADMIN_PASSWORD — consider hashing)';
    }
  }

  function collectEnvPayload() {
    const form = document.getElementById('env-form');
    const values = {};
    for (const el of form.querySelectorAll('[name]')) {
      values[el.name] = el.value;
    }
    // Sync all Elo fields from draftElo into env payload.
    const map = {
      ELO_VERSION: draftElo.eloVersion,
      ELO_MIN_TEAM_SIZE: draftElo.minTeamSize,
      ELO_MIN_DURATION_SECS: draftElo.minDurationSecs,
      ELO_SKIP_MODDED_RULES: draftElo.skipModdedRules,
      ELO_WEIGHT_COMBAT: draftElo.weightCombat,
      ELO_WEIGHT_CONQUESTS: draftElo.weightConquests,
      ELO_WEIGHT_TERRITORY: draftElo.weightTerritory,
      ELO_WEIGHT_ECONOMY: draftElo.weightEconomy,
      ELO_WEIGHT_ASSETS: draftElo.weightAssets,
      ELO_MAX_STAT_RATIO: draftElo.maxStatRatio,
      ELO_EARLY_DEATH_THRESHOLD_PCT: draftElo.earlyDeathThresholdPct,
      ELO_EARLY_DEATH_MULTIPLIER: draftElo.earlyDeathMultiplier,
      ELO_BETRAYAL_PENALTY_PER: draftElo.betrayalPenaltyPer,
      ELO_BETRAYAL_PENALTY_CAP: draftElo.betrayalPenaltyCap,
      ELO_DUEL_EXPONENT: draftElo.duelExponent,
      ELO_INITIAL_RATING: draftElo.initialRating,
      ELO_INITIAL_RD: draftElo.initialRd,
      ELO_MIN_RATING: draftElo.minRating,
      ELO_PLACEMENT_GAMES: draftElo.placementGames,
      ELO_K_PLACEMENT: draftElo.kPlacement,
      ELO_K_NORMAL: draftElo.kNormal,
      MIN_CLAN_PLAYERS: draftElo.minClanPlayers,
      CLAN_ACTIVE_DAYS: draftElo.clanActiveDays,
    };
    for (const [k, v] of Object.entries(map)) values[k] = String(v);
    return {
      values,
      newAdminPassword: document.getElementById('new-admin-pw')?.value || null,
      newAdminPasswordSha256: document.getElementById('new-admin-sha')?.value || null,
      clearAdminPassword: Boolean(document.getElementById('clear-admin-pw')?.checked),
    };
  }

  function fmtSigned(v, dec = 2) {
    const n = Number(v) || 0;
    const s = n.toFixed(dec);
    return n > 0 ? `+${s}` : s;
  }

  function fmtRankShift(shift) {
    if (shift === null || shift === undefined) return { text: 'NEW', cls: 'pos' };
    if (shift > 0) return { text: `▲${shift}`, cls: 'pos' };
    if (shift < 0) return { text: `▼${Math.abs(shift)}`, cls: 'neg' };
    return { text: '—', cls: 'muted' };
  }

  function td(text, cls = '') {
    const cell = document.createElement('td');
    cell.textContent = text;
    if (cls) cell.className = cls;
    return cell;
  }

  function renderDiffView() {
    if (!lastDiff) return;
    const b = lastDiff.baseline;
    const c = lastDiff.candidate;
    document.getElementById('sim-timing').textContent = `Simulated ${c.totalMatches} matches in ${lastDiff.elapsedMs} ms (read-only)`;
    document.getElementById('kpi-rated').textContent = String(c.ratedMatches);
    document.getElementById('kpi-rated-diff').textContent = `${fmtSigned(c.ratedMatches - b.ratedMatches, 0)} vs base`;
    document.getElementById('kpi-unrated').textContent = String(c.unratedMatches);
    document.getElementById('kpi-unrated-diff').textContent = `${fmtSigned(c.unratedMatches - b.unratedMatches, 0)} vs base`;
    document.getElementById('kpi-mean').textContent = `${c.meanRating} / ${c.medianRating}`;
    document.getElementById('kpi-max').textContent = `range ${c.minRating}–${c.maxRating}`;
    document.getElementById('kpi-clans').textContent = String(c.rankedClansCount);
    document.getElementById('kpi-clans-diff').textContent = `${fmtSigned(c.rankedClansCount - b.rankedClansCount, 0)} vs base`;
    document.getElementById('kpi-tiers').textContent = `${c.tiers.s} / ${c.tiers.a} / ${c.tiers.b} / ${c.tiers.c}`;
    document.getElementById('kpi-stddev').textContent = `σ = ${c.stdDev} (base ${b.stdDev})`;

    const showClans = activeSubtab === 'clans';
    document.getElementById('subpane-players').hidden = showClans;
    document.getElementById('subpane-clans').hidden = !showClans;

    if (showClans) {
      const tb = document.getElementById('tbody-clan-diff');
      tb.replaceChildren();
      if (!lastDiff.topClans.length) {
        const tr = document.createElement('tr');
        const c0 = td('No clans meet MIN_CLAN_PLAYERS with this config.', 'muted center');
        c0.colSpan = 7;
        tr.appendChild(c0);
        tb.appendChild(tr);
        return;
      }
      for (const row of lastDiff.topClans) {
        const tr = document.createElement('tr');
        const sh = fmtRankShift(row.rankChange);
        const dc = row.ratingDiff > 0 ? 'num pos' : row.ratingDiff < 0 ? 'num neg' : 'num muted';
        tr.append(
          td(`#${row.candidateRank ?? '—'}`, 'mono'),
          td(sh.text, `mono ${sh.cls}`),
          td(row.tag, 'mono'),
          td(row.baselineAvg !== null ? row.baselineAvg.toFixed(2) : '—', 'num muted'),
          td(row.candidateAvg !== null ? row.candidateAvg.toFixed(2) : '—', 'num'),
          td(fmtSigned(row.ratingDiff), dc),
          td(`${row.candidateActive} (was ${row.baselineActive})`, 'num'),
        );
        tb.appendChild(tr);
      }
      return;
    }

    const rows = activeSubtab === 'climbers'
      ? lastDiff.climbers
      : activeSubtab === 'fallers'
        ? lastDiff.fallers
        : lastDiff.topPlayers;
    const tb = document.getElementById('tbody-player-diff');
    tb.replaceChildren();
    if (!rows.length) {
      const tr = document.createElement('tr');
      const c0 = td('No rating differences in this slice (try tweaking a parameter and re-running).', 'muted center');
      c0.colSpan = 8;
      tr.appendChild(c0);
      tb.appendChild(tr);
      return;
    }
    for (const row of rows) {
      const tr = document.createElement('tr');
      const sh = fmtRankShift(row.rankChange);
      const dc = row.ratingDiff > 0 ? 'num pos' : row.ratingDiff < 0 ? 'num neg' : 'num muted';
      tr.append(
        td(`#${row.candidateRank ?? '—'}`, 'mono'),
        td(sh.text, `mono ${sh.cls}`),
        td(row.handle),
        td(row.clanTag || '—', 'muted mono'),
        td(row.baselineRating !== null ? row.baselineRating.toFixed(2) : '—', 'num muted'),
        td(row.candidateRating !== null ? row.candidateRating.toFixed(2) : '—', 'num'),
        td(fmtSigned(row.ratingDiff), dc),
        td(String(row.gamesPlayed), 'num'),
      );
      tb.appendChild(tr);
    }
  }

  function renderMatchOptions(matches) {
    const sel = document.getElementById('match-select');
    if (!sel) return;
    sel.replaceChildren();
    for (const m of matches) {
      const opt = document.createElement('option');
      opt.value = m.externalId;
      const win = m.humansWon ? 'W' : 'L';
      opt.textContent = `${m.externalId} · ${m.map} (${m.difficulty}) · ${m.numPlayers}p · ${win}`;
      sel.appendChild(opt);
    }
  }

  async function runDryRunReplay() {
    const btn = document.getElementById('btn-run-sim');
    btn.disabled = true;
    try {
      lastDiff = await apiFetch('/tuner/api/simulate/replay', {
        method: 'POST',
        body: JSON.stringify({ elo: draftElo }),
      });
      renderDiffView();
      setStatus(`Dry-run replay finished in ${lastDiff.elapsedMs} ms (${lastDiff.candidate.ratedMatches} rated matches). Database untouched.`, 'success');
    } catch (err) {
      setStatus(err.message, 'error');
    } finally {
      btn.disabled = false;
    }
  }

  async function runSingleMatchCompare() {
    const matchId = document.getElementById('match-select')?.value;
    if (!matchId) { setStatus('No match selected.', 'error'); return; }
    try {
      const cmp = await apiFetch('/tuner/api/simulate/match', {
        method: 'POST',
        body: JSON.stringify({ matchId, elo: draftElo }),
      });
      document.getElementById('match-meta').textContent =
        `${cmp.externalId} · ${cmp.map} (${cmp.difficulty}) · ${cmp.durationSecs}s · ${cmp.humansWon ? 'Humans Won' : 'Nations Won'} · Base: ${cmp.baselineRated ? cmp.baselineSwing : 'Unrated'} → New: ${cmp.candidateRated ? cmp.candidateSwing : 'Unrated'} (${cmp.elapsedMs} ms)`;
      const tb = document.getElementById('tbody-match-diff');
      tb.replaceChildren();
      for (const p of cmp.players) {
        const tr = document.createElement('tr');
        const diffCls = p.deltaDiff > 0 ? 'num pos' : p.deltaDiff < 0 ? 'num neg' : 'num muted';
        tr.append(
          td(p.handle),
          td(p.clanTag || '—', 'muted mono'),
          td(p.active ? (p.won ? 'Active (W)' : 'Active (L)') : 'AFK/Unrated', 'muted'),
          td(p.baselineScore !== null ? p.baselineScore.toFixed(3) : '—', 'num muted'),
          td(p.candidateScore !== null ? p.candidateScore.toFixed(3) : '—', 'num'),
          td(fmtSigned(p.baselineDelta), 'num muted'),
          td(fmtSigned(p.candidateDelta), p.candidateDelta > 0 ? 'num pos' : p.candidateDelta < 0 ? 'num neg' : 'num muted'),
          td(fmtSigned(p.deltaDiff), diffCls),
          td(p.candidateAfter.toFixed(2), 'num'),
        );
        tb.appendChild(tr);
      }
      setStatus(`Compared match ${cmp.externalId} in ${cmp.elapsedMs} ms.`, 'success');
    } catch (err) {
      setStatus(err.message, 'error');
    }
  }

  async function refreshEnvPreview() {
    try {
      const data = await apiFetch('/tuner/api/env/preview', {
        method: 'POST',
        body: JSON.stringify(collectEnvPayload()),
      });
      document.getElementById('env-diff-pre').textContent = data.diff;
      document.getElementById('vm-snippet-pre').textContent = data.vmSnippet;
    } catch (err) {
      setStatus(err.message, 'error');
    }
  }

  function applyPreset(name) {
    const def = clone(state.defaultElo);
    if (name === 'current') draftElo = clone(state.baselineElo);
    else if (name === 'default') draftElo = def;
    else if (name === 'combat') draftElo = Object.assign(def, { weightCombat: 0.45, weightConquests: 0.30, weightTerritory: 0.10, weightEconomy: 0.08, weightAssets: 0.07 });
    else if (name === 'fast') draftElo = Object.assign(def, { placementGames: 8, kPlacement: 48, kNormal: 28, duelExponent: 2.2 });
    else if (name === 'strict') draftElo = Object.assign(def, { minTeamSize: 8, minDurationSecs: 300, earlyDeathThresholdPct: 0.35, earlyDeathMultiplier: 0.78 });
    syncEloInputsFromDraft();
    setStatus(`Loaded "${name}" preset into tuner draft.`, 'info');
  }

  function renderTunnelStatus(t) {
    if (!t) return;
    const active = Boolean(t.active);
    document.getElementById('tunnel-status-val').textContent = active ? 'Active' : 'Offline';
    document.getElementById('tunnel-mode-val').textContent = active
      ? (t.mode === 'named' ? 'Named Cloudflare Tunnel' : 'Quick Tunnel (trycloudflare.com)')
      : (t.lastError ? `Error: ${t.lastError}` : 'Localhost only');
    document.getElementById('tunnel-url-val').textContent = t.publicUrl || (active ? 'Waiting for Cloudflare URL...' : '—');
    document.getElementById('tunnel-sessions-val').textContent = String(t.activeSessions ?? 0);
    document.getElementById('tunnel-perm-val').textContent = active
      ? (t.allowContributorEdit ? 'Contributors can save .env & replay' : 'Read-only formula simulation')
      : '—';
    document.getElementById('btn-copy-tunnel-url').hidden = !t.publicUrl;
    document.getElementById('btn-tunnel-stop').hidden = !active;
    document.getElementById('btn-tunnel-revoke').hidden = !active;
  }

  function applyRoleUi() {
    const badge = document.getElementById('role-badge');
    if (role === 'contributor') {
      if (badge) badge.textContent = canEdit ? 'CONTRIBUTOR · EDIT' : 'CONTRIBUTOR · READ-ONLY';
      document.getElementById('btn-logout').hidden = false;
      document.getElementById('tab-tunnel')?.setAttribute('hidden', '');
      document.querySelectorAll('.host-only-fieldset').forEach(fs => { fs.hidden = true; });
      if (!canEdit) {
        document.getElementById('btn-open-apply')?.setAttribute('hidden', '');
        const saveBtn = document.querySelector('#env-form button[type="submit"]');
        if (saveBtn) saveBtn.hidden = true;
      }
    }
  }

  async function boot() {
    applyRoleUi();
    buildControlGroup('controls-weights', WEIGHT_FIELDS);
    buildControlGroup('controls-filters', FILTER_FIELDS);
    buildControlGroup('controls-penalties', PENALTY_FIELDS);
    buildControlGroup('controls-ratings', RATING_FIELDS);

    // Tabs
    document.querySelectorAll('.tab').forEach(btn => {
      btn.addEventListener('click', () => {
        const target = btn.dataset.tab;
        document.querySelectorAll('.tab').forEach(b => {
          const on = b === btn;
          b.classList.toggle('active', on);
          b.setAttribute('aria-selected', String(on));
        });
        document.querySelectorAll('.pane').forEach(p => { p.hidden = p.id !== `pane-${target}`; });
        if (target === 'env' || target === 'deploy') refreshEnvPreview();
      });
    });

    document.querySelectorAll('.subtab').forEach(btn => {
      btn.addEventListener('click', () => {
        activeSubtab = btn.dataset.subtab;
        document.querySelectorAll('.subtab').forEach(b => b.classList.toggle('active', b === btn));
        renderDiffView();
      });
    });

    document.querySelectorAll('[data-preset]').forEach(btn => {
      btn.addEventListener('click', () => applyPreset(btn.dataset.preset));
    });

    document.getElementById('btn-run-sim').addEventListener('click', runDryRunReplay);
    document.getElementById('btn-sim-match').addEventListener('click', runSingleMatchCompare);
    document.getElementById('btn-env-preview').addEventListener('click', refreshEnvPreview);
    document.getElementById('btn-env-reset').addEventListener('click', () => {
      draftElo = clone(state.baselineElo);
      syncEloInputsFromDraft();
      populateEnvInputs(state.values);
      refreshEnvPreview();
    });
    document.getElementById('btn-env-defaults').addEventListener('click', () => {
      draftElo = clone(state.defaultElo);
      syncEloInputsFromDraft();
      populateEnvInputs(state.defaults);
      refreshEnvPreview();
    });

    document.getElementById('env-ELO_VERSION')?.addEventListener('input', e => { draftElo.eloVersion = e.target.value; });
    document.getElementById('env-MIN_CLAN_PLAYERS')?.addEventListener('input', e => { const v = Number(e.target.value); if (Number.isFinite(v)) { draftElo.minClanPlayers = v; syncEloInputsFromDraft(); } });
    document.getElementById('env-CLAN_ACTIVE_DAYS')?.addEventListener('input', e => { const v = Number(e.target.value); if (Number.isFinite(v)) { draftElo.clanActiveDays = v; syncEloInputsFromDraft(); } });

    document.getElementById('btn-toggle-pw').addEventListener('click', e => {
      const inp = document.getElementById('new-admin-pw');
      const show = inp.type === 'password';
      inp.type = show ? 'text' : 'password';
      e.currentTarget.setAttribute('aria-pressed', String(show));
      e.currentTarget.textContent = show ? 'Hide' : 'Show';
    });

    document.getElementById('btn-hash-pw').addEventListener('click', async () => {
      const password = document.getElementById('new-admin-pw').value;
      try {
        const data = await apiFetch('/tuner/api/hash-password', { method: 'POST', body: JSON.stringify({ password }) });
        document.getElementById('new-admin-sha').value = data.sha256;
        setStatus('Generated SHA-256 hash. Click "Save .env" to write ADMIN_PASSWORD_SHA256.', 'success');
        refreshEnvPreview();
      } catch (err) { setStatus(err.message, 'error'); }
    });

    document.getElementById('env-form').addEventListener('submit', async e => {
      e.preventDefault();
      try {
        const res = await apiFetch('/tuner/api/env/save', { method: 'POST', body: JSON.stringify(collectEnvPayload()) });
        state.values = res.values;
        state.secretStatus = res.secretStatus;
        state.baselineElo = res.baselineElo;
        document.getElementById('new-admin-pw').value = '';
        document.getElementById('new-admin-sha').value = '';
        document.getElementById('clear-admin-pw').checked = false;
        populateEnvInputs(state.values);
        document.getElementById('env-diff-pre').textContent = res.diff;
        setStatus(`Saved .env${res.backupPath ? ` (backup: ${res.backupPath})` : ''}. Restart the main server to apply server/poller changes.`, 'success');
      } catch (err) { setStatus(err.message, 'error'); }
    });

    document.getElementById('match-search-form').addEventListener('submit', async e => {
      e.preventDefault();
      const q = document.getElementById('match-search').value.trim();
      try {
        const data = await apiFetch(`/tuner/api/state?q=${encodeURIComponent(q)}`);
        renderMatchOptions(data.matches);
        setStatus(`Showing ${data.matches.length} matching games.`, 'info');
      } catch (err) { setStatus(err.message, 'error'); }
    });

    document.getElementById('btn-copy-vm').addEventListener('click', async () => {
      try {
        await navigator.clipboard.writeText(document.getElementById('vm-snippet-pre').textContent);
        setStatus('Copied VM .env snippet to clipboard.', 'success');
      } catch {
        setStatus('Clipboard blocked — select and copy manually.', 'error');
      }
    });

    const dialog = document.getElementById('confirm-replay-dialog');
    document.getElementById('btn-open-apply').addEventListener('click', () => {
      if (typeof dialog.showModal === 'function') dialog.showModal();
    });
    dialog.addEventListener('close', async () => {
      const choice = dialog.returnValue;
      dialog.returnValue = '';
      if (choice !== 'confirm') return;
      try {
        const envPayload = collectEnvPayload();
        const res = await apiFetch('/tuner/api/replay/apply', {
          method: 'POST',
          body: JSON.stringify({ confirm: true, elo: draftElo, envValues: envPayload.values }),
        });
        state.values = res.values;
        state.baselineElo = res.baselineElo;
        populateEnvInputs(state.values);
        setStatus(`Replayed ${res.summary.ratedMatches}/${res.summary.totalMatches} matches (${res.summary.players} players) in ${res.elapsedMs} ms.${res.dbBackup ? ` DB backup: ${res.dbBackup}` : ''}`, 'success');
      } catch (err) { setStatus(err.message, 'error'); }
    });

    document.getElementById('btn-logout')?.addEventListener('click', async () => {
      try {
        await apiFetch('/tuner/api/logout', { method: 'POST' });
        window.location.reload();
      } catch (err) { setStatus(err.message, 'error'); }
    });

    document.getElementById('btn-toggle-tunnel-pw')?.addEventListener('click', e => {
      const inp = document.getElementById('tunnel-pw');
      const show = inp.type === 'password';
      inp.type = show ? 'text' : 'password';
      e.currentTarget.setAttribute('aria-pressed', String(show));
      e.currentTarget.textContent = show ? 'Hide' : 'Show';
    });

    document.getElementById('tunnel-form')?.addEventListener('submit', async e => {
      e.preventDefault();
      const btn = document.getElementById('btn-tunnel-start');
      btn.disabled = true;
      try {
        const res = await apiFetch('/tuner/api/tunnel/start', {
          method: 'POST',
          body: JSON.stringify({
            password: document.getElementById('tunnel-pw').value,
            allowContributorEdit: Boolean(document.getElementById('tunnel-allow-edit').checked),
            tunnelToken: document.getElementById('tunnel-token').value || null,
            tunnelHostname: document.getElementById('tunnel-hostname').value || null,
          }),
        });
        renderTunnelStatus(res);
        setStatus(res.publicUrl ? `Cloudflare Tunnel active at ${res.publicUrl}` : 'Cloudflare Tunnel started — waiting for URL...', 'success');
      } catch (err) {
        setStatus(err.message, 'error');
      } finally {
        btn.disabled = false;
      }
    });

    document.getElementById('btn-tunnel-stop')?.addEventListener('click', async () => {
      try {
        const res = await apiFetch('/tuner/api/tunnel/stop', { method: 'POST' });
        renderTunnelStatus(res);
        setStatus('Cloudflare Tunnel stopped and all contributor sessions revoked.', 'info');
      } catch (err) { setStatus(err.message, 'error'); }
    });

    document.getElementById('btn-tunnel-revoke')?.addEventListener('click', async () => {
      try {
        const res = await apiFetch('/tuner/api/tunnel/revoke', { method: 'POST' });
        renderTunnelStatus(res.tunnel);
        setStatus(`Revoked ${res.revoked} contributor session(s).`, 'info');
      } catch (err) { setStatus(err.message, 'error'); }
    });

    document.getElementById('btn-copy-tunnel-url')?.addEventListener('click', async () => {
      const url = document.getElementById('tunnel-url-val')?.textContent || '';
      try {
        await navigator.clipboard.writeText(url);
        setStatus(`Copied ${url} to clipboard.`, 'success');
      } catch { setStatus('Clipboard blocked — copy URL manually.', 'error'); }
    });

    try {
      state = await apiFetch('/tuner/api/state');
      draftElo = clone(state.baselineElo);
      document.getElementById('meta-summary').textContent = `${state.totalMatches} matches · ${state.totalPlayers} players · ${state.rankedClans} ranked clans · ${state.dbPath}`;
      document.getElementById('env-path-hint').textContent = `Editing ${state.envPath} (${state.envExists ? 'exists' : 'will be created on save'}). Comments & unknown vars preserved.`;
      syncEloInputsFromDraft();
      populateEnvInputs(state.values);
      renderMatchOptions(state.matches);
      if (state.tunnel) renderTunnelStatus(state.tunnel);
    } catch (err) {
      setStatus(`Failed to load tuner state: ${err.message}`, 'error');
    }
  }

  document.addEventListener('DOMContentLoaded', boot);
})();
