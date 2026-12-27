// Player accounts: sign-in, the /me page, the notification inbox, and what an account adds to
// player profiles. Loaded before ui.js so it catches its first events; helpers come from
// window.hvnUi. Everything stays hidden while the server has accounts turned off.
(() => {
  const root = document.getElementById('me-root');
  const accountBtn = document.getElementById('account-btn');
  const accountLabel = document.getElementById('account-btn-label');
  const inboxBtn = document.getElementById('inbox-btn');
  const inboxCount = document.getElementById('inbox-count');
  const inboxPopover = document.getElementById('inbox-popover');
  const inboxList = document.getElementById('inbox-list');

  const TABS = [
    ['overview', 'Overview'],
    ['following', 'Following'],
    ['profile', 'Profile'],
    ['settings', 'Settings']
  ];
  const ACCENTS = ['default', 'mint', 'blue', 'purple', 'gold', 'red', 'green'];
  const LINK_SITES = [
    ['', 'None'],
    ['youtube', 'YouTube'],
    ['twitch', 'Twitch'],
    ['github', 'GitHub'],
    ['x', 'X'],
    ['discord', 'Discord invite']
  ];
  const RARITY_LABELS = {
    common: 'Common',
    rare: 'Rare',
    epic: 'Epic',
    legendary: 'Legendary',
    mythic: 'Mythic'
  };
  const KINDS = [
    ['match', 'A match of yours is rated'],
    ['peak', 'You reach a new peak rating'],
    ['goal', 'You reach your goal'],
    ['achievement', 'You earn an achievement'],
    ['passed', 'A player you follow passes you']
  ];
  const KIND_ICONS = { match: 'swords', peak: 'trending_up', goal: 'flag', achievement: 'military_tech', passed: 'arrow_upward' };

  let me = { enabled: false, account: null, csrfToken: null };
  let meError = null;
  let ready = false;
  let dash = null;
  let dashError = null;
  let tab = 'overview';
  let chart = null;
  let onPage = false;
  let notice = null;
  let openedPlayer = null;

  const ui = () => window.hvnUi;
  const esc = value => ui().escapeHtml(value);

  function rarityKey(r) {
    return Object.prototype.hasOwnProperty.call(RARITY_LABELS, r) ? r : 'common';
  }

  function creatorBadgeHtml() {
    return '<span class="badge badge-creator" title="Creator of HvN Elo"><span class="material-symbols-outlined ach-badge-icon" aria-hidden="true">auto_awesome</span>Creator</span>';
  }

  function rarityBadgeHtml(b) {
    const rarity = rarityKey(b && b.rarity);
    return `<span class="badge ach-badge ach-rarity-${esc(rarity)}" title="${esc(b.title + (b.detail ? ' — ' + b.detail : ''))}"><span class="material-symbols-outlined ach-badge-icon" aria-hidden="true">${esc(b.icon || 'military_tech')}</span>${esc(b.title)}</span>`;
  }

  async function copyToClipboard(text, btn) {
    if (!text) return;
    if (btn && !btn.dataset.copyLabel) btn.dataset.copyLabel = btn.textContent;
    const orig = (btn && btn.dataset.copyLabel) || 'Copy';
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
      } else {
        const tmp = document.createElement('input');
        tmp.value = text;
        document.body.appendChild(tmp);
        tmp.select();
        document.execCommand('copy');
        document.body.removeChild(tmp);
      }
      if (btn) {
        btn.textContent = 'Copied!';
        clearTimeout(btn._copyTimer);
        btn._copyTimer = setTimeout(() => { btn.textContent = orig; }, 1600);
      }
    } catch (_) {
      if (btn) {
        btn.textContent = 'Copy failed';
        clearTimeout(btn._copyTimer);
        btn._copyTimer = setTimeout(() => { btn.textContent = orig; }, 1600);
      }
    }
  }

  async function api(method, path, body) {
    const res = await fetch(`/api/me${path}`, {
      method,
      credentials: 'same-origin',
      headers: {
        Accept: 'application/json',
        ...(body === undefined ? {} : { 'Content-Type': 'application/json' }),
        ...(method !== 'GET' && me.csrfToken ? { 'X-CSRF-Token': me.csrfToken } : {})
      },
      ...(body === undefined ? {} : { body: JSON.stringify(body) })
    });
    const data = await res.json().catch(() => null);
    if (!res.ok) {
      const err = new Error((data && data.error) || `Request failed (${res.status})`);
      err.status = res.status;
      // The session ended, for example because another device signed everything out.
      if (res.status === 401 && me.account) {
        me = { ...me, account: null, csrfToken: null };
        dash = null;
        renderHeader();
        renderPage();
      }
      throw err;
    }
    return data;
  }

  async function loadMe() {
    me = await api('GET', '');
    meError = null;
    renderHeader();
  }

  async function loadDashboard() {
    if (!me.account) return;
    try {
      dash = await api('GET', '/dashboard');
      dashError = null;
    } catch (err) {
      dashError = err.message;
    }
  }

  // Reload everything after a change and draw the page again.
  async function refresh() {
    await loadMe();
    if (onPage) await loadDashboard();
    renderPage();
  }

  // ── Header ──────────────────────────────────────────────────────
  function displayName() {
    const a = me.account;
    return (a.anonymous ? a.aliasName : a.name) || a.publicId;
  }

  function renderHeader() {
    const a = me.account;
    accountBtn.classList.toggle('hidden', !me.enabled);
    inboxBtn.classList.toggle('hidden', !a);
    if (!me.enabled) return;
    accountLabel.textContent = a ? displayName() : 'Sign in';
    accountBtn.setAttribute('aria-label', a ? `My account: ${displayName()}` : 'Sign in');
    const unread = a ? a.unread : 0;
    inboxCount.classList.toggle('hidden', !unread);
    inboxCount.textContent = unread > 9 ? '9+' : String(unread);
    inboxBtn.setAttribute('aria-label', unread ? `Notifications, ${unread} unread` : 'Notifications');
  }

  // ── Inbox ───────────────────────────────────────────────────────
  function notificationText(n) {
    switch (n.kind) {
      case 'match':
        return n.map
          ? `${n.won ? 'Won' : 'Lost'} on <strong>${esc(n.map)}</strong> (${esc(n.difficulty)}) ${ui().formatDelta(n.delta)}`
          : 'One of your matches was rated';
      case 'peak': return `New peak rating: <strong>${ui().formatRating(n.detail)}</strong>`;
      case 'goal': return `Goal reached: <strong>${ui().formatInt(n.detail)}</strong>`;
      case 'achievement': return `Achievement earned: <strong>${esc(n.detail)}</strong>`;
      case 'passed': return `<strong>${esc(n.playerName)}</strong> passed you`;
      default: return 'News about your account';
    }
  }

  async function openInbox() {
    inboxList.innerHTML = '<p class="panel-meta">Loading…</p>';
    try {
      const { items } = await api('GET', '/notifications');
      inboxList.innerHTML = items.length
        ? items.map(n => `
          <button type="button" class="inbox-item ${n.read ? '' : 'unread'}" ${n.gameId && n.map ? `data-open="match" data-id="${esc(n.gameId)}"` : n.playerId ? `data-open="player" data-id="${esc(n.playerId)}"` : 'data-route="/me"'}>
            <span class="material-symbols-outlined" aria-hidden="true">${KIND_ICONS[n.kind] || 'notifications'}</span>
            <span class="inbox-text">${notificationText(n)}<small>${ui().formatRelativeTime(n.createdAt)}</small></span>
          </button>`).join('')
        : '<p class="panel-meta">Nothing yet. You will see rated matches, new peaks and achievements here.</p>';
      if (items.some(n => !n.read)) {
        await api('POST', '/notifications/read');
        me.account.unread = 0;
        renderHeader();
      }
    } catch (err) {
      inboxList.innerHTML = `<p class="status-bar error">${esc(err.message)}</p>`;
    }
  }

  inboxPopover.addEventListener('toggle', event => {
    if (event.newState === 'open') openInbox();
  });
  inboxPopover.addEventListener('click', event => {
    if (event.target.closest('.inbox-item, [data-route]')) inboxPopover.hidePopover();
  });

  // ── Page ────────────────────────────────────────────────────────
  function header(title, meta, controls = '') {
    return `
      <div class="panel-header">
        <div class="panel-title-area">
          <h2><span class="material-symbols-outlined panel-icon" style="color:var(--accent-blue)" aria-hidden="true">account_circle</span> ${title}</h2>
          <div class="panel-meta">${meta}</div>
        </div>
        ${controls ? `<div class="panel-controls">${controls}</div>` : ''}
      </div>`;
  }

  function noticeHtml() {
    return notice ? `<div class="status-bar ${notice.type}" role="status">${esc(notice.text)}</div>` : '';
  }

  function renderPage() {
    if (!onPage || !ready) return;
    if (chart) { chart.destroy(); chart = null; }
    if (meError) {
      root.innerHTML = `${header('My Account', 'Your account could not be loaded')}
        <div class="status-bar error">${esc(meError)}</div>
        <button type="button" class="page-btn" data-me="retry">Try again</button>`;
    } else if (!me.enabled) {
      root.innerHTML = header('Accounts', 'Accounts are not available on this site yet');
    } else if (!me.account) {
      renderSignIn();
    } else {
      renderAccount();
    }
  }

  function renderSignIn() {
    const form = me.signInUrl
      ? `<p>Accounts live on the main site.</p>
         <a class="btn-hero btn-hero-primary" href="${esc(me.signInUrl)}">Sign in on ${esc(me.site)}</a>`
      : `<ol class="me-steps">
           <li>In OpenFront, open <strong>Account settings</strong>, then <strong>Link to a third-party site</strong>.</li>
           <li>Choose <strong>${esc(me.site)}</strong> and copy the token.</li>
           <li>Paste it here within 10 minutes. Each token works once.</li>
         </ol>
         <form id="me-sign-in" class="admin-form" novalidate>
           <div class="admin-field">
             <label for="me-token">OpenFront token</label>
             <textarea id="me-token" class="admin-textarea me-token" rows="3" autocomplete="off" autocapitalize="off" spellcheck="false" required></textarea>
           </div>
           <div id="me-sign-in-error" class="status-bar error hidden" role="alert"></div>
           <button type="submit" class="btn-hero btn-hero-primary">Sign in</button>
         </form>
         <p class="panel-meta">The token only tells us your public player ID. We never see your password or email. <a href="/legal" data-route="/legal" class="inline-link">What an account stores</a></p>`;
    root.innerHTML = `
      ${header('Sign in', 'Use your OpenFront account. No password or email needed.')}
      <div id="me-notice">${noticeHtml()}</div>
      <div class="legal-grid">
        <article class="legal-card sleek-card">
          <h3>Connect your OpenFront account</h3>
          ${form}
        </article>
        <article class="legal-card sleek-card">
          <h3>What you get</h3>
          <ul>
            <li>Your rank, rating and matches on one page</li>
            <li>A rating goal and achievements</li>
            <li>Players you follow, and notifications</li>
            <li>Stars, theme and background on all your devices</li>
            <li>A bio, an accent colour and pinned matches on your profile</li>
            <li>Anonymous mode, which hides your name on this site</li>
          </ul>
        </article>
      </div>`;
  }

  function renderAccount() {
    const a = me.account;
    const publicId = a.anonymous ? a.aliasId : a.publicId;
    const controls = `
      ${dash && dash.detail ? `<button type="button" class="page-btn" data-open="player" data-id="${esc(publicId)}">View public profile</button>` : ''}
      <button type="button" class="page-btn" data-me="sign-out">Sign out</button>`;
    const meta = a.anonymous
      ? `Others see you as ${esc(a.aliasName)}${a.applying ? '. Applying to older matches…' : ''}`
      : `Player ID ${esc(a.publicId)}${a.applying ? ' · Applying to older matches…' : ''}`;
    root.innerHTML = `
      ${header(esc(a.name || a.publicId), meta, controls)}
      <div id="me-notice">${noticeHtml()}</div>
      <div class="role-tabs-bar" role="tablist" aria-label="Account sections">
        ${TABS.map(([id, label]) => `<button type="button" class="role-tab ${tab === id ? 'active' : ''}" role="tab" aria-selected="${tab === id}" data-me-tab="${id}">${label}</button>`).join('')}
      </div>
      <div id="me-tab">${dashError
        ? `<div class="status-bar error">${esc(dashError)}</div><button type="button" class="page-btn" data-me="retry">Try again</button>`
        : dash
          ? { overview, following, profile, settings }[tab]()
          : '<div class="chart-card"><div class="skeleton-bar" style="width:40%;margin-bottom:12px"></div><div class="skeleton-bar" style="height:180px;width:100%"></div></div>'}</div>`;
    if (dash && tab === 'overview' && dash.detail) {
      chart = ui().renderPlayerChart(document.getElementById('me-chart'), dash.detail.ratingHistory);
    }
    if (dash && tab === 'profile') updateBioCount();
  }

  const stat = (label, value) => `
    <div class="diag-stat"><div class="diag-stat-label">${label}</div><div class="diag-stat-value">${value}</div></div>`;

  function matchRows(matches, player = false) {
    return matches.map(m => `
      <tr class="clickable-row" data-open="match" data-id="${esc(m.externalId || m.gameId)}">
        ${player ? `<td class="td-left"><strong>${esc(m.name)}</strong></td>` : ''}
        <td class="td-left">${player ? esc(m.map) : `<strong>${esc(m.map)}</strong>`}</td>
        <td class="td-center mobile-hide">${esc(m.difficulty)}</td>
        <td class="td-center ${m.won ? 'val-pos' : 'val-neg'}">${m.won ? 'WIN' : 'LOSS'}</td>
        <td class="td-right">${ui().formatDelta(m.delta)}</td>
        <td class="td-right">${ui().formatRelativeTime(m.endedAt)}</td>
      </tr>`).join('');
  }

  function matchTable(matches, player = false) {
    return `
      <div class="modal-mini-table-wrap">
        <table class="modal-mini-table">
          <thead><tr>
            ${player ? '<th class="th-left">Player</th>' : ''}
            <th class="th-left">Map</th>
            <th class="th-center mobile-hide">Difficulty</th>
            <th class="th-center">Result</th>
            <th class="th-right">Delta</th>
            <th class="th-right">Ended</th>
          </tr></thead>
          <tbody>${matchRows(matches, player)}</tbody>
        </table>
      </div>`;
  }

  function overview() {
    const a = me.account;
    const publicId = a.anonymous ? a.aliasId : a.publicId;
    const profileUrl = `${window.location.origin}${a.profilePath || ('/players/' + encodeURIComponent(publicId))}`;
    const achByKey = new Map((dash.achievements || []).map(x => [x.key, x]));
    const featuredBadges = (a.badges || []).map(k => achByKey.get(k)).filter(x => x && x.earnedAt);
    const identityBar = `
      <div class="sleek-card me-profile-link-bar">
        <div class="me-profile-link-main">
          <span class="me-profile-link-label">Helios profile link</span>
          <code class="me-profile-link-url">${esc(profileUrl)}</code>
        </div>
        <button type="button" class="page-btn" data-me="copy-profile-link" data-copy-url="${esc(profileUrl)}">Copy profile link</button>
      </div>
      ${(a.creator || featuredBadges.length) ? `<div class="role-badge-strip me-overview-badges">${a.creator ? creatorBadgeHtml() : ''}${featuredBadges.map(rarityBadgeHtml).join('')}</div>` : ''}`;

    const detail = dash.detail;
    if (!detail) {
      return `${identityBar}<div class="status-bar info">You have no rated matches yet. Play a public Humans vs Nations match, and your rating appears here once its replay is verified.</div>${achievementsHtml()}`;
    }
    const p = detail.player;
    const since = dash.sinceLastVisit;
    const badges = detail.roleBadges || [];
    return `
      ${identityBar}
      <div class="me-stats">
        ${stat('Rank', `#${p.rank.toLocaleString()}`)}
        ${stat('Rating', `${ui().formatRating(p.rating)} ${ui().tierBadge(p.tier)}`)}
        ${stat('Since last visit', since ? ui().formatDelta(since.change) : '—')}
        ${stat('Record', `${p.wins}W-${p.losses}L`)}
        ${stat('Win rate', `${Number(p.winRate || 0).toFixed(1)}%`)}
        ${stat('Streak', ui().streakBadge(p.streak))}
      </div>
      ${badges.length ? `<div class="role-badge-strip">${badges.map(b => `<span class="badge badge-tier-a">${esc(b.label)} #${b.rank} (${ui().formatRating(b.rating)})</span>`).join('')}</div>` : ''}
      ${goalHtml(p.rating)}
      <div class="chart-card">
        <div class="chart-card-header"><strong>Rating</strong><span>${detail.ratingHistory.length} matches</span></div>
        <div class="chart-wrap"><canvas id="me-chart" role="img" aria-label="Your rating over time"></canvas></div>
      </div>
      <div class="modal-section-title">Recent matches</div>
      ${detail.recentMatches.length ? matchTable(detail.recentMatches.slice(0, 10)) : '<div class="status-bar info">No matches yet.</div>'}
      ${achievementsHtml()}`;
  }

  function goalHtml(rating) {
    const goal = dash.goal;
    if (!goal) {
      const suggestion = Math.ceil((rating + 25) / 50) * 50;
      return `
        <form id="me-goal" class="sleek-card me-card me-goal-form" novalidate>
          <label for="me-goal-target"><strong>Set a rating goal</strong></label>
          <input type="number" id="me-goal-target" class="admin-input" min="${Math.floor(rating) + 1}" max="5000" step="1" value="${suggestion}" />
          <button type="submit" class="btn-hero btn-hero-primary admin-btn-sm">Save goal</button>
        </form>`;
    }
    const span = goal.target - goal.start;
    const share = goal.reachedAt ? 100 : Math.max(0, Math.min(100, ((rating - goal.start) / span) * 100));
    return `
      <div class="sleek-card me-card">
        <div class="me-row">
          <strong>${goal.reachedAt ? `Goal reached: ${ui().formatInt(goal.target)}` : `Goal: ${ui().formatInt(goal.target)}`}</strong>
          <button type="button" class="page-btn" data-me="clear-goal">${goal.reachedAt ? 'Set a new goal' : 'Remove goal'}</button>
        </div>
        <div class="me-progress" role="progressbar" aria-label="Goal progress" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${Math.round(share)}"><span style="width:${share.toFixed(1)}%"></span></div>
        <p class="panel-meta">${goal.reachedAt ? `Reached ${ui().formatRelativeTime(goal.reachedAt)}` : `${ui().formatRating(goal.target - rating)} to go. You started at ${ui().formatRating(goal.start)}.`}</p>
      </div>`;
  }

  function achievementsHtml() {
    const earned = dash.achievements.filter(x => x.earnedAt).length;
    return `
      <div class="modal-section-title">Achievements (${earned} of ${dash.achievements.length})</div>
      <div class="me-achievements">
        ${dash.achievements.map(x => {
          const rarity = rarityKey(x.rarity);
          return `
          <div class="diag-stat me-achievement ${x.earnedAt ? 'earned' : ''}" data-rarity="${esc(rarity)}">
            <span class="material-symbols-outlined" aria-hidden="true">${esc(x.icon || 'military_tech')}</span>
            <div class="me-achievement-body">
              <div class="me-achievement-head">
                <strong>${esc(x.title)}</strong>
                <span class="ach-rarity-pill ach-rarity-${esc(rarity)}">${esc(RARITY_LABELS[rarity])}</span>
              </div>
              <p class="panel-meta">${esc(x.detail)}</p>
              <p class="panel-meta">${x.earnedAt
                ? `Earned ${ui().formatRelativeTime(x.earnedAt)}`
                : x.goal > 1 ? `${ui().formatInt(Math.min(x.value, x.goal))} of ${ui().formatInt(x.goal)}` : 'Not earned yet'}</p>
            </div>
          </div>`;
        }).join('')}
      </div>`;
  }

  function following() {
    if (!dash.follows.length) {
      return `
        <div class="status-bar info">You follow nobody yet. Open a player's profile and choose Follow.</div>
        <button type="button" class="page-btn" data-route="/players">Browse players</button>`;
    }
    return `
      <div class="modal-mini-table-wrap">
        <table class="modal-mini-table">
          <thead><tr>
            <th class="th-left">Player</th>
            <th class="th-right">Rating</th>
            <th class="th-right mobile-hide">Delta</th>
            <th class="th-right">Actions</th>
          </tr></thead>
          <tbody>${dash.follows.map(f => `
            <tr class="clickable-row" data-open="player" data-id="${esc(f.externalId)}">
              <td class="td-left"><strong>${esc(f.name)}</strong>${f.clanTag ? ` <span class="panel-meta">${esc(f.clanTag)}</span>` : ''}</td>
              <td class="td-right">${ui().formatRating(f.rating)}</td>
              <td class="td-right mobile-hide">${ui().formatDelta(f.delta)}</td>
              <td class="td-right me-actions">
                ${dash.detail ? `<button type="button" class="page-btn" data-me="compare" data-id="${esc(f.externalId)}">Compare</button>` : ''}
                <button type="button" class="page-btn" data-me="unfollow" data-id="${esc(f.externalId)}">Unfollow</button>
              </td>
            </tr>`).join('')}</tbody>
        </table>
      </div>
      <div class="modal-section-title">Their latest matches</div>
      ${dash.feed.length ? matchTable(dash.feed, true) : '<div class="status-bar info">No matches yet.</div>'}`;
  }

  function switchRow(id, label, checked, hint = '', extra = '') {
    return `
      <label class="switch-row me-switch">
        <span>${label}${hint ? `<small class="panel-meta">${hint}</small>` : ''}</span>
        <input type="checkbox" ${id} ${checked ? 'checked' : ''} ${extra} />
      </label>`;
  }

  function profile() {
    const a = me.account;
    const recent = dash.detail ? dash.detail.recentMatches : [];
    // A pinned match can be older than the recent list.
    const older = a.pins.filter(id => !recent.some(m => m.externalId === id));
    const earnedBadges = (dash.achievements || []).filter(x => x.earnedAt);
    const selectedBadges = Array.isArray(a.badges) ? a.badges : [];
    const currentLinks = Array.isArray(a.links) ? a.links : [];
    const locked = a.profileLocked ? 'disabled' : '';
    return `
      ${a.anonymous ? '<div class="status-bar info">Anonymous mode is on, so nobody sees your bio, profile links, featured badges, pins, achievements or follow list.</div>' : ''}
      ${a.profileLocked ? '<div class="status-bar error">A moderator locked profile editing for this account.</div>' : ''}
      <div class="legal-grid">
        <form id="me-profile" class="legal-card sleek-card" novalidate>
          <h3>Your profile</h3>
          <div class="admin-field">
            <label for="me-bio">Bio</label>
            <textarea id="me-bio" class="admin-textarea" maxlength="160" rows="3" ${locked}>${esc(a.bio)}</textarea>
            <span class="panel-meta"><span id="me-bio-count"></span> Plain text, no links.</span>
          </div>
          <div class="admin-field">
            <label for="me-slug">Custom Helios profile link</label>
            <div class="me-slug-row">
              <span class="me-slug-prefix">${esc(window.location.host)}/u/</span>
              <input type="text" id="me-slug" name="slug" class="admin-input" maxlength="24" placeholder="your-handle" value="${esc(a.slug || '')}" autocomplete="off" spellcheck="false" ${locked} />
            </div>
            <span class="panel-meta">3–24 lowercase letters, numbers, - or _. Leave blank to use your player ID.</span>
          </div>
          <fieldset class="me-fieldset" ${locked}>
            <legend>External links (up to 3)</legend>
            <div class="me-links">
              ${[0, 1, 2].map(i => {
                const cur = currentLinks[i] || { site: '', handle: '' };
                return `
                  <div class="me-link-row">
                    <select name="link-site" class="admin-input" aria-label="Link ${i + 1} platform">
                      ${LINK_SITES.map(([val, lbl]) => `<option value="${esc(val)}" ${cur.site === val ? 'selected' : ''}>${esc(lbl)}</option>`).join('')}
                    </select>
                    <input type="text" name="link-handle" class="admin-input" maxlength="40" placeholder="Handle or invite code" value="${esc(cur.handle || '')}" autocomplete="off" spellcheck="false" aria-label="Link ${i + 1} handle or invite code" />
                  </div>`;
              }).join('')}
            </div>
          </fieldset>
          <fieldset class="me-fieldset" ${locked}>
            <legend>Accent colour</legend>
            <div class="me-accents">
              ${ACCENTS.map(c => `<label title="${c}"><input type="radio" name="accent" value="${c}" ${a.accent === c ? 'checked' : ''} aria-label="${c}" /><span class="me-swatch" data-accent="${c}"></span></label>`).join('')}
            </div>
          </fieldset>
          <fieldset class="me-fieldset" ${locked}>
            <legend>Featured badges (up to 3)</legend>
            <div class="me-pins">
              ${earnedBadges.length
                ? earnedBadges.map(x => {
                  const rarity = rarityKey(x.rarity);
                  const label = `<span class="me-badge-option"><span class="material-symbols-outlined ach-badge-icon" aria-hidden="true">${esc(x.icon || 'military_tech')}</span><span>${esc(x.title)}</span><span class="ach-rarity-pill ach-rarity-${esc(rarity)}">${esc(RARITY_LABELS[rarity])}</span></span>`;
                  return switchRow(`name="badge" value="${esc(x.key)}"`, label, selectedBadges.includes(x.key), x.detail ? esc(x.detail) : '');
                }).join('')
                : '<p class="panel-meta">Earn achievements by playing rated HvN matches, then choose up to 3 to feature on your profile.</p>'}
            </div>
          </fieldset>
          <fieldset class="me-fieldset" ${locked}>
            <legend>Pinned matches (up to 3)</legend>
            <div class="me-pins">
              ${older.map(id => switchRow(`name="pin" value="${esc(id)}"`, `Older match ${esc(id.slice(0, 8))}`, true)).join('')}
              ${recent.map(m => switchRow(`name="pin" value="${esc(m.externalId)}"`, `${esc(m.map)} · ${esc(m.difficulty)}`, a.pins.includes(m.externalId), `${m.won ? 'Win' : 'Loss'} ${ui().formatDelta(m.delta)} · ${ui().formatRelativeTime(m.endedAt)}`)).join('')}
              ${recent.length + older.length ? '' : '<p class="panel-meta">No matches to pin yet.</p>'}
            </div>
          </fieldset>
          <button type="submit" class="btn-hero btn-hero-primary" ${locked}>Save profile</button>
        </form>
        <div class="legal-card sleek-card">
          <h3>What others can see</h3>
          ${switchRow('data-share="shareBadge"', 'Verified badge', a.shareBadge, 'Shows that this account belongs to you')}
          ${switchRow('data-share="shareProfile"', 'Bio, accent, profile links and pinned matches', a.shareProfile)}
          ${switchRow('data-share="shareAchievements"', 'Achievements and featured badges', a.shareAchievements)}
          ${switchRow('data-share="shareFollows"', 'Players you follow', a.shareFollows)}
        </div>
      </div>`;
  }

  function updateBioCount() {
    const bio = document.getElementById('me-bio');
    const count = document.getElementById('me-bio-count');
    if (bio && count) count.textContent = `${[...bio.value].length} of 160.`;
  }

  function settings() {
    const a = me.account;
    return `
      <div class="legal-grid">
        <div class="legal-card sleek-card">
          <h3>Privacy</h3>
          ${switchRow('id="me-anonymous"', 'Anonymous mode', a.anonymous, 'Replaces your name, hides your clan and changes your profile address on this site. Your rating and rank still count.')}
          <p class="panel-meta">Match results stay public on OpenFront, so someone who compares them could still work out who you are.</p>
        </div>
        <div class="legal-card sleek-card">
          <h3>Notifications</h3>
          ${KINDS.map(([kind, label]) => switchRow(`data-kind="${kind}"`, label, !a.muted.includes(kind))).join('')}
        </div>
        <div class="legal-card sleek-card">
          <h3>Signed-in devices</h3>
          ${dash.devices.map(d => `
            <div class="me-row">
              <span>${esc(d.device)}${d.current ? ' <span class="badge badge-status-active">This device</span>' : ''}<small class="panel-meta">Last used ${ui().formatRelativeTime(d.lastSeenAt)}</small></span>
              ${d.current ? '' : `<button type="button" class="page-btn" data-me="sign-out-device" data-id="${esc(d.id)}">Sign out</button>`}
            </div>`).join('')}
          <button type="button" class="page-btn" data-me="sign-out-all">Sign out everywhere</button>
        </div>
        <div class="legal-card sleek-card">
          <h3>Delete account</h3>
          <p>Removes your stars, follows, goal, achievements, notifications, profile and settings from HvN Elo at once. Your public rating stays, as for any player without an account.</p>
          <button type="button" class="page-btn me-danger" data-me="ask-delete">Delete my HvN Elo account</button>
          <form id="me-delete" class="admin-form hidden" novalidate>
            ${a.anonymous ? switchRow('id="me-keep-hidden"', 'Keep my name hidden', true, 'Keeps only your player ID and the replacement name.') : ''}
            <p><strong>This cannot be undone.</strong></p>
            <div class="me-actions">
              <button type="submit" class="page-btn me-danger">Delete permanently</button>
              <button type="button" class="page-btn" data-me="cancel-delete">Cancel</button>
            </div>
          </form>
        </div>
      </div>`;
  }

  // ── Actions ─────────────────────────────────────────────────────
  // Updates only the message, so a refused change keeps what the player typed.
  function showNotice(type, text) {
    notice = text ? { type, text } : null;
    const box = document.getElementById('me-notice');
    if (!box) return;
    box.innerHTML = noticeHtml();
    if (notice) box.scrollIntoView({ block: 'center' });
  }

  // Runs a change, then reloads and draws the page again.
  async function change(run, success = null) {
    try {
      await run();
      notice = success ? { type: 'info', text: success } : null;
      await refresh();
      showNotice('info', success);
      return true;
    } catch (err) {
      showNotice('error', err.message);
      return false;
    }
  }

  // Saves a switch without drawing the page again, so unsaved text next to it stays.
  async function saveSwitch(input, settings) {
    try {
      await api('PUT', '/settings', settings);
      Object.assign(me.account, settings);
      showNotice('info', null);
    } catch (err) {
      input.checked = !input.checked;
      showNotice('error', err.message);
    }
  }

  function signedOut(text) {
    me = { ...me, account: null, csrfToken: null };
    dash = null;
    tab = 'overview';
    notice = { type: 'info', text };
    renderHeader();
    renderPage();
  }

  async function signOut(everywhere) {
    try {
      await api('POST', '/sign-out', { everywhere });
      signedOut(everywhere ? 'You are signed out on all devices.' : 'You are signed out.');
    } catch (err) {
      showNotice('error', err.message);
    }
  }

  const ACTIONS = {
    retry: () => boot(),
    'copy-profile-link': (_id, el) => copyToClipboard(el && el.dataset.copyUrl, el),
    'sign-out': () => signOut(false),
    'sign-out-all': () => signOut(true),
    'sign-out-device': id => change(() => api('DELETE', `/devices/${encodeURIComponent(id)}`), 'The device is signed out.'),
    'clear-goal': () => change(() => api('DELETE', '/goal')),
    compare: id => ui().openCompareModal(me.account.anonymous ? me.account.aliasId : me.account.publicId, id),
    unfollow: id => change(() => api('DELETE', `/follows/${encodeURIComponent(id)}`)),
    'ask-delete': () => {
      document.getElementById('me-delete').classList.remove('hidden');
      root.querySelector('[data-me="ask-delete"]').classList.add('hidden');
    },
    'cancel-delete': () => {
      document.getElementById('me-delete').classList.add('hidden');
      root.querySelector('[data-me="ask-delete"]').classList.remove('hidden');
    }
  };

  document.addEventListener('click', event => {
    const tabBtn = event.target.closest('[data-me-tab]');
    if (tabBtn) {
      tab = tabBtn.dataset.meTab;
      notice = null;
      renderPage();
      return;
    }
    const inside = event.target.closest('#me-root, #inbox-popover, .account-extra');
    if (!inside) return;
    const action = event.target.closest('[data-me]');
    if (action) {
      ACTIONS[action.dataset.me](action.dataset.id, action);
      return;
    }
    const copyBtn = event.target.closest('[data-copy-url]');
    if (copyBtn) {
      copyToClipboard(copyBtn.dataset.copyUrl, copyBtn);
      return;
    }
    const open = event.target.closest('[data-open]');
    if (open) ui().openModal(open.dataset.open, open.dataset.id, true);
  });

  root.addEventListener('submit', async event => {
    event.preventDefault();
    const form = event.target;
    if (form.id === 'me-sign-in') await signIn(form);
    if (form.id === 'me-goal') {
      const target = Number(document.getElementById('me-goal-target').value);
      await change(() => api('PUT', '/goal', { target }));
    }
    if (form.id === 'me-profile') {
      const data = new FormData(form);
      const links = [...form.querySelectorAll('.me-link-row')]
        .map(row => ({
          site: (row.querySelector('[name="link-site"]')?.value || '').trim(),
          handle: (row.querySelector('[name="link-handle"]')?.value || '').trim()
        }))
        .filter(l => l.site && l.handle);
      await change(
        () => api('PUT', '/profile', {
          bio: document.getElementById('me-bio').value,
          accent: data.get('accent'),
          pins: data.getAll('pin'),
          badges: data.getAll('badge'),
          slug: document.getElementById('me-slug').value.trim(),
          links
        }),
        'Your profile is saved.'
      );
    }
    if (form.id === 'me-delete') {
      const keep = document.getElementById('me-keep-hidden');
      try {
        await api('DELETE', '', { keepHidden: Boolean(keep && keep.checked) });
        signedOut('Your HvN Elo account is deleted.');
        ui().reloadPlayers();
      } catch (err) {
        showNotice('error', err.message);
      }
    }
  });

  root.addEventListener('input', event => {
    if (event.target.id === 'me-bio') updateBioCount();
  });

  root.addEventListener('change', event => {
    const input = event.target;
    if (input.name === 'pin' && input.checked && root.querySelectorAll('[name="pin"]:checked').length > 3) {
      input.checked = false;
    } else if (input.name === 'badge' && input.checked && root.querySelectorAll('[name="badge"]:checked').length > 3) {
      input.checked = false;
    } else if (input.dataset.share) {
      saveSwitch(input, { [input.dataset.share]: input.checked });
    } else if (input.dataset.kind) {
      const muted = [...root.querySelectorAll('[data-kind]')].filter(k => !k.checked).map(k => k.dataset.kind);
      saveSwitch(input, { muted });
    } else if (input.id === 'me-anonymous') {
      const { checked } = input;
      input.disabled = true;
      change(async () => {
        await api('PUT', '/anonymous', { anonymous: checked });
        ui().reloadPlayers();
      }, checked ? 'Your name is hidden on this site.' : 'Your name is visible again.').then(saved => {
        if (saved) return waitForLabels();
        input.disabled = false;
        input.checked = !checked;
      });
    }
  });

  // Older match labels are rewritten in the background.
  async function waitForLabels() {
    for (let i = 0; i < 30 && me.account && me.account.applying; i++) {
      await new Promise(resolve => setTimeout(resolve, 2000));
      await loadMe().catch(() => {});
    }
    // Do not wipe a form the player started to fill in meanwhile.
    if (tab === 'overview' || tab === 'settings') renderPage();
  }

  async function signIn(form) {
    const error = document.getElementById('me-sign-in-error');
    const button = form.querySelector('button[type="submit"]');
    const input = document.getElementById('me-token');
    const token = input.value.trim();
    error.classList.add('hidden');
    if (!token) { input.focus(); return; }
    button.disabled = true;
    button.textContent = 'Signing in…';
    try {
      await api('POST', '/sign-in', { token });
      notice = null;
      await loadMe();
      await joinDevice();
      renderPage();
      window.scrollTo({ top: 0, behavior: 'instant' });
      await loadDashboard();
      renderPage();
    } catch (err) {
      error.textContent = err.message;
      error.classList.remove('hidden');
      button.disabled = false;
      button.textContent = 'Sign in';
    }
  }

  // ── Stars, theme and background ─────────────────────────────────
  const isStar = key => /^[pn]:./.test(key);

  // After signing in: this device's stars join the account's.
  async function joinDevice() {
    const add = ui().getFavorites().filter(k => isStar(k) && !me.account.stars.includes(k));
    if (add.length) {
      await api('POST', '/stars', { add });
      await loadMe();
    }
    applyAccount();
  }

  function applyAccount() {
    const { stars, prefs } = me.account;
    ui().setFavorites([...stars, ...ui().getFavorites().filter(k => !isStar(k))]);
    if (prefs.theme) window.hvnTheme.setUserScheme(prefs.theme);
    if (typeof prefs.background === 'boolean') ui().setBackground(prefs.background);
  }

  async function savePrefs(patch) {
    if (!me.account) return;
    const prefs = { ...me.account.prefs, ...patch };
    if (JSON.stringify(prefs) === JSON.stringify(me.account.prefs)) return;
    me.account.prefs = prefs;
    await api('PUT', '/settings', { prefs }).catch(() => {});
  }

  window.addEventListener('hvn:scheme-changed', e => savePrefs({ theme: e.detail.scheme }));
  window.addEventListener('hvn:background-changed', e => savePrefs({ background: e.detail.enabled }));
  window.addEventListener('hvn:star-changed', e => {
    const { key, starred } = e.detail;
    if (me.account && isStar(key)) {
      api('POST', '/stars', starred ? { add: [key] } : { remove: [key] }).catch(() => {});
    }
  });

  // ── Player profiles ─────────────────────────────────────────────
  function renderProfileExtras() {
    if (!openedPlayer || !openedPlayer.summary.isConnected) return;
    const { player, account, summary, body } = openedPlayer;
    document.querySelectorAll('.account-extra').forEach(el => el.remove());

    const mine = me.account && [me.account.publicId, me.account.aliasId].includes(player.externalId);
    const canFollow = me.account && !mine && !player.externalId.startsWith('hidden-');
    const followed = canFollow && me.account.follows.includes(player.externalId);
    const creator = Boolean(account && account.creator);
    const verified = Boolean(account && account.verified);
    const featuredBadges = (account && Array.isArray(account.badges)) ? account.badges : [];
    if (creator || verified || featuredBadges.length || canFollow) {
      summary.insertAdjacentHTML('beforeend', `
        <span class="account-extra me-actions">
          ${creator ? creatorBadgeHtml() : ''}
          ${verified ? '<span class="badge badge-status-verified" title="The owner of this OpenFront account signed in here">✓ Verified player</span>' : ''}
          ${featuredBadges.map(rarityBadgeHtml).join('')}
          ${canFollow ? `<button type="button" class="page-btn" data-follow="${esc(player.externalId)}" aria-pressed="${followed}">${followed ? 'Following' : 'Follow'}</button>` : ''}
          <span class="val-neg" role="alert"></span>
        </span>`);
    }
    if (!account) return;
    const slug = account.slug ? String(account.slug) : '';
    const links = (account.links || []).filter(l => l && typeof l.url === 'string' && l.url.startsWith('https://'));
    const pins = account.pins || [];
    const earned = account.achievements || [];
    const follows = account.follows || [];
    if (!account.bio && !slug && !links.length && !pins.length && !earned.length && !follows.length) return;
    const slugUrl = slug ? `${window.location.origin}/u/${encodeURIComponent(slug)}` : '';
    body.insertAdjacentHTML('afterbegin', `
      <div class="account-extra chart-card player-card" data-accent="${esc(account.accent || 'default')}">
        ${account.bio ? `<p class="player-bio">${esc(account.bio)}</p>` : ''}
        ${slug ? `
          <div class="me-profile-link-chip">
            <span class="material-symbols-outlined ach-badge-icon" aria-hidden="true">link</span>
            <code>${esc(window.location.host)}/u/${esc(slug)}</code>
            <button type="button" class="page-btn" data-copy-url="${esc(slugUrl)}">Copy</button>
          </div>` : ''}
        ${links.length ? `
          <div class="me-actions profile-links-row">
            ${links.map(l => `<a class="profile-link-pill" href="${esc(l.url)}" target="_blank" rel="nofollow ugc noopener noreferrer"><span class="profile-link-site">${esc(l.label || l.site)}</span><span class="profile-link-handle">${esc(l.display || l.handle)}</span><span class="material-symbols-outlined ach-badge-icon" aria-hidden="true">open_in_new</span></a>`).join('')}
          </div>` : ''}
        ${earned.length ? `<div class="role-badge-strip">${earned.map(rarityBadgeHtml).join('')}</div>` : ''}
        ${pins.length ? `<div class="modal-section-title">Pinned matches</div><div class="me-actions">${pins.map(m => `
          <button type="button" class="page-btn" data-open="match" data-id="${esc(m.gameId)}">${esc(m.map)} · ${esc(m.difficulty)} · ${m.won ? 'Win' : 'Loss'} ${ui().formatDelta(m.delta)}</button>`).join('')}</div>` : ''}
        ${follows.length ? `<div class="modal-section-title">Follows</div><div class="me-actions">${follows.map(f => `
          <button type="button" class="page-btn" data-open="player" data-id="${esc(f.externalId)}">${esc(f.name)}</button>`).join('')}</div>` : ''}
      </div>`);
  }

  window.addEventListener('hvn:player-opened', event => {
    openedPlayer = event.detail;
    if (ready) renderProfileExtras();
  });

  document.addEventListener('click', async event => {
    const btn = event.target.closest('[data-follow]');
    if (!btn) return;
    const id = btn.dataset.follow;
    const follow = btn.getAttribute('aria-pressed') !== 'true';
    btn.disabled = true;
    try {
      await api(follow ? 'PUT' : 'DELETE', `/follows/${encodeURIComponent(id)}`);
      const rest = me.account.follows.filter(f => f !== id);
      me.account.follows = follow ? [...rest, id] : rest;
      renderProfileExtras();
      if (onPage) { await loadDashboard(); renderPage(); }
    } catch (err) {
      btn.disabled = false;
      const message = btn.parentElement.querySelector('[role="alert"]');
      if (message) message.textContent = err.message;
    }
  });

  // ── Start ───────────────────────────────────────────────────────
  window.addEventListener('hvn:route', async event => {
    const wasOnPage = onPage;
    onPage = event.detail.panel === 'me';
    if (!onPage) { notice = null; return; }
    if (!ready || wasOnPage) return;
    renderPage();
    await loadDashboard();
    renderPage();
  });

  async function boot() {
    try {
      await loadMe();
      if (me.account) applyAccount();
    } catch (err) {
      meError = err.message;
    }
    ready = true;
    renderProfileExtras();
    renderPage();
    if (onPage && me.account) {
      await loadDashboard();
      renderPage();
    }
  }

  document.addEventListener('DOMContentLoaded', boot);
  setInterval(() => {
    if (!document.hidden && me.account) loadMe().catch(() => {});
  }, 60000);
})();
