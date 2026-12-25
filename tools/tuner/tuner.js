'use strict';

(() => {
  const token = document.querySelector('meta[name="tuner-token"]')?.content || '';
  const role = document.querySelector('meta[name="tuner-role"]')?.content || 'host';

  const WEIGHT_FIELDS = [
    { key: 'weightCombat', env: 'ELO_WEIGHT_COMBAT', label: 'Combat', min: 0, max: 1, step: 0.01, color: '#38bdf8' },
    { key: 'weightConquests', env: 'ELO_WEIGHT_CONQUESTS', label: 'Conquests', min: 0, max: 1, step: 0.01, color: '#f87171' },
    { key: 'weightTerritory', env: 'ELO_WEIGHT_TERRITORY', label: 'Territory', min: 0, max: 1, step: 0.01, color: '#34d399' },
    { key: 'weightEconomy', env: 'ELO_WEIGHT_ECONOMY', label: 'Economy', min: 0, max: 1, step: 0.01, color: '#fbbf24' },
    { key: 'weightAssets', env: 'ELO_WEIGHT_ASSETS', label: 'Assets', min: 0, max: 1, step: 0.01, color: '#a78bfa' },
  ];
  const FILTER_FIELDS = [
    { key: 'minTeamSize', env: 'ELO_MIN_TEAM_SIZE', label: 'Min Humans', min: 2, max: 30, step: 1 },
    { key: 'minDurationSecs', env: 'ELO_MIN_DURATION_SECS', label: 'Min Duration (s)', min: 0, max: 1800, step: 10 },
    { key: 'minClanPlayers', env: 'MIN_CLAN_PLAYERS', label: 'Min Clan Players', min: 1, max: 50, step: 1 },
    { key: 'clanActiveDays', env: 'CLAN_ACTIVE_DAYS', label: 'Clan Active Days', min: 0, max: 365, step: 1 },
  ];
  const PENALTY_FIELDS = [
    { key: 'maxStatRatio', env: 'ELO_MAX_STAT_RATIO', label: 'Max Stat Ratio', min: 1, max: 10, step: 0.1 },
    { key: 'duelExponent', env: 'ELO_DUEL_EXPONENT', label: 'Duel Exponent', min: 0.2, max: 5, step: 0.1 },
    { key: 'earlyDeathThresholdPct', env: 'ELO_EARLY_DEATH_THRESHOLD_PCT', label: 'Early-Death Pct', min: 0, max: 1, step: 0.01 },
    { key: 'earlyDeathMultiplier', env: 'ELO_EARLY_DEATH_MULTIPLIER', label: 'Early-Death Mult', min: 0.1, max: 1.5, step: 0.01 },
    { key: 'betrayalPenaltyPer', env: 'ELO_BETRAYAL_PENALTY_PER', label: 'Betrayal / Each', min: 0, max: 0.5, step: 0.01 },
    { key: 'betrayalPenaltyCap', env: 'ELO_BETRAYAL_PENALTY_CAP', label: 'Betrayal Cap', min: 0, max: 1, step: 0.01 },
  ];
  const RATING_FIELDS = [
    { key: 'initialRating', env: 'ELO_INITIAL_RATING', label: 'Initial Rating', min: 500, max: 2500, step: 50 },
    { key: 'initialRd', env: 'ELO_INITIAL_RD', label: 'Initial RD', min: 50, max: 600, step: 10 },
    { key: 'minRating', env: 'ELO_MIN_RATING', label: 'Rating Floor', min: 0, max: 1200, step: 25 },
    { key: 'placementGames', env: 'ELO_PLACEMENT_GAMES', label: 'Placement Games', min: 0, max: 100, step: 1 },
    { key: 'kPlacement', env: 'ELO_K_PLACEMENT', label: 'Placement K', min: 0, max: 140, step: 1 },
    { key: 'kNormal', env: 'ELO_K_NORMAL', label: 'Normal K', min: 0, max: 100, step: 1 },
  ];
  const ALL_NUM = [...WEIGHT_FIELDS, ...FILTER_FIELDS, ...PENALTY_FIELDS, ...RATING_FIELDS];
  const REMOTE_ENV_KEYS = [
    'INGEST_ENABLED', 'INGEST_MAX_REQ_PER_10S', 'INGEST_CONCURRENCY', 'INGEST_LIVE_POLL_SECS',
    'OPENFRONT_API_BASE', 'RUST_LOG', 'ADMIN_USERNAME', 'ADMIN_SESSION_TTL_SECS',
    'ADMIN_COOKIE_SECURE', 'ELO_VERSION', 'MIN_CLAN_PLAYERS', 'CLAN_ACTIVE_DAYS',
  ];

  let state = null;
  let draftElo = null;
  let lastDiff = null;
  let activeSubtab = 'top-players';
  let pendingOp = null;

  const clone = v => JSON.parse(JSON.stringify(v));

  function toast(msg, tone = 'info') {
    const stack = document.getElementById('toast-stack');
    if (!stack) return;
    const el = document.createElement('div');
    el.className = `toast ${tone}`;
    el.textContent = msg;
    stack.appendChild(el);
    setTimeout(() => el.remove(), 4500);
  }

  async function api(url, opts = {}) {
    const headers = Object.assign({ 'X-Tuner-Token': token, Accept: 'application/json' }, opts.headers || {});
    if (opts.body && !headers['Content-Type']) headers['Content-Type'] = 'application/json';
    const res = await fetch(url, Object.assign({}, opts, { headers }));
    const data = await res.json().catch(() => null);
    if (!res.ok) throw new Error((data && data.error) || `HTTP ${res.status}`);
    return data;
  }

  function renderDiff(id, text) {
    const host = document.getElementById(id);
    if (!host) return;
    host.replaceChildren();
    for (const line of String(text || 'No changes.').split('\n')) {
      const d = document.createElement('div');
      d.className = line.startsWith('+ ') ? 'diff-line diff-add' : line.startsWith('- ') ? 'diff-line diff-del' : 'diff-line diff-ctx';
      d.textContent = line;
      host.appendChild(d);
    }
  }

  function syncSlider(rng) {
    rng.style.setProperty('--attr-min', rng.min || 0);
    rng.style.setProperty('--attr-max', rng.max || 100);
    rng.style.setProperty('--control-value', rng.value);
  }

  function updateWeightBar() {
    const bar = document.getElementById('weight-bar');
    const legend = document.getElementById('weight-legend');
    if (!bar || !legend || !draftElo) return;
    const sum = WEIGHT_FIELDS.reduce((a, f) => a + Math.max(0, Number(draftElo[f.key]) || 0), 0);
    bar.replaceChildren();
    legend.replaceChildren();
    for (const f of WEIGHT_FIELDS) {
      const pct = sum > 0 ? (Math.max(0, Number(draftElo[f.key]) || 0) / sum) * 100 : 0;
      const seg = document.createElement('div');
      seg.className = 'weight-seg';
      seg.style.width = `${pct.toFixed(2)}%`;
      seg.style.background = f.color;
      bar.appendChild(seg);
      const item = document.createElement('span');
      const dot = document.createElement('span');
      dot.className = 'weight-dot';
      dot.style.background = f.color;
      item.append(dot, `${f.label} ${pct.toFixed(0)}%`);
      legend.appendChild(item);
    }
  }

  function buildControls(id, fields) {
    const host = document.getElementById(id);
    if (!host) return;
    host.replaceChildren();
    for (const f of fields) {
      const wrap = document.createElement('div');
      wrap.className = 'ctrl-item';
      const head = document.createElement('div');
      head.className = 'ctrl-head';
      const lbl = document.createElement('span');
      lbl.textContent = f.label;
      const tag = document.createElement('small');
      tag.textContent = f.env;
      head.append(lbl, tag);

      const row = document.createElement('div');
      row.className = 'ctrl-row';
      const rng = document.createElement('input');
      rng.type = 'range';
      rng.id = `rng-${f.key}`;
      rng.min = String(f.min);
      rng.max = String(f.max);
      rng.step = String(f.step);
      rng.setAttribute('aria-label', f.label);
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
        syncSlider(rng);
        updateWeightBar();
        syncOracleEloFields();
      };
      rng.addEventListener('input', () => onVal(rng.value));
      num.addEventListener('input', () => onVal(num.value));
      row.append(rng, num);
      wrap.append(head, row);
      host.appendChild(wrap);
    }
    if (id === 'controls-filters') {
      const lbl = document.createElement('label');
      lbl.className = 'check-row';
      const chk = document.createElement('input');
      chk.type = 'checkbox';
      chk.id = 'chk-skipModdedRules';
      chk.addEventListener('change', () => { draftElo.skipModdedRules = chk.checked; });
      lbl.append(chk, 'Skip modded rules (ELO_SKIP_MODDED_RULES)');
      host.appendChild(lbl);
    }
  }

  function syncEloInputs() {
    for (const f of ALL_NUM) {
      const rng = document.getElementById(`rng-${f.key}`);
      const num = document.getElementById(`num-${f.key}`);
      const v = Number(draftElo[f.key]);
      if (rng) { rng.value = String(Math.min(f.max, Math.max(f.min, v))); syncSlider(rng); }
      if (num) num.value = String(v);
    }
    const chk = document.getElementById('chk-skipModdedRules');
    if (chk) chk.checked = Boolean(draftElo.skipModdedRules);
    updateWeightBar();
    syncOracleEloFields();
  }

  function syncOracleEloFields() {
    if (!draftElo) return;
    const set = (id, v) => { const el = document.getElementById(id); if (el && v !== undefined) el.value = String(v); };
    set('env-ELO_VERSION', draftElo.eloVersion);
    set('env-MIN_CLAN_PLAYERS', draftElo.minClanPlayers);
    set('env-CLAN_ACTIVE_DAYS', draftElo.clanActiveDays);
  }

  function populateOracleEnv(values) {
    for (const k of REMOTE_ENV_KEYS) {
      const el = document.getElementById(`env-${k}`);
      if (el && values[k] !== undefined) el.value = values[k];
    }
  }

  function collectOracleValues() {
    const out = {};
    for (const k of REMOTE_ENV_KEYS) {
      const el = document.getElementById(`env-${k}`);
      if (el) out[k] = el.value;
    }
    const eloMap = {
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
    for (const [k, v] of Object.entries(eloMap)) out[k] = String(v);
    return out;
  }

  function collectSsh() {
    return {
      host: document.getElementById('ssh-host')?.value.trim() || '',
      user: document.getElementById('ssh-user')?.value.trim() || '',
      port: Number(document.getElementById('ssh-port')?.value) || 22,
      keyPath: document.getElementById('ssh-key-path')?.value.trim() || '',
      remoteEnv: document.getElementById('ssh-remote-env')?.value.trim() || '/opt/hvn-elo/.env',
      service: document.getElementById('ssh-service')?.value.trim() || 'hvn-elo.service',
    };
  }

  function populateSsh(cfg) {
    if (!cfg) return;
    document.getElementById('ssh-host').value = cfg.host || '';
    document.getElementById('ssh-user').value = cfg.user || '';
    document.getElementById('ssh-port').value = String(cfg.port || 22);
    document.getElementById('ssh-key-path').value = cfg.keyPath || '';
    document.getElementById('ssh-remote-env').value = cfg.remoteEnv || '/opt/hvn-elo/.env';
    document.getElementById('ssh-service').value = cfg.service || 'hvn-elo.service';
    document.getElementById('ssh-key-note').textContent = cfg.inlineKeySet
      ? 'DEPLOY_SSH_KEY found in local .env (used automatically if Key Path is blank).'
      : 'Set Key Path above or add DEPLOY_SSH_KEY to local .env.';
  }

  function fmtSigned(v, dec = 2) {
    const n = Number(v) || 0;
    const s = n.toFixed(dec);
    return n > 0 ? `+${s}` : s;
  }
  function td(text, cls = '') {
    const c = document.createElement('td');
    c.textContent = text;
    if (cls) c.className = cls;
    return c;
  }
  function fmtShift(s) {
    if (s === null || s === undefined) return ['NEW', 'pos'];
    if (s > 0) return [`▲${s}`, 'pos'];
    if (s < 0) return [`▼${Math.abs(s)}`, 'neg'];
    return ['—', 'muted'];
  }

  function renderDiffTables() {
    if (!lastDiff) return;
    const b = lastDiff.baseline;
    const c = lastDiff.candidate;
    document.getElementById('sim-timing').textContent = `${c.totalMatches} matches in ${lastDiff.elapsedMs} ms`;
    document.getElementById('kpi-rated').textContent = String(c.ratedMatches);
    document.getElementById('kpi-rated-diff').textContent = fmtSigned(c.ratedMatches - b.ratedMatches, 0);
    document.getElementById('kpi-unrated').textContent = String(c.unratedMatches);
    document.getElementById('kpi-unrated-diff').textContent = fmtSigned(c.unratedMatches - b.unratedMatches, 0);
    document.getElementById('kpi-mean').textContent = `${c.meanRating} / ${c.medianRating}`;
    document.getElementById('kpi-max').textContent = `${c.minRating}–${c.maxRating}`;
    document.getElementById('kpi-clans').textContent = String(c.rankedClansCount);
    document.getElementById('kpi-clans-diff').textContent = fmtSigned(c.rankedClansCount - b.rankedClansCount, 0);
    document.getElementById('kpi-tiers').textContent = `${c.tiers.s}/${c.tiers.a}/${c.tiers.b}/${c.tiers.c}`;
    document.getElementById('kpi-stddev').textContent = `σ ${c.stdDev}`;

    const q = (document.getElementById('diff-filter')?.value || '').trim().toLowerCase();
    const showClans = activeSubtab === 'clans';
    document.getElementById('subpane-players').hidden = showClans;
    document.getElementById('subpane-clans').hidden = !showClans;

    if (showClans) {
      const tb = document.getElementById('tbody-clan-diff');
      tb.replaceChildren();
      const rows = lastDiff.topClans.filter(r => !q || r.tag.toLowerCase().includes(q));
      for (const r of rows) {
        const tr = document.createElement('tr');
        const [st, sc] = fmtShift(r.rankChange);
        tr.append(
          td(`#${r.candidateRank ?? '—'}`, 'mono'),
          td(st, `mono ${sc}`),
          td(r.tag, 'mono'),
          td(r.baselineAvg !== null ? r.baselineAvg.toFixed(1) : '—', 'num muted'),
          td(r.candidateAvg !== null ? r.candidateAvg.toFixed(1) : '—', 'num'),
          td(fmtSigned(r.ratingDiff), r.ratingDiff > 0 ? 'num pos' : r.ratingDiff < 0 ? 'num neg' : 'num muted'),
          td(String(r.candidateActive), 'num'),
        );
        tb.appendChild(tr);
      }
      return;
    }

    const src = activeSubtab === 'climbers' ? lastDiff.climbers : activeSubtab === 'fallers' ? lastDiff.fallers : lastDiff.topPlayers;
    const rows = src.filter(r => !q || r.handle.toLowerCase().includes(q) || (r.clanTag && r.clanTag.toLowerCase().includes(q)));
    const tb = document.getElementById('tbody-player-diff');
    tb.replaceChildren();
    for (const r of rows) {
      const tr = document.createElement('tr');
      const [st, sc] = fmtShift(r.rankChange);
      tr.append(
        td(`#${r.candidateRank ?? '—'}`, 'mono'),
        td(st, `mono ${sc}`),
        td(r.handle),
        td(r.clanTag || '—', 'muted mono'),
        td(r.baselineRating !== null ? r.baselineRating.toFixed(1) : '—', 'num muted'),
        td(r.candidateRating !== null ? r.candidateRating.toFixed(1) : '—', 'num'),
        td(fmtSigned(r.ratingDiff), r.ratingDiff > 0 ? 'num pos' : r.ratingDiff < 0 ? 'num neg' : 'num muted'),
        td(String(r.gamesPlayed), 'num'),
      );
      tb.appendChild(tr);
    }
  }

  function renderMatchOptions(matches) {
    const sel = document.getElementById('match-select');
    if (!sel) return;
    sel.replaceChildren();
    for (const m of matches) {
      const o = document.createElement('option');
      o.value = m.externalId;
      o.textContent = `${m.externalId} · ${m.map} (${m.difficulty}) · ${m.numPlayers}p`;
      sel.appendChild(o);
    }
  }

  function renderTunnel(t) {
    if (!t) return;
    const on = Boolean(t.active);
    document.getElementById('tunnel-status-val').textContent = on ? 'Active' : 'Offline';
    document.getElementById('tunnel-mode-val').textContent = on ? t.mode : (t.lastError || 'off');
    document.getElementById('tunnel-url-val').textContent = t.publicUrl || '—';
    document.getElementById('tunnel-sessions-val').textContent = String(t.activeSessions ?? 0);
    document.getElementById('btn-copy-tunnel-url').hidden = !t.publicUrl;
    document.getElementById('btn-tunnel-stop').hidden = !on;
    document.getElementById('btn-tunnel-revoke').hidden = !on;
    document.getElementById('tunnel-dot')?.classList.toggle('online', on);
  }

  function switchTab(name) {
    document.querySelectorAll('.tab').forEach(b => {
      const on = b.dataset.tab === name;
      b.classList.toggle('active', on);
      b.setAttribute('aria-selected', String(on));
    });
    document.querySelectorAll('.pane').forEach(p => { p.hidden = p.id !== `pane-${name}`; });
  }

  async function runSim() {
    const btn = document.getElementById('btn-sim');
    btn.disabled = true;
    try {
      lastDiff = await api('/tuner/api/simulate/replay', { method: 'POST', body: JSON.stringify({ elo: draftElo }) });
      renderDiffTables();
      toast(`Simulated ${lastDiff.candidate.ratedMatches} rated matches (${lastDiff.elapsedMs} ms).`, 'success');
    } catch (e) { toast(e.message, 'error'); }
    finally { btn.disabled = false; }
  }

  async function boot() {
    if (role === 'contributor') {
      document.getElementById('role-badge').textContent = 'CONTRIBUTOR';
      document.getElementById('btn-logout').hidden = false;
      document.querySelectorAll('.host-only').forEach(el => { el.hidden = true; });
      switchTab('elo');
    } else {
      switchTab('oracle');
    }

    buildControls('controls-weights', WEIGHT_FIELDS);
    buildControls('controls-filters', FILTER_FIELDS);
    buildControls('controls-penalties', PENALTY_FIELDS);
    buildControls('controls-ratings', RATING_FIELDS);

    document.querySelectorAll('.tab').forEach(b => b.addEventListener('click', () => switchTab(b.dataset.tab)));
    document.querySelectorAll('.subtab').forEach(b => b.addEventListener('click', () => {
      activeSubtab = b.dataset.subtab;
      document.querySelectorAll('.subtab').forEach(x => x.classList.toggle('active', x === b));
      renderDiffTables();
    }));
    document.getElementById('diff-filter')?.addEventListener('input', renderDiffTables);
    document.getElementById('btn-sim').addEventListener('click', runSim);
    document.addEventListener('keydown', e => { if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') { e.preventDefault(); runSim(); } });

    document.querySelectorAll('[data-preset]').forEach(b => b.addEventListener('click', () => {
      const p = b.dataset.preset;
      const d = clone(state.defaultElo);
      if (p === 'current') draftElo = clone(state.baselineElo);
      else if (p === 'default') draftElo = d;
      else if (p === 'combat') draftElo = Object.assign(d, { weightCombat: 0.45, weightConquests: 0.30, weightTerritory: 0.10, weightEconomy: 0.08, weightAssets: 0.07 });
      else if (p === 'fast') draftElo = Object.assign(d, { placementGames: 8, kPlacement: 96, kNormal: 56, duelExponent: 2.2 });
      else if (p === 'strict') draftElo = Object.assign(d, { minTeamSize: 8, minDurationSecs: 300, earlyDeathThresholdPct: 0.35, earlyDeathMultiplier: 0.78 });
      syncEloInputs();
      toast(`Loaded ${p} preset.`, 'info');
    }));

    document.getElementById('env-ELO_VERSION')?.addEventListener('input', e => { draftElo.eloVersion = e.target.value; });
    document.getElementById('env-MIN_CLAN_PLAYERS')?.addEventListener('input', e => { const v = Number(e.target.value); if (Number.isFinite(v)) { draftElo.minClanPlayers = v; syncEloInputs(); } });
    document.getElementById('env-CLAN_ACTIVE_DAYS')?.addEventListener('input', e => { const v = Number(e.target.value); if (Number.isFinite(v)) { draftElo.clanActiveDays = v; syncEloInputs(); } });

    document.getElementById('btn-hash-pw')?.addEventListener('click', async () => {
      try {
        const res = await api('/tuner/api/hash-password', { method: 'POST', body: JSON.stringify({ password: document.getElementById('new-admin-pw').value }) });
        document.getElementById('new-admin-sha').value = res.sha256;
        toast('Hashed password to SHA-256. Click Push to Oracle to apply.', 'success');
      } catch (e) { toast(e.message, 'error'); }
    });

    document.getElementById('match-search-form')?.addEventListener('submit', async e => {
      e.preventDefault();
      try {
        const data = await api(`/tuner/api/state?q=${encodeURIComponent(document.getElementById('match-search').value.trim())}`);
        renderMatchOptions(data.matches);
      } catch (err) { toast(err.message, 'error'); }
    });

    document.getElementById('btn-sim-match')?.addEventListener('click', async () => {
      const matchId = document.getElementById('match-select')?.value;
      if (!matchId) return;
      try {
        const cmp = await api('/tuner/api/simulate/match', { method: 'POST', body: JSON.stringify({ matchId, elo: draftElo }) });
        document.getElementById('match-meta').textContent = `${cmp.externalId} · ${cmp.map} (${cmp.difficulty}) · ${cmp.durationSecs}s · Base ${cmp.baselineSwing} → New ${cmp.candidateSwing} (${cmp.elapsedMs} ms)`;
        const tb = document.getElementById('tbody-match-diff');
        tb.replaceChildren();
        for (const p of cmp.players) {
          const tr = document.createElement('tr');
          tr.append(
            td(p.handle),
            td(p.clanTag || '—', 'muted mono'),
            td(p.active ? (p.won ? 'W' : 'L') : 'AFK', 'muted'),
            td(p.baselineScore !== null ? p.baselineScore.toFixed(3) : '—', 'num muted'),
            td(p.candidateScore !== null ? p.candidateScore.toFixed(3) : '—', 'num'),
            td(fmtSigned(p.baselineDelta), 'num muted'),
            td(fmtSigned(p.candidateDelta), p.candidateDelta > 0 ? 'num pos' : p.candidateDelta < 0 ? 'num neg' : 'num muted'),
            td(fmtSigned(p.deltaDiff), p.deltaDiff > 0 ? 'num pos' : p.deltaDiff < 0 ? 'num neg' : 'num muted'),
            td(p.candidateAfter.toFixed(1), 'num'),
          );
          tb.appendChild(tr);
        }
      } catch (e) { toast(e.message, 'error'); }
    });

    // SSH & Oracle Ops
    document.getElementById('ssh-form')?.addEventListener('submit', async e => {
      e.preventDefault();
      try {
        const res = await api('/tuner/api/remote/config/save', { method: 'POST', body: JSON.stringify(collectSsh()) });
        populateSsh(res.ssh);
        toast('Saved SSH settings.', 'success');
      } catch (err) { toast(err.message, 'error'); }
    });

    document.getElementById('btn-ssh-test')?.addEventListener('click', async e => {
      const btn = e.currentTarget; btn.disabled = true;
      try {
        const res = await api('/tuner/api/remote/test', { method: 'POST', body: JSON.stringify({ ssh: collectSsh() }) });
        const i = res.info || {};
        document.getElementById('ssh-status').hidden = false;
        document.getElementById('vm-host').textContent = `${i.USER || '?'}@${i.HOST || '?'}`;
        document.getElementById('vm-arch').textContent = i.ARCH || '—';
        document.getElementById('vm-service').textContent = i.SERVICE || '?';
        document.getElementById('vm-disk').textContent = i.DISK || '—';
        let hl = i.HEALTH || 'unreachable';
        try { const h = JSON.parse(hl); hl = `${h.status} (${h.tracked_matches} matches)`; } catch {}
        document.getElementById('vm-health').textContent = hl;
        toast(`SSH OK (${res.elapsedMs} ms).`, 'success');
      } catch (err) { toast(err.message, 'error'); }
      finally { btn.disabled = false; }
    });

    document.getElementById('btn-pull')?.addEventListener('click', async e => {
      const btn = e.currentTarget; btn.disabled = true;
      try {
        const res = await api('/tuner/api/remote/env/pull', {
          method: 'POST',
          body: JSON.stringify({ ssh: collectSsh(), localValues: collectOracleValues() }),
        });
        if (res.remoteElo) { draftElo = clone(res.remoteElo); syncEloInputs(); }
        if (res.values) populateOracleEnv(res.values);
        const mode = res.secretStatus?.adminPasswordMode || 'unset';
        document.getElementById('remote-env-note').textContent = `Loaded ${res.remoteEnv} (${Object.keys(res.values || {}).length} keys, admin password: ${mode}).`;
        renderDiff('remote-diff', res.diffVsLocal || 'In sync with Oracle.');
        toast(`Pulled ${res.remoteEnv}.`, 'success');
      } catch (err) { toast(err.message, 'error'); }
      finally { btn.disabled = false; }
    });

    const dlg = document.getElementById('confirm-remote-dialog');
    const openConfirm = op => {
      pendingOp = op;
      document.getElementById('confirm-remote-title').textContent = op.title;
      document.getElementById('confirm-remote-desc').textContent = op.desc;
      document.getElementById('confirm-remote-extra').hidden = op.kind !== 'push';
      document.getElementById('confirm-remote-ok').textContent = op.ok || 'Confirm';
      if (typeof dlg.showModal === 'function') dlg.showModal();
    };

    const triggerPush = () => openConfirm({
      kind: 'push',
      title: 'Push to Oracle /opt/hvn-elo/.env?',
      desc: 'Backs up remote .env to .env.bak.<timestamp>, writes updated settings, and keeps remote DATABASE_URL and existing secrets.',
      ok: 'Push to Oracle',
    });
    document.getElementById('btn-push')?.addEventListener('click', triggerPush);
    document.getElementById('btn-push-top')?.addEventListener('click', triggerPush);

    document.querySelectorAll('[data-remote-action]').forEach(btn => btn.addEventListener('click', async () => {
      const action = btn.dataset.remoteAction;
      if (action === 'logs' || action === 'backup') {
        btn.disabled = true;
        try {
          const res = await api('/tuner/api/remote/action', { method: 'POST', body: JSON.stringify({ action, confirm: true, ssh: collectSsh() }) });
          document.getElementById('remote-console').textContent = res.output || '(done)';
          toast(`Remote ${action} done (${res.elapsedMs} ms).`, 'success');
        } catch (err) { toast(err.message, 'error'); }
        finally { btn.disabled = false; }
        return;
      }
      openConfirm({
        kind: 'action',
        action,
        title: action === 'replay' ? 'Backup & Replay Oracle DB?' : 'Restart Oracle Service?',
        desc: action === 'replay'
          ? 'Runs online SQLite backup, stops service, replays all Oracle matches using /opt/hvn-elo/.env, and starts service.'
          : 'Restarts hvn-elo.service on the Oracle VM.',
        ok: action === 'replay' ? 'Backup & Replay' : 'Restart',
      });
    }));

    dlg?.addEventListener('close', async () => {
      const choice = dlg.returnValue;
      dlg.returnValue = '';
      const op = pendingOp;
      pendingOp = null;
      if (choice !== 'confirm' || !op) return;
      try {
        if (op.kind === 'push') {
          const res = await api('/tuner/api/remote/env/push', {
            method: 'POST',
            body: JSON.stringify({
              confirm: true,
              values: collectOracleValues(),
              newAdminPasswordSha256: document.getElementById('new-admin-sha')?.value.trim() || null,
              restartService: Boolean(document.getElementById('remote-push-restart')?.checked),
              ssh: collectSsh(),
            }),
          });
          document.getElementById('new-admin-pw').value = '';
          document.getElementById('new-admin-sha').value = '';
          renderDiff('remote-diff', res.diff);
          document.getElementById('remote-console').textContent = res.output || 'Pushed.';
          toast('Pushed to Oracle /opt/hvn-elo/.env.', 'success');
        } else {
          toast(`Running ${op.action} on Oracle...`, 'info');
          const res = await api('/tuner/api/remote/action', { method: 'POST', body: JSON.stringify({ action: op.action, confirm: true, ssh: collectSsh() }) });
          document.getElementById('remote-console').textContent = res.output || '(done)';
          toast(`Oracle ${op.action} done (${res.elapsedMs} ms).`, 'success');
        }
      } catch (err) { toast(err.message, 'error'); }
    });

    // Tunnel
    document.getElementById('tunnel-form')?.addEventListener('submit', async e => {
      e.preventDefault();
      try {
        const res = await api('/tuner/api/tunnel/start', {
          method: 'POST',
          body: JSON.stringify({
            password: document.getElementById('tunnel-pw').value,
            allowContributorEdit: false,
            tunnelToken: document.getElementById('tunnel-token').value || null,
            tunnelHostname: document.getElementById('tunnel-hostname').value || null,
          }),
        });
        renderTunnel(res);
        toast(res.publicUrl ? `Tunnel live: ${res.publicUrl}` : 'Tunnel started.', 'success');
      } catch (err) { toast(err.message, 'error'); }
    });
    document.getElementById('btn-tunnel-stop')?.addEventListener('click', async () => {
      try { renderTunnel(await api('/tuner/api/tunnel/stop', { method: 'POST' })); toast('Tunnel stopped.', 'info'); }
      catch (err) { toast(err.message, 'error'); }
    });
    document.getElementById('btn-tunnel-revoke')?.addEventListener('click', async () => {
      try { const r = await api('/tuner/api/tunnel/revoke', { method: 'POST' }); renderTunnel(r.tunnel); toast(`Revoked ${r.revoked} session(s).`, 'info'); }
      catch (err) { toast(err.message, 'error'); }
    });
    document.getElementById('btn-copy-tunnel-url')?.addEventListener('click', async () => {
      try { await navigator.clipboard.writeText(document.getElementById('tunnel-url-val').textContent); toast('Copied URL.', 'success'); }
      catch { toast('Copy failed.', 'error'); }
    });
    document.getElementById('btn-logout')?.addEventListener('click', async () => {
      try { await api('/tuner/api/logout', { method: 'POST' }); window.location.reload(); }
      catch (err) { toast(err.message, 'error'); }
    });

    try {
      state = await api('/tuner/api/state');
      draftElo = clone(state.baselineElo);
      document.getElementById('db-meta').textContent = `${state.totalMatches} matches · ${state.totalPlayers} players`;
      syncEloInputs();
      populateOracleEnv(state.values);
      renderMatchOptions(state.matches);
      if (state.tunnel) renderTunnel(state.tunnel);
      if (role === 'host') populateSsh(await api('/tuner/api/remote/config'));
    } catch (err) { toast(err.message, 'error'); }
  }

  document.addEventListener('DOMContentLoaded', boot);
})();
