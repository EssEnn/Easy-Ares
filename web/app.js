/* Easy-Ares dashboard. No build step, no external assets. */
'use strict';

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => Array.from(root.querySelectorAll(sel));

const state = {
  bootstrap: null,
  status: null,
  stats: null,
  history: [],
  configs: [],
  options: [],
  groups: [],
  models: [],
  settings: null,
  page: '/',
  token: localStorage.getItem('easy-ares-admin-token') || '',
  theme: localStorage.getItem('easy-ares-theme') || 'system',
  configDraft: null,
  configIsNew: false,
  // The dashboard mode from Settings: auto, basic or advanced.
  mode: 'auto',
  memoryPinned: readPref('easy-ares-memory-pinned') !== 'false',
  selectedModel: '',
  selectedConfig: '',
  logs: [],
  logsPaused: false,
  abort: new AbortController(),
  // Open live streams by name, so one can be closed without the others.
  streams: {},
};

// A per-browser preference. Storage can be blocked (private windows, cleared
// site data); the dashboard then falls back to the default.
function readPref(key) {
  try { return localStorage.getItem(key); } catch { return null; }
}

function writePref(key, value) {
  try { localStorage.setItem(key, value); } catch { /* preference not kept */ }
}

const SPECIAL_KEYS = new Set(['model', 'aliases', 'load-on-startup', 'idle-unload', 'exclusive_vram']);
const SERVER_KEYS = new Set(['host', 'port', 'timeout', 'api-key', 'api-key-file', 'allowed-hosts', 'cors-origins', 'log-format', 'log-file', 'log-text', 'vram']);

function esc(value) {
  return String(value ?? '').replace(/[&<>"']/g, (c) => ({
    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
  }[c]));
}

function slug(text) {
  return String(text || '')
    .toLowerCase()
    .replace(/\.gguf$/i, '')
    .replace(/[^a-z0-9._-]+/g, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 70) || 'config';
}

function humanBytes(bytes) {
  if (!bytes) return '—';
  const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
  let value = Number(bytes);
  let i = 0;
  while (value >= 1024 && i < units.length - 1) { value /= 1024; i++; }
  return `${value.toFixed(value >= 10 || i === 0 ? 0 : 1)} ${units[i]}`;
}

function humanDuration(seconds) {
  if (seconds == null) return '—';
  if (seconds < 60) return `${Math.round(seconds)}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${Math.round(seconds % 60)}s`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

function ago(at) {
  if (!at) return 'never';
  const delta = Math.max(0, Math.floor(Date.now() / 1000) - at);
  return humanDuration(delta) + ' ago';
}

function toast(message, kind = 'info', action = null) {
  let box = $('#toasts');
  if (!box) {
    box = document.createElement('div');
    box.id = 'toasts';
    document.body.appendChild(box);
  }
  const item = document.createElement('div');
  item.className = `toast ${kind}`;
  item.textContent = message;
  // An action button, such as Undo, keeps the toast up a little longer.
  if (action) {
    const button = document.createElement('button');
    button.type = 'button';
    button.className = 'small toast-action';
    button.textContent = action.label;
    button.addEventListener('click', () => { item.remove(); action.run(); });
    item.appendChild(button);
  }
  box.appendChild(item);
  setTimeout(() => item.remove(), action ? 10000 : 5000);
}

async function api(path, options = {}) {
  const opts = { ...options };
  opts.headers = { ...(options.headers || {}) };
  if (opts.body && typeof opts.body !== 'string') {
    opts.headers['Content-Type'] = 'application/json';
    opts.body = JSON.stringify(opts.body);
  }
  if (opts.method && opts.method !== 'GET') {
    opts.headers['X-Easy-Ares-Request'] = '1';
  }
  if (state.token) opts.headers.Authorization = `Bearer ${state.token}`;
  const response = await fetch(path, opts);
  if (response.status === 401) {
    showTokenModal();
    throw new Error('Admin token required');
  }
  const text = await response.text();
  let data = null;
  try { data = text ? JSON.parse(text) : null; } catch { data = { error: text }; }
  if (!response.ok) {
    const message = data?.error?.message || data?.error || data?.message || response.statusText;
    const error = new Error(message);
    error.status = response.status;
    error.data = data;
    throw error;
  }
  return data;
}

// ---------------------------------------------------------------------------
// Theme

function preferredTheme() {
  if (state.theme !== 'system') return state.theme;
  return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
}

function applyTheme() {
  document.documentElement.dataset.theme = preferredTheme();
  document.documentElement.dataset.themePreference = state.theme;
  localStorage.setItem('easy-ares-theme', state.theme);
  const button = $('#theme-toggle');
  if (button) {
    button.textContent = state.theme === 'system' ? '◐' : state.theme === 'dark' ? '☾' : '☀';
    button.title = `Theme: ${state.theme} (click to cycle)`;
  }
  drawAllCharts();
}

function cycleTheme() {
  state.theme = state.theme === 'system' ? 'light' : state.theme === 'light' ? 'dark' : 'system';
  applyTheme();
}

window.matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => {
  if (state.theme === 'system') applyTheme();
});

// ---------------------------------------------------------------------------
// Layout

const svg = (path) => `<svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${path}</svg>`;
const NAV_ICONS = {
  overview: svg('<path d="M3 12h4l3-8 4 16 3-8h4"></path>'),
  configs: svg('<path d="M4 6h16M4 12h16M4 18h10"></path>'),
  settings: svg('<circle cx="12" cy="12" r="3"></circle><path d="M12 2v3M12 19v3M2 12h3M19 12h3M5 5l2 2M17 17l2 2M5 19l2-2M17 7l2-2"></path>'),
  tests: svg('<path d="M9 3h6M10 3v6l-5 9a2 2 0 0 0 2 3h10a2 2 0 0 0 2-3l-5-9V3M7.5 14h9"></path>'),
  logs: svg('<path d="M5 4h14v16H5zM8 8h8M8 12h8M8 16h5"></path>'),
};

// Controls beside the page title; each page sets its own.
function setPageActions(html = '') {
  const slot = $('#page-actions');
  if (slot) slot.innerHTML = html;
}

function shell() {
  const app = $('#app');
  app.innerHTML = `
    <div class="shell">
      <aside class="sidebar">
        <a class="brand" href="/" data-link>
          <img class="brand-mark" src="/_easy/static/logo.png" alt="">
          <span><strong>Easy-Ares</strong><small>Ares control plane</small></span>
        </a>
        <nav aria-label="Main">
          <a href="/" data-link data-nav="/">${NAV_ICONS.overview}Overview</a>
          <a href="/configs" data-link data-nav="/configs">${NAV_ICONS.configs}Configurations</a>
          <a href="/tests" class="adv-only" data-link data-nav="/tests">${NAV_ICONS.tests}Tests</a>
          <a href="/settings" data-link data-nav="/settings">${NAV_ICONS.settings}Settings</a>
          <a href="/logs" data-link data-nav="/logs">${NAV_ICONS.logs}Logs</a>
        </nav>
        <div class="sidebar-foot">
          <div class="side-card">
            <div id="side-status" class="side-status"><span class="dot"></span>Ares: unknown</div>
            <span class="muted small" id="side-detail"></span>
          </div>
          <div class="side-meta">
            <span class="muted small" id="side-version"></span>
            <button id="theme-toggle" class="icon-button ghost" title="Switch theme" aria-label="Switch theme">◐</button>
          </div>
        </div>
      </aside>
      <section class="main">
        <header class="topbar">
          <div>
            <h1 id="page-title">Overview</h1>
            <div class="muted" id="page-subtitle"></div>
          </div>
          <div class="top-actions">
            <div id="page-actions" class="page-actions"></div>
            <button id="refresh" class="ghost" title="Reload status from Easy-Ares; on Configurations, scan the model folders again">Refresh</button>
          </div>
        </header>
        <div id="setup-banner"></div>
        <main id="view"></main>
      </section>
    </div>
    <div id="modal-root"></div>
    <div id="toasts"></div>
  `;
  $('#theme-toggle').addEventListener('click', cycleTheme);
  $('#refresh').addEventListener('click', () => refreshAll({ rescan: true }));
  document.addEventListener('click', (event) => {
    const link = event.target.closest('[data-link]');
    if (link) {
      event.preventDefault();
      navigate(link.getAttribute('href'));
    }
  });
}

function setActiveNav() {
  $$('[data-nav]').forEach((a) => a.classList.toggle('active', a.dataset.nav === state.page));
  const titles = {
    '/': ['Overview', 'Live state of Ares, the active configuration and your GPUs'],
    '/configs': ['Configurations', 'Each configuration is one model with its own settings'],
    '/tests': ['Tests', 'Measure configurations, keep the results and compare them'],
    '/settings': ['Settings', 'Shared by every configuration, and Easy-Ares itself'],
    '/logs': ['Logs', 'Ares and Easy-Ares process output'],
    '/setup': ['Setup', 'Get Ares running'],
    '/welcome': ['Setup', 'Install Ares and set up your first model'],
  };
  const [title, subtitle] = titles[state.page] || (isWizardPage() ? titles['/welcome'] : titles['/']);
  $('#page-title').textContent = title;
  $('#page-subtitle').textContent = subtitle;
  document.title = `Easy-Ares · ${title}`;
}

const PAGES = ['/', '/configs', '/tests', '/settings', '/logs', '/setup', '/welcome'];

function knownPage(path) {
  return PAGES.includes(path) || isWizardPage(path);
}

function navigate(path, push = true) {
  if (!knownPage(path)) path = '/';
  path = pageForMode(path);
  if (push && location.pathname !== path) history.pushState({}, '', path);
  state.page = path;
  setActiveNav();
  render();
}

// Page actions are part of the page, so clear them whenever it changes.
function clearPageActionsFor(page) {
  if (state.actionsPage !== page) {
    setPageActions();
    state.actionsPage = page;
  }
}

// Reload status. Only the Refresh button rescans the model folders (on the
// Configurations page): events call this too, and should not scan or toast.
async function refreshAll({ rescan = false } = {}) {
  try {
    state.bootstrap = await fetch('/_easy/api/v1/bootstrap').then((r) => r.json());
    state.status = await api('/_easy/api/v1/status');
    if (state.status.tuning && state.tuningJob?.status !== 'running') {
      state.tuningJob = { ...state.status.tuning, status: 'running', candidates: [] };
    }
    if (state.status.testing) {
      const t = testsState();
      if (t.current?.id !== state.status.testing.id || t.current?.status !== 'running') {
        t.current = { ...state.status.testing, status: 'running', results: [] };
        t.running = state.status.testing.id;
      }
    }
    updateSideStatus();
    if (state.page === '/') await loadConfigs().catch(() => {});
    if (state.page === '/' && state.stats) render();
    if (rescan && state.page === '/configs') await rescanModels();
  } catch (error) {
    toast(error.message, 'error');
  }
}

function updateSideStatus() {
  const process = state.stats?.process || state.status?.process;
  const pill = $('#side-status');
  if (pill && process) {
    const word = process.status === 'running' ? 'Ares running' : `Ares ${process.status || 'unknown'}`;
    pill.innerHTML = `<span class="dot ${esc(process.status)}"></span>${esc(word)}`;
    const served = state.stats ? servedModel(state.stats) : null;
    const active = served?.id || state.stats?.active_config || state.status?.active;
    const loaded = (state.stats?.models || []).find((m) => m.id === active);
    const build = (process.version || '').match(/\(([0-9a-f]{6,})/)?.[1];
    const detail = $('#side-detail');
    if (detail) {
      detail.textContent = [
        active ? `${active}${loaded ? ` ${loaded.status}` : ''}` : 'no active configuration',
        build ? `build ${build}` : null,
      ].filter(Boolean).join(' · ');
    }
  }
  const version = $('#side-version');
  if (version) version.textContent = `Easy-Ares ${state.bootstrap?.version || ''}`;
  const banner = $('#setup-banner');
  if (banner) {
    // A run holding Ares comes first: clients are refused until it ends.
    if (state.tuningJob?.status === 'running') {
      banner.innerHTML = tuningBannerHtml(state.tuningJob);
    } else if (state.tests?.current?.status === 'running') {
      banner.innerHTML = testBannerHtml(state.tests.current);
    } else if (state.bootstrap?.setup_required) {
      banner.innerHTML = `<div class="banner">
        <strong>Setup needed.</strong>
        ${!state.bootstrap.build_stored ? 'Ares is not installed yet: <a href="/setup" data-link>install Ares</a>.' : ''}
        ${!state.bootstrap.has_configs ? ' Create your first configuration with the setup wizard.'
          : !state.bootstrap.has_applied ? ` Start Ares with a <a href="/configs" data-link>configuration</a>: ${modeAtLeast('advanced') ? 'press <em>Apply &amp; restart</em>' : modeAtLeast('basic') ? 'press <em>Save &amp; apply</em>' : 'press <em>Change settings</em>'}.` : ''}
        <a class="button-link" href="/welcome" data-link>Open the setup wizard</a>
      </div>`;
    } else if (state.newBuild && state.newBuild.id !== state.dismissedBuild) {
      banner.innerHTML = newBuildBannerHtml(state.newBuild);
    } else {
      banner.innerHTML = '';
    }
  }
}

// ---------------------------------------------------------------------------
// SSE

// Browsers allow six connections per server across all tabs, so each tab
// keeps as few streams open as it can: the events stream always, the log
// stream only while the Logs page is shown.
function stopStream(key) {
  state.streams[key]?.abort();
  delete state.streams[key];
}

async function startStream(path, onEvent, key = 'default') {
  stopStream(key);
  const controller = new AbortController();
  state.streams[key] = controller;
  while (!controller.signal.aborted) {
    try {
      const headers = state.token ? { Authorization: `Bearer ${state.token}` } : {};
      const response = await fetch(path, { headers, signal: controller.signal });
      if (!response.ok) throw new Error(`stream ${response.status}`);
      const reader = response.body.getReader();
      const decoder = new TextDecoder();
      let buffer = '';
      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let index;
        while ((index = buffer.indexOf('\n\n')) >= 0) {
          const frame = buffer.slice(0, index);
          buffer = buffer.slice(index + 2);
          const data = frame
            .split('\n')
            .filter((line) => line.startsWith('data:'))
            .map((line) => line.slice(5).trim())
            .join('\n');
          if (!data) continue;
          try { onEvent(JSON.parse(data), key); } catch { /* ignore malformed frames */ }
        }
      }
    } catch (error) {
      if (controller.signal.aborted) return;
    }
    await new Promise((resolve) => setTimeout(resolve, 2500));
  }
}

function connectEvents() {
  startStream('/_easy/api/v1/events', (event) => {
    if (event.kind === 'stats') {
      state.stats = event.data;
      const point = {
        at: event.data.at * 1000,
        generated: event.data.models.reduce((sum, m) => sum + (m.generated_tokens_per_s || 0), 0),
        prompt: event.data.models.reduce((sum, m) => sum + (m.prompt_tokens_per_s || 0), 0),
        gpu: Math.max(0, ...event.data.gpus.map((g) => g.utilization || 0)),
        vram: event.data.gpus.reduce((sum, g) => sum + (g.memory_used || 0), 0),
        pcie_rx: event.data.gpus.reduce((sum, g) => sum + (g.pcie_rx || 0), 0),
        pcie_tx: event.data.gpus.reduce((sum, g) => sum + (g.pcie_tx || 0), 0),
        disk_read: event.data.host?.disk_read || 0,
        disk_write: event.data.host?.disk_write || 0,
      };
      state.history.push(point);
      // Enough points for the longest chart window (one a second).
      while (state.history.length > 3600) state.history.shift();
      updateSideStatus();
      if (state.page === '/') renderOverviewLive();
      if (state.page === '/logs') updateStatusOnly();
      if (state.page === '/tests') renderTestLive();
    } else if (event.kind === 'process') {
      if (state.stats) state.stats.process = event.data;
      if (state.status) state.status.process = event.data;
      updateSideStatus();
      if (state.page === '/') renderOverviewLive();
    } else if (event.kind === 'tuning') {
      const was = state.tuningJob?.status;
      state.tuningJob = event.data;
      if (was === 'running' && event.data.status !== 'running') {
        const ok = event.data.status === 'done';
        toast(`Test loads ${event.data.status}${event.data.error ? `: ${event.data.error}` : ''}`, ok ? 'success' : 'error');
        refreshAll();
      }
      updateSideStatus();
      renderTuning();
      renderRetune();
    } else if (event.kind === 'tests') {
      onTestEvent(event.data);
    } else if (event.kind === 'releases') {
      if (['/settings', '/setup'].includes(state.page) && !releaseTimer) loadReleases();
    } else if (event.kind === 'builds') {
      checkNewBuild();
      if (state.page === '/settings') loadBuilds();
    } else if (event.kind === 'configs') {
      if (state.page === '/configs') loadConfigs().then(renderConfigs).catch(() => {});
      else loadConfigs().catch(() => {});
      refreshAll();
    } else if (event.kind === 'operation') {
      const applying = event.data.kind === 'apply';
      if (event.data.status === 'done') toast(applying ? 'Apply finished' : event.data.message, 'success');
      if (event.data.status === 'failed') toast(event.data.error || (applying ? 'Apply failed' : event.data.message), 'error');
      if (state.page === '/configs') refreshConfigsSoon();
    }
  });
}

// Chart points the server kept (one a second, up to 15 minutes), merged with
// what this page already has, so charts do not start empty or show a gap
// after the tab was in the background.
async function loadHistory() {
  try {
    const result = await api('/_easy/api/v1/stats/history?window=900');
    const points = (result.points || []).map((p) => ({
      at: p.at * 1000,
      generated: p.generated_tokens_per_s || 0,
      prompt: p.prompt_tokens_per_s || 0,
      gpu: p.gpu_utilization || 0,
      vram: p.vram_used || 0,
      pcie_rx: p.pcie_rx || 0,
      pcie_tx: p.pcie_tx || 0,
      disk_read: p.disk_read || 0,
      disk_write: p.disk_write || 0,
    }));
    if (!points.length) return;
    const first = points[0].at;
    const last = points[points.length - 1].at;
    state.history = [
      ...state.history.filter((p) => p.at < first),
      ...points,
      ...state.history.filter((p) => p.at > last),
    ].slice(-3600);
    if (state.page === '/') drawAllCharts();
  } catch { /* charts fill from the live stream instead */ }
}

// A tab in the background gives its streams back after a short while, so
// many open tabs do not use up the browser's connections to Easy-Ares.
const HIDDEN_GRACE_MS = 15000;
let hiddenTimer = null;
function watchVisibility() {
  document.addEventListener('visibilitychange', () => {
    clearTimeout(hiddenTimer);
    if (document.hidden) {
      hiddenTimer = setTimeout(() => {
        stopStream('default');
        stopStream('logs');
      }, HIDDEN_GRACE_MS);
      return;
    }
    if (!state.streams.default) {
      loadHistory();
      connectEvents();
      refreshAll();
      if (state.page === '/logs') renderLogsPage();
    }
  });
}

function sameLogLine(a, b) {
  return a.at === b.at && a.stream === b.stream && a.line === b.line;
}

// The stream sends only new lines. The Logs page opens it and then loads the
// recent lines, so a line can arrive both ways; keep it once.
function connectLogs() {
  startStream('/_easy/api/v1/logs/stream', (line) => {
    if (state.logsPaused) return;
    if (state.logs.slice(-50).some((seen) => sameLogLine(seen, line))) return;
    state.logs.push(line);
    while (state.logs.length > 3000) state.logs.shift();
    if (state.page === '/logs') appendLogLine(line);
  }, 'logs');
}

// ---------------------------------------------------------------------------
// Router render

// Pages a mode hides lead to the Overview.
function pageForMode(path) {
  if (path === '/tests' && !modeAtLeast('advanced')) return '/';
  return path;
}

function render() {
  if (pageForMode(state.page) !== state.page) {
    state.page = '/';
    history.replaceState({}, '', '/');
    setActiveNav();
  }
  clearPageActionsFor(state.page);
  $('.shell')?.classList.toggle('wizard-mode', isWizardPage());
  if (state.page !== '/logs') stopStream('logs');
  updateSideStatus();
  if (state.page === '/') renderOverview();
  else if (state.page === '/configs') renderConfigsPage();
  else if (state.page === '/tests') renderTestsPage();
  else if (state.page === '/settings') renderSettingsPage();
  else if (state.page === '/logs') renderLogsPage();
  else if (state.page === '/setup') renderSetupPage();
  else if (isWizardPage()) renderWizardPage();
}

// ---------------------------------------------------------------------------
// Overview

function renderOverview() {
  const view = $('#view');
  overviewActions();
  if (!state.stats) {
    view.innerHTML = `<div class="empty">Waiting for the first statistics sample…</div>`;
    return;
  }
  view.innerHTML = overviewHtml();
  bindOverview();
  bindConfigSwitch();
  drawAllCharts();
}

// Refreshes the live parts every sample. The configuration switcher is left
// alone (an open menu would close) unless the configurations changed and it
// is not in use.
function renderOverviewLive() {
  if (state.page !== '/') return;
  const view = $('#view');
  if (!view) return;
  if (!$('#overview-root')) {
    renderOverview();
    return;
  }
  const scroll = window.scrollY;
  const parts = overviewParts();
  $('#overview-banner').innerHTML = parts.banner;
  $('#now-serving-live').innerHTML = parts.serving;
  $('#overview-live').innerHTML = parts.live;
  const switcher = $('#config-switch');
  if (switcher && switcher.dataset.key !== configSwitchKey() && !switcher.contains(document.activeElement)) {
    switcher.outerHTML = configSwitchHtml();
    bindConfigSwitch();
  }
  bindOverview();
  drawAllCharts();
  window.scrollTo(0, scroll);
}

const CHART_WINDOWS = [[60, '1 min'], [300, '5 min'], [1800, '30 min']];

// The chart window switch beside the page title. It changes this view only;
// the default is Chart history in Settings.
function overviewActions() {
  const current = state.chartWindow || 300;
  const windows = CHART_WINDOWS.some(([seconds]) => seconds === current)
    ? CHART_WINDOWS
    : [...CHART_WINDOWS, [current, current < 120 ? `${current} s` : `${Math.round(current / 60)} min`]].sort((a, b) => a[0] - b[0]);
  setPageActions(`<div class="segmented" role="group" aria-label="Chart window">
    ${windows.map(([seconds, label]) => `<button type="button" data-window="${seconds}" class="${seconds === current ? 'on' : ''}" aria-pressed="${seconds === current}">${label}</button>`).join('')}
  </div>`);
  $$('#page-actions [data-window]').forEach((button) => button.addEventListener('click', () => {
    state.chartWindow = Number(button.dataset.window);
    overviewActions();
    renderOverviewLive();
  }));
}

// The model Ares is serving: the active configuration when it is loaded,
// otherwise one a request loaded (Ares loads any applied configuration a
// request names), otherwise the active one.
function servedModel(stats) {
  const models = stats?.models || [];
  const active = models.find((m) => m.id === stats.active_config);
  if (active?.loaded) return active;
  return models.find((m) => m.loaded) || models.find((m) => m.status === 'loading') || active;
}

// The configuration Ares serves, with the settings that shape it and the
// controls for the process, so the Overview says in one place what is running.
function nowServingHtml(shownId, process, model, stats) {
  const config = state.configs.find((c) => c.id === shownId);
  const running = process.status === 'running';
  const controls = `
    ${running ? '<button type="button" id="stop-ares">Stop</button>' : '<button type="button" id="start-ares">Start</button>'}
    <button type="button" id="restart-ares">Restart Ares</button>
    ${model?.loaded ? `<button type="button" id="unload-active" data-id="${esc(model.id)}">Unload</button>` : ''}`;
  const activeId = stats?.active_config;
  const models = stats?.models || [];
  const others = models.filter((m) => m.loaded && m.id !== shownId).map((m) => m.id);
  const failed = models.filter((m) => m.status === 'failed' || m.error).map((m) => `${m.id}: ${m.reason || m.error || 'failed to load'}`);
  const notes = [
    activeId && activeId !== shownId ? `Loaded by a request; the active configuration is ${activeId}.` : null,
    others.length ? `Also loaded: ${others.join(', ')}.` : null,
  ].filter(Boolean);
  const failures = failed.length ? `<span class="error small">${esc(failed.join(' · '))}</span>` : '';
  if (!config) {
    return `<div><span class="eyebrow">Ares ${esc(process.status || 'stopped')}</span>
        <strong class="now-name">No active configuration</strong>
        <span class="muted small">Pick one with Switch configuration, or on the Configurations page.</span>${failures}</div>
      <div class="actions">${controls}<a class="button-link" href="/configs" data-link>Configurations</a></div>`;
  }
  const o = config.options || {};
  const list = (v) => (Array.isArray(v) ? v.join(',') : v);
  const cap = config.exclusive_vram || state.settings?.ares?.server?.vram;
  const facts = [
    o.context ? `context ${Number(o.context).toLocaleString()}` : 'context: fills free VRAM',
    `parallel ${o.parallel ?? 4}`,
    `K/V ${o.kv || 'q8'}`,
    o.drafters ? `drafters ${list(o.drafters)}` : null,
    o.ram ? `RAM ${o.ram}` : null,
    cap ? `${config.exclusive_vram ? 'exclusive VRAM' : 'VRAM cap'} ${cap}` : null,
    o.mmproj ? 'images on' : null,
  ].filter(Boolean);
  const label = running ? (model?.loaded ? 'Now serving' : `Active · ${model?.status || 'not loaded'}`) : `Ares ${process.status || 'stopped'}`;
  return `<div>
      <span class="eyebrow">${esc(label)}</span>
      <strong class="now-name">${esc(config.name || config.id)}</strong>
      <span class="mono muted small">${esc(facts.join(' · '))}</span>
      ${notes.length ? `<span class="muted small">${esc(notes.join(' '))}</span>` : ''}
      ${failures}
    </div>
    <div class="actions">${controls}<a class="button-link" href="/configs" data-link>Edit configuration</a></div>`;
}

// What the switcher lists; it is rebuilt only when this changes.
function configSwitchKey() {
  return JSON.stringify([state.stats?.active_config, state.configs.map((c) => [c.id, c.name, c.applied])]);
}

// Activates another configuration from the Overview: the same call as
// Activate on the Configurations page. Only applied configurations can run.
function configSwitchHtml() {
  const active = state.stats?.active_config;
  const configs = [...state.configs].sort((a, b) => (a.name || a.id).localeCompare(b.name || b.id));
  const options = configs.map((c) => {
    const notes = [c.id === active ? 'active' : '', c.applied ? '' : 'not applied'].filter(Boolean).join(', ');
    return `<option value="${esc(c.id)}" ${c.id === active ? 'selected' : ''} ${c.applied ? '' : 'disabled'}>${esc(c.name || c.id)}${notes ? ` (${esc(notes)})` : ''}</option>`;
  }).join('');
  return `<div id="config-switch" class="config-switch" data-key="${esc(configSwitchKey())}">
    <label for="switch-config" class="muted small">Switch configuration</label>
    <div class="switch-row">
      <select id="switch-config" ${configs.length ? '' : 'disabled'}>${options || '<option>No configurations yet</option>'}</select>
      <button type="button" id="switch-activate" ${configs.length ? '' : 'disabled'}>Activate</button>
    </div>
    <span class="muted small">Loads it now. Ares restarts when it runs on another Ares build.</span>
  </div>`;
}

function bindConfigSwitch() {
  $('#switch-activate')?.addEventListener('click', async () => {
    const id = $('#switch-config')?.value;
    if (!id) return;
    if (id === state.stats?.active_config && servedModel(state.stats)?.loaded) {
      toast(`${id} is already active and loaded`);
      return;
    }
    try {
      const result = await api(`/_easy/api/v1/configs/${encodeURIComponent(id)}/activate`, {
        method: 'POST',
        body: { unload_others: false },
      });
      toast(result.restarted ? 'Ares restarted for this configuration' : 'Model loading');
      await refreshAll();
    } catch (error) { toast(error.message, 'error'); }
  });
}

// A tile with a big live value and, on the right, a second value (the
// request's own average, or the other half of a pair).
function tile(label, value, unit, note, side) {
  const sideHtml = side ? `<span class="tile-side">
      <span class="tile-side-value">${side.value}${side.unit ? ` <small>${esc(side.unit)}</small>` : ''}</span>
      ${side.label ? `<span class="muted small">${esc(side.label)}</span>` : ''}
    </span>` : '';
  return `<div class="card tile">
    <div class="tile-head"><span class="tile-label">${esc(label)}</span>${side?.heading ? `<span class="tile-label">${esc(side.heading)}</span>` : ''}</div>
    <div class="tile-row">
      <span class="tile-value">${value}${unit ? ` <small>${esc(unit)}</small>` : ''}</span>
      ${sideHtml}
    </div>
    <span class="muted small">${esc(note)}</span>
  </div>`;
}

// Prompt reading speed of one request: the tokens not taken from the cache
// over the time Ares spent reading them.
// 30812 → "30.8K", for token counts in tiles.
function tokensShort(n) {
  if (n >= 1e6) return `${(n / 1048576).toFixed(n >= 1e7 ? 0 : 2)}M`;
  if (n >= 1000) return `${(n / 1000).toFixed(n >= 1e5 ? 0 : 1)}K`;
  return String(n);
}

function prefillSpeed(r) {
  if (!r || !(r.prompt_ms > 0) || r.prompt_tokens == null) return null;
  const read = r.prompt_tokens - (r.cached_tokens || 0);
  return read > 0 ? (read * 1000) / r.prompt_ms : null;
}

function mean(values) {
  const known = values.filter((v) => v != null && Number.isFinite(v));
  return known.length ? known.reduce((a, b) => a + b, 0) / known.length : null;
}

// The speeds the tiles show on their right: the running request's average
// so far (from the chart samples since it was taken; its reading speed from
// Ares' log once the prompt is read), or the last finished request's.
function requestSpeeds(stats) {
  const recent = stats.requests?.recent || [];
  const running = recent.filter((r) => r.status === 'running');
  if (running.length) {
    const since = Math.min(...running.map((r) => r.taken_at)) * 1000;
    const points = state.history.filter((p) => p.at >= since);
    const average = (key) => mean(points.map((p) => p[key]).filter((v) => v > 0));
    const one = running.length === 1 ? running[0] : null;
    return {
      label: one ? 'this request, average' : `${running.length} running, average`,
      generated: average('generated'),
      prompt: prefillSpeed(one) ?? average('prompt'),
      request: one,
    };
  }
  const last = recent.find((r) => r.status === 'done');
  return { label: 'last request', generated: last?.decode_tps ?? null, prompt: prefillSpeed(last), request: last };
}

function speedTilesHtml(models, active, stats) {
  const sum = (key) => models.reduce((total, m) => total + (m[key] || 0), 0);
  const m = active || {};
  const config = state.configs.find((c) => c.id === m.id);
  const slots = config?.options?.parallel ?? 4;
  const pct = (v) => (v == null ? '—' : (v * 100).toFixed(0));
  const speeds = requestSpeeds(stats);
  const r = speeds.request;
  const promptNote = r?.prompt_tokens != null
    ? `${Number(r.prompt_tokens).toLocaleString()} tokens${r.cached_tokens ? `, ${Number(r.cached_tokens).toLocaleString()} cached` : ''}`
    : 'prompt tokens processed per second';
  return `<section class="tiles four" aria-label="Speed">
    ${tile('Generating', sum('generated_tokens_per_s').toFixed(1), 'tok/s',
      m.draft_acceptance != null ? `drafts ${pct(m.draft_acceptance)} % accepted` : 'tokens written per second',
      { value: speeds.generated != null ? speeds.generated.toFixed(1) : '—', label: speeds.label })}
    ${tile('Reading prompts', sum('prompt_tokens_per_s').toFixed(0), 'tok/s', promptNote,
      { value: speeds.prompt != null ? Math.round(speeds.prompt).toLocaleString() : '—', label: speeds.label })}
    ${tile('First token', m.ttft_ms != null ? (m.ttft_ms / 1000).toFixed(2) : '—', 's',
      'time to the first token, recent requests',
      { heading: 'Reuse', value: pct(m.cache_hit_ratio), unit: '%', label: 'prompt taken from the cache' })}
    ${tile('Context in use', m.context_used != null ? tokensShort(m.context_used) : '—',
      m.context_room ? `of ${tokensShort(m.context_room)}` : '',
      `${plural(slots, 'parallel slot')} · ${sum('requests_per_min').toFixed(1)} requests a minute`,
      { heading: 'Requests', value: String(sum('sequences')), label: 'running' })}
  </section>`;
}

// Bytes a second, in decimal units as disks and nvidia-smi give them.
function rateText(n) {
  if (n == null) return '—';
  const units = ['B/s', 'kB/s', 'MB/s', 'GB/s'];
  let value = Number(n);
  let i = 0;
  while (value >= 1000 && i < units.length - 1) { value /= 1000; i++; }
  return `${value.toFixed(value >= 10 || i === 0 ? 0 : 1)} ${units[i]}`;
}

// GPU memory by owner (Ares, other programs, the driver), from nvidia-smi.
function gpuMemoryHtml(gpu) {
  const total = gpu.memory_total || 0;
  if (!total) return '';
  const ares = gpu.ares_memory ?? null;
  const reserved = gpu.reserved_memory || 0;
  const used = gpu.memory_used || 0;
  const others = ares == null ? null : Math.max(0, used - reserved - ares);
  const free = Math.max(0, total - used);
  const parts = ares == null
    ? [['used', 'In use', used - reserved], ['driver', 'Driver', reserved]]
    : [['ares', 'Ares', ares], ['others', 'Other programs', others], ['driver', 'Driver', reserved]];
  const pct = (v) => `${((100 * Math.max(0, v)) / total).toFixed(2)}%`;
  return `<div class="owner-block">
    <div class="mem-pool-head"><strong>${esc(gpu.name)}</strong><span class="mono">${esc(bytes(used))} of ${esc(bytes(total))}</span></div>
    <div class="owner-bar" role="img" aria-label="${esc(parts.map(([, l, v]) => `${l} ${bytes(v)}`).join(', '))}, free ${esc(bytes(free))}">
      ${parts.map(([key, l, v]) => `<span class="own-${key}" style="width:${pct(v)}" title="${esc(`${l}: ${bytes(v)}`)}"></span>`).join('')}
    </div>
    <div class="owner-legend">
      ${parts.map(([key, l, v]) => `<span><i class="own-${key}"></i>${esc(l)} ${esc(bytes(v))}</span>`).join('')}
      <span><i class="own-free"></i>Free ${esc(bytes(free))}</span>
    </div>
    <div class="mini-stats">
      <div><span class="muted small">GPU busy</span><strong>${gpu.utilization != null ? `${gpu.utilization.toFixed(0)} %` : '—'}</strong></div>
      <div><span class="muted small">Temperature</span><strong>${gpu.temperature != null ? `${gpu.temperature.toFixed(0)} °C` : '—'}</strong></div>
      <div><span class="muted small">Power</span><strong>${gpu.power_w != null ? `${gpu.power_w.toFixed(0)} W` : '—'}</strong></div>
    </div>
  </div>`;
}

function computerHtml(stats) {
  const host = stats.host || {};
  const gpus = stats.gpus || [];
  const ramTotal = host.ram_total || 0;
  const aresRam = host.ares_ram ?? null;
  const other = Math.max(0, (host.ram_used || 0) - (aresRam || 0));
  const pct = (v) => (ramTotal ? `${((100 * v) / ramTotal).toFixed(2)}%` : '0%');
  const pcie = (key) => (gpus.some((g) => g[key] != null) ? gpus.reduce((sum, g) => sum + (g[key] || 0), 0) : null);
  return `<section class="card computer" aria-label="This computer">
    <div class="card-head"><h2>This computer</h2><span class="muted small">${stats.gpu_error ? esc(stats.gpu_error) : `CPU ${(host.cpu_usage ?? 0).toFixed(0)} % · load ${(host.load1 ?? 0).toFixed(2)}`}</span></div>
    ${gpus.map(gpuMemoryHtml).join('') || '<p class="muted small">No GPU data. Is nvidia-smi installed?</p>'}
    <div class="owner-block">
      <div class="mem-pool-head"><strong>RAM</strong><span class="mono">${esc(bytes(host.ram_used))} of ${esc(bytes(ramTotal))} in use</span></div>
      <div class="owner-bar thin">
        ${aresRam != null ? `<span class="own-ares" style="width:${pct(aresRam)}" title="Ares: ${esc(bytes(aresRam))}"></span>` : ''}
        <span class="own-others" style="width:${pct(other)}" title="Everything else: ${esc(bytes(other))}"></span>
      </div>
      <span class="muted small">${aresRam != null ? `Ares holds ${esc(bytes(aresRam))}, including its prompt cache, which it gives back when other programs need RAM.` : 'Ares is not running.'}${host.swap_used ? ` Swap in use: ${esc(bytes(host.swap_used))}.` : ''}</span>
    </div>
    <div class="mini-stats two">
      <div title="Traffic over PCIe to and from the GPU${gpus.length > 1 ? 's, all together' : ''}"><span class="muted small">PCIe in / out</span><strong class="mono">${esc(rateText(pcie('pcie_rx')))} · ${esc(rateText(pcie('pcie_tx')))}</strong></div>
      <div title="All physical disks together"><span class="muted small">SSD read / write</span><strong class="mono">${esc(rateText(host.disk_read))} · ${esc(rateText(host.disk_write))}</strong></div>
    </div>
  </section>`;
}

// Averages over the last ten finished requests, from Ares' log. While a test
// run or tuning job runs (`testing` is "test run" or "tuning job"), the
// requests are its own, from its Ares.
function lastRequestsHtml(requests, testing) {
  const finished = (requests?.recent || []).filter((r) => r.status === 'done' || r.status === 'failed').slice(0, 10);
  const done = finished.filter((r) => r.status === 'done');
  const failed = finished.length - done.length;
  const withCache = done.filter((r) => r.prompt_tokens && r.cached_tokens != null);
  const prompts = withCache.reduce((sum, r) => sum + r.prompt_tokens, 0);
  const reuse = prompts ? withCache.reduce((sum, r) => sum + r.cached_tokens, 0) / prompts : null;
  const writing = mean(done.map((r) => r.decode_tps));
  const reading = mean(done.map(prefillSpeed));
  const first = mean(done.map((r) => r.first_token_ms));
  const drafts = mean(done.map((r) => r.drafts_accepted));
  const promptTokens = mean(done.map((r) => r.prompt_tokens));
  const generated = mean(done.map((r) => r.generated));
  const cell = (label, value) => `<div><span class="muted small">${esc(label)}</span><strong class="mono">${value}</strong></div>`;
  const body = finished.length
    ? `<div class="mini-stats six">
        ${cell('Writing', writing != null ? `${writing.toFixed(1)} tok/s` : '—')}
        ${cell('Reading', reading != null ? `${Math.round(reading).toLocaleString()} tok/s` : '—')}
        ${cell('First token', first != null ? `${(first / 1000).toFixed(2)} s` : '—')}
        ${cell('Prompt reuse', reuse != null ? `${Math.round(reuse * 100)} %` : '—')}
        ${cell('Drafts accepted', drafts != null ? `${Math.round(drafts * 100)} %` : '—')}
        ${cell('Failed', `${failed} of ${finished.length}`)}
      </div>
      <span class="muted small">On average ${promptTokens != null ? `${Math.round(promptTokens).toLocaleString()} prompt tokens` : '— prompt tokens'} and ${generated != null ? `${Math.round(generated).toLocaleString()} tokens written` : '— tokens written'} a request.</span>`
    : '<p class="muted small">No finished requests since Easy-Ares started.</p>';
  return `<div class="card">
    <div class="card-head"><h2>Last ${finished.length === 1 ? 'request' : `${finished.length || 10} requests`}</h2><span class="muted small">${esc(testing ? `averages of the ${testing}'s test requests` : "averages, from Ares' log")}</span></div>
    ${body}
  </div>`;
}

// The newest requests, from Ares' log: counts and timings, never text.
function recentRequestsHtml(requests, testing) {
  if (!requests) return '';
  const list = requests.recent || [];
  const secs = (ms) => (ms == null ? '—' : ms < 10000 ? `${(ms / 1000).toFixed(1)} s` : `${Math.round(ms / 1000)} s`);
  const time = (at) => new Date(at * 1000).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  const open = [requests.running ? `${requests.running} running` : '', requests.waiting ? `${requests.waiting} waiting` : ''].filter(Boolean).join(' · ') || 'none open';
  const rows = list.map((r) => {
    const cached = r.prompt_tokens && r.cached_tokens != null ? ` <span class="muted small">${Math.round((100 * r.cached_tokens) / r.prompt_tokens)} % cached</span>` : '';
    const generated = r.generated != null ? `${Number(r.generated).toLocaleString()}${r.thinking ? ` <span class="muted small">${Number(r.thinking).toLocaleString()} thinking</span>` : ''}` : '—';
    const status = r.status === 'done' || r.status === 'failed' ? (r.finish || r.status) : r.status;
    const statusClass = r.status === 'failed' ? 'failed' : r.status === 'done' ? (r.finish === 'stop' || r.finish === 'length' ? 'loaded' : '') : 'loading';
    return `<tr>
      <td class="mono">${esc(time(r.taken_at))}</td>
      <td><strong>${esc(r.model)}</strong></td>
      <td><span class="status ${statusClass}">${esc(status)}</span>${r.error ? `<div class="error small">${esc(r.error)}</div>` : ''}</td>
      <td class="mono right">${r.prompt_tokens != null ? Number(r.prompt_tokens).toLocaleString() : '—'}${cached}</td>
      <td class="mono right">${esc(secs(r.first_token_ms))}</td>
      <td class="mono right">${r.decode_tps != null ? `${r.decode_tps.toFixed(1)}` : '—'}</td>
      <td class="mono right">${generated}</td>
      <td class="mono right">${r.drafts_accepted != null ? `${Math.round(r.drafts_accepted * 100)} %` : '—'}</td>
    </tr>`;
  }).join('');
  return `<div class="card">
    <div class="card-head"><h2>${testing ? `Recent test requests` : 'Recent requests'}</h2><span class="muted small">${esc(open)} · ${esc(testing ? `the ${testing}'s, from its Ares' log` : "from Ares' log")}, counts and timings only</span></div>
    <div class="table-wrap"><table>
      <thead><tr><th>Taken</th><th>Model</th><th>Result</th><th class="right">Prompt tokens</th><th class="right">First token</th><th class="right">Writing tok/s</th><th class="right">Generated</th><th class="right">Drafts</th></tr></thead>
      <tbody>${rows || '<tr><td colspan="8" class="empty">No requests since Easy-Ares started.</td></tr>'}</tbody>
    </table></div>
  </div>`;
}

const chartLegend = (items) => `<span class="chart-legend">${items.map(([cls, label]) => `<span><i class="${cls}"></i>${esc(label)}</span>`).join('')}</span>`;

// The parts of the page that change with every sample.
function overviewParts() {
  const stats = state.stats || {};
  const process = stats.process || state.status?.process || {};
  const models = stats.models || [];
  const served = servedModel(stats);
  return {
    banner: [
      stats.testing ? `<div class="banner">A ${esc(stats.testing)} is running on its own Ares. Clients get 503 until it ends; the requests below are its test requests, not theirs.</div>` : '',
      stats.pending ? `<div class="banner warn">There are configuration changes not applied to Ares. <button class="primary" id="apply-pending">Apply &amp; restart</button></div>` : '',
    ].join(''),
    serving: nowServingHtml(served?.id || stats.active_config, process, served, stats),
    live: `
      ${speedTilesHtml(models, served, stats)}

      <div class="grid two">
        <div class="card chart-card fill">
          <div class="card-head"><h2>Tokens per second</h2>${chartLegend([['line-green dashed', 'reading prompts (left)'], ['line-accent', 'generating (right)']])}</div>
          <div class="chart-box"><canvas id="chart-tokens"></canvas></div>
          <span class="muted small">${chartWindowLabel()} · each axis scales to its own line</span>
        </div>
        ${computerHtml(stats)}
      </div>

      <div class="grid two adv-only">
        <div class="card chart-card">
          <div class="card-head"><h2>GPU busy and VRAM</h2>${chartLegend([['line-amber', 'busy (left)'], ['line-green', 'VRAM in use (right)']])}</div>
          <canvas id="chart-gpu" height="170"></canvas>
          <span class="muted small">${chartWindowLabel()}</span>
        </div>
        <div class="card chart-card">
          <div class="card-head"><h2>PCIe and SSD</h2>${chartLegend([['line-accent', 'PCIe in'], ['line-accent faint', 'out'], ['line-pink dashed', 'SSD read'], ['line-pink dashed faint', 'write']])}</div>
          <canvas id="chart-io" height="170"></canvas>
          <span class="muted small">${chartWindowLabel()} · PCIe is the driver's short sample, every 2 s</span>
        </div>
      </div>

      <div class="basic-up page-stack">
        ${lastRequestsHtml(stats.requests, stats.testing)}
        ${recentRequestsHtml(stats.requests, stats.testing)}
      </div>
      ${(stats.warnings || []).length ? `<div class="card warnings">${stats.warnings.map((w) => `<div>⚠ ${esc(w)}</div>`).join('')}</div>` : ''}`,
  };
}

function overviewHtml() {
  const parts = overviewParts();
  return `
    <div id="overview-root" class="page-stack">
      <div id="overview-banner">${parts.banner}</div>
      <section class="card now-serving" aria-label="Now serving">
        <div id="now-serving-live">${parts.serving}</div>
        ${configSwitchHtml()}
      </section>
      <div id="overview-live" class="page-stack">${parts.live}</div>
    </div>`;
}

function bindOverview() {
  const actions = {
    'start-ares': () => api('/_easy/api/v1/ares/start', { method: 'POST', body: {} }).then(() => toast('Starting Ares')).catch((e) => toast(e.message, 'error')),
    'stop-ares': () => confirm('Stop Ares? Requests fail until it is started again.') && api('/_easy/api/v1/ares/stop', { method: 'POST', body: {} }).then(() => toast('Stopping Ares')).catch((e) => toast(e.message, 'error')),
    'restart-ares': () => api('/_easy/api/v1/ares/restart', { method: 'POST', body: {} }).then(() => toast('Restarting Ares')).catch((e) => toast(e.message, 'error')),
    'unload-active': () => {
      const id = $('#unload-active')?.dataset.id;
      if (!id) return;
      api(`/_easy/api/v1/configs/${encodeURIComponent(id)}/unload`, { method: 'POST', body: {} }).then(() => toast('Unloading the model')).catch((e) => toast(e.message, 'error'));
    },
    'apply-pending': () => api('/_easy/api/v1/apply', { method: 'POST', body: {} }).then((r) => toast(`Applying ${r.operation_id}`)).catch((e) => toast(e.message, 'error')),
  };
  for (const [id, fn] of Object.entries(actions)) {
    const el = document.getElementById(id);
    if (el) el.addEventListener('click', fn);
  }
}

function drawAllCharts() {
  if (state.page !== '/') return;
  const since = Date.now() - (state.chartWindow || 300) * 1000;
  const history = state.history.filter((point) => point.at >= since);
  const values = (key) => history.map((p) => p[key] || 0);
  drawChart($('#chart-tokens'), [
    { values: values('prompt'), color: 'var(--accent-2)', dashed: true },
    { values: values('generated'), color: 'var(--accent)', axis: 'right' },
  ], { min: 0, color: 'var(--accent-2)', right: { min: 0, color: 'var(--accent)' } });
  const vramTotal = (state.stats?.gpus || []).reduce((sum, g) => sum + (g.memory_total || 0), 0);
  drawChart($('#chart-gpu'), [
    { values: values('vram'), color: 'var(--accent-2)', fill: true, axis: 'right' },
    { values: values('gpu'), color: 'var(--accent-3)' },
  ], { min: 0, max: 100, suffix: '%', color: 'var(--accent-3)', right: { min: 0, max: vramTotal || undefined, format: humanBytes, color: 'var(--accent-2)' } });
  drawChart($('#chart-io'), [
    { values: values('pcie_tx'), color: 'var(--accent)', alpha: 0.4 },
    { values: values('disk_write'), color: 'var(--seg-images)', dashed: true, alpha: 0.4 },
    { values: values('pcie_rx'), color: 'var(--accent)' },
    { values: values('disk_read'), color: 'var(--seg-images)', dashed: true },
  ], { min: 0, format: rateText });
}

function cssColor(color) {
  const name = color.startsWith('var(') ? color.slice(4, -1) : null;
  return (name && getComputedStyle(document.documentElement).getPropertyValue(name).trim()) || color;
}

// A line chart. Series with `axis: 'right'` use their own scale, labelled on
// the right (options.right); each axis grows to fit its own lines.
function drawChart(canvas, series, options = {}) {
  if (!canvas) return;
  const dpr = window.devicePixelRatio || 1;
  const width = canvas.clientWidth || 500;
  const height = canvas.clientHeight || 160;
  canvas.width = Math.max(1, Math.floor(width * dpr));
  canvas.height = Math.max(1, Math.floor(height * dpr));
  const ctx = canvas.getContext('2d');
  ctx.scale(dpr, dpr);
  ctx.clearRect(0, 0, width, height);
  const grid = cssColor('var(--grid)') || '#333';
  const muted = cssColor('var(--muted)') || '#888';
  const right = options.right;
  const pad = { left: 56, right: right ? 60 : 10, top: 10, bottom: 20 };
  const plotW = width - pad.left - pad.right;
  const plotH = height - pad.top - pad.bottom;
  const scaleOf = (axis) => {
    const opts = axis === 'right' ? right : options;
    const all = series.filter((s) => (s.axis || 'left') === axis).flatMap((s) => s.values).filter((v) => Number.isFinite(v));
    let max = opts.max ?? Math.max(1, ...all) * 1.15;
    if (opts.min != null) max = Math.max(max, opts.min + 1);
    return max;
  };
  const maxes = { left: scaleOf('left'), right: right ? scaleOf('right') : 1 };
  const label = (opts, value) => (opts.format ? opts.format(value) : `${value.toFixed(value >= 100 ? 0 : 1)}${opts.suffix || ''}`);
  ctx.strokeStyle = grid;
  ctx.lineWidth = 1;
  ctx.font = '11px system-ui, sans-serif';
  for (let i = 0; i <= 4; i++) {
    const y = pad.top + (plotH * i) / 4;
    ctx.beginPath();
    ctx.moveTo(pad.left, y);
    ctx.lineTo(width - pad.right, y);
    ctx.stroke();
    ctx.fillStyle = right && options.color ? cssColor(options.color) : muted;
    ctx.textAlign = 'left';
    ctx.fillText(label(options, maxes.left - (maxes.left * i) / 4), 4, y + 4);
    if (right) {
      ctx.fillStyle = right.color ? cssColor(right.color) : muted;
      ctx.textAlign = 'right';
      ctx.fillText(label(right, maxes.right - (maxes.right * i) / 4), width - 4, y + 4);
    }
  }
  ctx.textAlign = 'left';
  const count = historyLength(series);
  for (const s of series) {
    if (s.values.length === 0) continue;
    const max = maxes[s.axis || 'left'];
    ctx.beginPath();
    ctx.strokeStyle = cssColor(s.color);
    ctx.lineWidth = 2;
    ctx.globalAlpha = s.alpha ?? 1;
    if (s.dashed) ctx.setLineDash([4, 3]); else ctx.setLineDash([]);
    s.values.forEach((value, index) => {
      const x = pad.left + (count <= 1 ? 0 : (plotW * index) / (count - 1));
      const y = pad.top + plotH - (Math.max(0, Math.min(max, value || 0)) / max) * plotH;
      if (index === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
    });
    ctx.stroke();
    if (s.fill) {
      ctx.lineTo(pad.left + (count <= 1 ? 0 : (plotW * (s.values.length - 1)) / (count - 1)), pad.top + plotH);
      ctx.lineTo(pad.left, pad.top + plotH);
      ctx.closePath();
      ctx.globalAlpha = 0.12;
      ctx.fillStyle = ctx.strokeStyle;
      ctx.fill();
    }
    ctx.globalAlpha = 1;
  }
  ctx.setLineDash([]);
}

function historyLength(series) {
  return Math.max(0, ...series.map((s) => s.values.length));
}

// ---------------------------------------------------------------------------
// Configurations

async function loadConfigs() {
  const [configs, options, models, settings, moved] = await Promise.all([
    api('/_easy/api/v1/configs'),
    api('/_easy/api/v1/options'),
    api('/_easy/api/v1/models/scan'),
    api('/_easy/api/v1/settings'),
    api('/_easy/api/v1/configs/moved').catch(() => ({ moved: [] })),
  ]);
  state.moved = moved.moved || [];
  state.configs = configs.configs || [];
  state.configPending = configs.pending;
  state.options = options.options || [];
  state.groups = options.groups || [];
  state.groupNotes = options.group_notes || {};
  state.build = options.build || null;
  state.models = models.models || [];
  state.settings = settings;
  applyUiSettings(settings.ui);
}

let configsTimer = null;
function refreshConfigsSoon() {
  clearTimeout(configsTimer);
  configsTimer = setTimeout(() => loadConfigs().then(renderConfigs).catch((e) => toast(e.message, 'error')), 800);
}

function renderConfigsPage() {
  const view = $('#view');
  if (!state.hardware) loadHardware();
  if (!state.options.length) {
    view.innerHTML = `<div class="empty">Loading configuration catalog…</div>`;
    loadConfigs().then(renderConfigs).catch((e) => { view.innerHTML = `<div class="error">${esc(e.message)}</div>`; });
    return;
  }
  renderConfigs();
}

// Text struck through with U+0336, since a native <select> ignores CSS
// text-decoration on its options.
function struck(text) {
  return [...text].map((c) => (c === ' ' ? c : `${c}̶`)).join('');
}

// The Model menu. Models whose architecture Ares does not run come last,
// grey and struck through; one stays pickable only while it is selected.
function modelSelectOptions(models, selected) {
  const sorted = [...models].sort((a, b) => Number(b.ares_runs) - Number(a.ares_runs));
  return `<option value="">All models</option>${sorted.map((m) => {
    const label = `${m.name}${m.quant ? ` · ${m.quant}` : ''}${m.context_length ? ` · ${m.context_length}` : ''}`;
    const isSelected = samePath(m.path, selected);
    if (m.ares_runs) return `<option value="${esc(m.path)}" ${isSelected ? 'selected' : ''}>${esc(label)}</option>`;
    const why = `Ares does not run ${m.architecture || 'this'} models`;
    return `<option value="${esc(m.path)}" class="unsupported" title="${esc(why)}" ${isSelected ? 'selected' : 'disabled'}>${esc(struck(label))} — ${esc(why)}</option>`;
  }).join('')}`;
}

function modelPathOptions() {
  return state.models.map((m) => `<option value="${esc(m.path)}">${esc(m.name)}</option>`).join('');
}

// Scan the model folders again and update the model lists in place, so a
// model added to a folder shows up without losing unsaved edits.
async function rescanModels() {
  const scan = await api('/_easy/api/v1/models/scan');
  const before = state.models.length;
  state.models = scan.models || [];
  const select = $('#model-select');
  if (!select) { renderConfigs(); return; }
  select.innerHTML = modelSelectOptions(state.models.filter((m) => m.kind === 'model'), state.selectedModel || '');
  const paths = $('#model-paths');
  if (paths) paths.innerHTML = modelPathOptions();
  const moved = await api('/_easy/api/v1/configs/moved').catch(() => null);
  if (moved) {
    state.moved = moved.moved || [];
    const banner = movedBanner();
    const old = $('.moved-banner');
    if (old) old.outerHTML = banner;
    else if (banner) select.closest('.config-toolbar')?.insertAdjacentHTML('beforebegin', banner);
    $('#update-moved')?.addEventListener('click', updateMoved);
  }
  const added = state.models.length - before;
  toast(added > 0 ? `Found ${plural(added, 'new model file')}` : 'Model folders scanned', 'success');
}

const FILE_FIELD = { model: 'model', mmproj: 'image projector', drafters: 'drafter', 'draft-vocab': 'drafter vocabulary', 'chat-template-file': 'chat template' };

// Configurations naming files that no longer exist (a model moved to another
// folder), with where each file is now. Apply is refused until they are fixed.
function movedBanner() {
  const moved = state.moved || [];
  if (!moved.length) return '';
  const configs = new Set(moved.map((m) => m.config)).size;
  const fixable = moved.filter((m) => m.to).length;
  const lines = moved.map((m) => {
    const where = m.to
      ? `is now <code>${esc(m.to)}</code>`
      : m.found.length > 1
        ? `is in ${m.found.length} places in the model folders; choose one in the configuration`
        : 'was not found in the model folders; choose the file in the configuration or delete it';
    return `<li><strong>${esc(m.config)}</strong>: ${esc(FILE_FIELD[m.field] || m.field)} <code>${esc(m.from)}</code> ${where}</li>`;
  }).join('');
  return `<div class="banner warn moved-banner">
    <span><strong>Files moved.</strong> ${plural(configs, 'configuration')} ${configs === 1 ? 'names' : 'name'} files that no longer exist, so <strong>Apply &amp; restart</strong> is refused until ${configs === 1 ? 'it is' : 'they are'} fixed.</span>
    ${fixable ? `<button type="button" class="small primary" id="update-moved">Update ${plural(fixable, 'path')}</button>` : ''}
    <ul class="moved-list">${lines}</ul>
  </div>`;
}

async function updateMoved() {
  try {
    const result = await api('/_easy/api/v1/configs/moved', { method: 'POST', body: {} });
    if (result.updated.includes(state.configDraft?.id)) state.configDraft = null;
    toast(`Updated ${plural(result.updated.length, 'configuration')}; each one's history can undo it`, 'success');
    await loadConfigs();
    renderConfigs();
  } catch (error) {
    toast(error.message, 'error');
  }
}

// ---- Auto mode: a card per configuration ---------------------------------
// No settings on screen: a configuration is made and changed with the
// wizard. The card says what it is, whether it fits, and offers the few
// actions that need no settings.

function configSummary(c) {
  const o = c.options || {};
  return [
    o.context ? `${tokensLabel(Number(o.context))} context` : null,
    o.parallel ? `${o.parallel} at a time` : null,
    c.tuned?.objective ? `tuned for ${c.tuned.objective}` : null,
  ].filter(Boolean).join(' · ');
}

function configCardHtml(c) {
  const model = (state.models || []).find((m) => samePath(m.path, c.model));
  const badges = [
    c.active ? '<span class="badge active">active</span>' : '',
    c.favorite ? '<span class="badge favorite">favorite</span>' : '',
    !c.applied ? '<span class="badge pending">not applied</span>' : '',
    c.model_exists === false ? '<span class="badge pending">model file missing</span>' : '',
  ].join('');
  return `<article class="card config-card" data-config="${esc(c.id)}">
    <div class="badges"><h2>${esc(c.name || c.id)}</h2>${badges}</div>
    <p class="muted small">${esc([model?.name || c.model.split('/').pop(), modelSize(c.model)].filter(Boolean).join(' · '))}</p>
    <p class="small">${esc(configSummary(c)) || '&nbsp;'}</p>
    <p class="small config-fit" data-fit="${esc(c.id)}"><span class="muted">Checking the fit…</span></p>
    <p class="muted small mono">Model name for clients: ${esc(c.id)}</p>
    <div class="actions">
      ${c.active ? '' : `<button type="button" class="small" data-card-action="activate" ${c.applied ? '' : 'disabled title="Not applied yet: Change settings applies it."'}>Use now</button>`}
      <button type="button" class="small ghost" data-card-action="favorite" title="Favorites are the models clients see in /v1/models.">${c.favorite ? '★ Favorite' : '☆ Favorite'}</button>
      <button type="button" class="small" data-card-action="change" title="Choose how you use it, tune it again, and restart Ares with it.">Change settings</button>
      <button type="button" class="small ghost danger" data-card-action="delete">Delete</button>
    </div>
  </article>`;
}

function renderConfigCards() {
  const view = $('#view');
  setPageActions('<button id="new-config" class="primary">New configuration</button>');
  const configs = state.configs || [];
  view.innerHTML = `
    ${movedBanner()}
    ${configs.length ? `<div class="config-cards">${configs.map(configCardHtml).join('')}</div>`
    : '<div class="card"><p>No configuration yet.</p><p class="muted small">New configuration finds your models, picks settings that suit this machine and starts Ares with one.</p></div>'}`;
  $('#new-config')?.addEventListener('click', () => startWizard('new'));
  $('#update-moved')?.addEventListener('click', updateMoved);
  $$('[data-card-action]', view).forEach((button) => button.addEventListener('click', () => {
    const id = button.closest('[data-config]').dataset.config;
    cardAction(button.dataset.cardAction, id);
  }));
  configs.forEach(fillCardFit);
}

async function fillCardFit(c) {
  const box = $(`[data-fit="${CSS.escape(c.id)}"]`);
  if (!box) return;
  try {
    const e = await api('/_easy/api/v1/configs/estimate', { method: 'POST', body: { model: c.model, options: c.options || {}, exclusive_vram: c.exclusive_vram || '' } });
    const cls = e.status === 'over' ? 'over' : e.status === 'tight' ? 'over-trained' : 'fits';
    box.innerHTML = `<span class="tier-fit ${cls}">${esc(e.headline || e.status || '')}</span>`;
  } catch {
    box.innerHTML = '';
  }
}

async function cardAction(action, id) {
  const c = (state.configs || []).find((x) => x.id === id);
  if (!c) return;
  state.configDraft = clone(c);
  state.selectedConfig = id;
  if (action === 'change') { startWizard('change', id); return; }
  if (action === 'favorite') { await favoriteConfig(); return; }
  if (action === 'activate') { await activateConfig(); return; }
  if (action === 'delete') {
    // No drafts in Auto: Ares stops offering an applied configuration at
    // once. With none left there is nothing to apply, so Ares stops.
    const last = (state.configs || []).length === 1;
    const effect = !c.applied ? '' : last ? ' Ares stops: it is the last configuration.' : ' Ares restarts without it.';
    if (!confirm(`Delete "${c.name}"?${effect} It stays in the trash for 30 days.`)) return;
    if (!(await deleteConfig({ quiet: c.applied }))) return;
    const undo = { label: 'Undo', run: () => restoreFromTrash(c.id) };
    if (!c.applied) return;
    if ((state.configs || []).length) {
      toast(`"${c.name}" moved to the trash.`, 'info', undo);
      await applyConfig(null);
      return;
    }
    try {
      await api('/_easy/api/v1/ares/stop', { method: 'POST' });
      toast(`"${c.name}" moved to the trash, and Ares stopped.`, 'info', undo);
    } catch (error) {
      toast(`"${c.name}" moved to the trash, but Ares did not stop: ${error.message}`, 'error');
    }
    await refreshAll();
  }
}

function renderConfigs() {
  const view = $('#view');
  // Late redraws (a refresh after an event) must not cover another page.
  if (!view || state.page !== '/configs') return;
  if (!modeAtLeast('basic')) { renderConfigCards(); return; }
  const models = state.models.filter((m) => m.kind === 'model');
  const selectedModel = state.selectedModel || '';
  const configs = state.configs;
  const filtered = selectedModel ? configs.filter((c) => samePath(c.model, selectedModel)) : configs;
  const selectedConfig = state.selectedConfig || filtered[0]?.id || '';
  if (!state.configDraft && selectedConfig) {
    const existing = configs.find((c) => c.id === selectedConfig);
    if (existing) state.configDraft = clone(existing);
  }
  const config = state.configDraft;
  setPageActions(`
    ${config ? `<label class="filter-box adv-only">${svg('<circle cx="11" cy="11" r="7"></circle><path d="M20 20l-3.5-3.5"></path>')}<span class="visually-hidden">Filter settings</span>
      <input id="option-filter" type="search" placeholder="Filter settings" autocomplete="off"></label>` : ''}
    <button id="new-config">New configuration</button>`);
  view.innerHTML = `
    ${movedBanner()}
    <div class="config-toolbar">
      <label class="field inline"><span>Model</span>
        <select id="model-select">
          ${modelSelectOptions(models, selectedModel)}
        </select>
      </label>
      <label class="field inline"><span>Configuration</span>
        <select id="config-select">
          ${filtered.map((c) => `<option value="${esc(c.id)}" ${c.id === selectedConfig ? 'selected' : ''}>${esc(c.name)}${c.favorite ? ' ★' : ''}${c.pending ? ' · pending' : ''}</option>`).join('')}
          ${filtered.length === 0 ? '<option value="">No configurations</option>' : ''}
        </select>
      </label>
      <span class="muted small toolbar-note">${plural(state.configs.length, 'configuration')} · ${plural(state.configs.filter((c) => c.favorite).length, 'favorite')} · ${state.configPending ? 'changes not applied yet' : 'all applied'}</span>
    </div>
    ${config ? configEditorHtml(config) : emptyConfigHtml()}
    ${trashAndAppliedHtml()}
  `;
  bindConfigsPage();
  if (config) fillConfigEditor(config);
  if (config) loadBuildChoices();
  if (!config) bindHistoryPanels();
}

// The builds a configuration can run on: the kept builds that are enabled,
// and the one it has even when disabled.
async function loadBuildChoices() {
  try {
    state.buildList = await api('/_easy/api/v1/ares/builds');
  } catch {
    state.buildList = null;
  }
  const box = $('#cfg-build-box');
  if (!box || !state.configDraft) return;
  box.innerHTML = buildSelectHtml(state.configDraft);
  const select = $('#cfg-ares-build');
  if (select) watchEdits(select);
}

function buildSelectHtml(config) {
  const list = state.buildList;
  if (!list) return '<span class="muted small">Loading the kept builds…</span>';
  const active = list.active || '';
  // A new configuration stays on the build it is made on.
  const own = config.ares_build ?? (state.configIsNew ? active : '');
  const all = list.builds || [];
  const choices = all.filter((b) => b.enabled || b.id === own);
  const settings = all.find((b) => b.id === active);
  const follow = `<option value="" ${own ? '' : 'selected'}>Follow Settings${settings ? ` (now ${esc(buildLabel(settings))})` : ''}</option>`;
  const options = choices.map((b) => `<option value="${esc(b.id)}" ${b.id === own ? 'selected' : ''}>${esc(buildLabel(b))}${b.date ? ` · ${esc(b.date)}` : ''}${b.enabled ? '' : ' · disabled'}</option>`).join('');
  const missing = own && !choices.some((b) => b.id === own)
    ? `<option value="${esc(own)}" selected>${esc(own)} (no longer kept)</option>` : '';
  return `<select id="cfg-ares-build">${follow}${options}${missing}</select>`;
}

function modelSize(path) {
  const model = state.models.find((m) => samePath(m.path, path));
  return model?.size_bytes ? bytes(model.size_bytes) : '';
}

function samePath(a, b) {
  if (!a || !b) return false;
  return a.replace(/\/+$/, '') === b.replace(/\/+$/, '');
}

function clone(value) {
  return JSON.parse(JSON.stringify(value));
}

function emptyConfigHtml() {
  return `<div class="card empty">
    <h2>No configuration selected</h2>
    <p>Choose a model above and press <strong>New configuration</strong>.</p>
  </div>`;
}

function configEditorHtml(config) {
  return `
    <section class="card editor-head" aria-label="Selected configuration">
      <div class="editor-title">
        <div class="editor-name">
          <div class="badges">
            <h2>${esc(config.name || config.id)}</h2>
            ${state.configIsNew ? '<span class="badge new">new</span>' : config.applied ? '<span class="badge applied">applied</span>' : '<span class="badge pending">not applied</span>'}
            ${config.active ? '<span class="badge active">active</span>' : ''}
            ${config.favorite ? '<span class="badge favorite">favorite</span>' : ''}
          </div>
          <span class="mono muted small">${esc([config.id, config.model, modelSize(config.model)].filter(Boolean).join(' · '))}</span>
        </div>
        <div class="actions">
          ${state.configIsNew ? '' : `<button id="duplicate-config" class="ghost" title="Copy this configuration under a new id.">Duplicate</button>
          <button id="delete-config" class="ghost danger" title="Delete this configuration. Ares keeps serving it until the next Apply.">Delete</button>
          <button id="favorite-config" class="ghost" title="Favorites are the models clients see in /v1/models. Takes effect at once, without a restart.">${config.favorite ? '★ Unfavorite' : '☆ Favorite'}</button>
          <button id="activate-config" class="ghost" title="Make this the active model and load it now.">Activate</button>
          <button id="retune-config" class="ghost" title="Load the saved configuration on Ares with settings near it, time the replies and offer the best: useful after an Ares update, a driver update or new hardware. Ares stops serving while it runs.">Auto-tune again</button>`}
          <button id="save-config" class="adv-only" title="Save your changes. Ares keeps using the applied version until you apply.">Save draft</button>
          <button id="apply-config" class="primary" title="Save, then restart Ares with the saved configurations. Ares is unavailable for a moment.">${modeAtLeast('advanced') ? 'Apply &amp; restart' : 'Save &amp; apply'}</button>
        </div>
      </div>
      <div id="config-message"></div>
      <div id="retune-box"></div>
    </section>
    <div class="editor-layout">
    <div class="editor-main">
    <div class="adv-only">${hardwareCardHtml()}</div>
    <section class="starting-points" aria-label="Starting points">
      <div class="section-label"><h3>Starting points</h3>${helpIcon('Sets the context length; fine-tune below. The fit is for this GPU.')}</div>
      <div id="tier-cards" class="tier-cards">${tierCardsHtml(config)}</div>
    </section>
    <div id="config-fields">
    <div class="card advanced-bar adv-only">
      <span class="recommend-actions">
        <button type="button" id="use-recommended" class="small" title="Work out the runtime settings that suit this machine and show what would change. Sampling and chat settings are left alone.">Recommended settings</button>
        ${config.recommended ? '<button type="button" id="reset-runtime" class="small ghost" title="Put every recommended setting back to its recommended value.">Reset runtime to recommended</button>' : ''}
      </span>
    </div>
    <div id="recommend-notes">${recommendNotesHtml()}</div>
    <div class="card">
      <h2>Identity</h2>
      <div class="form-grid">
        ${tipSpecField('model', `<input id="cfg-model" list="model-paths" value="${esc(config.model)}"><datalist id="model-paths">${modelPathOptions()}</datalist>`)}
        ${tipField('Display name', `<input id="cfg-name" value="${esc(config.name)}">`, 'A name for this dashboard only; clients never see it.', 'Takes effect when you save.')}
        ${tipField('Favorite', `<label class="check"><input id="cfg-favorite" type="checkbox" ${config.favorite ? 'checked' : ''}> Offer to clients</label>`, 'Favorites are the models clients see in /v1/models, once applied.', 'Only favorite configurations are listed in the public /v1/models. Takes effect when you save, without restarting Ares.')}
        ${switchFieldHtml(SWITCHES.Images)}
        ${tipField('Config id', `<input id="cfg-id" value="${esc(config.id)}" ${state.configIsNew ? '' : 'readonly'}>`, 'The model name clients send in their requests.', 'Letters, digits, ".", "_" and "-". It cannot be changed once the configuration is created; duplicate the configuration to get a new id.', state.configIsNew ? '' : 'advanced')}
        ${tipSpecField('aliases', `<input id="cfg-aliases" value="${esc((config.aliases || []).join(', '))}" placeholder="none">`, 'advanced')}
        ${tipSpecField('load-on-startup', `<select id="cfg-load-on-startup"><option value="false" ${!config.load_on_startup ? 'selected' : ''}>No</option><option value="true" ${config.load_on_startup ? 'selected' : ''}>Yes</option></select>`, 'advanced')}
        ${tipSpecField('idle-unload', idleUnloadControl(config.idle_unload), 'advanced')}
        ${tipSpecField('exclusive_vram', `<input id="cfg-exclusive-vram" value="${esc(config.exclusive_vram || '')}" placeholder="none (server limit)">`, 'advanced')}
        ${tipField('Ares build', `<span id="cfg-build-box">${buildSelectHtml(config)}</span>`, 'The Ares build this configuration runs on.', 'A new configuration stays on the build it was made on; choose Follow Settings to move with the build chosen in Settings → Ares builds. Builds that have run before are kept there. Activating a configuration on another build restarts Ares on that build, with only the configurations that run on it.', 'advanced')}
        ${state.configIsNew ? '' : tipField('Compatibility', '<div id="cfg-compat" class="compat-box muted small">Checking…</div>', 'Whether the build this configuration runs on can run it as saved.', 'Verified: it has loaded on that build. Not loaded yet: the build takes every option it uses. When Ares renamed or removed an option it uses, the changes are listed to accept one by one; each accepted set is a saved version that Undo reverses.', 'wide advanced compat-field')}
      </div>
    </div>
    <div id="options-root">${optionsHtml(config)}</div>
    <p id="filter-empty" class="card muted" hidden>No setting matches this filter.</p>
    </div>
    </div>
    <aside id="memory-panel" class="card memory-panel" aria-label="Memory fit" aria-live="polite">
      <div class="memory-head"><h2>Memory fit</h2></div>
      <p class="muted small">Working out how much memory this configuration needs…</p>
    </aside>
    </div>
    <div class="card advanced-card">
      <details>
        <summary><strong>Shared server settings</strong>${helpIcon('Shared by every configuration; change them in Settings.')}</summary>
        <div class="form-grid readonly-grid">
          ${serverOptionsHtml()}
        </div>
      </details>
    </div>
    <div class="card advanced-card">
      <details>
        <summary><strong>What Ares receives</strong>${helpIcon('The preset section and command line.')}</summary>
        <pre id="effective-preview" class="preview">Press Preview to see what Ares gets for the saved version of this configuration.</pre>
        <button id="preview-config" class="ghost">Preview</button>
      </details>
    </div>
    <div class="card advanced-card">
      <details id="history-card">
        <summary><strong>History</strong>${helpIcon('Every saved version of this configuration; restore puts one back as a draft save.')}</summary>
        <div id="history-list" class="history-list"><p class="muted small">Open to load.</p></div>
      </details>
    </div>
    ${tuningCardHtml()}
    <div class="savebar" id="config-savebar">
      <div id="memory-strip" class="memory-strip" aria-label="Memory fit" aria-live="polite"></div>
      <span class="draft-undo">
        <button type="button" id="draft-undo" class="small ghost" title="Undo the last change to this draft (Ctrl+Z)" disabled>Undo</button>
        <button type="button" id="draft-redo" class="small ghost" title="Redo (Ctrl+Shift+Z)" disabled>Redo</button>
      </span>
      <span id="dirty-note" class="muted small">${modeAtLeast('advanced') ? 'Save keeps your changes as a draft. Apply &amp; restart makes Ares use them.' : 'Save &amp; apply restarts Ares with your changes.'}</span>
      <button id="save-config-bottom" class="primary">${modeAtLeast('advanced') ? 'Save draft' : 'Save &amp; apply'}</button>
    </div>`;
}

// How the catalog's `restart` values, and the Settings page's equivalents,
// read on the page.
const TAKES_EFFECT = {
  immediate: 'right away',
  'model load': 'after Apply, when the model loads again',
  'Ares restart': 'when Ares restarts',
  'Easy-Ares': 'when you save',
  'Easy-Ares restart': 'after Easy-Ares restarts',
};

function takesEffect(tag) {
  return TAKES_EFFECT[tag] ? `Takes effect ${TAKES_EFFECT[tag]}.` : '';
}

function withEffect(text, tag) {
  return [text, takesEffect(tag)].filter(Boolean).join('\n\n');
}

// Appearance settings saved on the server apply to every page.
// The dashboard modes, from the simplest. Auto hides everything Easy-Ares
// sets by itself, Basic shows the few settings people change, Advanced
// shows everything. Only what the dashboard shows changes.
const MODES = ['auto', 'basic', 'advanced'];

function modeAtLeast(mode) {
  return MODES.indexOf(state.mode) >= MODES.indexOf(mode);
}

// Elements marked `basic-up` show from Basic on, `adv-only` in Advanced.
function setMode(mode) {
  const next = MODES.includes(mode) ? mode : 'auto';
  const changed = next !== state.mode;
  state.mode = next;
  for (const m of MODES) document.body.classList.toggle(`mode-${m}`, m === next);
  return changed;
}

function applyUiSettings(ui = {}) {
  setMode(ui.mode);
  const root = document.documentElement;
  root.dataset.density = ui.density === 'compact' ? 'compact' : 'comfortable';
  root.dataset.reduceMotion = ui.reduce_motion ? 'true' : 'false';
  const seconds = Number(ui.chart_window_seconds) || 300;
  state.chartWindow = Math.min(3600, Math.max(30, seconds));
}

function chartWindowLabel() {
  const seconds = state.chartWindow || 300;
  if (seconds < 120) return `last ${seconds} seconds`;
  const minutes = Math.round(seconds / 60);
  return `last ${minutes} minutes`;
}

function plural(count, word) {
  return `${count} ${word}${count === 1 ? '' : 's'}`;
}

// A "?" in a folding heading shows its tip without folding the section.
document.addEventListener('click', (event) => {
  if (event.target.closest('summary .help')) event.preventDefault();
});

// The "?" tooltip. It uses data-tip, not title, so the browser does not show
// its own tooltip on top of the styled one.
function helpIcon(text) {
  if (!text) return '';
  return `<span class="help" data-tip="${esc(text)}" aria-label="${esc(text)}" role="note" tabindex="0">?</span>`;
}

// The summary is shown under the label; the tooltip adds the details. `tip`
// may also be a restart tag such as 'Ares restart'.
function field(label, control, summary = '', tip = '', extraClass = '') {
  const details = takesEffect(tip) || tip;
  return `<div class="field ${extraClass}">
    <span class="field-label">${esc(label)} ${helpIcon(details)}</span>
    ${control}
    ${summary ? `<span class="hint">${esc(summary)}</span>` : ''}
  </div>`;
}

function specTip(spec) {
  const facts = [];
  if (spec.default) facts.push(`Default: ${spec.default}`);
  if (spec.build_default && spec.build_default !== spec.default) facts.push(`Ares' own help says: ${spec.build_default}`);
  if (takesEffect(spec.restart)) facts.push(takesEffect(spec.restart));
  if (spec.available === false) facts.push(`${buildLabel(state.build)} does not take this option. Reset it before you apply.`);
  return [spec.help, facts.join('\n')].filter(Boolean).join('\n\n');
}

// A field whose label and text come from the option catalog.
function specField(key, control, extraClass = '') {
  const spec = state.options.find((s) => s.key === key) || { key, label: key };
  return field(spec.label || key, control, spec.summary || '', specTip(spec), extraClass);
}

// The configuration editor keeps its descriptions in the tooltip, so the
// page shows only labels and controls.
function tipField(label, control, summary = '', tip = '', extraClass = '') {
  return field(label, control, '', [summary, takesEffect(tip) || tip].filter(Boolean).join('\n\n'), extraClass);
}

function tipSpecField(key, control, extraClass = '') {
  const spec = state.options.find((s) => s.key === key) || { key, label: key };
  return tipField(spec.label || key, control, spec.summary || '', specTip(spec), extraClass);
}

// ---------------------------------------------------------------------------
// Memory fit: a live estimate of the VRAM and RAM the draft needs.

const TIERS = [
  { name: 'Chat', context: 32768, detail: '32K context · quick replies' },
  { name: 'Coding', context: 131072, detail: '128K context · long files' },
  { name: 'Long documents', context: 262144, detail: '256K context · the full length' },
];

function contextInput() {
  return $('#options-root [data-option="context"]');
}

function currentContext() {
  const value = Number(contextInput()?.value);
  return Number.isFinite(value) && value > 0 ? value : null;
}

// Whether a context of `tokens` fits, from the last estimate: everything but
// the context stays the same, and the context costs per_1000_tokens.
function tierFit(tokens) {
  const e = state.estimate;
  const vram = e?.vram;
  const c = e?.context;
  if (!vram?.budget || !c?.per_1000_tokens) return null;
  if (c.trained && tokens > c.trained) return 'over-trained';
  // Flash-Next keeps the context beyond its first pages in RAM, so RAM, not
  // VRAM, sets how long it can be.
  if (e.experts) return c.max_fit && tokens <= c.max_fit ? 'fits' : 'over';
  const fixed = vram.used - (c.used * c.per_1000_tokens) / 1000;
  return fixed + (tokens * c.per_1000_tokens) / 1000 <= vram.budget ? 'fits' : 'over';
}

function tierCardsHtml() {
  const current = currentContext() ?? state.configDraft?.options?.context ?? null;
  const cards = TIERS.map((tier) => {
    const fit = tierFit(tier.context);
    const label = fit === null ? '' : fit === 'fits' ? 'Fits on this GPU' : fit === 'over-trained' ? 'Longer than the model was trained for' : 'Won’t fit as set';
    return `<button type="button" class="tier ${current === tier.context ? 'on' : ''}" data-context="${tier.context}">
      <strong>${esc(tier.name)}</strong><span class="muted small">${esc(tier.detail)}</span>
      <span class="tier-fit ${fit || ''}">${esc(label)}</span></button>`;
  });
  const custom = current && !TIERS.some((t) => t.context === current);
  cards.push(`<div class="tier ${custom ? 'on' : ''}"><strong>Custom</strong>
    <span class="muted small">${current ? `${Number(current).toLocaleString()} tokens` : 'Ares fills the free VRAM'}</span>
    <span class="tier-fit muted">set Context length below</span></div>`);
  return cards.join('');
}

function setContextValue(tokens) {
  const input = contextInput();
  if (!input) return;
  input.value = String(tokens);
  input.dispatchEvent(new Event('input', { bubbles: true }));
  const tiers = $('#tier-cards');
  if (tiers) tiers.innerHTML = tierCardsHtml();
}

let estimateTimer = null;
let estimateSeq = 0;
function scheduleEstimate(delay = 300) {
  clearTimeout(estimateTimer);
  estimateTimer = setTimeout(runEstimate, delay);
}

async function runEstimate() {
  const panel = $('#memory-panel');
  if (!panel || !state.configDraft) return;
  const seq = ++estimateSeq;
  const draft = collectConfig();
  panel.classList.add('busy');
  try {
    const estimate = await api('/_easy/api/v1/configs/estimate', {
      method: 'POST',
      body: { model: draft.model, options: draft.options, exclusive_vram: draft.exclusive_vram },
    });
    if (seq !== estimateSeq) return;
    state.estimate = estimate;
    panel.innerHTML = memoryPanelHtml(estimate);
    renderMemoryStrip();
    updateContextFit(estimate);
    const tiers = $('#tier-cards');
    if (tiers) tiers.innerHTML = tierCardsHtml();
    $('#use-max-context')?.addEventListener('click', () => setContextValue(estimate.context.max_fit));
  } catch (error) {
    if (seq === estimateSeq) renderMemoryStrip(error.message);
    if (seq === estimateSeq) panel.innerHTML = `<div class="memory-head"><h2>Memory fit</h2></div><p class="error small">${esc(error.message)}</p>`;
  } finally {
    if (seq === estimateSeq) panel.classList.remove('busy');
  }
}

function bytes(n) {
  if (n === null || n === undefined) return '—';
  const gib = n / 1073741824;
  if (Math.abs(gib) >= 10) return `${gib.toFixed(1)} GiB`;
  if (Math.abs(gib) >= 1) return `${gib.toFixed(2)} GiB`;
  return `${Math.round(n / 1048576)} MiB`;
}

const SOURCE_LABEL = {
  measured: ['measured', 'Calibrated by what Ares measured when it loaded this file.'],
  estimated: ['estimated', 'Worked out from the model file; exact once Ares has loaded it.'],
  rough: ['rough', 'A mixture of experts: Ares places experts where they fit.'],
};

// One stacked bar: segments scaled to the larger of use and budget, with a
// marker at the budget so an overflow shows past it.
function memoryScale(pool, elasticScale = false) {
  const total = pool.segments.reduce((sum, s) => sum + s.bytes, 0);
  return Math.max(elasticScale ? total : pool.used, pool.budget || 0, 1) * 1.02;
}

function memoryBar(pool, { elasticScale = false } = {}) {
  const scale = memoryScale(pool, elasticScale);
  const parts = pool.segments.map((s) => `<span class="seg seg-${esc(s.key)}${s.elastic ? ' elastic' : ''}"
      style="width:${((s.bytes / scale) * 100).toFixed(2)}%" title="${esc(`${s.label}: ${bytes(s.bytes)}`)}"></span>`).join('');
  const marker = pool.budget ? `<span class="budget-marker" style="left:${((pool.budget / scale) * 100).toFixed(2)}%" title="Budget ${esc(bytes(pool.budget))}"></span>` : '';
  return `<div class="mem-bar" role="img" aria-label="${esc(pool.segments.map((s) => `${s.label} ${bytes(s.bytes)}`).join(', '))}">${parts}${marker}</div>`;
}

// The name and size of each part under its bar, with a line from the part to
// them. Lines never cross, however narrow the parts: names stand to the right
// of their lines, the rightmost part in the top row; where that would pull
// the lines far from parts at the bar's end, those have their names to the
// left, the leftmost on top, in rows above the others. `width`: the bar's, in
// pixels; positions are per cent of it.
function memoryCallouts(pool, width) {
  const scale = memoryScale(pool);
  const [slant, row, apart, edge] = [14, 20, 3, 1];
  let start = 0;
  const parts = pool.segments.filter((s) => s.bytes > 0).map((s) => {
    const [a, b] = [(start / scale) * 100, ((start + s.bytes) / scale) * 100];
    start += s.bytes;
    const inset = Math.min(1.5, (b - a) / 2);
    return { ...s, a: a + inset, b: b - inset, size: bytes(s.bytes) };
  });
  if (!parts.length) return '';
  const clamp = (n, lo, hi) => Math.max(lo, Math.min(hi, n));
  // The room the longest name needs beside its line.
  const room = clamp((Math.max(...parts.map((p) => p.label.length * 7.5 + p.size.length * 7.5)) + 28) / Math.max(width, 1) * 100, 10, 75);
  // Where the lines of some neighbouring parts go down, between `lo` and
  // `hi`: under their part where they can, `apart` from each other.
  const place = (list, lo, hi) => {
    const at = list.map((p) => clamp((p.a + p.b) / 2, lo, hi));
    for (let i = at.length - 2; i >= 0; i -= 1) at[i] = Math.min(at[i], at[i + 1] - apart);
    for (let i = 0; i < at.length; i += 1) at[i] = Math.max(at[i], i ? at[i - 1] + apart : lo);
    return at;
  };
  // Every split into names right of their line and names left of it: the one
  // whose lines lean least.
  let best = null;
  for (let split = parts.length; split >= 0; split -= 1) {
    const [first, last] = [parts.slice(0, split), parts.slice(split)];
    // The names on the left stop short of the lines that go further down.
    const limits = first.length && last.length ? Array.from({ length: 12 }, (_, i) => edge + i * 4) : [100 - room];
    for (const limit of limits) {
      const at = [...place(first, edge, limit), ...place(last, first.length ? limit + room : room, 100 - edge)];
      const fits = (!first.length || at[split - 1] <= limit) && (!last.length || at[at.length - 1] <= 100 - edge);
      if (!fits && split < parts.length) continue;
      const lean = at.reduce((sum, x, i) => sum + (x - clamp(x, parts[i].a, parts[i].b)) ** 2, 0);
      if (!best || lean < best.lean - 0.01) best = { at, split, lean };
    }
  }
  const { at, split } = best;
  const left = parts.length - split;
  const height = slant + parts.length * row;
  const rows = parts.map((p, i) => ({
    ...p,
    at: at[i],
    from: clamp(at[i], p.a, p.b),
    row: i >= split ? i - split : left + split - 1 - i,
    side: i >= split ? `right:${(100 - at[i]).toFixed(2)}%` : `left:${at[i].toFixed(2)}%`,
    cls: i >= split ? ' class="before"' : '',
  })).sort((x, y) => x.row - y.row);
  return `<div class="mem-callouts" style="height:${height}px">
    <svg viewBox="0 0 100 ${height}" preserveAspectRatio="none" aria-hidden="true">${rows.map((p) => `<path class="seg-${esc(p.key)}" d="M${p.from.toFixed(2)} 0L${p.at.toFixed(2)} ${slant}V${slant + p.row * row + row / 2}"></path>`).join('')}</svg>
    <ul>${rows.map((p) => `<li${p.cls} style="${p.side};top:${slant + p.row * row}px" title="${esc(p.detail)}"><i class="seg-${esc(p.key)}"></i><strong>${esc(p.label)}</strong><span class="mono">${esc(p.size)}</span></li>`).join('')}</ul>
  </div>`;
}

function memoryLegend(pool) {
  return `<ul class="mem-legend">${pool.segments.map((s) => `<li>
      <span class="swatch seg-${esc(s.key)}${s.elastic ? ' elastic' : ''}"></span>
      <span><strong>${esc(s.label)}</strong><span class="muted small">${esc(s.detail)}</span></span>
      <span class="mono">${esc(bytes(s.bytes))}</span></li>`).join('')}</ul>`;
}

function memoryPanelHtml(e) {
  const [sourceTag, sourceText] = SOURCE_LABEL[e.source] || ['', ''];
  const head = `<div class="memory-head"><h2>Memory fit</h2>${sourceTag ? `<span class="source-tag ${esc(e.source)}">${esc(sourceTag)}</span>` : ''}</div>`;
  const icon = e.status === 'over'
    ? '<path d="M12 8v5M12 17h.01M10.3 3.9 2 18a2 2 0 0 0 1.7 3h16.6a2 2 0 0 0 1.7-3L13.7 3.9a2 2 0 0 0-3.4 0z"></path>'
    : e.status === 'unknown' ? '<circle cx="12" cy="12" r="9"></circle><path d="M12 8h.01M11 12h1v5h1"></path>'
      : '<path d="M20 6 9 17l-5-5"></path>';
  const status = `<div class="fit-status ${esc(e.status)}" role="status">
      <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" aria-hidden="true">${icon}</svg>
      <span>${esc(e.headline)}</span></div>`;
  if (!e.vram) return head + status;
  const c = e.context;
  const vram = `<div class="mem-pool">
      <div class="mem-pool-head"><strong>VRAM</strong><span class="mono">${esc(bytes(e.vram.used))}${e.vram.budget ? ` of ${esc(bytes(e.vram.budget))}` : ''}</span></div>
      ${memoryBar(e.vram)}
      <p class="muted small">${esc(e.vram.budget ? `Ares may plan ${bytes(e.vram.budget)}: ${e.vram.budget_detail}.` : e.vram.budget_detail)}</p>
      ${memoryLegend(e.vram)}</div>`;
  const fit = !c || !c.max_fit ? '' : e.experts
    ? `<div class="fit-context"><span>The context beyond its first pages is kept in RAM, so RAM sets its length: up to <strong class="mono">${Number(c.max_fit).toLocaleString()}</strong> tokens here. Every token in RAM is one less for experts.</span></div>`
    : `<div class="fit-context">
      <span>Context fits up to <strong class="mono">${Number(c.max_fit).toLocaleString()}</strong> tokens here${c.chosen_by_ares ? ' (Ares picks this when Context length is empty)' : ''}.</span>
      ${!c.chosen_by_ares && c.max_fit !== c.used ? `<button type="button" id="use-max-context" class="small">Use ${Number(c.max_fit).toLocaleString()}</button>` : ''}</div>`;
  const experts = e.experts ? expertPlacementHtml(e.experts) : '';
  const ram = e.ram ? `<div class="mem-pool">
      <div class="mem-pool-head"><strong>RAM</strong><span class="mono">${esc(bytes(e.ram.used))} needed${e.ram.budget ? ` of ${esc(bytes(e.ram.budget))}` : ''}</span></div>
      ${memoryBar(e.ram, { elasticScale: true })}
      <p class="muted small">${esc(`Budget: ${e.ram.budget_detail}`)}</p>
      ${memoryLegend(e.ram)}</div>` : '';
  const tips = [...(e.suggestions || [])].map((s) => `<li>${esc(s)}</li>`).join('');
  const notes = [...(e.notes || [])].map((s) => `<li>${esc(s)}</li>`).join('');
  return `${head}${status}
    ${tips ? `<ul class="fit-tips">${tips}</ul>` : ''}
    ${vram}${fit}${experts}${ram}
    ${notes ? `<ul class="fit-notes muted small">${notes}</ul>` : ''}
    <p class="muted small memory-basis">${esc(e.experts ? e.basis : (sourceText || e.basis || ''))} Ares plans for itself at load; this is a forecast.</p>`;
}

// The slim memory strip, for windows too narrow for the panel beside the
// settings: the fit, VRAM and RAM in one line. Pinned, it rides along in the
// save bar at the bottom; unpinned, it sits at the top of the settings.
function memoryStripHtml(e) {
  const pool = (label, p, opts) => (p ? `<span class="strip-pool"><span class="strip-label">${label}</span>${memoryBar(p, opts)}<span class="mono small">${esc(bytes(p.used))}${p.budget ? ` / ${esc(bytes(p.budget))}` : ''}</span></span>` : '');
  return `<button type="button" class="fit-status strip-status ${esc(e.status)}" data-strip-details title="Show the memory details">${esc(e.headline)}</button>
    ${pool('VRAM', e.vram)}${pool('RAM', e.ram, { elasticScale: true })}
    ${stripPinHtml()}`;
}

function stripPinHtml() {
  const pinned = state.memoryPinned;
  return `<button type="button" class="small ghost strip-pin" data-strip-pin aria-pressed="${pinned}" title="${pinned ? 'Let the memory strip scroll with the page, at the top of the settings' : 'Keep the memory strip in view, at the bottom of the window'}">${pinned ? 'Unpin' : 'Pin'}</button>`;
}

function renderMemoryStrip(text) {
  const strip = $('#memory-strip');
  if (!strip) return;
  strip.innerHTML = text !== undefined
    ? `<span class="muted small">${esc(text)}</span>${stripPinHtml()}`
    : state.estimate ? memoryStripHtml(state.estimate) : `<span class="muted small">Working out memory…</span>${stripPinHtml()}`;
}

function placeMemoryStrip() {
  const strip = $('#memory-strip');
  const bar = $('#config-savebar');
  if (!strip || !bar) return;
  if (state.memoryPinned) bar.prepend(strip);
  else $('.editor-main')?.prepend(strip);
  bar.classList.toggle('pinned', state.memoryPinned);
}

function bindMemoryStrip() {
  const strip = $('#memory-strip');
  if (!strip) return;
  placeMemoryStrip();
  renderMemoryStrip();
  strip.addEventListener('click', (event) => {
    if (event.target.closest('[data-strip-details]')) {
      $('#memory-panel')?.scrollIntoView({ behavior: 'smooth', block: 'start' });
    } else if (event.target.closest('[data-strip-pin]')) {
      state.memoryPinned = !state.memoryPinned;
      writePref('easy-ares-memory-pinned', String(state.memoryPinned));
      placeMemoryStrip();
      renderMemoryStrip();
    }
  });
}

// A mixture of experts: how its experts divide between VRAM slots, the RAM
// tier and the SSD, which is what decides its speed.
function expertPlacementHtml(x) {
  const total = x.total || 1;
  const share = (n) => `${((100 * n) / total).toFixed(n && n < total / 100 ? 1 : 0)} %`;
  const count = (n) => Math.round(n / Math.max(1, x.expert_bytes)).toLocaleString();
  const parts = [
    ['vram', 'VRAM slots', x.in_vram, 'computed on the GPU'],
    ['ram', 'RAM tier', x.in_ram, 'uploaded or computed on the CPU when picked'],
    ['ssd', 'Read from the SSD', x.on_ssd, 'read from the model file while it runs; slowest'],
  ];
  return `<div class="mem-pool">
    <div class="mem-pool-head"><strong>Experts</strong><span class="mono">${esc(bytes(x.total))}</span></div>
    <div class="owner-bar" role="img" aria-label="${esc(parts.map(([, l, n]) => `${l} ${share(n)}`).join(', '))}">
      ${parts.map(([key, l, n]) => `<span class="place-${key}" style="width:${((100 * n) / total).toFixed(2)}%" title="${esc(`${l}: ${bytes(n)}`)}"></span>`).join('')}
    </div>
    <p class="muted small">${esc(`${x.count} experts in each of ${x.layers} layers, ${x.used_per_token} used per token, ${bytes(x.expert_bytes)} each.`)}</p>
    <ul class="mem-legend">${parts.map(([key, l, n, what]) => `<li>
      <span class="swatch place-${key}"></span>
      <span><strong>${esc(l)}</strong><span class="muted small">${esc(`${count(n)} experts, ${share(n)}; ${what}`)}</span></span>
      <span class="mono">${esc(bytes(n))}</span></li>`).join('')}
      ${x.ngram_table ? `<li><span class="swatch place-table"></span>
      <span><strong>N-gram table</strong><span class="muted small">read from the SSD row by row as tokens need it</span></span>
      <span class="mono">${esc(bytes(x.ngram_table))}</span></li>` : ''}
    </ul></div>`;
}

// Filter the option rows by label, key or description. Matching advanced
// settings show while a filter is typed.
function applyOptionFilter(text) {
  const query = text.trim().toLowerCase();
  const fields = $('#config-fields');
  fields?.classList.toggle('filtering', !!query);
  let shown = 0;
  $$('#options-root .option-row').forEach((row) => {
    const match = !query || `${row.dataset.search || ''} ${row.textContent}`.toLowerCase().includes(query);
    row.classList.toggle('filtered-out', !match);
    if (match) shown += 1;
  });
  $$('#options-root .option-group').forEach((group) => {
    const any = $$('.option-row', group).some((row) => !row.classList.contains('filtered-out'));
    group.classList.toggle('filtered-out', !!query && !any);
  });
  const empty = $('#filter-empty');
  if (empty) empty.hidden = !query || shown > 0;
}

// Advanced settings are hidden unless "Everyday + advanced" is on. Hidden
// fields stay in the page, so saving keeps their values.
function isAdvanced(key) {
  return state.options.find((spec) => spec.key === key)?.advanced === true;
}

function optionIsSet(value) {
  if (value === undefined || value === null) return false;
  if (typeof value === 'string') return value !== '';
  if (Array.isArray(value)) return value.length > 0;
  return true;
}

// Options the installed Ares build does not take are left out, except one
// this configuration sets: it stays, marked, so it can be cleared.
function configOptionSpecs() {
  return state.options.filter((spec) => spec.scope !== 'server'
    && !SPECIAL_KEYS.has(spec.key)
    && (spec.available !== false || optionIsSet(state.configDraft?.options?.[spec.key])));
}

function buildLabel(build) {
  if (!build) return '';
  return `Ares ${build.commit || build.version || 'build'} (${build.id})`;
}

// ---------------------------------------------------------------------------
// Quick switches: one Auto / Yes / No choice that stands for a few advanced
// settings. Auto is the recommended value for this machine (or the Ares
// default without a recommendation); the switch writes the advanced inputs,
// which stay what is saved.

const DEFAULT_PROMPT_CACHE = '~/.cache/easy-ares/prompts';

const SWITCHES = {
  'Memory and prompt cache': {
    id: 'cache',
    advanced: true,
    label: 'Prompt cache',
    tip: 'Saves processed prompts on disk, so a long conversation resumes without being read again after an unload or a restart.\n\nAuto: the recommended folder and size for this machine. Yes: a cache in the folder set under advanced settings. No: no cache.\n\nThe folder and its size are advanced settings.',
    keys: ['cache', 'cache-size'],
    choices: ['auto', 'yes', 'no'],
    current: (o) => (optionIsSet(o.cache) ? 'yes' : 'no'),
    yes: (o, rec) => ({ cache: o.cache || rec.cache || DEFAULT_PROMPT_CACHE, 'cache-size': o['cache-size'] ?? rec['cache-size'] }),
    no: () => ({ cache: undefined, 'cache-size': undefined }),
  },
  'Speculative decoding and batching': {
    id: 'drafting',
    label: 'Speculative decoding',
    tip: 'A drafter guesses the next tokens and the model checks them, so replies come faster with the same text.\n\nAuto: the recommended drafter for this model, or Ares decides. Yes: draft with the MTP block in the model file, or a drafter made for it. No: no model drafter.\n\nThe drafter file, its vocabulary and the batch sizes are advanced settings.',
    keys: ['drafters', 'draft-vocab'],
    choices: ['auto', 'yes', 'no'],
    current: (o) => (sameValue(o.drafters, ['none']) ? 'no' : 'yes'),
    yes: (o, rec) => {
      const on = (v) => optionIsSet(v) && !sameValue(v, ['none']);
      if (on(o.drafters)) return { drafters: o.drafters, 'draft-vocab': o['draft-vocab'] };
      if (on(rec.drafters)) return { drafters: rec.drafters, 'draft-vocab': rec['draft-vocab'] };
      const made = state.companions?.drafters?.find((f) => f.matches);
      return { drafters: state.companions?.mtp_block || !made ? ['mtp'] : [made.path], 'draft-vocab': undefined };
    },
    no: () => ({ drafters: ['none'], 'draft-vocab': undefined }),
  },
  Images: {
    id: 'images',
    inIdentity: true,
    label: 'Images',
    tip: 'Lets the model read images, with the image projector made for it and the model\'s own image settings.\n\nThe projector file, where it is kept and the tokens per image are advanced settings.',
    keys: ['mmproj', 'mmproj-weights', 'image-max-tokens'],
    choices: ['yes', 'no'],
    current: (o) => (optionIsSet(o.mmproj) ? 'yes' : 'no'),
    yes: (o, rec) => {
      const made = state.companions?.projectors?.find((f) => f.matches);
      const mmproj = o.mmproj || rec.mmproj || made?.path;
      if (!mmproj) return null;
      return { mmproj, 'mmproj-weights': o['mmproj-weights'] ?? rec['mmproj-weights'], 'image-max-tokens': o['image-max-tokens'] ?? rec['image-max-tokens'] };
    },
    no: () => ({ mmproj: undefined, 'mmproj-weights': undefined, 'image-max-tokens': undefined }),
  },
};

const SWITCH_LABELS = { auto: 'Auto', yes: 'Yes', no: 'No' };

function switchAuto(sw) {
  const rec = recommendedOptions();
  return Object.fromEntries(sw.keys.map((key) => [key, rec[key]]));
}

function switchState(sw) {
  const options = collectOptions();
  if (sw.choices.includes('auto')) {
    const auto = switchAuto(sw);
    if (sw.keys.every((key) => sameValue(options[key], auto[key]))) return 'auto';
  }
  return sw.current(options);
}

function switchHtml(sw) {
  return `<div class="quick-switch${sw.advanced ? ' advanced' : ''}" data-switch="${esc(sw.id)}">
    <span class="option-name">${esc(sw.label)}</span>${helpIcon(sw.tip)}
    <div class="chips" role="group" aria-label="${esc(sw.label)}">
      ${sw.choices.map((c) => `<button type="button" class="chip" data-switch-choice="${c}" aria-pressed="false">${SWITCH_LABELS[c]}</button>`).join('')}
    </div>
  </div>`;
}

// A switch shown in the Identity card, as a field beside Favorite.
function switchFieldHtml(sw) {
  return `<div class="field" data-switch="${esc(sw.id)}">
    <span class="field-label">${esc(sw.label)} ${helpIcon(sw.tip)}</span>
    <div class="chips" role="group" aria-label="${esc(sw.label)}">
      ${sw.choices.map((c) => `<button type="button" class="chip" data-switch-choice="${c}" aria-pressed="false">${SWITCH_LABELS[c]}</button>`).join('')}
    </div>
  </div>`;
}

function updateSwitches() {
  for (const sw of Object.values(SWITCHES)) {
    const box = $(`[data-switch="${sw.id}"]`);
    if (!box) continue;
    const on = switchState(sw);
    $$('.chip', box).forEach((chip) => {
      chip.classList.toggle('on', chip.dataset.switchChoice === on);
      chip.setAttribute('aria-pressed', String(chip.dataset.switchChoice === on));
    });
  }
}

function setSwitch(sw, choice) {
  const options = collectOptions();
  const values = choice === 'auto' ? switchAuto(sw) : choice === 'yes' ? sw.yes(options, recommendedOptions()) : sw.no(options);
  if (!values) {
    toast(`No ${sw.label.toLowerCase()} file was found for this model. Choose one under advanced settings.`, 'error');
    return;
  }
  draftCheckpoint();
  for (const key of sw.keys) {
    const input = $(`#opt-${CSS.escape(key)}`);
    if (!input) continue;
    const value = values[key];
    input.value = value === undefined || value === null ? '' : inputText(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
    syncOptionWidgets(input.closest('.option-row'));
  }
  updateSwitches();
}

function bindSwitches() {
  for (const sw of Object.values(SWITCHES)) {
    $(`[data-switch="${sw.id}"]`)?.addEventListener('click', (event) => {
      const chip = event.target.closest('[data-switch-choice]');
      if (chip) setSwitch(sw, chip.dataset.switchChoice);
    });
  }
  updateSwitches();
}

// Groups whose everyday part is one short control share a row in the
// Everyday view.
const HALF_GROUPS = new Set(['Speculative decoding and batching', 'Thinking']);

function optionsHtml(config) {
  const grouped = new Map();
  for (const spec of configOptionSpecs()) {
    if (!grouped.has(spec.group)) grouped.set(spec.group, []);
    grouped.get(spec.group).push(spec);
  }
  const order = state.groups.length ? state.groups : [...grouped.keys()];
  const names = [...new Set([...order, ...grouped.keys()])];
  return names.map((group) => {
    const items = grouped.get(group) || [];
    if (!items.length) return '';
    const basic = items.filter((spec) => !spec.advanced).length;
    // The model's sampling templates sit at the top of the sampling group,
    // which then always shows; so does a group with an everyday quick switch.
    const templates = group === SAMPLING_GROUP;
    const sw = SWITCHES[group]?.inIdentity ? null : SWITCHES[group];
    const onlyAdvanced = basic === 0 && !(sw && !sw.advanced) && !(templates && hasTemplates());
    const note = state.groupNotes?.[group] || '';
    const half = HALF_GROUPS.has(group) ? 'half' : '';
    return `<div class="card option-group ${onlyAdvanced ? 'only-advanced' : ''} ${half}">
      <details open>
        <summary><h2>${esc(group)}</h2>${helpIcon(note)}</summary>
        ${sw ? switchHtml(sw) : ''}
        ${templates ? `<div id="sampling-templates">${samplingTemplatesHtml()}</div>` : ''}
        <div class="option-list">
          ${items.map((spec) => optionRow(spec, config)).join('')}
        </div>
      </details>
    </div>`;
  }).join('');
}

// Selects with a few short choices show as a row of buttons; the select stays
// in the page (hidden) and is what gets saved.
function chipChoices(spec) {
  const choices = (spec.choices || []).filter(Boolean);
  return choices.length > 0 && choices.length <= 8 && choices.every((c) => c.length <= 8) ? choices : null;
}

const CONTEXT_MIN = 4096;
const CONTEXT_STEP = 1024;

function contextMax() {
  return state.estimate?.context?.trained || state.estimate?.model?.trained_context || 262144;
}

function optionControl(spec, value, present) {
  const id = `opt-${esc(spec.key)}`;
  const displayValue = present ? value : '';
  if (spec.control === 'toggle') {
    return `<select id="${id}" data-option="${esc(spec.key)}" data-control="toggle">
      <option value="" ${!present ? 'selected' : ''}>Default (${esc(spec.default)})</option>
      <option value="true" ${present && value === true ? 'selected' : ''}>On</option>
      <option value="false" ${present && value === false ? 'selected' : ''}>Off</option>
    </select>`;
  }
  if (spec.control === 'select') {
    const select = `<select id="${id}" data-option="${esc(spec.key)}" data-control="select">
      <option value="" ${!present ? 'selected' : ''}>Default (${esc(spec.default)})</option>
      ${spec.choices.filter(Boolean).map((choice) => `<option value="${esc(choice)}" ${String(displayValue) === choice ? 'selected' : ''}>${esc(choice)}</option>`).join('')}
    </select>`;
    const chips = chipChoices(spec);
    if (!chips) return select;
    const current = present ? String(value) : '';
    // When the default is one of the choices, that choice stands for it,
    // marked "default", instead of a separate Default button.
    const own = chips.includes(spec.default);
    const isOn = (choice) => current === choice || (own && current === '' && choice === spec.default);
    return `<div class="chips" role="group" aria-label="${esc(spec.label || spec.key)}">
      ${own ? '' : `<button type="button" class="chip ${current === '' ? 'on' : ''}" data-chip="" aria-pressed="${current === ''}">Default <span class="muted">${esc(spec.default)}</span></button>`}
      ${chips.map((choice) => `<button type="button" class="chip mono ${isOn(choice) ? 'on' : ''}" data-chip="${esc(choice)}" ${own && choice === spec.default ? 'data-default' : ''} aria-pressed="${isOn(choice)}">${esc(choice)}${own && choice === spec.default ? ' <span class="muted">default</span>' : ''}</button>`).join('')}
    </div><span hidden>${select}</span>`;
  }
  if (spec.control === 'number' || spec.control === 'float') {
    const input = `<input id="${id}" type="number" step="${spec.control === 'float' ? 'any' : '1'}" data-option="${esc(spec.key)}" data-control="${spec.control}" value="${esc(displayValue)}" placeholder="${esc(spec.default)}">`;
    if (spec.key === 'context') {
      const max = contextMax();
      const at = present ? Number(value) : max;
      return `<div class="range-control">
        <input type="range" id="context-range" min="${CONTEXT_MIN}" max="${max}" step="${CONTEXT_STEP}" value="${Math.min(max, at)}" aria-label="Context length slider">
        ${input}
      </div>
      <div class="fit-track" aria-hidden="true"><span id="fit-marker" class="fit-marker" hidden><span id="fit-marker-label"></span></span></div>`;
    }
    if (spec.key === 'parallel') {
      return `<div class="stepper">
        <button type="button" data-step="-1" aria-label="Fewer ${esc(spec.label || spec.key)}">−</button>
        ${input.replace('type="number"', 'type="number" min="1"')}
        <button type="button" data-step="1" aria-label="More ${esc(spec.label || spec.key)}">+</button>
      </div>`;
    }
    return input;
  }
  if (spec.control === 'chat-var') {
    const text = Array.isArray(displayValue) ? displayValue.join('\n') : (displayValue || '');
    return `<textarea id="${id}" rows="3" data-option="${esc(spec.key)}" data-control="chat-var" placeholder="NAME=VALUE one per line">${esc(text)}</textarea>`;
  }
  if (spec.control === 'json') {
    return `<textarea id="${id}" rows="3" data-option="${esc(spec.key)}" data-control="json" placeholder="${esc(spec.default)}">${esc(displayValue)}</textarea>`;
  }
  if (FILE_MENUS[spec.key]) return fileMenuControl(spec, displayValue);
  if (spec.control === 'list') {
    const text = Array.isArray(displayValue) ? displayValue.join(', ') : (displayValue || '');
    return `<input id="${id}" data-option="${esc(spec.key)}" data-control="list" value="${esc(text)}" placeholder="${esc(spec.default)}">`;
  }
  return `<input id="${id}" data-option="${esc(spec.key)}" data-control="text" value="${esc(displayValue)}" placeholder="${esc(spec.default)}">`;
}

// ---------------------------------------------------------------------------
// File menus: Drafters and Image projector, one choice each from the files
// Easy-Ares found for the model (GET /models/companions, which marks each
// file as Ares would take it or not). Files made for this model are listed;
// "Show all" adds the others with the reason Ares would refuse them. The
// hidden input holds the value as the plain field would (`mtp`, `none` or a
// path for drafters; a path or nothing for the projector), so saving is
// unchanged.

const FILE_MENUS = {
  drafters: {
    list: 'drafters',
    control: 'list',
    noun: 'drafter files',
    fixed: (info) => [
      { value: '', title: 'Ares decides', detail: 'The 27B uses its MTP block if it has one; Flash-Next and Qwen4-35B-A3B draft only with a drafter named here.' },
      { value: 'none', title: 'Off', detail: 'No model drafter. The cheap n-gram drafter still runs.' },
      ...(info?.mtp_block ? [{ value: 'mtp', title: 'Built-in MTP block', detail: `In the model file · ${bytes(info.mtp_block.bytes)}`, tag: 'built in' }] : []),
      ...(info?.dflash_download ? [{ value: 'dflash', title: 'DFlash drafter from Ares', detail: 'Ares downloads the model’s DFlash2 drafter at the first load.', tag: 'download' }] : []),
    ],
    kindLabel: (f) => (f.kind === 'dflash' ? 'DFlash drafter' : 'MTP drafter'),
    empty: (info) => (info?.mtp_block ? '' : 'No MTP block in this model, and no drafter made for it in the model folders.'),
  },
  mmproj: {
    list: 'projectors',
    control: 'text',
    noun: 'projectors',
    fixed: () => [
      { value: '', title: 'No projector', detail: 'Requests with images are refused.' },
    ],
    kindLabel: () => 'image projector',
    empty: () => 'No image projector made for this model in the model folders.',
  },
};

function fileMenuControl(spec, value) {
  const items = Array.isArray(value) ? value : value ? [value] : [];
  const key = spec.key;
  return `<div class="file-picker" data-menu="${esc(key)}">
    <input type="hidden" id="opt-${esc(key)}" data-option="${esc(key)}" data-control="${FILE_MENUS[key].control}" value="${esc(items.join(', '))}">
    <button type="button" class="file-button" aria-haspopup="true" aria-expanded="false">
      <span class="file-summary">${esc(fileMenuSummary(key, items))}</span>
      ${svg('<path d="M6 9l6 6 6-6"></path>')}
    </button>
    <div class="file-menu" hidden role="radiogroup" aria-label="${esc(spec.label || key)}"><p class="muted small">Looking in the model folders…</p></div>
  </div>`;
}

function fileMenuItems(key) {
  const value = $(`#opt-${key}`)?.value || '';
  return FILE_MENUS[key].control === 'list'
    ? value.split(',').map((s) => s.trim()).filter(Boolean)
    : (value.trim() ? [value.trim()] : []);
}

function fileMenuName(key, item) {
  const fixed = FILE_MENUS[key].fixed(state.companions).find((f) => f.value === item);
  if (fixed) return fixed.title;
  const file = state.companions?.[FILE_MENUS[key].list]?.find((f) => samePath(f.path, item));
  return file?.name || item.split('/').pop();
}

function fileMenuSummary(key, items) {
  if (!items.length) return FILE_MENUS[key].fixed(state.companions)[0].title;
  if (items.length > 1) return `Several: ${items.map((i) => fileMenuName(key, i)).join(', ')}`;
  return fileMenuName(key, items[0]);
}

function fileMenuRow(key, value, title, detail, tag, current, tagClass = '') {
  const on = current === value;
  return `<label class="file-row ${on ? 'on' : ''}">
    <input type="radio" name="file-choice-${esc(key)}" data-choice value="${esc(value)}" ${on ? 'checked' : ''}>
    <span class="file-text"><span>${esc(title)}</span>${detail ? `<span class="muted small">${esc(detail)}</span>` : ''}</span>
    ${tag ? `<span class="tag ${tagClass}">${esc(tag)}</span>` : ''}
  </label>`;
}

function fileMenuHtml(key) {
  const menu = FILE_MENUS[key];
  const info = state.companions;
  const items = fileMenuItems(key);
  const several = items.length > 1;
  const raw = items.length === 1 ? items[0] : '';
  const all = !!state.fileShowAll?.[key];
  const files = info?.[menu.list] || [];
  // The current value as a row's value: a file's path as listed.
  const listed = files.find((f) => samePath(f.path, raw));
  const current = several ? '__several' : listed ? listed.path : raw;
  const fixed = menu.fixed(info);
  const shown = files.filter((f) => all || f.matches || f.path === current);
  const known = several || fixed.some((f) => f.value === current) || shown.some((f) => f.path === current);
  const others = files.filter((f) => !f.matches).length;
  const fileRow = (f) => fileMenuRow(key, f.path, f.name,
    [`${f.path.replace(/\/[^/]*$/, '/')} · ${menu.kindLabel(f)} · ${bytes(f.size_bytes)}`, f.matches ? '' : `Ares would refuse it: ${f.reason || 'not made for this model'}`].filter(Boolean).join('. '),
    f.matches ? 'made for it' : 'refused', current, f.matches ? 'rec' : 'bad');
  const matching = files.some((f) => f.matches);
  const note = info?.problem
    ? `<p class="small file-note error">${esc(info.problem)}</p>`
    : !matching && menu.empty(info) ? `<p class="muted small file-note">${esc(menu.empty(info))}</p>` : '';
  return `
    ${fixed.map((f) => fileMenuRow(key, f.value, f.title, f.detail, f.tag, current, 'rec')).join('')}
    ${shown.map(fileRow).join('')}
    ${several ? fileMenuRow(key, '__several', `Keep: ${items.map((i) => fileMenuName(key, i)).join(', ')}`, 'This configuration names several; pick one above to replace them.', '', current) : ''}
    ${!known ? fileMenuRow(key, current, fileMenuName(key, current), `${current} · not in the model folders, so not checked`, '', current) : ''}
    ${note}
    <div class="file-foot">
      <label class="check small"><input type="checkbox" data-show-all ${all ? 'checked' : ''}> Show all ${esc(menu.noun)}${others ? ` (${others} not for this model)` : ''}</label>
    </div>`;
}

function renderFileMenus() {
  for (const picker of $$('.file-picker')) {
    const key = picker.dataset.menu;
    $('.file-menu', picker).innerHTML = fileMenuHtml(key);
    $('.file-summary', picker).textContent = fileMenuSummary(key, fileMenuItems(key));
  }
}

let companionsSeq = 0;
async function loadCompanions() {
  if (!$('.file-picker')) return;
  const seq = ++companionsSeq;
  const model = $('#cfg-model')?.value.trim() || state.configDraft?.model || '';
  let info = null;
  if (model) {
    try {
      info = await api(`/_easy/api/v1/models/companions?model=${encodeURIComponent(model)}`);
    } catch (error) {
      info = { problem: error.message, drafters: [], projectors: [] };
    }
  }
  if (seq !== companionsSeq) return;
  state.companions = info;
  renderFileMenus();
}

function bindFileMenus() {
  for (const picker of $$('.file-picker')) {
    const key = picker.dataset.menu;
    const button = $('.file-button', picker);
    const menu = $('.file-menu', picker);
    const input = $(`#opt-${key}`);
    const close = () => { menu.hidden = true; button.setAttribute('aria-expanded', 'false'); };
    button.addEventListener('click', () => {
      menu.hidden = !menu.hidden;
      button.setAttribute('aria-expanded', String(!menu.hidden));
    });
    picker.addEventListener('focusout', (event) => {
      if (!picker.contains(event.relatedTarget)) close();
    });
    picker.addEventListener('keydown', (event) => {
      if (event.key === 'Escape') { close(); button.focus(); }
    });
    menu.addEventListener('change', (event) => {
      if (event.target.matches('[data-show-all]')) {
        state.fileShowAll = { ...state.fileShowAll, [key]: event.target.checked };
        renderFileMenus();
        return;
      }
      if (!event.target.matches('[data-choice]') || event.target.value === '__several') return;
      input.value = event.target.value;
      input.dispatchEvent(new Event('input', { bubbles: true }));
      renderFileMenus();
      close();
      button.focus();
    });
  }
  $('#cfg-model')?.addEventListener('change', loadCompanions);
  loadCompanions();
}

function optionRow(spec, config) {
  const value = config.options?.[spec.key];
  const present = optionIsSet(value);
  const wide = spec.key === 'context' || ['chat-var', 'json'].includes(spec.control);
  const unsupported = spec.available === false;
  // An option the build does not take shows even when advanced, to be cleared.
  const rowClass = [spec.advanced ? 'advanced' : '', wide ? 'wide' : '', unsupported ? 'unsupported attention' : ''].filter(Boolean).join(' ');
  const reason = recommendedReasons()[spec.key];
  const tip = [spec.summary, specTip(spec), reason ? `Why recommended: ${reason}` : '', spec.flag ? `Ares option: ${spec.flag}` : ''].filter(Boolean).join('\n\n');
  return `<div class="option-row ${rowClass}" data-key="${esc(spec.key)}" data-search="${esc(`${spec.key} ${spec.flag || ''} ${spec.summary || ''}`)}">
    <div class="option-head">
      <label class="option-name" for="opt-${esc(spec.key)}">${esc(spec.label || spec.key)}</label>
      ${helpIcon(tip)}
      ${spec.restart === 'Ares restart' ? '<span class="tag warn">restart</span>' : ''}
      ${unsupported ? '<span class="tag bad">not in this build</span>' : ''}
      ${markerHtml(spec.key, value)}
      <button type="button" class="reset-option link-button" data-reset="${esc(spec.key)}" title="${recommendedOptions()[spec.key] === undefined ? 'Clear this setting so Ares uses its default' : 'Back to the recommended value'}">Reset</button>
    </div>
    <div class="option-control">${optionControl(spec, value, present)}</div>
  </div>`;
}

// ---------------------------------------------------------------------------
// Recommended settings (docs/auto-tune.md, Phase 1)

function recommendedOptions() {
  return state.configDraft?.recommended?.options || {};
}

function recommendedReasons() {
  return state.configDraft?.recommended?.reasons || {};
}

function sameValue(a, b) {
  const norm = (v) => (Array.isArray(v) ? v.map(String).join(',') : v === undefined || v === null ? '' : String(v));
  return norm(a) === norm(b);
}

// A value as the field's input shows it.
function inputText(input, value) {
  if (Array.isArray(value)) return input.dataset.control === 'chat-var' ? value.join('\n') : value.join(', ');
  return String(value);
}

function markerHtml(key, value) {
  const recommended = recommendedOptions()[key];
  if (recommended === undefined) return '';
  return sameValue(value, recommended)
    ? '<span class="tag rec" data-marker>recommended</span>'
    : '<span class="tag changed-tag" data-marker>changed</span>';
}

// Re-mark fields as recommended or changed while the user types.
function updateMarkers() {
  const recommended = recommendedOptions();
  if (!Object.keys(recommended).length) return;
  const current = collectOptions();
  for (const [key, value] of Object.entries(recommended)) {
    const tag = $(`.option-row[data-key="${CSS.escape(key)}"] [data-marker]`);
    if (!tag) continue;
    const same = sameValue(current[key], value);
    tag.textContent = same ? 'recommended' : 'changed';
    tag.className = same ? 'tag rec' : 'tag changed-tag';
  }
}

function formatValue(value) {
  if (value === undefined || value === null || value === '') return 'Ares default';
  return Array.isArray(value) ? value.join(', ') : String(value);
}

// Fetch the recommendation for the draft's model and put it in the draft.
// With `ask`, show what would change first. Nothing is saved.
async function applyRecommendation({ ask }) {
  if (!state.configDraft) return;
  draftCheckpoint();
  const draft = { ...state.configDraft, ...collectConfig() };
  if (!draft.model) {
    toast('Choose a model file first.', 'error');
    return;
  }
  const note = $('#recommend-notes');
  if (note) note.innerHTML = '<p class="muted small">Working out recommended settings for this machine…</p>';
  let rec;
  try {
    // A K/V format set by hand is the user's choice: the recommendation keeps it.
    const kv = draft.options?.kv;
    const ownKv = kv && kv !== recommendedOptions().kv ? kv : undefined;
    rec = await api('/_easy/api/v1/configs/recommend', { method: 'POST', body: { model: draft.model, kv: ownKv } });
  } catch (error) {
    if (note) note.innerHTML = '';
    toast(error.message, 'error');
    return;
  }
  const changes = Object.entries(rec.options || {}).filter(([key, value]) => !sameValue(draft.options?.[key], value));
  if (ask && changes.length) {
    const lines = changes.map(([key, value]) => `${key}: ${formatValue(draft.options?.[key])} → ${formatValue(value)}`);
    if (!confirm(`Change ${plural(changes.length, 'setting')} to the recommended values?\n\n${lines.join('\n')}\n\nSampling and chat settings stay as they are. Nothing is saved until you press Save draft.`)) {
      if (note) note.innerHTML = '';
      return;
    }
  }
  draft.options = { ...(draft.options || {}), ...(rec.options || {}) };
  draft.recommended = rec.keep;
  // A new configuration starts from the model's first sampling template
  // (the makers' recommended settings), where it sets nothing itself.
  if (!ask && state.configIsNew) {
    const templates = await templatesFor(draft.model);
    if (templates[0]) {
      for (const [key, value] of templates[0].options) {
        if (draft.options[key] === undefined || draft.options[key] === '') draft.options[key] = value;
      }
    }
  }
  state.configDraft = draft;
  state.recommendInfo = { id: draft.id, warnings: rec.warnings || [], omitted: rec.omitted || {}, suggestions: rec.suggestions || [], confidence: rec.confidence };
  renderConfigs();
  if (ask && !changes.length) toast('The runtime settings already match the recommendation.');
}

function resetRuntimeToRecommended() {
  const recommended = recommendedOptions();
  for (const [key, value] of Object.entries(recommended)) {
    const row = $(`.option-row[data-key="${CSS.escape(key)}"]`);
    const input = row?.querySelector('[data-option]');
    if (!input) continue;
    input.value = inputText(input, value);
    input.dispatchEvent(new Event('input', { bubbles: true }));
    syncOptionWidgets(row);
  }
  updateMarkers();
}

function recommendNotesHtml() {
  const info = state.recommendInfo;
  if (!info || info.id !== state.configDraft?.id) return '';
  const omitted = Object.entries(info.omitted || {});
  const suggestions = info.suggestions || [];
  if (!info.warnings.length && !omitted.length && !suggestions.length) return '';
  return `<div class="banner warn recommend-notes">
    <div>${info.warnings.map((w) => `<p>${esc(w)}</p>`).join('')}
    ${suggestions.map((s) => `<p class="small"><strong>Your choice:</strong> ${esc(s)}</p>`).join('')}
    ${omitted.length ? `<p class="small">Not recommended: ${omitted.map(([key, why]) => `<strong>${esc(key)}</strong> (${esc(why)})`).join('; ')}</p>` : ''}</div>
  </div>`;
}

async function loadHardware(refresh = false) {
  try {
    state.hardware = await api(`/_easy/api/v1/hardware${refresh ? '/refresh' : ''}`, refresh ? { method: 'POST', body: {} } : {});
    const card = $('#hardware-card');
    if (card) card.outerHTML = hardwareCardHtml();
    $('#hardware-refresh')?.addEventListener('click', () => loadHardware(true));
  } catch (error) {
    toast(error.message, 'error');
  }
}

function hardwareCardHtml() {
  const hw = state.hardware;
  if (!hw) return '<details id="hardware-card" class="card hardware-card"><summary><strong>This machine</strong> <span class="muted small">reading…</span></summary></details>';
  const gpu = hw.gpus?.[0];
  const summary = [
    gpu ? `${gpu.name}, ${bytes(gpu.vram_total)}` : 'no GPU reading',
    `${bytes(hw.ram?.total)} RAM`,
    hw.ares?.build ? `Ares ${hw.ares.build.commit || hw.ares.build.version}` : 'Ares not checked',
  ].join(' · ');
  const rows = [
    ...(hw.gpus || []).map((g) => [`GPU ${g.index}`, `${g.name}, ${bytes(g.vram_total)}, compute ${g.compute_capability}${g.ares_supported ? '' : ' (Ares does not run on it)'}, driver ${g.driver}${g.display_active ? ', drives a display' : ''}${g.pcie_gen ? `, PCIe ${g.pcie_gen} ×${g.pcie_width}` : ''}`]),
    ['CPU', `${hw.cpu?.model || 'unknown'}, ${hw.cpu?.logical_cores || '?'} threads${hw.cpu?.avx2 ? ', AVX2' : ''}${hw.cpu?.vnni ? ', VNNI' : ''}`],
    ['RAM', `${bytes(hw.ram?.total)}, ${bytes(hw.ram?.available)} free now${hw.ram?.swap_total ? `, ${bytes(hw.ram.swap_total)} swap` : ''}`],
    ['Prompt cache drive', `${hw.storage?.path || ''}: ${hw.storage?.free != null ? `${bytes(hw.storage.free)} free` : 'free space unknown'}${hw.storage?.rotational === false ? ', SSD' : hw.storage?.rotational ? ', spinning disk' : ''}`],
    ['Ares', hw.ares?.build ? `${buildLabel(hw.ares.build)}${hw.ares.build.date ? `, built ${hw.ares.build.date}` : ''}${hw.ares.supported ? '' : ', no supported GPU'}` : (hw.ares?.error || 'not checked')],
  ];
  return `<details id="hardware-card" class="card hardware-card">
    <summary><strong>This machine</strong> <span class="muted small">${esc(summary)}</span></summary>
    <dl class="hardware-list">${rows.map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(v)}</dd>`).join('')}</dl>
    ${(hw.warnings || []).map((w) => `<p class="warn-text small">${esc(w)}</p>`).join('')}
    <button type="button" id="hardware-refresh" class="small ghost">Read again</button>
  </details>`;
}

// Keep the slider and chips in step with the input that is saved.
function syncOptionWidgets(row) {
  if (!row) return;
  const input = row.querySelector('[data-option]');
  if (!input) return;
  $$('.chip', row).forEach((chip) => {
    const on = chip.dataset.chip === input.value || (input.value === '' && chip.dataset.default !== undefined);
    chip.classList.toggle('on', on);
    chip.setAttribute('aria-pressed', String(on));
  });
  const range = row.querySelector('#context-range');
  if (range) range.value = input.value === '' ? range.max : input.value;
  if (input.closest('.file-picker')) renderFileMenus();
}

function bindOptionWidgets() {
  const root = $('#options-root');
  if (!root) return;
  root.addEventListener('click', (event) => {
    const chip = event.target.closest('.chip');
    const step = event.target.closest('[data-step]');
    const row = event.target.closest('.option-row');
    const input = row?.querySelector('[data-option]');
    if (!input || (!chip && !step)) return;
    if (chip) {
      input.value = chip.dataset.chip;
    } else {
      const current = Number(input.value || input.placeholder) || 1;
      input.value = String(Math.max(1, current + Number(step.dataset.step)));
    }
    input.dispatchEvent(new Event('input', { bubbles: true }));
    syncOptionWidgets(row);
  });
  const range = $('#context-range');
  range?.addEventListener('input', () => {
    const input = contextInput();
    if (!input) return;
    input.value = range.value;
    input.dispatchEvent(new Event('input', { bubbles: true }));
    const tiers = $('#tier-cards');
    if (tiers) tiers.innerHTML = tierCardsHtml();
  });
  contextInput()?.addEventListener('input', () => syncOptionWidgets(contextInput().closest('.option-row')));
  bindFileMenus();
  bindSwitches();
}

// The "fits up to" marker under the context slider, from the last estimate.
function updateContextFit(estimate) {
  const range = $('#context-range');
  const marker = $('#fit-marker');
  if (!range || !marker) return;
  const trained = estimate?.context?.trained;
  if (trained && Number(range.max) !== trained) {
    range.max = String(trained);
    syncOptionWidgets(range.closest('.option-row'));
  }
  const fit = estimate?.context?.max_fit;
  if (!fit) {
    marker.hidden = true;
    return;
  }
  const min = Number(range.min);
  const max = Number(range.max);
  const share = Math.max(0, Math.min(1, (Math.min(fit, max) - min) / (max - min)));
  marker.hidden = false;
  marker.style.left = `${(share * 100).toFixed(2)}%`;
  marker.classList.toggle('flip', share > 0.6);
  $('#fit-marker-label').textContent = fit >= max ? 'fits at full length' : `fits up to ${Number(fit).toLocaleString()}`;
}

function serverOptionsHtml() {
  const settings = state.settings || {};
  const ares = settings.ares || {};
  const server = ares.server || {};
  const values = {
    host: 'managed by Easy-Ares',
    port: 'managed by Easy-Ares',
    timeout: server.timeout ?? '',
    'api-key': settings.server?.api_key_set ? 'configured' : 'not set',
    'api-key-file': 'managed by Easy-Ares',
    'allowed-hosts': server.allowed_hosts || '',
    'cors-origins': server.cors_origins || '',
    'log-format': ares.log?.format || '',
    'log-file': ares.log?.file || '',
    'log-text': ares.log?.text ? 'on' : 'off',
    vram: server.vram || '',
    backend: server.backend || '',
  };
  return state.options
    .filter((spec) => spec.scope === 'server')
    .map((spec) => `<div class="readonly-field">
      <span>${esc(spec.label)} ${helpIcon([spec.summary, spec.help, `Default: ${spec.default}`].filter(Boolean).join('\n\n'))}</span>
      <code>${esc(values[spec.key] ?? '')}</code>
    </div>`).join('');
}

function bindConfigsPage() {
  bindMemoryStrip();
  $('#model-select')?.addEventListener('change', (e) => {
    state.selectedModel = e.target.value;
    state.selectedConfig = '';
    state.configDraft = null;
    renderConfigs();
  });
  $('#config-select')?.addEventListener('change', (e) => {
    state.selectedConfig = e.target.value;
    state.configDraft = clone(state.configs.find((c) => c.id === e.target.value));
    state.configIsNew = false;
    renderConfigs();
  });
  $('#update-moved')?.addEventListener('click', updateMoved);
  // Every new configuration is made with the wizard (docs/simple-mode.md §5).
  $('#new-config')?.addEventListener('click', () => startWizard('new'));
  $('#use-recommended')?.addEventListener('click', () => applyRecommendation({ ask: true }));
  $('#reset-runtime')?.addEventListener('click', resetRuntimeToRecommended);
  $('#hardware-refresh')?.addEventListener('click', () => loadHardware(true));
  $('#option-filter')?.addEventListener('input', (e) => applyOptionFilter(e.target.value));
  $('#tier-cards')?.addEventListener('click', (e) => {
    const card = e.target.closest('[data-context]');
    if (card) setContextValue(Number(card.dataset.context));
  });
  $('#duplicate-config')?.addEventListener('click', duplicateConfig);
  $('#delete-config')?.addEventListener('click', () => deleteConfig());
  $('#save-config')?.addEventListener('click', () => saveConfig());
  // Below Advanced there are no drafts: saving applies.
  $('#save-config-bottom')?.addEventListener('click', () => saveConfig(!modeAtLeast('advanced')));
  $('#favorite-config')?.addEventListener('click', favoriteConfig);
  $('#activate-config')?.addEventListener('click', activateConfig);
  $('#apply-config')?.addEventListener('click', () => saveConfig(true));
  $('#retune-config')?.addEventListener('click', retuneConfig);
  renderRetune();
  $('#preview-config')?.addEventListener('click', previewConfig);
  $$('.reset-option').forEach((button) => {
    button.addEventListener('click', () => {
      const row = button.closest('.option-row');
      const input = row?.querySelector('[data-option]');
      if (input) {
        // Back to the recommended value when there is one, else Ares' default.
        const recommended = recommendedOptions()[button.dataset.reset];
        input.value = recommended === undefined ? '' : inputText(input, recommended);
        input.dispatchEvent(new Event('input', { bubbles: true }));
        syncOptionWidgets(row);
      }
    });
  });
  bindOptionWidgets();
}

function watchEdits(input) {
  input.addEventListener('input', () => {
    input.classList.add('changed');
    const note = $('#dirty-note');
    if (note) note.textContent = 'You have unsaved changes.';
    scheduleEstimate();
    updateMarkers();
    updateSwitches();
    scheduleCheckpoint();
  });
}

// "Unload when idle" as minutes, or Never. Ares takes seconds or a number
// with s, m or h; a value that is not whole minutes is kept in seconds.
function idleSeconds(value) {
  const text = String(value || '').trim();
  if (!text || text === 'never') return null;
  const match = text.match(/^(\d+)([smh]?)$/);
  if (!match) return null;
  return Number(match[1]) * ({ s: 1, '': 1, m: 60, h: 3600 }[match[2]]);
}

function idleUnloadControl(value) {
  const seconds = idleSeconds(value);
  const never = seconds == null;
  const minutes = never ? 10 : Math.round((seconds / 60) * 100) / 100;
  return `<div class="input-row idle-row">
    <input id="cfg-idle-minutes" type="number" min="1" step="1" value="${minutes}" ${never ? 'disabled' : ''} aria-label="Minutes without a request">
    <span class="muted">minutes</span>
    <label class="check"><input id="cfg-idle-never" type="checkbox" ${never ? 'checked' : ''}> Never</label>
  </div>`;
}

function idleUnloadValue(fallback) {
  const never = $('#cfg-idle-never');
  if (!never) return fallback || '10m';
  if (never.checked) return 'never';
  const minutes = Number($('#cfg-idle-minutes')?.value);
  if (!(minutes > 0)) return '10m';
  return Number.isInteger(minutes) ? `${minutes}m` : `${Math.round(minutes * 60)}s`;
}

// ---------------------------------------------------------------------------
// Compatibility with Ares builds

const COMPAT_LABEL = {
  verified: ['rec', 'Verified on'],
  compatible: ['', 'Not loaded yet on'],
  'needs-migration': ['warn', 'Needs changes for'],
  incompatible: ['bad', 'Cannot run on'],
  failed: ['bad', 'Failed to load on'],
};

function compatTag(compat, short = false) {
  const [cls, words] = COMPAT_LABEL[compat.status] || ['', compat.status];
  const text = short ? ({ verified: 'verified', compatible: 'not loaded yet', 'needs-migration': 'needs changes', incompatible: 'cannot run', failed: 'failed' }[compat.status] || compat.status) : `${words} ${compat.build_name}`;
  const tip = [
    compat.missing?.length ? `options this build lacks: ${compat.missing.join(', ')}` : '',
    compat.failure ? `Ares said: ${compat.failure}` : '',
  ].filter(Boolean).join('. ');
  return `<span class="tag ${cls}"${tip ? ` title="${esc(tip)}"` : ''}>${esc(text)}</span>`;
}

async function loadCompat(id) {
  const box = $('#cfg-compat');
  if (!box) return;
  try {
    const compat = await api(`/_easy/api/v1/configs/${encodeURIComponent(id)}/compat`);
    if ($('#cfg-compat') !== box) return;
    const lines = [];
    if (compat.failure) lines.push(`<p class="error small">Ares said: ${esc(compat.failure)}</p>`);
    const fixable = new Set((compat.migrations || []).map((m) => m.key));
    const unfixable = (compat.missing || []).filter((k) => !fixable.has(k));
    if (unfixable.length) {
      lines.push(`<p class="small">${esc(compat.build_name)} does not take ${unfixable.map((k) => `<code>${esc(k)}</code>`).join(', ')}, and no replacement is known. Clear ${unfixable.length === 1 ? 'it' : 'them'} below, or set this configuration to a build that takes ${unfixable.length === 1 ? 'it' : 'them'}.</p>`);
    }
    if (compat.migrations?.length) {
      lines.push(`<ul class="migrations">${compat.migrations.map((m) => `<li><label class="check"><input type="checkbox" data-migrate="${esc(m.key)}" checked>
        ${m.kind === 'renamed' ? `<code>${esc(m.key)}</code> → <code>${esc(m.to)}</code> (renamed)` : `drop <code>${esc(m.key)}</code> (removed)`}
        <span class="muted">= ${esc(JSON.stringify(m.value))} · since Ares ${esc(m.since_commit)}${m.note ? ` · ${esc(m.note)}` : ''}</span></label></li>`).join('')}</ul>
        <button type="button" class="small" id="apply-migration">Apply the ticked changes</button>`);
    }
    for (const note of compat.notes || []) {
      lines.push(`<p class="muted small"><code>${esc(note.key)}</code> changed meaning in Ares ${esc(note.since_commit)}: ${esc(note.note)}</p>`);
    }
    box.classList.remove('muted');
    box.innerHTML = `${compatTag(compat)}${lines.join('')}`;
    // Hidden with the advanced settings unless it needs attention.
    box.closest('.compat-field')?.classList.toggle('attention', lines.length > 0);
    $('#apply-migration', box)?.addEventListener('click', () => applyMigration(id, compat.build));
  } catch (error) {
    box.textContent = error.message;
  }
}

async function applyMigration(id, build) {
  const accept = $$('#cfg-compat [data-migrate]').filter((c) => c.checked).map((c) => c.dataset.migrate);
  if (!accept.length) { toast('Tick at least one change', 'error'); return; }
  try {
    await api(`/_easy/api/v1/configs/${encodeURIComponent(id)}/migrate`, { method: 'POST', body: { build, accept } });
    toast(`Changed ${plural(accept.length, 'option')}; Undo in the history puts ${accept.length === 1 ? 'it' : 'them'} back`, 'success');
    if (state.configDraft?.id === id) state.configDraft = null;
    await loadConfigs();
    renderConfigs();
  } catch (error) { toast(error.message, 'error'); }
}

function fillConfigEditor(config) {
  if (!state.configIsNew && config?.id) loadCompat(config.id);
  $('#cfg-idle-never')?.addEventListener('change', (event) => {
    const minutes = $('#cfg-idle-minutes');
    if (minutes) minutes.disabled = event.target.checked;
  });
  // Inputs are already populated by the template. Keep this hook for future
  // live validation and dirty-state tracking.
  $$('#config-fields input, #config-fields select, #config-fields textarea').forEach((input) => {
    if (input.id === 'option-filter') return;
    watchEdits(input);
  });
  startDraftHistory(config);
  bindHistoryPanels();
  scheduleEstimate(0);
}

function collectOptions() {
  const options = {};
  for (const input of $$('#options-root [data-option]')) {
    const key = input.dataset.option;
    const control = input.dataset.control;
    let value;
    if (control === 'toggle') value = input.value === '' ? undefined : input.value === 'true';
    else if (control === 'select') value = input.value === '' ? undefined : input.value;
    else if (control === 'number') {
      if (input.value.trim() === '') value = undefined;
      else value = Number.parseInt(input.value, 10);
    } else if (control === 'float') {
      if (input.value.trim() === '') value = undefined;
      else value = Number.parseFloat(input.value);
    } else if (control === 'chat-var') {
      const lines = input.value.split('\n').map((s) => s.trim()).filter(Boolean);
      value = lines.length ? lines : undefined;
    } else if (control === 'list') {
      const items = input.value.split(',').map((s) => s.trim()).filter(Boolean);
      value = items.length ? items : undefined;
    } else {
      value = input.value === '' ? undefined : input.value;
    }
    if (value !== undefined) options[key] = value;
  }
  return options;
}

function collectConfig() {
  const existing = state.configDraft || {};
  return {
    id: $('#cfg-id')?.value.trim() || existing.id,
    name: $('#cfg-name')?.value.trim() || existing.name,
    model: $('#cfg-model')?.value.trim() || existing.model,
    favorite: $('#cfg-favorite')?.checked ?? false,
    aliases: ($('#cfg-aliases')?.value || '').split(',').map((s) => s.trim()).filter(Boolean),
    load_on_startup: $('#cfg-load-on-startup')?.value === 'true',
    idle_unload: idleUnloadValue(existing.idle_unload),
    exclusive_vram: $('#cfg-exclusive-vram')?.value.trim() || '',
    // Left out until the builds are known: the server keeps the build.
    ares_build: $('#cfg-ares-build') ? $('#cfg-ares-build').value : existing.ares_build,
    options: collectOptions(),
    recommended: existing.recommended || null,
  };
}

async function saveConfig(apply = false) {
  const config = collectConfig();
  const isNew = state.configIsNew;
  try {
    const saved = isNew
      ? await api('/_easy/api/v1/configs', { method: 'POST', body: config })
      : await api(`/_easy/api/v1/configs/${encodeURIComponent(config.id)}`, { method: 'PUT', body: config });
    state.configIsNew = false;
    state.selectedConfig = saved.id;
    state.configDraft = clone(saved);
    await loadConfigs();
    renderConfigs();
    toast(apply ? 'Saved' : 'Draft saved', 'info', { label: 'Undo', run: () => undoLastSave(saved.id) });
    if (apply) await applyConfig(saved.id);
  } catch (error) {
    const message = $('#config-message');
    if (message) message.innerHTML = `<div class="error">${esc(error.message)}</div>`;
    toast(error.message, 'error');
  }
}

async function favoriteConfig() {
  const config = state.configDraft;
  if (!config?.id) return;
  try {
    const updated = await api(`/_easy/api/v1/configs/${encodeURIComponent(config.id)}/favorite`, {
      method: 'PUT',
      body: { favorite: !config.favorite },
    });
    state.configDraft = clone(updated);
    await loadConfigs();
    renderConfigs();
  } catch (error) { toast(error.message, 'error'); }
}

async function activateConfig() {
  const config = state.configDraft;
  if (!config?.id) return;
  try {
    const result = await api(`/_easy/api/v1/configs/${encodeURIComponent(config.id)}/activate`, {
      method: 'POST',
      body: { unload_others: false },
    });
    toast(result.restarted ? 'Ares restarted for this configuration' : 'Model loading');
    await refreshAll();
  } catch (error) { toast(error.message, 'error'); }
}

async function applyConfig(id) {
  try {
    const result = await api('/_easy/api/v1/apply', { method: 'POST', body: { config_id: id } });
    toast('Applying: Ares is restarting…');
    pollOperation(result.operation_id);
  } catch (error) { toast(error.message, 'error'); }
}

async function pollOperation(id) {
  for (let i = 0; i < 180; i++) {
    await new Promise((resolve) => setTimeout(resolve, 1000));
    try {
      const operation = await api(`/_easy/api/v1/operations/${encodeURIComponent(id)}`);
      if (operation.status === 'done') {
        toast('Configuration applied', 'success', { label: 'Undo apply', run: undoLastApply });
        await loadConfigs();
        renderConfigs();
        return;
      }
      if (operation.status === 'failed') {
        toast(operation.error || 'Apply failed', 'error');
        return;
      }
    } catch (error) { toast(error.message, 'error'); return; }
  }
}

async function duplicateConfig() {
  const config = state.configDraft;
  if (!config?.id) return;
  const base = `${config.id}-copy`;
  let id = base;
  let n = 2;
  while (state.configs.some((c) => c.id === id)) id = `${base}-${n++}`;
  try {
    const copy = await api(`/_easy/api/v1/configs/${encodeURIComponent(config.id)}/duplicate`, {
      method: 'POST',
      body: { id, name: `${config.name} (copy)` },
    });
    state.selectedConfig = copy.id;
    state.configDraft = clone(copy);
    state.configIsNew = false;
    await loadConfigs();
    renderConfigs();
    toast('Configuration duplicated');
  } catch (error) { toast(error.message, 'error'); }
}

// ---------------------------------------------------------------------------
// Undo (docs/auto-tune.md section 11)

// Draft undo/redo: snapshots of the unsaved draft, per configuration.
const DRAFT_STEPS = 50;
let checkpointTimer = null;

function startDraftHistory(config) {
  if (state.draftHistory?.id === config.id) {
    updateDraftButtons();
    return;
  }
  state.draftHistory = { id: config.id, past: [], future: [], current: JSON.stringify(collectConfig()) };
  updateDraftButtons();
}

function scheduleCheckpoint() {
  clearTimeout(checkpointTimer);
  checkpointTimer = setTimeout(draftCheckpoint, 500);
}

// Keep the draft as it was before the latest changes, if they changed it.
function draftCheckpoint() {
  const h = state.draftHistory;
  if (!h || h.id !== state.configDraft?.id) return;
  const now = JSON.stringify(collectConfig());
  if (now === h.current) return;
  h.past.push(h.current);
  while (h.past.length > DRAFT_STEPS) h.past.shift();
  h.current = now;
  h.future = [];
  updateDraftButtons();
}

function showDraft(snapshot) {
  state.configDraft = { ...state.configDraft, ...JSON.parse(snapshot) };
  state.draftHistory.current = snapshot;
  renderConfigs();
  const note = $('#dirty-note');
  if (note) note.textContent = 'You have unsaved changes.';
}

function draftUndo() {
  draftCheckpoint();
  const h = state.draftHistory;
  if (!h?.past.length) return;
  h.future.push(h.current);
  showDraft(h.past.pop());
}

function draftRedo() {
  const h = state.draftHistory;
  if (!h?.future.length) return;
  h.past.push(h.current);
  showDraft(h.future.pop());
}

function updateDraftButtons() {
  const h = state.draftHistory;
  const undo = $('#draft-undo');
  const redo = $('#draft-redo');
  if (undo) undo.disabled = !h?.past.length;
  if (redo) redo.disabled = !h?.future.length;
}

document.addEventListener('keydown', (event) => {
  if (state.page !== '/configs' || !(event.ctrlKey || event.metaKey) || event.key.toLowerCase() !== 'z') return;
  // Text fields keep the browser's own undo for what is typed in them.
  if (event.target.closest?.('input, textarea, select')) return;
  event.preventDefault();
  if (event.shiftKey) draftRedo(); else draftUndo();
});

// Saved versions, the trash and earlier applies.

const ACTION_LABEL = {
  create: 'created', edit: 'saved', saved: 'saved before history began', favorite: 'favorite changed',
  copy: 'copied', restore: 'restored', 'files moved': 'paths updated after files moved', migrated: 'migrated for a new Ares build', 'kept on build': 'kept on its Ares build', undo: 'undo', recommended: 'recommended settings', reset: 'reset', tuned: 'auto-tuned settings',
};

function when(at) {
  return new Date(at * 1000).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });
}

// Option keys that differ between two saved versions.
function changedKeys(a, b) {
  const keys = new Set([...Object.keys(a?.options || {}), ...Object.keys(b?.options || {})]);
  const out = [...keys].filter((k) => !sameValue(a?.options?.[k], b?.options?.[k]));
  for (const field of ['name', 'model', 'favorite', 'aliases', 'exclusive_vram', 'ares_build', 'idle_unload', 'load_on_startup']) {
    if (JSON.stringify(a?.[field]) !== JSON.stringify(b?.[field])) out.push(field);
  }
  return out;
}

async function loadConfigHistory() {
  const box = $('#history-list');
  const id = state.configDraft?.id;
  if (!box || !id || state.configIsNew) {
    if (box) box.innerHTML = '<p class="muted small">Saved versions appear here once this configuration is saved.</p>';
    return;
  }
  try {
    const { revisions } = await api(`/_easy/api/v1/configs/${encodeURIComponent(id)}/history`);
    if (!revisions.length) {
      box.innerHTML = '<p class="muted small">No saved versions yet; the next save starts the history.</p>';
      return;
    }
    box.innerHTML = `<ol class="revisions">${revisions.map((r, i) => {
      const older = revisions[i + 1];
      const changes = older ? changedKeys(older.config, r.config) : [];
      return `<li>
        <span><strong>${esc(ACTION_LABEL[r.action] || r.action)}</strong> <span class="muted small">${esc(when(r.at))} · version ${r.revision}</span>
        ${changes.length ? `<span class="muted small">changed: ${esc(changes.join(', '))}</span>` : ''}</span>
        ${i === 0 ? '<span class="tag">current</span>' : `<button type="button" class="small ghost" data-restore-revision="${r.revision}">Restore</button>`}
      </li>`;
    }).join('')}</ol>`;
    $$('[data-restore-revision]', box).forEach((button) => button.addEventListener('click', () => restoreRevision(id, button.dataset.restoreRevision)));
  } catch (error) {
    box.innerHTML = `<p class="error small">${esc(error.message)}</p>`;
  }
}

async function afterConfigChange(config, message) {
  state.selectedConfig = config.id;
  state.configDraft = clone(config);
  state.configIsNew = false;
  state.draftHistory = null;
  await loadConfigs();
  renderConfigs();
  toast(message, 'success');
}

async function restoreRevision(id, revision) {
  try {
    const config = await api(`/_easy/api/v1/configs/${encodeURIComponent(id)}/revisions/${revision}/restore`, { method: 'POST', body: {} });
    await afterConfigChange(config, `Version ${revision} restored. Apply & restart makes Ares use it.`);
  } catch (error) { toast(error.message, 'error'); }
}

async function undoLastSave(id) {
  try {
    const config = await api(`/_easy/api/v1/configs/${encodeURIComponent(id)}/undo`, { method: 'POST', body: {} });
    await afterConfigChange(config, 'The previous saved version is back.');
  } catch (error) { toast(error.message, 'error'); }
}

async function restoreFromTrash(id) {
  try {
    const config = await api(`/_easy/api/v1/trash/${encodeURIComponent(id)}/restore`, { method: 'POST', body: {} });
    await afterConfigChange(config, `"${config.name}" is back.`);
  } catch (error) { toast(error.message, 'error'); }
}

async function deleteFromTrash(id) {
  if (!confirm(`Delete "${id}" for good? It cannot be restored afterwards.`)) return;
  try {
    await api(`/_easy/api/v1/trash/${encodeURIComponent(id)}`, { method: 'DELETE' });
    await loadTrash();
    toast('Deleted for good.');
  } catch (error) { toast(error.message, 'error'); }
}

async function restoreApply(id, label) {
  if (!confirm(`${label}? Ares restarts with the configurations as they were applied then; requests fail for a moment. Your saved configurations stay as they are.`)) return;
  try {
    const result = await api(`/_easy/api/v1/applied/${id}/restore`, { method: 'POST', body: {} });
    toast('Restarting Ares with the earlier configuration…');
    pollOperation(result.operation_id);
  } catch (error) { toast(error.message, 'error'); }
}

async function undoLastApply() {
  try {
    const { applied } = await api('/_easy/api/v1/applied/history');
    if (!applied.length) { toast('There is no earlier apply to go back to.'); return; }
    await restoreApply(applied[0].id, 'Undo the last apply');
  } catch (error) { toast(error.message, 'error'); }
}

function trashAndAppliedHtml() {
  return `<div class="card advanced-card">
      <details id="trash-card">
        <summary><strong>Trash</strong>${helpIcon('Deleted configurations, kept 30 days.')}</summary>
        <div id="trash-list"><p class="muted small">Open to load.</p></div>
      </details>
    </div>
    <div class="card advanced-card">
      <details id="applied-card">
        <summary><strong>Earlier applies</strong>${helpIcon('The last 5 configurations Ares ran; go back to one if an apply made things worse.')}</summary>
        <div id="applied-list"><p class="muted small">Open to load.</p></div>
      </details>
    </div>`;
}

async function loadTrash() {
  const box = $('#trash-list');
  if (!box) return;
  try {
    const { trash } = await api('/_easy/api/v1/trash');
    box.innerHTML = trash.length
      ? `<ul class="revisions">${trash.map((t) => `<li>
          <span><strong>${esc(t.config.name || t.config.id)}</strong> <span class="muted small">${esc(t.config.id)} · deleted ${esc(when(t.deleted_at))}</span></span>
          <span class="actions"><button type="button" class="small" data-untrash="${esc(t.config.id)}">Restore</button>
          <button type="button" class="small ghost danger" data-purge="${esc(t.config.id)}">Delete for good</button></span></li>`).join('')}</ul>`
      : '<p class="muted small">The trash is empty.</p>';
    $$('[data-untrash]', box).forEach((b) => b.addEventListener('click', () => restoreFromTrash(b.dataset.untrash)));
    $$('[data-purge]', box).forEach((b) => b.addEventListener('click', () => deleteFromTrash(b.dataset.purge)));
  } catch (error) { box.innerHTML = `<p class="error small">${esc(error.message)}</p>`; }
}

async function loadApplied() {
  const box = $('#applied-list');
  if (!box) return;
  try {
    const { applied } = await api('/_easy/api/v1/applied/history');
    box.innerHTML = applied.length
      ? `<ul class="revisions">${applied.map((a, i) => `<li>
          <span><strong>${i === 0 ? 'Before the last apply' : `Applied ${esc(a.applied_at ? when(a.applied_at) : 'earlier')}`}</strong>
          <span class="muted small">replaced ${esc(when(a.at))} · ${esc((a.config_ids || []).join(', ') || 'no configurations')}${a.active ? ` · active ${esc(a.active)}` : ''}</span></span>
          <button type="button" class="small${i === 0 ? '' : ' ghost'}" data-restore-apply="${a.id}">${i === 0 ? 'Undo last apply' : 'Go back to this'}</button></li>`).join('')}</ul>`
      : '<p class="muted small">No earlier apply yet.</p>';
    $$('[data-restore-apply]', box).forEach((b) => b.addEventListener('click', () => restoreApply(b.dataset.restoreApply, b.textContent)));
  } catch (error) { box.innerHTML = `<p class="error small">${esc(error.message)}</p>`; }
}

function bindHistoryPanels() {
  loadSamplingTemplates();
  $('#history-card')?.addEventListener('toggle', (e) => { if (e.target.open) loadConfigHistory(); });
  $('#trash-card')?.addEventListener('toggle', (e) => { if (e.target.open) loadTrash(); });
  $('#applied-card')?.addEventListener('toggle', (e) => { if (e.target.open) loadApplied(); });
  bindTuningCard();
  $('#draft-undo')?.addEventListener('click', draftUndo);
  $('#draft-redo')?.addEventListener('click', draftRedo);
}

// True once the configuration is in the trash.
async function deleteConfig({ quiet = false } = {}) {
  const config = state.configDraft;
  if (!config?.id) return false;
  try {
    await api(`/_easy/api/v1/configs/${encodeURIComponent(config.id)}`, { method: 'DELETE' });
  } catch (error) {
    toast(error.message, 'error');
    return false;
  }
  state.configDraft = null;
  state.selectedConfig = '';
  await loadConfigs().catch(() => {});
  renderConfigs();
  if (!quiet) toast(`"${config.name}" moved to the trash. Ares keeps serving it until the next apply.`, 'info', { label: 'Undo', run: () => restoreFromTrash(config.id) });
  return true;
}

async function previewConfig() {
  const pre = $('#effective-preview');
  if (!pre) return;
  const config = collectConfig();
  if (!config.id) return;
  try {
    const effective = await api(`/_easy/api/v1/configs/${encodeURIComponent(config.id)}/effective`);
    pre.textContent = effective.section + (effective.warnings?.length ? `\n# warnings\n${effective.warnings.map((w) => `# ${w}`).join('\n')}` : '');
  } catch (error) {
    pre.textContent = error.message;
  }
}

// ---------------------------------------------------------------------------
// Settings

async function renderSettingsPage() {
  const view = $('#view');
  try {
    if (!state.settings) state.settings = await api('/_easy/api/v1/settings');
  } catch (error) {
    view.innerHTML = `<div class="error">${esc(error.message)}</div>`;
    return;
  }
  const settings = state.settings;
  const server = settings.server || {};
  const ares = settings.ares || {};
  const log = ares.log || {};
  const aresServer = ares.server || {};
  const ui = settings.ui || {};
  const models = settings.models || {};
  const yesNo = (id, on) => `<select id="${id}"><option value="true" ${on ? 'selected' : ''}>Yes</option><option value="false" ${on ? '' : 'selected'}>No</option></select>`;
  view.innerHTML = `
    <form id="settings-form">
      ${modeCardHtml()}
      <div class="card adv-only">
        <h2>Running Ares</h2>
        <p class="group-note muted small">How Easy-Ares starts Ares. Ares itself comes from its releases, in the Ares card above: Easy-Ares runs only the Ares it installed itself, never one installed elsewhere.</p>
        <div class="form-grid">
          ${field('Working folder', `<input id="set-working-dir" value="${esc(ares.working_dir || '')}" placeholder="the folder Easy-Ares started in">`, 'The folder Ares runs in.', withEffect('Relative paths to models, caches and the log file are read from this folder.', 'Ares restart'))}
          ${field('Extra arguments', `<textarea id="set-extra-args" rows="3" placeholder="--option value">${esc((ares.extra_args || []).join('\n'))}</textarea>`, 'More Ares command-line options, one per line.', withEffect('For options that have no field here. Options Easy-Ares sets itself, such as --models-preset and --port, are refused, and per-model options belong in a configuration.', 'Ares restart'))}
          ${field('Environment', `<textarea id="set-env" rows="3" placeholder="NAME=value">${esc(Object.entries(ares.env || {}).map(([k, v]) => `${k}=${v}`).join('\n'))}</textarea>`, 'Environment variables for Ares, one NAME=value per line.', withEffect('For example ARES_LIBCUDA to load a particular CUDA driver library.', 'Ares restart'))}
        </div>
        <div id="binary-result" class="muted small">${state.build ? `Ares runs build: <code>${esc(buildLabel(state.build))}</code>${state.build.date ? `, built ${esc(state.build.date)}` : ''}. Its options decide what the Configurations page offers.` : ''}</div>
      </div>

      <div class="card" id="release-card">
        <h2>Ares</h2>
        <p class="group-note muted small">Easy-Ares installs the official Ares release made for this machine, only when you ask. The first one becomes the one Ares runs; Ares restarts on a newer one only when you switch.</p>
        <div id="release-box"><p class="muted small">Loading…</p></div>
      </div>

      <div class="card adv-only" id="builds-card">
        <h2>Ares builds</h2>
        <p class="group-note muted small">Ares runs from a copy kept here, so a new build does not change what runs until you switch. The newest 5 builds, the one Ares runs, the builds configurations are set to run on and the last build each configuration worked on are kept.</p>
        <div id="builds-list"><p class="muted small">Loading…</p></div>
      </div>

      <div class="card basic-up">
        <h2>Memory limits</h2>
        <p class="group-note muted small">Limits for Ares as a whole. Each configuration takes its share within them.</p>
        <div class="form-grid">
          ${field('RAM limit', `<input id="set-ram-limit" value="${esc(aresServer.ram_limit || '')}" placeholder="all the machine has">`, 'The most RAM Ares may use, for all models together.', withEffect('A size such as 48G. A configuration\'s RAM budget is its share of this. Without a limit Ares uses what the machine has free and gives memory back when other programs need it.', 'Ares restart'))}
          ${specField('vram', `<input id="set-vram" value="${esc(aresServer.vram || '')}" placeholder="92% of each GPU">`)}
          ${specField('backend', `<select id="set-backend">${[['', 'Ares chooses'], ['cuda', 'CUDA'], ['vulkan', 'Vulkan']].map(([value, label]) => `<option value="${value}"${(aresServer.backend || '') === value ? ' selected' : ''}>${label}</option>`).join('')}</select>`, 'adv-only')}
        </div>
      </div>

      <div class="card adv-only">
        <h2>Ares network</h2>
        <p class="group-note muted small">How Easy-Ares talks to Ares. Clients never connect to Ares directly; they use the public address below.</p>
        <div class="form-grid">
          ${field('Internal address', `<input id="set-internal" value="${esc(ares.internal_listen || '')}">`, 'The private address Easy-Ares uses to reach Ares.', withEffect('Keep it on 127.0.0.1 with a free port, so only Easy-Ares can reach Ares.', 'Ares restart'))}
          ${specField('timeout', `<input id="set-timeout" type="number" min="1" value="${esc(aresServer.timeout ?? 600)}">`)}
          ${specField('cors-origins', `<input id="set-cors-origins" value="${esc(aresServer.cors_origins || '')}" placeholder="none">`)}
          ${specField('allowed-hosts', `<input id="set-allowed-hosts" value="${esc(aresServer.allowed_hosts || '')}" placeholder="local names only">`)}
        </div>
      </div>

      <div class="card adv-only">
        <h2>Logging</h2>
        <p class="group-note muted small">What Ares writes to its log. The Logs page shows it either way.</p>
        <div class="form-grid">
          ${field('Log level', `<input id="set-log-level" value="${esc(log.level || 'info')}" placeholder="info">`, 'How much detail Ares logs.', withEffect('error, warn, info, debug or trace, or a RUST_LOG filter such as info,ares=debug. info suits normal use.', 'Ares restart'))}
          ${field('Log format', `<select id="set-log-format"><option value="json" ${log.format !== 'text' ? 'selected' : ''}>json</option><option value="text" ${log.format === 'text' ? 'selected' : ''}>text</option></select>`, 'The format of the Ares log.', withEffect('text is easier to read; json gives one JSON object per line, for log collectors.', 'Ares restart'))}
          ${specField('log-file', `<input id="set-log-file" value="${esc(log.file || '')}" placeholder="none">`)}
          ${specField('log-text', `<label class="check"><input id="set-log-text" type="checkbox" ${log.text ? 'checked' : ''}> Include prompts and replies</label>`)}
        </div>
      </div>

      <div class="card basic-up">
        <h2>Ares process</h2>
        <p class="group-note muted small">How Easy-Ares starts, stops and restarts Ares.</p>
        <div class="form-grid">
          ${field('Start with Easy-Ares', yesNo('set-start-on-launch', ares.start_on_launch !== false), 'Start Ares when Easy-Ares starts.', withEffect('Only once a configuration has been applied.', 'Easy-Ares'))}
          ${field('Load the active model', yesNo('set-preload', ares.preload_active !== false), 'Load the active configuration\'s model whenever Ares starts.', withEffect('Saves the first request from waiting for the model to load. Without it the model loads at its first request, unless its configuration loads it on startup.', 'Easy-Ares'))}
          ${field('Startup timeout', `<input id="set-startup-timeout" type="number" min="1" value="${esc(ares.startup_timeout_seconds ?? 30)}">`, 'Seconds to wait for Ares to report healthy after it starts.', withEffect('If it takes longer, Easy-Ares stops it; during an apply it then restores the previous configuration. Raise it if starts time out.', 'Easy-Ares'), 'adv-only')}
          ${field('Stop timeout', `<input id="set-graceful-stop" type="number" min="1" value="${esc(ares.graceful_stop_seconds ?? 60)}">`, 'Seconds Ares gets to finish running requests when it is stopped.', withEffect('After that Easy-Ares asks once more, waits another 10 seconds, and then forces it to stop.', 'Easy-Ares'), 'adv-only')}
          ${field('Restart after a crash', yesNo('set-auto-restart', ares.auto_restart !== false), 'Start Ares again if it exits unexpectedly.', withEffect('Each attempt waits longer than the last, from 1 up to 32 seconds.', 'Easy-Ares'), 'adv-only')}
          ${field('Restart limit', `<input id="set-max-restarts" type="number" min="0" value="${esc(ares.max_restarts ?? 10)}">`, 'Stop restarting after this many unexpected exits in a row.', withEffect('The count starts again when Ares has run healthy for five minutes, and when you start, restart or apply by hand. Each automatic restart waits longer than the last, from 1 up to 32 seconds.', 'Easy-Ares'), 'adv-only')}
        </div>
      </div>

      <div class="card">
        <h2>Easy-Ares address and access</h2>
        <p class="group-note muted small">Where clients and this dashboard reach Easy-Ares, and who may use it.</p>
        <div class="form-grid">
          ${field(`Who can connect`, reachSelectHtml(server.listen), `Who can reach the API and this dashboard.`, `This computer keeps Easy-Ares on 127.0.0.1. My network opens it on every address of this machine (0.0.0.0); from the network the admin token is always required. Takes effect when Easy-Ares restarts.`)}
          ${field('Public address', `<input id="set-listen" value="${esc(server.listen || '')}">`, 'Where clients and this dashboard reach Easy-Ares.', withEffect('127.0.0.1:8080 keeps it on this machine. 0.0.0.0:8080 opens it to your network, where the admin token is always required.', 'Easy-Ares restart'), 'adv-only')}
          ${field('Admin access', `<select id="set-admin-auth"><option value="localhost" ${server.admin_auth === 'localhost' ? 'selected' : ''}>No token needed on this machine</option><option value="token" ${server.admin_auth === 'token' ? 'selected' : ''}>Always require the token</option></select>`, 'Whether the dashboard and admin API need the admin token.', withEffect('From another machine the token is always required. On this machine it can be skipped, which is the default.', 'Easy-Ares'), 'basic-up')}
          ${field('Admin token', `<div class="input-row"><input id="set-admin-token" type="password" autocomplete="off" placeholder="${server.admin_token_set ? 'saved; leave blank to keep it' : 'not set'}"><button type="button" id="rotate-token" class="ghost">Rotate</button></div>`, 'The password for admin access from other machines, scripts and agents.', withEffect('Leave blank to keep the current token. Rotate makes a new random one; anything using the old one stops working until it is given the new one.', 'Easy-Ares'), 'basic-up')}
          ${field('API key', `<input id="set-api-key" type="password" autocomplete="off" placeholder="${server.api_key_set ? 'saved; leave blank to keep it' : 'not set'}">`, 'A key clients must send to use the public API (/v1).', 'Sent as Authorization: Bearer <key> or x-api-key: <key>. Leave blank to keep the current key, or to stay without one. Easy-Ares checks it as soon as you save; Ares receives it at its next restart.')}
          ${field('Folder browser', `<label class="check"><input id="set-fs-browse" type="checkbox" ${server.allow_fs_browse !== false ? 'checked' : ''}> Allow listing folders</label>`, 'Let the dashboard list folders when you pick a model or a path.', withEffect('Read-only. Turn it off if people you do not trust can reach the admin API.', 'Easy-Ares'), 'basic-up')}
        </div>
      </div>

      <div class="card">
        <h2>Model discovery</h2>
        <p class="group-note muted small">Where the model lists on the Configurations page come from.</p>
        <div class="form-grid">
          ${field('Model folders', `<textarea id="set-model-dirs" rows="4" placeholder="/path/to/models">${esc((models.directories || []).join('\n'))}</textarea><button type="button" class="small" id="set-browse-dir">Browse…</button>`, 'Folders searched for GGUF files, one per line.', 'Easy-Ares')}
          ${field('Search depth', `<input id="set-scan-depth" type="number" min="1" value="${esc(models.scan_depth ?? 4)}">`, 'How many levels of subfolders to search.', 'Easy-Ares', 'adv-only')}
          ${field('Symbolic links', `<label class="check"><input id="set-follow-links" type="checkbox" ${models.follow_symlinks ? 'checked' : ''}> Follow symbolic links</label>`, 'Also search the folders that links point to.', withEffect('This can reach outside the folders listed above.', 'Easy-Ares'), 'adv-only')}
          ${field('Split models', `<label class="check"><input id="set-group-splits" type="checkbox" ${models.group_split_files !== false ? 'checked' : ''}> Show as one entry</label>`, 'List a model split into several files as a single model.', 'Easy-Ares', 'adv-only')}
        </div>
      </div>

      <div class="card adv-only" id="tuning-settings">
        <h2>Tuning</h2>
        <p class="group-note muted small">Limits for test loads, which load models on Ares one after another.</p>
        <div class="form-grid">
          ${field('Heat safeguard', `<label class="check"><input id="set-heat-guard" type="checkbox" ${(settings.tuning?.heat_guard ?? true) ? 'checked' : ''}> Stop a test when the GPU gets too hot</label>`, 'Checks the GPU temperature every 2 seconds while a test runs.', withEffect('The test stops its current load, skips the rest and puts Ares back. Ares serving normally is not limited by this.', 'Easy-Ares'))}
          ${field('Highest GPU temperature', `<div class="input-row"><input id="set-max-gpu-temp" type="number" min="50" max="100" step="1" value="${esc(String(settings.tuning?.max_gpu_temp ?? 85))}"><span class="muted">°C</span></div>`, 'A test stops when any GPU reaches this.', withEffect('50 to 100 °C. 85 °C suits most cards; a lower value is gentler on a card in a warm room.', 'Easy-Ares'))}
        </div>
        <h3 class="small-heading">What test loads measured</h3>
        <div id="profiles-list" class="muted small">Loading…</div>
      </div>

      <div class="card">
        <h2>Appearance</h2>
        <div class="form-grid">
          ${field('Theme', `<select id="set-theme"><option value="system" ${state.theme === 'system' ? 'selected' : ''}>System</option><option value="light" ${state.theme === 'light' ? 'selected' : ''}>Light</option><option value="dark" ${state.theme === 'dark' ? 'selected' : ''}>Dark</option></select>`, 'Light, dark, or follow your system. Saved in this browser only.', 'immediate')}
          ${field('Default theme', `<select id="set-default-theme"><option value="system" ${server.default_theme === 'system' ? 'selected' : ''}>System</option><option value="light" ${server.default_theme === 'light' ? 'selected' : ''}>Light</option><option value="dark" ${server.default_theme === 'dark' ? 'selected' : ''}>Dark</option></select>`, 'The theme for browsers that have not chosen one.', 'Easy-Ares', 'adv-only')}
          ${field('Density', `<select id="set-density"><option value="comfortable" ${ui.density !== 'compact' ? 'selected' : ''}>Comfortable</option><option value="compact" ${ui.density === 'compact' ? 'selected' : ''}>Compact</option></select>`, 'Spacing on every page. Compact fits more on screen.', 'Easy-Ares', 'adv-only')}
          ${field('Chart history', `<input id="set-chart-window" type="number" min="30" max="3600" value="${esc(ui.chart_window_seconds ?? 300)}">`, 'Seconds of history the Overview charts show.', withEffect('From 30 to 3600. The charts start with the last 15 minutes Easy-Ares kept; a longer window fills up while the page stays open.', 'Easy-Ares'), 'adv-only')}
          ${field('Motion', `<label class="check"><input id="set-reduce-motion" type="checkbox" ${ui.reduce_motion ? 'checked' : ''}> Turn off animations</label>`, 'Turn off transitions and animations in the dashboard.', withEffect('Your system\'s reduce-motion setting turns them off too.', 'Easy-Ares'), 'adv-only')}
        </div>
      </div>

      <div class="savebar">
        <span id="settings-note" class="muted small">Saving writes the settings to disk. If a change needs Ares to restart, you are asked first.</span>
        <button type="submit" class="primary">Save settings</button>
      </div>
    </form>`;

  $('#set-theme')?.addEventListener('change', (e) => { state.theme = e.target.value; applyTheme(); });
  bindModeCard();
  $('#set-reach')?.addEventListener('change', (e) => {
    const listen = $('#set-listen');
    listen.value = reachListen(e.target.value, listen.value);
  });
  $('#set-browse-dir')?.addEventListener('click', () => {
    const box = $('#set-model-dirs');
    const lines = box.value.split('\n').map((s) => s.trim()).filter(Boolean);
    pickFolder(lines.at(-1) || '', (path) => {
      if (!lines.includes(path)) lines.push(path);
      box.value = lines.join('\n');
    });
  });
  $('#rotate-token')?.addEventListener('click', rotateToken);
  $('#settings-form')?.addEventListener('submit', saveSettings);
  loadBuilds();
  loadReleases();
  loadProfiles();
}

// "Who can connect" stands for the public address's host: this computer
// (loopback) or the network (every address). Another host is Custom, changed
// in Advanced. The port stays.
const LOCAL_HOSTS = ['127.0.0.1', 'localhost', '[::1]'];
const NETWORK_HOSTS = ['0.0.0.0', '[::]'];

function splitListen(listen = '') {
  const at = listen.lastIndexOf(':');
  return at < 0 ? [listen, '8080'] : [listen.slice(0, at), listen.slice(at + 1) || '8080'];
}

function reachOf(listen) {
  const [host] = splitListen(listen);
  if (LOCAL_HOSTS.includes(host)) return 'local';
  if (NETWORK_HOSTS.includes(host)) return 'network';
  return 'custom';
}

function reachListen(reach, listen) {
  const [, port] = splitListen(listen);
  if (reach === 'local') return `127.0.0.1:${port}`;
  if (reach === 'network') return `0.0.0.0:${port}`;
  return listen;
}

function reachSelectHtml(listen) {
  const reach = reachOf(listen);
  const choices = [['local', 'This computer only'], ['network', 'My network']];
  if (reach === 'custom') choices.push(['custom', `Custom (${listen})`]);
  return `<select id="set-reach">${choices.map(([v, label]) => `<option value="${v}" ${reach === v ? 'selected' : ''}>${esc(label)}</option>`).join('')}</select>`;
}

const MODE_TEXT = {
  auto: ['Auto', 'Easy-Ares sets everything for this machine. Configurations are made and changed with the setup wizard.'],
  basic: ['Basic', 'Also lets you set the context, parallel requests, thinking, sampling, images, drafting, context precision and reply limit, and the memory limits.'],
  advanced: ['Advanced', 'Every Ares option, Ares builds, test loads, auto-tune results and the Tests page.'],
};

function modeCardHtml() {
  return `<div class="card" id="mode-card">
    <h2>Dashboard mode</h2>
    <p class="group-note muted small">How much the dashboard shows. It changes nothing in Ares, and the command line and MCP can always change everything.</p>
    <div class="segmented" role="group" aria-label="Dashboard mode">
      ${MODES.map((m) => `<button type="button" data-mode="${m}" class="${state.mode === m ? 'on' : ''}" aria-pressed="${state.mode === m}">${MODE_TEXT[m][0]}</button>`).join('')}
    </div>
    <p id="mode-note" class="muted small">${esc(MODE_TEXT[state.mode][1])}</p>
  </div>`;
}

function bindModeCard() {
  $$('#mode-card [data-mode]').forEach((button) => button.addEventListener('click', () => saveMode(button.dataset.mode)));
}

// The mode saves at once and alone: the rest of the Settings form keeps its
// unsaved edits, and the page is not drawn again.
async function saveMode(mode) {
  if (mode === state.mode) return;
  try {
    await api('/_easy/api/v1/settings/mode', { method: 'PUT', body: { mode } });
  } catch (error) {
    toast(error.message, 'error');
    return;
  }
  setMode(mode);
  if (state.settings?.ui) state.settings.ui.mode = mode;
  $$('#mode-card [data-mode]').forEach((b) => {
    b.classList.toggle('on', b.dataset.mode === mode);
    b.setAttribute('aria-pressed', String(b.dataset.mode === mode));
  });
  $('#mode-note').textContent = MODE_TEXT[mode][1];
}

async function rotateToken() {
  if (!confirm('Make a new admin token? Anything that uses the current one (other browsers, scripts, agents) stops working until it is given the new one.')) return;
  try {
    const result = await api('/_easy/api/v1/settings/rotate-token', { method: 'POST', body: {} });
    state.token = result.admin_token;
    localStorage.setItem('easy-ares-admin-token', state.token);
    toast('Admin token rotated and stored in this browser', 'success');
  } catch (error) { toast(error.message, 'error'); }
}

async function saveSettings(event) {
  event.preventDefault();
  const current = state.settings;
  const payload = {
    server: {
      listen: $('#set-listen').value.trim(),
      admin_auth: $('#set-admin-auth').value,
      admin_token: $('#set-admin-token').value || null,
      api_key: $('#set-api-key').value || null,
      allow_fs_browse: $('#set-fs-browse').checked,
      default_theme: $('#set-default-theme').value,
    },
    ui: {
      mode: state.mode,
      density: $('#set-density').value,
      chart_window_seconds: Number($('#set-chart-window').value) || 300,
      reduce_motion: $('#set-reduce-motion').checked,
      time_format: current.ui?.time_format || '24h',
    },
    ares: {
      working_dir: $('#set-working-dir').value.trim(),
      internal_listen: $('#set-internal').value.trim(),
      extra_args: $('#set-extra-args').value.split('\n').map((s) => s.trim()).filter(Boolean),
      env: Object.fromEntries($('#set-env').value.split('\n').map((s) => s.trim()).filter(Boolean).map((line) => {
        const index = line.indexOf('=');
        return index > 0 ? [line.slice(0, index).trim(), line.slice(index + 1)] : [line, ''];
      })),
      log: {
        level: $('#set-log-level').value.trim(),
        format: $('#set-log-format').value,
        file: $('#set-log-file').value.trim(),
        text: $('#set-log-text').checked,
      },
      server: {
        ram_limit: $('#set-ram-limit').value.trim(),
        vram: $('#set-vram').value.trim(),
        timeout: Number($('#set-timeout').value) || 600,
        allowed_hosts: $('#set-allowed-hosts').value.trim(),
        cors_origins: $('#set-cors-origins').value.trim(),
        backend: $('#set-backend').value,
      },
      startup_timeout_seconds: Number($('#set-startup-timeout').value) || 30,
      graceful_stop_seconds: Number($('#set-graceful-stop').value) || 60,
      auto_restart: $('#set-auto-restart').value === 'true',
      max_restarts: Number($('#set-max-restarts').value) || 10,
      preload_active: $('#set-preload').value === 'true',
      start_on_launch: $('#set-start-on-launch').value === 'true',
    },
    tuning: {
      heat_guard: $('#set-heat-guard')?.checked ?? true,
      max_gpu_temp: Math.round(Number($('#set-max-gpu-temp')?.value) || 85),
    },
    models: {
      directories: $('#set-model-dirs').value.split('\n').map((s) => s.trim()).filter(Boolean),
      scan_depth: Number($('#set-scan-depth').value) || 4,
      follow_symlinks: $('#set-follow-links').checked,
      group_split_files: $('#set-group-splits').checked,
    },
  };
  try {
    const result = await api('/_easy/api/v1/settings', { method: 'PUT', body: payload });
    state.settings = await api('/_easy/api/v1/settings');
    applyUiSettings(state.settings.ui);
    const notes = [];
    if (result.admin_token) {
      state.token = result.admin_token;
      localStorage.setItem('easy-ares-admin-token', state.token);
    }
    if (result.ares_restart_required) notes.push('Some changes take effect when Ares restarts.');
    if (result.easy_ares_restart_required) notes.push('The new public address takes effect after Easy-Ares restarts.');
    $('#settings-note').textContent = ['Settings saved.', ...notes].join(' ');
    if (result.ares_restart_required && confirm('Restart Ares now so the new settings take effect? Requests fail until it is back up.')) {
      await api('/_easy/api/v1/ares/restart', { method: 'POST', body: {} });
      toast('Ares restarting', 'success');
    }
    toast('Settings saved', 'success');
    await refreshAll();
  } catch (error) {
    $('#settings-note').textContent = error.message;
    toast(error.message, 'error');
  }
}

// ---------------------------------------------------------------------------
// Logs

async function renderLogsPage() {
  const view = $('#view');
  view.innerHTML = `
    <div class="card">
      <div class="config-toolbar">
        <label class="field inline"><span>Filter</span><input id="log-filter" placeholder="text or level"></label>
        <label class="check"><input id="log-pause" type="checkbox"> Pause stream</label>
        <button id="log-refresh" class="ghost">Refresh</button>
        <button id="log-clear" class="ghost">Clear</button>
        <span class="muted small">${state.logs.length} lines</span>
      </div>
      <div id="log-view" class="log-view"></div>
    </div>`;
  $('#log-filter').addEventListener('input', renderLogLines);
  $('#log-pause').addEventListener('change', (e) => { state.logsPaused = e.target.checked; });
  $('#log-refresh').addEventListener('click', loadLogs);
  $('#log-clear').addEventListener('click', () => { state.logs = []; renderLogLines(); });
  // Lines are not streamed while another page is shown: stream from now on,
  // then fill in what came before.
  connectLogs();
  await loadLogs();
}

async function loadLogs() {
  try {
    const result = await api('/_easy/api/v1/logs?limit=1000');
    const lines = result.lines || [];
    // Keep lines the stream delivered after the server read these.
    const lastAt = lines.at(-1)?.at ?? 0;
    const tail = lines.slice(-200);
    const newer = state.logs.filter((l) => (l.at ?? 0) >= lastAt && !tail.some((seen) => sameLogLine(seen, l)));
    state.logs = [...lines, ...newer];
    renderLogLines();
  } catch (error) { toast(error.message, 'error'); }
}

function renderLogLines() {
  const view = $('#log-view');
  if (!view) return;
  const filter = ($('#log-filter')?.value || '').toLowerCase();
  const atBottom = view.scrollHeight - view.scrollTop - view.clientHeight < 80;
  view.innerHTML = state.logs
    .filter((line) => !filter || line.line.toLowerCase().includes(filter))
    .map(logLineHtml)
    .join('');
  if (atBottom) view.scrollTop = view.scrollHeight;
}

function appendLogLine(line) {
  const view = $('#log-view');
  if (!view) return;
  const filter = ($('#log-filter')?.value || '').toLowerCase();
  if (filter && !line.line.toLowerCase().includes(filter)) return;
  const atBottom = view.scrollHeight - view.scrollTop - view.clientHeight < 80;
  view.insertAdjacentHTML('beforeend', logLineHtml(line));
  while (view.childElementCount > 2500) view.firstElementChild.remove();
  if (atBottom) view.scrollTop = view.scrollHeight;
}

function logLineHtml(line) {
  let level = line.stream || 'log';
  let text = line.line;
  try {
    const parsed = JSON.parse(text);
    if (parsed.level) level = parsed.level;
    if (parsed.fields?.message) text = parsed.fields.message;
    else if (parsed.message) text = parsed.message;
    if (parsed.target) text = `${text}  (${parsed.target})`;
  } catch { /* plain text */ }
  const time = new Date((line.at || 0) * 1000).toLocaleTimeString();
  return `<div class="log-line"><span class="log-time">${esc(time)}</span><span class="log-level ${esc(level.toLowerCase())}">${esc(level)}</span><span class="log-text">${esc(text)}</span></div>`;
}

function updateStatusOnly() {
  // no-op hook kept for the live stream on the logs page
}

// ---------------------------------------------------------------------------
// Setup

function renderSetupPage() {
  const view = $('#view');
  view.innerHTML = `
    <div class="banner">
      <span><strong>Setup wizard.</strong> Installs Ares, finds your models, sets up and tunes one, and starts it.</span>
      <a class="button-link" href="/welcome" data-link id="open-wizard">Open the setup wizard</a>
    </div>
    <div class="card">
      <h2>Getting started</h2>
      <ol class="steps">
        <li>Install Ares below: Easy-Ares downloads the official release for this machine. It runs only the Ares it installed itself, never one installed elsewhere. Ares needs Linux and an NVIDIA card with CUDA 13, or a Vulkan card.</li>
        <li>Add your model folders, then press <strong>New configuration</strong> under <a href="/configs" data-link>Configurations</a>: the wizard picks settings for this machine and starts Ares.</li>
        <li>Favorite configurations appear in <code>/v1/models</code>.</li>
      </ol>
    </div>
    <div class="card" id="release-card">
      <h2>Ares</h2>
      <div id="release-box"><p class="muted small">Loading…</p></div>
    </div>`;
  loadReleases();
}

// ---------------------------------------------------------------------------
// Token modal

function showTokenModal() {
  if ($('#token-modal')) return;
  const root = $('#modal-root');
  root.innerHTML = `
    <div class="modal-backdrop" id="token-modal">
      <div class="modal">
        <h2>Admin token required</h2>
        <p class="muted">This Easy-Ares instance asks for its admin token from this address.</p>
        <input id="token-input" type="password" placeholder="admin token" autofocus>
        <div class="actions">
          <button id="token-save" class="primary">Use token</button>
          <button id="token-cancel" class="ghost">Cancel</button>
        </div>
      </div>
    </div>`;
  $('#token-save').addEventListener('click', () => {
    state.token = $('#token-input').value.trim();
    localStorage.setItem('easy-ares-admin-token', state.token);
    root.innerHTML = '';
    location.reload();
  });
  $('#token-cancel').addEventListener('click', () => { root.innerHTML = ''; });
}

// ---------------------------------------------------------------------------
// Boot

async function boot() {
  applyTheme();
  shell();
  try {
    state.bootstrap = await fetch('/_easy/api/v1/bootstrap').then((r) => r.json());
    setMode(state.bootstrap?.mode);
    if (!localStorage.getItem('easy-ares-theme') && state.bootstrap?.default_theme) {
      state.theme = state.bootstrap.default_theme;
      applyTheme();
    }
  } catch {
    state.bootstrap = null;
  }
  state.page = knownPage(location.pathname) ? location.pathname : '/';
  setActiveNav();
  try {
    state.status = await api('/_easy/api/v1/status');
  } catch (error) {
    toast(error.message, 'error');
  }
  updateSideStatus();
  connectEvents();
  watchVisibility();
  loadHistory();
  if (!state.options.length) {
    try { await loadConfigs(); } catch (error) { toast(error.message, 'error'); }
  }
  // The first run opens the setup wizard instead of an empty overview.
  if (state.page === '/' && wizardShouldOpen()) {
    history.replaceState({}, '', wizardRoute());
    state.page = wizardRoute();
    setActiveNav();
  }
  window.addEventListener('resize', () => drawAllCharts());
  navigationReady();
  render();
}

let navigationBound = false;
function navigationReady() {
  if (navigationBound) return;
  navigationBound = true;
  window.addEventListener('popstate', () => {
    state.page = location.pathname;
    state.configDraft = null;
    setActiveNav();
    render();
  });
}

boot();

// ---------------------------------------------------------------------------
// Ares builds

function newBuildBannerHtml(build) {
  return `<div class="banner">
    <span><strong>A newer Ares is installed:</strong> <code>${esc(build.label || build.name || build.id)}</code>. Ares keeps running the one it has until you switch.</span>
    <a href="/settings" data-link>Switch in Settings → Ares</a>
    <button type="button" class="small ghost" id="dismiss-build">Dismiss</button>
  </div>`;
}

document.addEventListener('click', (event) => {
  if (event.target?.id !== 'dismiss-build') return;
  state.dismissedBuild = state.newBuild?.id || null;
  try { localStorage.setItem('easy-ares-dismissed-build', state.dismissedBuild || ''); } catch { /* optional */ }
  updateSideStatus();
});
try { state.dismissedBuild = localStorage.getItem('easy-ares-dismissed-build') || null; } catch { /* optional */ }

// A build Easy-Ares made that is newer than the one Ares runs.
async function checkNewBuild() {
  try {
    const { newer } = await api('/_easy/api/v1/ares/builds');
    state.newBuild = newer || null;
    updateSideStatus();
  } catch { /* the banner is optional */ }
}
setTimeout(checkNewBuild, 1500);

function buildTags(b) {
  const tags = [];
  if (b.active) tags.push('<span class="tag rec">Ares runs this</span>');
  if (b.previous) tags.push('<span class="tag">previous</span>');
  tags.push(b.proven_at ? '<span class="tag">proven</span>' : '<span class="tag changed-tag">not proven yet</span>');
  if (!b.enabled) tags.push('<span class="tag">disabled</span>');
  if (b.label) tags.push(`<span class="tag">${esc(b.label)}</span>`);
  return tags.join(' ');
}

function buildDetail(b) {
  const crashes = b.crashes === 1 ? '1 crash' : `${b.crashes} crashes`;
  return [
    b.date ? `built ${b.date}` : null,
    `stored ${when(b.imported_at)}`,
    b.last_used_at ? `last run ${when(b.last_used_at)}` : null,
    bytes(b.size),
    b.crashes ? `${crashes}${b.last_crash_at ? `, last ${when(b.last_crash_at)}` : ''}` : null,
    b.needed_by?.length ? `last worked for ${b.needed_by.join(', ')}` : null,
  ].filter(Boolean).join(' · ');
}

// Measured profiles: what test loads found per model, machine and build.
async function loadProfiles() {
  const box = $('#profiles-list');
  if (!box) return;
  try {
    const { profiles } = await api('/_easy/api/v1/profiles');
    if (!profiles.length) {
      box.textContent = 'Nothing yet. Test loads and Find the best settings record the longest context that loaded and the writing speed here; recommendations then use them instead of the estimate.';
      return;
    }
    box.classList.remove('muted');
    box.innerHTML = `<div class="table-wrap"><table class="compat-table profiles-table"><thead><tr><th>Model</th><th>K/V</th><th>Parallel</th><th>VRAM limit</th><th class="right">Context that fits</th><th class="right">Writing</th><th>When</th><th></th></tr></thead><tbody>
      ${profiles.map((p) => `<tr>
        <td><strong title="${esc(p.model)}">${esc(p.model_name)}</strong>${p.this_machine ? '' : ' <span class="tag" title="Measured on other hardware or another Ares build: recommendations here do not use it">other machine or build</span>'}</td>
        <td>${esc(p.kv)}</td><td>${p.parallel ?? ''}</td><td>${esc(p.vram_limit || 'none')}</td>
        <td class="mono right">${p.room ? Number(p.room).toLocaleString() : '—'}${p.drafting ? `<br><span class="muted small">${Number(p.drafting).toLocaleString()} with the drafter</span>` : ''}</td>
        <td class="mono right">${p.decode_tps ? `${p.decode_tps.toFixed(1)} tok/s` : '—'}</td>
        <td class="small">${esc(when(p.at))}<br><span class="muted">${esc(p.job)}</span></td>
        <td><button type="button" class="small ghost" data-forget-profile="${esc(p.key)}">Forget</button></td>
      </tr>`).join('')}</tbody></table></div>
      <p class="muted small">Recommendations for this machine and Ares build use these instead of the estimate. Forget one that no longer holds, for example after the desktop started taking more VRAM.</p>`;
    $$('[data-forget-profile]', box).forEach((b) => b.addEventListener('click', async () => {
      try {
        await api(`/_easy/api/v1/profiles?key=${encodeURIComponent(b.dataset.forgetProfile)}`, { method: 'DELETE' });
        loadProfiles();
      } catch (error) { toast(error.message, 'error'); }
    }));
  } catch (error) { box.textContent = error.message; }
}

async function loadBuilds() {
  const box = $('#builds-list');
  if (!box) return;
  try {
    const result = await api('/_easy/api/v1/ares/builds');
    const newer = result.newer;
    const notice = newer
      ? `<div class="banner"><span><strong>A newer build is stored:</strong> <code>${esc(newer.name)}</code>${newer.label ? ` (${esc(newer.label)})` : ''}, not used until you switch.</span> <button type="button" class="small primary" data-switch-build="${esc(newer.id)}" data-name="${esc(newer.name)}">Switch to it</button></div>`
      : '';
    const rows = result.builds.map((b) => `<li>
        <span><span><strong>${esc(b.name)}</strong> ${buildTags(b)}</span>
        <span class="muted small">${esc(buildDetail(b))}</span></span>
        <span class="actions">
          ${!b.active && b.enabled ? `<button type="button" class="small" data-switch-build="${esc(b.id)}" data-name="${esc(b.name)}">Switch to this</button>` : ''}
          <button type="button" class="small ghost" data-label-build="${esc(b.id)}" data-label="${esc(b.label || '')}">${b.label ? 'Rename' : 'Label'}</button>
          ${!b.active ? `<button type="button" class="small ghost" data-enable-build="${esc(b.id)}" data-enabled="${b.enabled}">${b.enabled ? 'Disable' : 'Enable'}</button>` : ''}
          ${!b.active ? `<button type="button" class="small ghost danger" data-delete-build="${esc(b.id)}">Delete</button>` : ''}
        </span></li>`).join('');
    box.innerHTML = `${notice}${result.builds.length
      ? `<ul class="revisions">${rows}</ul>`
      : '<p class="muted small">No build stored yet. Install Ares in the Ares card above; the first release installed becomes the one Ares runs.</p>'}
      <div id="compat-matrix"></div>
      <p class="muted small">Stored in <code>${esc(result.dir)}</code>.</p>`;
    const columns = result.builds.filter((b) => b.enabled).map((b) => ({ id: b.id, name: b.commit || b.id, newer: b.id === newer?.id }));
    loadCompatMatrix(columns);
    $$('[data-switch-build]', box).forEach((b) => b.addEventListener('click', () => switchBuild(b.dataset.switchBuild, b.dataset.name)));
    $$('[data-label-build]', box).forEach((b) => b.addEventListener('click', () => labelBuild(b.dataset.labelBuild, b.dataset.label)));
    $$('[data-enable-build]', box).forEach((b) => b.addEventListener('click', () => enableBuild(b.dataset.enableBuild, b.dataset.enabled !== 'true')));
    $$('[data-delete-build]', box).forEach((b) => b.addEventListener('click', () => deleteBuild(b.dataset.deleteBuild)));
  } catch (error) { box.innerHTML = `<p class="error small">${esc(error.message)}</p>`; }
}

// Configurations × builds: whether each build can run each configuration.
async function loadCompatMatrix(columns) {
  const box = $('#compat-matrix');
  if (!box || !columns.length) return;
  const reports = await Promise.all(columns.map((c) => api(`/_easy/api/v1/ares/builds/${encodeURIComponent(c.id)}/compat`).catch(() => null)));
  if ($('#compat-matrix') !== box) return;
  const configs = reports.find(Boolean)?.configs || [];
  if (!configs.length) return;
  const source = columns.findIndex((c) => c.newer);
  const blocked = source >= 0 ? reports[source]?.blocked || 0 : 0;
  const head = columns.map((c) => `<th>${esc(c.name)}${c.newer ? ' (newer)' : ''}</th>`).join('');
  const body = configs.map((config, row) => `<tr><td><strong>${esc(config.config)}</strong></td>${reports.map((report) => {
    const cell = report?.configs?.[row];
    return `<td>${cell ? compatTag(cell, true) : '—'}</td>`;
  }).join('')}</tr>`).join('');
  box.innerHTML = `<h3 class="small-heading">Which build runs which configuration</h3>
    ${source >= 0 ? `<p class="small ${blocked ? 'error' : 'muted'}">The newer build ${blocked ? `cannot run ${plural(blocked, 'configuration')} that would move to it as saved; Switch offers to keep them on the build they run on now.` : 'runs every configuration that would move to it.'}</p>` : ''}
    <div class="table-wrap"><table class="compat-table"><thead><tr><th>Configuration</th>${head}</tr></thead><tbody>${body}</tbody></table></div>
    <p class="muted small">Verified: it has loaded on that build. Not loaded yet: the build takes every option it uses. Point at a tag for the options a build lacks.</p>`;
}

async function switchBuild(id, name) {
  // Configurations the target cannot run as saved: keep them where they run.
  let keep = [];
  const report = await api(`/_easy/api/v1/ares/builds/${encodeURIComponent(id)}/compat`).catch(() => null);
  const blocked = (report?.configs || []).filter((c) => c.moves && !['verified', 'compatible', 'failed'].includes(c.status));
  if (blocked.length) {
    const list = blocked.map((c) => `${c.config} (lacks ${c.missing.join(', ')})`).join('\n');
    if (!confirm(`${name} cannot run these configurations as saved:\n${list}\n\nKeep them on the build they run on now (set as their own build) and switch the others? Cancel to migrate them first on the Configurations page.`)) return;
    keep = blocked.map((c) => c.config);
  } else if (!confirm(`Switch Ares to ${name}? Ares restarts with the configurations it runs now; requests fail for a moment. If it does not start, it stays on ${name} so you can see why, and you can switch back here.`)) return;
  try {
    const { operation_id: op } = await api(`/_easy/api/v1/ares/builds/${encodeURIComponent(id)}/activate`, { method: 'POST', body: { keep } });
    toast(`Switching Ares to ${name}…`);
    for (let i = 0; i < 180; i++) {
      await new Promise((resolve) => setTimeout(resolve, 1000));
      const operation = await api(`/_easy/api/v1/operations/${encodeURIComponent(op)}`);
      if (operation.status === 'running') continue;
      if (operation.status === 'done') state.newBuild = null;
      updateSideStatus();
      loadBuilds();
      // The Ares card names the release Ares runs and offers the switch.
      loadReleases();
      refreshAll();
      return;
    }
  } catch (error) { toast(error.message, 'error'); loadBuilds(); }
}

async function enableBuild(id, enabled) {
  try {
    await api(`/_easy/api/v1/ares/builds/${encodeURIComponent(id)}`, { method: 'PUT', body: { enabled } });
    loadBuilds();
  } catch (error) { toast(error.message, 'error'); }
}

async function deleteBuild(id, force = false) {
  if (!force && !confirm(`Delete build ${id}? Its stored copy goes, and Ares can no longer be switched back to it.`)) return;
  try {
    await api(`/_easy/api/v1/ares/builds/${encodeURIComponent(id)}${force ? '?force=true' : ''}`, { method: 'DELETE' });
    toast(`Deleted build ${id}`);
    loadBuilds();
  } catch (error) {
    if (error.status === 409 && error.data?.needed_by && !force) {
      if (confirm(`${error.data.needed_by.join(', ')} last worked on this build. Delete it anyway?`)) deleteBuild(id, true);
      return;
    }
    toast(error.message, 'error');
  }
}

// ---------------------------------------------------------------------------
// Tuning jobs: test loads of a configuration with other runtime settings

function tuningCardHtml() {
  return `<div class="card advanced-card">
      <details id="tuning-card">
        <summary><strong>Test loads and auto-tune</strong>${helpIcon('Load the saved configuration on Ares with other settings, measure memory and speed, and keep the best as a new configuration.')}</summary>
        <p class="muted small">Ares stops serving while this runs and is put back afterwards. The K/V format and sampling always stay as the configuration sets them.</p>
        <div class="segmented" role="group" aria-label="What to try">
          <button type="button" id="tune-mode-search" class="${state.tuneMode !== 'list' ? 'on' : ''}">Find the best settings</button>
          <button type="button" id="tune-mode-list" class="${state.tuneMode === 'list' ? 'on' : ''}">Try my list</button>
        </div>
        <div class="form-grid">
          ${state.tuneMode === 'list' ? `
          ${field('Context lengths', '<input id="tune-contexts" placeholder="as saved, e.g. 65536, 98304">', 'Tokens of context to try, separated by commas.', '')}` : `
          ${field('Goal', '<select id="tune-objective"><option value="balanced" selected>Balanced</option><option value="context">Longest context</option><option value="speed">Fastest</option></select>', 'What the best settings are best at.', 'Balanced weighs writing speed most, then reading speed, context and steadiness. Longest context finds the most context that loads. Fastest keeps the context and tries what makes replies quicker.')}
          ${field('Most loads', '<input id="tune-loads" type="number" min="2" max="16" step="1" value="12">', 'How many settings it may load, each a minute or two.', 'It starts from the estimate and narrows the context with the room Ares reports, then tries the drafter on and off, then larger micro-batches, which read prompts faster for some context; on Flash-Next also the RAM budget.')}`}
          ${field('Repeats', `<input id="tune-repeats" type="number" min="1" max="5" step="1" value="${state.tuneMode === 'list' ? 1 : 3}">`, 'Times each load is timed; the middle value counts.', '')}
          ${field('Measure speed', '<label class="check"><input id="tune-bench" type="checkbox" checked> Time replies on each load</label>', 'A prompt that fills part of the context, then a 128-token reply.', '')}
          ${field('Prompt fill', '<div class="input-row"><input id="tune-fill" type="number" min="1" max="90" step="1" value="25"><span class="muted">% of the context</span></div>', 'How much of each context the test prompt fills, so reading a long prompt is timed too.', 'Within what one request may hold: with parallel requests the context is shared.')}
          ${field('Runs', '<select id="tune-runs"><option value="cold_warm" selected>Cold and warm</option><option value="cold">Cold only</option></select>', 'Cold reads the whole prompt; warm is the conversation\'s next turn, from the prompt cache.', '')}
        </div>
        <button type="button" id="start-tuning" class="primary">${state.tuneMode === 'list' ? 'Start test loads' : 'Find the best settings'}</button>
        <div id="tuning-results"></div>
      </details>
    </div>`;
}

function listInput(id, parse) {
  return ($(id)?.value || '').split(',').map((s) => s.trim()).filter(Boolean).map(parse);
}

function tuningCandidates() {
  const contexts = listInput('#tune-contexts', (s) => Number(s.replace(/[_\s]/g, '')));
  if (contexts.some((n) => !Number.isInteger(n) || n <= 0)) throw new Error('Context lengths must be whole numbers.');
  if (contexts.length > 16) throw new Error(`That is ${contexts.length} context lengths; at most 16 per run.`);
  return contexts.map((context) => ({ context }));
}

async function startTuning() {
  const id = state.configDraft?.id;
  if (!id || state.configIsNew) { toast('Save the configuration first.', 'error'); return; }
  const search = state.tuneMode !== 'list';
  let candidates = [];
  if (!search) {
    try { candidates = tuningCandidates(); } catch (error) { toast(error.message, 'error'); return; }
  }
  const loads = search ? Math.min(16, Math.max(2, Number($("#tune-loads")?.value) || 12)) : Math.max(1, candidates.length);
  const question = search
    ? `Find the best settings for "${id}"? Easy-Ares loads it up to ${loads} times with settings it chooses. Ares stops serving while this runs (clients get "503, try again"), for about ${loads}–${loads * 2} minutes, and is put back afterwards. The best result can then become a new configuration; this one is not changed.`
    : `Load "${id}" ${loads === 1 ? 'once' : `${loads} times`} to measure it? Ares stops serving while this runs (clients get "503, try again") and is put back afterwards. Each load can take a minute or more.`;
  if (!confirm(question)) return;
  const body = {
    base_config_id: id,
    benchmark: $('#tune-bench')?.checked !== false,
    fill: Math.min(90, Math.max(1, Number($('#tune-fill')?.value) || 25)) / 100,
    runs: $('#tune-runs')?.value || 'cold_warm',
    repeats: Math.min(5, Math.max(1, Number($('#tune-repeats')?.value) || 1)),
    allow_downtime: true,
  };
  if (search) Object.assign(body, { search: true, objective: $('#tune-objective')?.value || 'balanced', max_loads: loads });
  else body.candidates = candidates;
  try {
    const { job_id: job } = await api('/_easy/api/v1/tuning/jobs', { method: 'POST', body });
    state.tuningJob = { id: job, status: 'running', stage: 'starting', base_config_id: id, candidates: [] };
    renderTuning();
    updateSideStatus();
  } catch (error) { toast(error.message, 'error'); }
}

async function cancelTuning() {
  const job = state.tuningJob;
  if (!job) return;
  try {
    await api(`/_easy/api/v1/tuning/jobs/${encodeURIComponent(job.id)}/cancel`, { method: 'POST', body: {} });
    toast('Stopping after the current step; Ares is then put back.');
  } catch (error) { toast(error.message, 'error'); }
}

// The share of the context, in per cent, a result leaves free when it is
// kept. The longest context that loads has no VRAM to spare; nor has the
// longest that keeps the drafter, which Ares drops without an error when
// another program takes a little more. The server does the same when no margin
// is sent (`default_margin` in src/search.rs); keep the two alike.
function tunedMargin(job) {
  if (job.objective === 'context') return 5;
  const candidates = job.candidates || [];
  const winner = candidates.find((c) => c.n === job.winner);
  const lost = candidates.some((c) => c.status === 'done' && c.drafter_dropped);
  return job.objective === 'balanced' && lost && winner && !winner.drafter_dropped && 'context' in (winner.options || {}) ? 5 : 0;
}

function candidateLabel(c) {
  const parts = Object.entries(c.options || {}).map(([k, v]) => `${k} ${v === null ? 'default' : v}`);
  return parts.length ? parts.join(' · ') : 'as saved';
}

function tuningRowsHtml(job) {
  const ranks = new Map((job.ranking || []).map((r, i) => [r.n, i + 1]));
  return (job.candidates || []).map((c) => {
    const m = c.measured || {};
    const pick = (kind) => (c.median || []).find((r) => r.kind === kind) || (c.runs || []).find((r) => r.kind === kind);
    const cold = pick('cold') || {};
    const warm = pick('warm');
    const secs = (s) => (s === undefined || s === null ? '' : `${s < 10 ? s.toFixed(1) : Math.round(s)} s`);
    const speed = c.decode_tps ? `${c.decode_tps.toFixed(1)} tok/s` : '';
    const coldCell = cold.prompt_tokens
      ? `${secs(cold.prompt_seconds)} <span class="muted small">${Number(cold.prompt_tokens).toLocaleString()} tokens${cold.prompt_tps ? ` at ${Math.round(cold.prompt_tps)} tok/s` : ''}</span>`
      : '';
    const warmCell = warm
      ? `${secs(warm.prompt_seconds)}${warm.prompt_tokens ? ` <span class="muted small">${Math.round((100 * (warm.cached_tokens || 0)) / warm.prompt_tokens)} % cached${warm.replayed_tokens ? `, ${Number(warm.replayed_tokens).toLocaleString()} replayed` : ''}</span>` : ''}`
      : '';
    const rank = ranks.get(c.n);
    const winner = job.winner === c.n;
    const made = c.status === 'done' && job.status !== 'running'
      ? `<button type="button" class="small${winner ? ' primary' : ' ghost'}" data-tuned="${c.n}">New configuration</button>`
      : '';
    return `<tr${winner ? ' class="winner"' : ''}>
      <td>${c.n}${rank ? `<br><span class="muted small">rank ${rank}</span>` : ''}</td>
      <td>${esc(candidateLabel(c))}${winner ? ' <span class="tag rec">best</span>' : ''}${c.purpose ? `<br><span class="muted small">${esc(c.purpose)}</span>` : ''}</td>
      <td><span class="status ${c.status === 'done' ? 'loaded' : c.status === 'failed' ? 'failed' : ''}">${esc(c.status)}</span></td>
      <td>${c.load_seconds ? `${c.load_seconds.toFixed(0)} s` : ''}</td>
      <td>${m.taken ? esc(bytes(m.taken)) : ''}</td>
      <td>${coldCell}</td><td>${warmCell}</td><td>${esc(speed)}</td>
      <td class="small">${c.error ? esc(c.error) : c.drafter_dropped ? 'Ares left the drafter out: no room beside this context' : c.drafts_accepted ? `drafts ${Math.round(c.drafts_accepted * 100)} % accepted` : ''}${made ? `<br>${made}` : ''}</td>
    </tr>`;
  }).join('');
}

function renderTuning() {
  const box = $('#tuning-results');
  const job = state.tuningJob;
  if (!box) return;
  if (!job || job.base_config_id !== state.configDraft?.id) { box.innerHTML = ''; return; }
  const running = job.status === 'running';
  const goal = { balanced: 'balanced', context: 'longest context', speed: 'fastest' }[job.objective] || 'balanced';
  box.innerHTML = `<div class="tuning-head">
      <strong>${running ? 'Running' : esc(job.status)}</strong> <span class="muted small">${job.search ? `finding the best settings, ${esc(goal)} · ` : ''}${esc(job.stage || '')}${job.build ? ` · ${esc(job.build)}` : ''}</span>
      ${running ? '<button type="button" id="cancel-tuning" class="small ghost danger">Cancel</button>' : ''}
    </div>
    ${(job.candidates || []).length ? `<div class="table-wrap"><table class="tuning-table">
      <thead><tr><th>#</th><th>Settings</th><th>Result</th><th>Load</th><th>VRAM Ares took</th><th title="Time to the first token reading the whole prompt (middle of the repeats)">First token, cold</th><th title="The conversation's next turn, from the prompt cache">First token, warm</th><th>Writing</th><th></th></tr></thead>
      <tbody>${tuningRowsHtml(job)}</tbody></table></div>` : ''}
    ${job.verdict && !running ? `<p class="small"><strong>Best:</strong> ${esc(job.verdict)}</p>` : ''}
    ${!running && job.winner ? `<p class="small"><label>A new configuration leaves <select id="tuned-margin">${[0, 5, 10].map((m) => `<option value="${m}" ${m === tunedMargin(job) ? 'selected' : ''}>${m ? `${m} %` : 'none'}</option>`).join('')}</select> of the context free</label> <span class="muted">so it still loads, and keeps its drafter, on a day the desktop takes more VRAM.</span></p>` : ''}
    ${(job.created || []).length ? `<p class="small">Made from this run: ${job.created.map((id) => `<code>${esc(id)}</code>`).join(', ')}. Pick it in the Configuration list, then Apply &amp; restart to use it.</p>` : ''}
    ${(job.suggestions || []).map((s) => `<p class="small"><strong>Your choice:</strong> ${esc(s)}</p>`).join('')}
    ${job.restore ? `<p class="muted small">${esc(job.restore)}${job.error ? '' : '.'}</p>` : ''}
    ${job.error ? `<p class="error small">${esc(job.error)}</p>` : ''}`;
  $('#cancel-tuning')?.addEventListener('click', cancelTuning);
  $$('[data-tuned]', box).forEach((b) => b.addEventListener('click', () => createTunedConfig(Number(b.dataset.tuned))));
}

async function createTunedConfig(n) {
  const job = state.tuningJob;
  if (!job) return;
  try {
    const margin = Number($('#tuned-margin')?.value || 0);
    const config = await api(`/_easy/api/v1/tuning/jobs/${encodeURIComponent(job.id)}/configs`, { method: 'POST', body: { candidate: n, context_margin: margin } });
    toast(`Made "${config.id || 'the new configuration'}" from #${n}. It is not applied or a favorite yet.`, 'success');
    await loadConfigs();
    loadTuning();
  } catch (error) { toast(error.message, 'error'); }
}

function bindTuneMode() {
  const set = (mode) => {
    state.tuneMode = mode;
    const card = $('#tuning-card');
    const open = card?.open;
    if (card?.parentElement) card.parentElement.outerHTML = tuningCardHtml();
    const fresh = $('#tuning-card');
    if (fresh) fresh.open = open !== false;
    bindTuningCard();
    renderTuning();
  };
  $('#tune-mode-search')?.addEventListener('click', () => set('search'));
  $('#tune-mode-list')?.addEventListener('click', () => set('list'));
}

function bindTuningCard() {
  $('#tuning-card')?.addEventListener('toggle', (e) => { if (e.target.open) loadTuning(); });
  $('#start-tuning')?.addEventListener('click', startTuning);
  bindTuneMode();
}

async function loadTuning() {
  const id = state.configDraft?.id;
  if (!id) return;
  try {
    const { jobs } = await api('/_easy/api/v1/tuning/jobs');
    const latest = jobs.find((j) => j.base_config_id === id);
    if (latest && (!state.tuningJob || state.tuningJob.base_config_id !== id || state.tuningJob.status !== 'running')) state.tuningJob = latest;
    renderTuning();
  } catch (error) { toast(error.message, 'error'); }
}

function tuningBannerHtml(job) {
  return `<div class="banner warn">
    <span><strong>Testing loads of ${esc(job.base_config_id)}:</strong> ${esc(job.stage || 'running')}. Clients get "503, try again" until it finishes; Ares is then put back.</span>
    <button type="button" class="small ghost" id="banner-cancel-tuning">Cancel</button>
  </div>`;
}

document.addEventListener('click', (event) => {
  if (event.target?.id === 'banner-cancel-tuning') cancelTuning();
});

// ---------------------------------------------------------------------------
// Sampling templates: the makers' recommended settings per mode

// The option group the templates belong to (`src/options.rs`).
const SAMPLING_GROUP = 'Sampling defaults';

const templateCache = new Map();

function hasTemplates() {
  const info = state.samplingTemplates;
  return !!(info && info.model === state.configDraft?.model && info.list.length);
}

async function templatesFor(model) {
  if (!model) return [];
  if (!templateCache.has(model)) {
    try {
      const { templates } = await api(`/_easy/api/v1/sampling/templates?model=${encodeURIComponent(model)}`);
      templateCache.set(model, templates || []);
    } catch {
      return [];
    }
  }
  return templateCache.get(model);
}

async function loadSamplingTemplates() {
  const model = state.configDraft?.model;
  const list = await templatesFor(model);
  if (state.configDraft?.model !== model) return;
  state.samplingTemplates = { model, list };
  const box = $('#sampling-templates');
  if (box) {
    box.innerHTML = samplingTemplatesHtml();
    bindSamplingTemplates();
    // The group may have rendered hidden before the templates were known.
    if (hasTemplates()) box.closest('.option-group')?.classList.remove('only-advanced');
  }
}

function templateInUse(template) {
  const options = { ...(state.configDraft?.options || {}), ...collectOptions() };
  return template.options.every(([key, value]) => sameValue(options[key], value));
}

function samplingTemplatesHtml() {
  const info = state.samplingTemplates;
  if (!info || info.model !== state.configDraft?.model || !info.list.length) return '';
  return `<div class="sampling-templates">
    <div class="section-label"><h3>Templates</h3><span class="muted small">${esc(info.list[0].source)}; one click fills the settings below</span></div>
    <div class="tier-cards">${info.list.map((t) => {
      const used = templateInUse(t);
      const values = t.options.map(([k, v]) => `${k} ${v}`).join(' · ');
      return `<button type="button" class="tier${used ? ' on' : ''}" data-template="${esc(t.id)}" aria-pressed="${used}" title="${esc(values)}">
        <strong>${esc(t.name)}</strong>${used ? ' <span class="tag rec">in use</span>' : ''}
        <span class="muted small">${esc(t.summary)}</span>
        <span class="muted small mono">${esc(values)}</span>
      </button>`;
    }).join('')}</div>
  </div>`;
}

function bindSamplingTemplates() {
  $$('[data-template]').forEach((b) => b.addEventListener('click', () => applyTemplate(b.dataset.template)));
}

function applyTemplate(id) {
  const template = state.samplingTemplates?.list.find((t) => t.id === id);
  if (!template || !state.configDraft) return;
  draftCheckpoint();
  const draft = { ...state.configDraft, ...collectConfig() };
  draft.options = { ...(draft.options || {}), ...Object.fromEntries(template.options) };
  state.configDraft = draft;
  renderConfigs();
  toast(`${template.name} settings filled in. Save draft to keep them.`, 'info', { label: 'Undo', run: draftUndo });
}

async function labelBuild(id, current) {
  const label = prompt('A name for this build, such as "before the K/V rework" (empty removes it):', current || '');
  if (label === null) return;
  try {
    await api(`/_easy/api/v1/ares/builds/${encodeURIComponent(id)}`, { method: 'PUT', body: { label: label.trim() } });
    loadBuilds();
  } catch (error) { toast(error.message, 'error'); }
}

// ---------------------------------------------------------------------------
// Tests: test runs of chosen configurations, kept and compared
// (`src/testbench.rs`, docs/tests.md)

const TEST_SIZES = [1024, 4096, 16384, 32768, 65536, 131072, 262144, 524288, 1048576];
const TEST_KINDS = {
  speed: ['Speed', 'Reading, first token cold and warm, writing and drafts at each prompt size. Each prompt is read once; the sizes grow one text.'],
  concurrent: ['Several at once', 'As many requests together as the configuration\'s parallel; left out when it is 1.'],
  recall: ['Recall', 'Facts hidden at chosen depths of one long prompt, read once, then asked for one by one.'],
  answers: ['Answers', 'Fixed questions; the replies are kept to read side by side.'],
  challenge: ['Coding challenge', 'One HTML file of a 2D Rube Goldberg machine (three ramps, a see-saw pulling a string, a trap door, a finale); minutes per attempt; you watch and judge it.'],
};

function tokensLabel(n) {
  if (n === null || n === undefined) return '';
  if (n >= 1048576 && n % 1048576 === 0) return `${n / 1048576}M`;
  if (n >= 1024 && n % 1024 === 0) return `${n / 1024}K`;
  return Number(n).toLocaleString();
}

// One line under a configuration's name in the test form: id, model file
// and context, in full in the tooltip when the line is cut short.
function testConfigDetail(c) {
  const context = c.options?.context ? ` · ${tokensLabel(Number(c.options.context))} context` : '';
  const detail = `${c.id} · ${(c.model || '').split('/').pop()}${context}`;
  return `<span class="muted small" title="${esc(detail)}">${esc(detail)}</span>`;
}

function num(value, digits = 0) {
  if (value === null || value === undefined || Number.isNaN(value)) return '';
  return Number(value).toLocaleString(undefined, { minimumFractionDigits: digits, maximumFractionDigits: digits });
}

function secs(s) {
  if (s === null || s === undefined) return '';
  return `${s < 10 ? s.toFixed(2) : s < 100 ? s.toFixed(1) : Math.round(s)} s`;
}

function testsState() {
  if (!state.tests) {
    state.tests = {
      runs: [],
      standard: null,
      running: null,
      current: null,
      selected: new Set(),
      full: new Map(),
      compare: null,
      form: {
        kind: 'standard',
        tests: { speed: true, concurrent: true, recall: true, answers: true, challenge: false },
        configs: new Set(),
        sizes: new Set([4096, 16384]),
        recallSizes: new Set([16384]),
      },
    };
  }
  return state.tests;
}

async function renderTestsPage() {
  const t = testsState();
  const view = $('#view');
  setPageActions('');
  view.innerHTML = `<div class="page-stack">
      <div id="tests-progress"></div>
      <div class="card" id="tests-form-card"></div>
      <div class="card" id="tests-runs"></div>
      <div id="tests-compare"></div>
    </div>`;
  try {
    await Promise.all([loadConfigs().catch(() => {}), loadTestRuns()]);
  } catch (error) {
    view.innerHTML = `<div class="error">${esc(error.message)}</div>`;
    return;
  }
  renderTestForm();
  renderTestProgress();
  renderTestRuns();
  if (t.selected.size) compareTestRuns();
}

async function loadTestRuns() {
  const t = testsState();
  const list = await api('/_easy/api/v1/tests');
  t.runs = list.runs || [];
  t.standard = list.standard;
  t.running = list.running;
  if (t.running && t.current?.id !== t.running) {
    t.current = await api(`/_easy/api/v1/tests/${encodeURIComponent(t.running)}`).catch(() => null);
  }
  for (const id of [...t.selected]) if (!t.runs.some((r) => r.id === id)) t.selected.delete(id);
}

function sizeChips(set, name) {
  return `<div class="chips" data-chips="${name}">${TEST_SIZES.map((n) => `<button type="button" class="chip ${set.has(n) ? 'on' : ''}" data-size="${n}" aria-pressed="${set.has(n)}">${tokensLabel(n)}</button>`).join('')}</div>`;
}

function standardSummary(plan) {
  if (!plan) return '';
  const s = plan.sampling || {};
  return `<p class="muted small"><strong>${esc(plan.version)}:</strong>
    speed at ${plan.prompt_sizes.map(tokensLabel).join(', ')} tokens (each only where the context holds it),
    each prompt read once${plan.grow ? ' on top of the size before' : ''}, then ${plan.repeats} ${plan.reply_tokens}-token replies and the warm turn;
    recall at ${plan.recall_sizes.map(tokensLabel).join(', ')} tokens (the longest that fits where one does not), ${plan.recall_depths.join(', ')} % deep, all in one prompt;
    coding challenge thinking up to ${(plan.challenge_thinking_tokens || 0).toLocaleString()} tokens;
    ${plan.questions.length} questions; sampling temperature ${s.temperature}, top-p ${s.top_p}, top-k ${s.top_k}, seed ${s.seed}.
    The same plan every time, so runs compare across models, builds and days.</p>`;
}

function renderTestForm() {
  const t = testsState();
  const f = t.form;
  const box = $('#tests-form-card');
  if (!box) return;
  const custom = f.kind === 'custom';
  const configs = [...(state.configs || [])].sort((a, b) => a.id.localeCompare(b.id));
  const sampling = f.sampling || 'fixed';
  const questions = f.questions ?? (t.standard?.questions || []).join('\n');
  box.innerHTML = `
    <h2>New test run</h2>
    <p class="group-note muted small">Loads each configuration you pick on an Ares of its own and runs the tests you pick. Ares stops serving while it runs (clients get "503, try again") and is put back afterwards. Load time and memory are always recorded.</p>
    <div class="segmented" role="group" aria-label="Plan">
      <button type="button" data-test-kind="standard" class="${custom ? '' : 'on'}">Standard test</button>
      <button type="button" data-test-kind="custom" class="${custom ? 'on' : ''}">My own test</button>
    </div>
    ${custom ? '' : standardSummary(t.standard)}
    <div class="form-grid test-pick">
      ${field('Tests', `<div class="test-checks">${Object.entries(TEST_KINDS).map(([key, [label, tip]]) => `<label class="check" title="${esc(tip)}"><input type="checkbox" data-test="${key}" ${f.tests[key] ? 'checked' : ''}> ${esc(label)}</label>`).join('')}</div>`, 'Pick only what you need to check; each test takes time on every configuration.', Object.values(TEST_KINDS).map(([l, d]) => `${l}: ${d}`).join(' '))}
      ${field('Configurations', configs.length ? `<div class="test-configs" data-resize-key="test-configs">${configs.map((c) => `<label class="check"><input type="checkbox" data-test-config="${esc(c.id)}" ${f.configs.has(c.id) ? 'checked' : ''}> <span><strong>${esc(c.name || c.id)}</strong> ${testConfigDetail(c)}</span></label>`).join('')}</div>` : '<p class="muted">No configurations yet.</p>', 'Any saved configuration, any model or build; they are tested in this order.', '')}
    </div>
    ${custom ? `<div class="form-grid">
      ${field('Prompt sizes', sizeChips(f.sizes, 'sizes'), 'Speed test prompt lengths in tokens.', 'A size larger than a configuration\'s context is left out for it, with a note; one up to 5 % larger is trimmed to fit (1M on a 1,048,576 context).')}
      ${field('Reply tokens', `<input id="test-reply" type="number" min="16" max="4096" value="${esc(f.reply ?? 256)}">`, 'Tokens each timed reply writes.', '')}
      ${field('Replies', `<div class="input-row"><input id="test-repeats" type="number" min="1" max="10" value="${esc(f.repeats ?? 3)}"><span class="muted">over 128K:</span><input id="test-long-repeats" type="number" min="1" max="10" value="${esc(f.longRepeats ?? f.repeats ?? 3)}"></div>`, 'Replies written per size on top of the prompt, which is read once; the middle writing speed and the range are kept.', 'Each reply is short beside reading a long prompt, so a long size can take as many.')}
      ${field('Reading', `<select id="test-grow"><option value="true" ${f.grow !== false ? 'selected' : ''}>Grow one text</option><option value="false" ${f.grow === false ? 'selected' : ''}>Each size from nothing</option></select>`, 'Grow reads each size on top of the one before, from the prompt cache; the time to read a size whole is the sum of the steps.', 'The longest prompt is then read once in all. Each size from nothing reads every size in full.')}
      ${field('Runs', `<select id="test-warm"><option value="true" ${f.warm !== false ? 'selected' : ''}>Cold and warm</option><option value="false" ${f.warm === false ? 'selected' : ''}>Cold only</option></select>`, 'Warm is the conversation\'s next turn, from the prompt cache.', '')}
      ${field('Recall sizes', sizeChips(f.recallSizes, 'recall'), 'Prompt lengths the facts are hidden in.', 'Each size is read once, with a fact at every depth; a size larger than the context is tested at the longest prompt it holds.')}
      ${field('Recall depths', `<input id="test-depths" value="${esc(f.depths ?? '0, 25, 50, 75, 100')}">`, 'Per cent of the prompt before the fact: 0 is its start, 100 its end.', '')}
      ${field('Recall reply tokens', `<input id="test-recall-reply" type="number" min="16" max="16384" value="${esc(f.recallReply ?? 2048)}">`, 'Room for the answer, and for thinking on models that think first.', '')}
      ${field('Sampling', `<select id="test-sampling"><option value="fixed" ${sampling === 'fixed' ? 'selected' : ''}>Fixed for every configuration</option><option value="config" ${sampling === 'config' ? 'selected' : ''}>Each configuration's own</option><option value="greedy" ${sampling === 'greedy' ? 'selected' : ''}>Greedy (temperature 0)</option></select>
        ${sampling === 'fixed' ? `<div class="input-row test-sampling"><label>temp <input id="test-temp" type="number" step="0.05" min="0" max="2" value="${esc(f.temp ?? 0.6)}"></label><label>top-p <input id="test-top-p" type="number" step="0.01" min="0" max="1" value="${esc(f.topP ?? 0.95)}"></label><label>top-k <input id="test-top-k" type="number" min="0" value="${esc(f.topK ?? 20)}"></label><label>seed <input id="test-seed" type="number" min="0" value="${esc(f.seed ?? 42)}"></label></div>` : ''}`, 'Writing speed with a drafter depends on sampling.', 'Fixed compares models like for like; each configuration\'s own measures what you would get.')}
      ${field('Questions', `<textarea id="test-questions" rows="5">${esc(questions)}</textarea>`, 'One question a line, for the answer test.', '')}
      ${field('Coding challenge', `<div class="input-row"><input id="test-attempts" type="number" min="1" max="3" value="${esc(f.attempts ?? 1)}"><span class="muted">attempts, room</span><input id="test-room" type="number" min="4096" step="1024" placeholder="auto" value="${esc(f.room ?? '')}"><span class="muted">tokens, thinking</span><select id="test-thinking">${[['', "model's own"], ['on', 'on'], ['off', 'off']].map(([v, l]) => `<option value="${v}" ${(f.thinking ?? '') === v ? 'selected' : ''}>${l}</option>`).join('')}</select><span class="muted">up to</span><input id="test-budget" type="number" min="0" step="1024" value="${esc(f.budget ?? 16384)}"><span class="muted">tokens</span></div>`, 'Attempts per configuration, the tokens a reply may take with its thinking, whether the model thinks first, and how long it may think before it writes the file.', 'Auto room is the larger of 32,768 tokens and a quarter of the context, cut to what the context holds. The thinking budget is cut to leave 8,192 tokens for the file; 0 sends none.')}
    </div>` : ''}
    <div class="form-grid">
      ${field('Name', `<input id="test-name" value="${esc(f.name || '')}" placeholder="e.g. 35B: MTP on and off">`, 'Shown in the list of runs.', '')}
      ${field('Notes', `<input id="test-notes" value="${esc(f.notes || '')}" placeholder="what you are checking">`, 'Kept with the run.', '')}
    </div>
    <div class="actions"><button type="button" id="start-test" class="primary" ${t.running ? 'disabled' : ''}>Start test run</button>
      <span class="muted small" id="test-estimate"></span></div>`;
  bindTestForm();
}

function readTestForm() {
  const f = testsState().form;
  const value = (id) => $(id)?.value;
  if ($('#test-name')) f.name = value('#test-name');
  if ($('#test-notes')) f.notes = value('#test-notes');
  if ($('#test-reply')) {
    f.reply = value('#test-reply');
    f.repeats = value('#test-repeats');
    f.longRepeats = value('#test-long-repeats');
    f.warm = value('#test-warm') !== 'false';
    f.depths = value('#test-depths');
    f.recallReply = value('#test-recall-reply');
    f.sampling = value('#test-sampling');
    f.questions = value('#test-questions');
    f.attempts = value('#test-attempts');
    f.room = value('#test-room');
    f.thinking = value('#test-thinking');
    f.budget = value('#test-budget');
    f.grow = value('#test-grow') !== 'false';
    if ($('#test-temp')) {
      f.temp = value('#test-temp');
      f.topP = value('#test-top-p');
      f.topK = value('#test-top-k');
      f.seed = value('#test-seed');
    }
  }
  return f;
}

function bindTestForm() {
  const t = testsState();
  const f = t.form;
  $$('[data-test-kind]').forEach((b) => b.addEventListener('click', () => { readTestForm(); f.kind = b.dataset.testKind; renderTestForm(); }));
  $$('[data-test]').forEach((c) => c.addEventListener('change', () => { f.tests[c.dataset.test] = c.checked; }));
  $$('[data-test-config]').forEach((c) => c.addEventListener('change', () => {
    if (c.checked) f.configs.add(c.dataset.testConfig); else f.configs.delete(c.dataset.testConfig);
  }));
  $$('[data-chips]').forEach((group) => {
    const set = group.dataset.chips === 'sizes' ? f.sizes : f.recallSizes;
    $$('[data-size]', group).forEach((b) => b.addEventListener('click', () => {
      const n = Number(b.dataset.size);
      if (set.has(n)) set.delete(n); else set.add(n);
      b.classList.toggle('on', set.has(n));
      b.setAttribute('aria-pressed', set.has(n));
    }));
  });
  $('#test-sampling')?.addEventListener('change', () => { readTestForm(); renderTestForm(); });
  $('#start-test')?.addEventListener('click', startTestRun);
}

function testRequest() {
  const f = readTestForm();
  const configs = [...(state.configs || [])].map((c) => c.id).filter((id) => f.configs.has(id));
  if (!configs.length) throw new Error('Pick at least one configuration.');
  if (!Object.values(f.tests).some(Boolean) && !confirm('No test is ticked: only load each configuration and record its load time and memory?')) return null;
  const body = {
    config_ids: configs,
    allow_downtime: true,
    kind: f.kind,
    tests: { ...f.tests },
    name: f.name || undefined,
    notes: f.notes || undefined,
  };
  if (f.kind === 'custom') {
    const n = (v, d) => (v === undefined || v === '' ? d : Number(v));
    if (f.tests.speed && !f.sizes.size) throw new Error('Pick at least one prompt size.');
    if (f.tests.recall && !f.recallSizes.size) throw new Error('Pick at least one recall size.');
    const depths = String(f.depths ?? '0, 25, 50, 75, 100').split(',').map((s) => s.trim()).filter(Boolean).map(Number);
    if (depths.some((d) => !Number.isInteger(d) || d < 0 || d > 100)) throw new Error('Recall depths are whole per cents from 0 to 100.');
    Object.assign(body, {
      prompt_sizes: [...f.sizes].sort((a, b) => a - b),
      reply_tokens: n(f.reply, 256),
      repeats: n(f.repeats, 3),
      long_repeats: n(f.longRepeats, n(f.repeats, 3)),
      warm: f.warm !== false,
      grow: f.grow !== false,
      recall_sizes: [...f.recallSizes].sort((a, b) => a - b),
      recall_depths: depths,
      recall_reply_tokens: n(f.recallReply, 2048),
      questions: String(f.questions ?? '').split('\n').map((q) => q.trim()).filter(Boolean),
      challenge_attempts: n(f.attempts, 1),
      challenge_tokens: f.room ? Number(f.room) : undefined,
      challenge_thinking: f.thinking === 'on' ? true : f.thinking === 'off' ? false : undefined,
      challenge_thinking_tokens: n(f.budget, 16384),
      sampling: (f.sampling || 'fixed') === 'fixed'
        ? { mode: 'fixed', temperature: n(f.temp, 0.6), top_p: n(f.topP, 0.95), top_k: n(f.topK, 20), seed: n(f.seed, 42) }
        : { mode: f.sampling },
    });
  }
  return body;
}

async function startTestRun() {
  const t = testsState();
  let body;
  try { body = testRequest(); } catch (error) { toast(error.message, 'error'); return; }
  if (!body) return;
  const long = (body.kind === 'standard' ? t.standard?.prompt_sizes || [] : body.prompt_sizes || []).some((n) => n > 131072);
  const question = `Test ${body.config_ids.length === 1 ? `"${body.config_ids[0]}"` : `${body.config_ids.length} configurations`}? Ares stops serving while this runs (clients get "503, try again") and is put back afterwards. Each load takes a minute or more${long && (body.tests.speed || body.tests.recall) ? '; prompts over 128K tokens take several minutes each' : ''}.`;
  if (!confirm(question)) return;
  try {
    const { run_id: id } = await api('/_easy/api/v1/tests', { method: 'POST', body });
    t.running = id;
    t.current = await api(`/_easy/api/v1/tests/${encodeURIComponent(id)}`);
    renderTestProgress();
    renderTestForm();
    updateSideStatus();
  } catch (error) { toast(error.message, 'error'); }
}

async function cancelTestRun() {
  const run = testsState().current;
  if (!run) return;
  try {
    await api(`/_easy/api/v1/tests/${encodeURIComponent(run.id)}/cancel`, { method: 'POST', body: {} });
    toast('Stopping after the current step; what was measured is kept and Ares is put back.');
  } catch (error) { toast(error.message, 'error'); }
}

function renderTestProgress() {
  const box = $('#tests-progress');
  if (!box) return;
  const run = testsState().current;
  if (!run || run.status !== 'running') { box.innerHTML = ''; return; }
  box.innerHTML = `<div class="card">
    <div class="tuning-head"><strong>Running: ${esc(run.name)}</strong>
      <button type="button" id="cancel-test" class="small ghost danger">Cancel</button></div>
    <div id="test-live">${testLiveHtml(run)}</div>
    <div class="table-wrap"><table>
      <thead><tr><th>Configuration</th><th>Status</th><th>Load</th><th>Measured</th></tr></thead>
      <tbody>${(run.results || []).map((r) => `<tr>
        <td><strong>${esc(r.config_name || r.config_id)}</strong><br><span class="muted small">${esc(r.config_id)}</span></td>
        <td><span class="status ${testStatusClass(r.status)}"${errorTip(r.error)}>${esc(r.status)}</span></td>
        <td>${r.load_seconds ? `${r.load_seconds.toFixed(0)} s` : ''}</td>
        <td class="small">${[
          r.speed?.length ? `${r.speed.length} size${r.speed.length === 1 ? '' : 's'}` : '',
          r.concurrent ? 'together' : '',
          r.recall?.length ? `recall ${r.recall.filter((x) => x.found).length}/${r.recall.length}` : '',
          r.answers?.length ? `${r.answers.length} answer${r.answers.length === 1 ? '' : 's'}` : '',
          r.error ? `<span class="error">${esc(r.error)}</span>` : '',
        ].filter(Boolean).join(' · ')}</td></tr>`).join('')}</tbody></table></div></div>`;
  $('#cancel-test')?.addEventListener('click', cancelTestRun);
}

// Live figures of a running test, from the test Ares the stats now follow.
//
// Ares answers /metrics only between steps, and a step of a long prompt
// (32K tokens) takes up to a minute, so the counters stand still while a
// prompt is read. The request itself is followed by the lines Ares logs for
// it (stats.requests): when it started reading and how much it has to
// compute, when reading ended and how long it took, when it finished. How
// far a read has got is estimated from the time since it started, fitted to
// the reads that finished before it.
const testTracker = { key: null, written: 0, genAt: null, genBase: null, writeTps: null };

// What a test step is, from the stage the run reports.
function testStepInfo(stage, reply = 256) {
  const text = stage || '';
  let m = text.match(/^speed, (\d+) tokens/);
  if (m) return { test: 'Speed', detail: `${tokensShort(+m[1])}-token prompt, read then ${reply.toLocaleString()} tokens written`, tokens: +m[1], reply };
  m = text.match(/^recall, (\d+) tokens, (\d+) % deep/);
  if (m) return { test: 'Recall', detail: `a fact hidden ${m[2]} % into a ${tokensShort(+m[1])}-token prompt`, tokens: +m[1] };
  m = text.match(/^(\d+) requests at once/);
  if (m) return { test: 'Several at once', detail: `${m[1]} requests together`, tokens: null };
  m = text.match(/^answer (\d+) of (\d+)/);
  if (m) return { test: 'Answers', detail: `question ${m[1]} of ${m[2]}`, tokens: null };
  m = text.match(/^coding challenge, attempt (\d+) of (\d+)/);
  if (m) return { test: 'Coding challenge', detail: `attempt ${m[1]} of ${m[2]}`, tokens: null };
  if (/^loading/.test(text)) return { test: 'Loading', detail: 'the model is loading', tokens: null, loading: true };
  return { test: text ? text[0].toUpperCase() + text.slice(1) : 'Starting', detail: '', tokens: null };
}

// Seconds to read tokens from position `from` to `to`: a + b·position per
// token, so a(to−from) + b(to²−from²)/2. Fitted by least squares to the
// finished reads; b is 0 with fewer than two sizes.
function readModel(done) {
  const points = done
    .filter((r) => r.prompt_ms > 0 && (r.prompt_tokens || 0) - (r.cached_tokens || 0) >= 1024)
    .map((r) => {
      const from = r.cached_tokens || 0;
      const to = r.prompt_tokens;
      return { x: to - from, y: (to * to - from * from) / 2, t: r.prompt_ms / 1000 };
    });
  if (!points.length) return null;
  let sxx = 0, sxy = 0, syy = 0, sxt = 0, syt = 0;
  for (const p of points) { sxx += p.x * p.x; sxy += p.x * p.y; syy += p.y * p.y; sxt += p.x * p.t; syt += p.y * p.t; }
  const det = sxx * syy - sxy * sxy;
  let a = sxt / sxx;
  let b = 0;
  if (points.length > 1 && det > 0) {
    const a2 = (sxt * syy - syt * sxy) / det;
    const b2 = (sxx * syt - sxy * sxt) / det;
    if (a2 > 0 && b2 >= 0) { a = a2; b = b2; }
  }
  return { a, b };
}

// Tokens read after `seconds`, from position `from`, by the model above.
function readSoFar(model, from, seconds) {
  if (!model || seconds <= 0) return 0;
  const { a, b } = model;
  if (b <= 0) return seconds / a;
  // b/2·r² + (a + b·from)·r − seconds = 0
  const p = a + b * from;
  return (-p + Math.sqrt(p * p + 2 * b * seconds)) / b;
}

function testLiveHtml(run) {
  const s = state.stats;
  const live = s?.testing ? (s.models || []).find((m) => m.loaded) : null;
  const nowMs = Date.now();
  const elapsed = Math.max(0, Math.floor(nowMs / 1000) - (run.created_at || 0));
  const clock = `${Math.floor(elapsed / 3600) ? `${Math.floor(elapsed / 3600)}:` : ''}${String(Math.floor(elapsed / 60) % 60).padStart(Math.floor(elapsed / 3600) ? 2 : 1, '0')}:${String(elapsed % 60).padStart(2, '0')}`;
  const current = (run.results || []).find((r) => ['loading', 'starting', 'testing'].includes(r.status));
  const step = testStepInfo(current?.stage || run.stage, run.plan?.reply_tokens || 256);
  const recent = s?.testing ? (s.requests?.recent || []) : [];
  const req = recent[0] && ['waiting', 'running'].includes(recent[0].status) ? recent[0] : null;
  const done = recent.filter((r) => r.status === 'done');
  const phase = !req || step.loading ? 'idle' : req.status === 'waiting' ? 'waiting' : req.prompt_ms == null ? 'reading' : 'writing';

  // Tokens written: Ares' counter when it answers, held when it does not.
  const t = testTracker;
  const key = `${run.id}:${current?.config_id || ''}`;
  if (t.key !== key) Object.assign(t, { key, written: 0, genAt: null, genBase: null, writeTps: null });
  if (live && live.error == null) {
    t.written = live.generated_tokens_total || 0;
    if (live.generated_tokens_per_s > 0) t.writeTps = live.generated_tokens_per_s;
  }
  if (phase === 'writing' && t.genBase == null) t.genBase = t.written;
  if (phase !== 'writing') t.genBase = null;

  const pct = (part, whole) => (whole > 0 ? Math.max(0, Math.min(100, (part / whole) * 100)) : 0);
  const cached = req?.cached_tokens || 0;
  const compute = req ? Math.max(0, (req.prompt_tokens || 0) - cached) : 0;
  let read = 0;
  let readFill = 0;
  if (phase === 'reading') {
    const started = (req.taken_at || 0) * 1000 + (req.waited_ms || 0);
    read = Math.min(compute * 0.99, readSoFar(readModel(done), cached, (nowMs - started) / 1000));
    readFill = pct(read, compute);
  } else if (phase === 'writing') {
    read = compute;
    readFill = 100;
  }
  // The reading speed: this request's once its read ended, else the last one's.
  const speedOf = (r) => (r && r.prompt_ms > 0 ? ((r.prompt_tokens || 0) - (r.cached_tokens || 0)) / (r.prompt_ms / 1000) : null);
  const lastRead = done.find((r) => (r.prompt_tokens || 0) - (r.cached_tokens || 0) >= 1024);
  const readTps = phase === 'writing' && compute >= 1024 ? speedOf(req) : speedOf(lastRead);
  const written = phase === 'writing' ? Math.max(0, t.written - (t.genBase ?? t.written)) : 0;
  const writeFill = phase === 'writing' && step.reply ? pct(written, step.reply) : 0;
  const writeTps = t.writeTps ?? done[0]?.decode_tps ?? null;
  const context = phase === 'reading' ? cached + read : phase === 'writing' ? (req.prompt_tokens || 0) + written : 0;
  const room = live?.context_room || current?.context || 0;
  const contextFill = pct(context, room);

  const gpu = (s?.gpus || [])[0];
  const tile = (label, value, sub, opts = {}) => `<div class="live-tile${opts.active ? ' active' : ''}"${opts.title ? ` title="${esc(opts.title)}"` : ''}>
      ${opts.fill != null ? `<i class="live-fill${opts.fillClass ? ` ${opts.fillClass}` : ''}" style="width:${opts.fill.toFixed(1)}%"></i>` : ''}
      <span class="muted small">${label}</span><strong>${value}</strong>${sub ? `<span class="muted small">${sub}</span>` : ''}</div>`;
  const testCount = (run.results || []).length;
  const index = current ? run.results.indexOf(current) + 1 : 0;
  const readSub = phase === 'reading'
    ? `≈ ${tokensShort(read)} of ${tokensShort(compute)} · ${readFill.toFixed(0)} %${cached ? ` (${tokensShort(cached)} cached)` : ''}`
    : phase === 'writing' ? `${tokensShort(compute)} read${cached ? `, ${tokensShort(cached)} cached` : ''}` : 'last prompt';
  return `<div class="test-now">
      <span class="test-now-label">Now</span>
      <strong>${esc(step.test)}</strong>${step.detail ? ` <span>${esc(step.detail)}</span>` : ''}
      ${phase !== 'idle' ? `<span class="test-now-phase ${phase}">${phase}</span>` : ''}
      <span class="muted small test-now-config">${current ? `${esc(current.config_name || current.config_id)}${testCount > 1 ? ` · configuration ${index} of ${testCount}` : ''}` : ''}</span>
    </div>
    <div class="mini-stats test-live">
    ${tile('Running for', clock)}
    ${tile('Reading', readTps ? `${Math.round(readTps).toLocaleString()} tok/s` : '—', readSub,
      { active: phase === 'reading', fill: readFill, title: 'Prompt tokens read per second: this prompt\'s once Ares has read it, the last prompt\'s before. The bar is an estimate from the time since the read started (Ares reports a read only when it ends), fitted to the reads before it.' })}
    ${tile('Writing', writeTps ? `${writeTps.toFixed(1)} tok/s` : '—',
      phase === 'writing' ? `${written.toLocaleString()}${step.reply ? ` of ${step.reply}` : ''} tokens` : 'last reply',
      { active: phase === 'writing', fill: writeFill, title: 'Tokens written per second. The bar is how much of this reply is written.' })}
    ${tile('Written', live ? t.written.toLocaleString() : '—', 'tokens since the load')}
    ${tile('Context in use', room ? tokensShort(Math.round(context)) : '—', room ? `of ${tokensShort(room)} · ${contextFill.toFixed(contextFill < 10 && contextFill > 0 ? 1 : 0)} %` : '',
      { fill: contextFill, fillClass: 'context', title: 'What this request holds in the context: the cached part of its prompt and what Ares has read of the rest (estimated while reading), then its reply.' })}
    ${tile('GPU', gpu?.utilization != null ? `${gpu.utilization.toFixed(0)} %` : '—',
      gpu ? `${gpu.temperature != null ? `${gpu.temperature.toFixed(0)} °C` : '—'} · ${gpu.power_w != null ? `${gpu.power_w.toFixed(0)} W` : '—'}` : '',
      { fill: gpu?.utilization ?? null, fillClass: 'gpu' })}
    </div>`;
}

function renderTestLive() {
  const box = $('#test-live');
  const run = testsState().current;
  if (box && run?.status === 'running') box.innerHTML = testLiveHtml(run);
}

// How long a run took, or has been going.
function runLength(run) {
  if (!run.created_at) return '';
  if (run.status === 'running') return `running ${humanDuration(Date.now() / 1000 - run.created_at)}`;
  return run.ended_at ? `took ${humanDuration(run.ended_at - run.created_at)}` : '';
}

// A tooltip with the error a run or configuration failed on.
function errorTip(error) {
  return error ? ` title="${esc(error)}" style="cursor: help"` : '';
}

function testStatusClass(status) {
  return { done: 'loaded', failed: 'failed', loading: 'loading', starting: 'starting', testing: 'loading', running: 'loading' }[status] || '';
}

function renderTestRuns() {
  const t = testsState();
  const box = $('#tests-runs');
  if (!box) return;
  if (!t.runs.length) {
    box.innerHTML = '<h2>Runs</h2><p class="muted">No test runs yet. Every run is kept here until you delete it.</p>';
    return;
  }
  const testsText = (tests) => Object.entries(TEST_KINDS).filter(([k]) => tests?.[k]).map(([, [l]]) => l).join(', ') || 'load only';
  box.innerHTML = `<div class="card-head"><h2>Runs</h2>
      <div class="actions"><button type="button" id="compare-runs" class="primary small" ${t.selected.size ? '' : 'disabled'}>Compare ${t.selected.size || ''}</button>
      <button type="button" id="export-runs" class="ghost small" ${t.selected.size ? '' : 'disabled'}>Export CSV</button></div></div>
    <p class="muted small">Tick runs to compare them; one run alone shows its details.</p>
    <div class="table-wrap"><table>
      <thead><tr><th></th><th>Run</th><th>When</th><th>Plan</th><th>Configurations</th><th>Status</th><th></th></tr></thead>
      <tbody>${t.runs.map((r) => `<tr>
        <td><input type="checkbox" data-run-pick="${esc(r.id)}" ${t.selected.has(r.id) ? 'checked' : ''} aria-label="Select ${esc(r.name)}"></td>
        <td><strong>${esc(r.name)}</strong>${r.notes ? `<br><span class="muted small">${esc(r.notes)}</span>` : ''}</td>
        <td class="small">${esc(when(r.created_at))}<br><span class="muted">${esc(runLength(r))}</span></td>
        <td class="small">${esc(r.version || 'own plan')}<br><span class="muted">${esc(testsText(r.tests))}</span></td>
        <td class="small">${(r.configs || []).map((c) => `${esc(c.config_name || c.config_id)}${c.decode_tps ? ` <span class="muted">${num(c.decode_tps, 1)} tok/s</span>` : ''}${c.status !== 'done' ? ` <span class="tag ${c.status === 'failed' ? 'bad' : ''}"${errorTip(c.error)}>${esc(c.status)}</span>` : ''}`).join('<br>')}</td>
        <td><span class="status ${testStatusClass(r.status)}"${errorTip(r.error)}>${esc(r.status)}</span></td>
        <td class="small nowrap"><button type="button" class="link-button" data-run-again="${esc(r.id)}">Run again</button> · <button type="button" class="link-button" data-run-edit="${esc(r.id)}">Rename</button> · <button type="button" class="link-button danger" data-run-delete="${esc(r.id)}" ${r.status === 'running' ? 'disabled' : ''}>Delete</button></td>
      </tr>`).join('')}</tbody></table></div>`;
  $$('[data-run-pick]', box).forEach((c) => c.addEventListener('change', () => {
    if (c.checked) t.selected.add(c.dataset.runPick); else t.selected.delete(c.dataset.runPick);
    renderTestRuns();
    compareTestRuns();
  }));
  $('#compare-runs')?.addEventListener('click', compareTestRuns);
  $('#export-runs')?.addEventListener('click', exportTestRuns);
  $$('[data-run-again]', box).forEach((b) => b.addEventListener('click', () => runAgain(b.dataset.runAgain)));
  $$('[data-run-edit]', box).forEach((b) => b.addEventListener('click', () => editTestRun(b.dataset.runEdit)));
  $$('[data-run-delete]', box).forEach((b) => b.addEventListener('click', () => deleteTestRun(b.dataset.runDelete)));
}

async function fullRun(id) {
  const t = testsState();
  const cached = t.full.get(id);
  if (cached && cached.status !== 'running') return cached;
  const run = await api(`/_easy/api/v1/tests/${encodeURIComponent(id)}`);
  t.full.set(id, run);
  return run;
}

async function runAgain(id) {
  const t = testsState();
  try {
    const run = await fullRun(id);
    const p = run.plan;
    const f = t.form;
    f.kind = p.kind;
    f.tests = { ...p.tests };
    f.configs = new Set(run.results.map((r) => r.config_id));
    f.sizes = new Set(p.prompt_sizes);
    f.recallSizes = new Set(p.recall_sizes);
    Object.assign(f, {
      reply: p.reply_tokens, repeats: p.repeats, longRepeats: p.long_repeats, warm: p.warm, grow: p.grow === true,
      depths: p.recall_depths.join(', '), recallReply: p.recall_reply_tokens,
      questions: p.questions.join('\n'), sampling: p.sampling.mode,
      attempts: p.challenge_attempts || 1, room: p.challenge_tokens || '', thinking: p.challenge_thinking == null ? '' : p.challenge_thinking ? 'on' : 'off', budget: p.challenge_thinking_tokens ?? 0,
      temp: p.sampling.temperature, topP: p.sampling.top_p, topK: p.sampling.top_k, seed: p.sampling.seed,
      name: `${run.name} (again)`, notes: run.notes,
    });
    renderTestForm();
    $('#tests-form-card')?.scrollIntoView({ behavior: 'smooth' });
    const missing = run.results.filter((r) => !(state.configs || []).some((c) => c.id === r.config_id));
    if (missing.length) toast(`No longer saved: ${missing.map((r) => r.config_id).join(', ')}`, 'error');
  } catch (error) { toast(error.message, 'error'); }
}

async function editTestRun(id) {
  const t = testsState();
  const run = t.runs.find((r) => r.id === id);
  if (!run) return;
  const name = prompt('Name of the run', run.name);
  if (name === null) return;
  const notes = prompt('Notes', run.notes || '');
  if (notes === null) return;
  try {
    await api(`/_easy/api/v1/tests/${encodeURIComponent(id)}`, { method: 'PATCH', body: { name, notes } });
    t.full.delete(id);
    await loadTestRuns();
    renderTestRuns();
    if (t.selected.has(id)) compareTestRuns();
  } catch (error) { toast(error.message, 'error'); }
}

async function deleteTestRun(id) {
  const t = testsState();
  const run = t.runs.find((r) => r.id === id);
  if (!confirm(`Delete the run "${run?.name || id}" and everything it measured? This cannot be undone.`)) return;
  try {
    await api(`/_easy/api/v1/tests/${encodeURIComponent(id)}`, { method: 'DELETE' });
    t.selected.delete(id);
    t.full.delete(id);
    await loadTestRuns();
    renderTestRuns();
    compareTestRuns();
  } catch (error) { toast(error.message, 'error'); }
}

async function exportTestRuns() {
  const t = testsState();
  const ids = [...t.selected].join(',');
  try {
    const headers = state.token ? { Authorization: `Bearer ${state.token}` } : {};
    const response = await fetch(`/_easy/api/v1/tests/compare?runs=${encodeURIComponent(ids)}&format=csv`, { headers });
    if (!response.ok) throw new Error(`Export failed: ${response.status}`);
    const blob = await response.blob();
    const link = document.createElement('a');
    link.href = URL.createObjectURL(blob);
    link.download = 'easy-ares-tests.csv';
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  } catch (error) { toast(error.message, 'error'); }
}

async function compareTestRuns() {
  const t = testsState();
  const box = $('#tests-compare');
  if (!box) return;
  if (!t.selected.size) { box.innerHTML = ''; return; }
  const ids = [...t.selected];
  try {
    const [compared, runs] = await Promise.all([
      api(`/_easy/api/v1/tests/compare?runs=${encodeURIComponent(ids.join(','))}`),
      Promise.all(ids.map(fullRun)),
    ]);
    box.innerHTML = compareHtml(compared, runs);
  } catch (error) {
    box.innerHTML = `<div class="card error">${esc(error.message)}</div>`;
  }
}

// The best value of a column: highest for speeds, lowest for times.
function bestOf(rows, key, low) {
  const values = rows.map((r) => r[key]).filter((v) => typeof v === 'number');
  if (values.length < 2) return null;
  return low ? Math.min(...values) : Math.max(...values);
}

function compareHtml(compared, runs) {
  const rows = compared.rows || [];
  const many = runs.length > 1;
  const maxOf = (key) => Math.max(0, ...rows.map((r) => r[key] || 0));
  const scale = { reading_tps: maxOf('reading_high') || maxOf('reading_tps'), writing_tps: maxOf('writing_high') || maxOf('writing_tps') };
  const best = {
    reading_tps: bestOf(rows, 'reading_tps'), writing_tps: bestOf(rows, 'writing_tps'),
    first_token: bestOf(rows, 'first_token', true), warm_first_token: bestOf(rows, 'warm_first_token', true),
    load_seconds: bestOf(rows, 'load_seconds', true), together_tps: bestOf(rows, 'together_tps'),
  };
  const mark = (key, v) => (best[key] !== null && best[key] !== undefined && v === best[key] ? ' class="best"' : '');
  const bar = (key, v, low, high) => (typeof v === 'number'
    ? `<div class="test-bar"><span style="width:${Math.max(2, Math.round((100 * v) / (scale[key] || v)))}%"></span></div>${num(v, key === 'writing_tps' ? 1 : 0)}${typeof low === 'number' && typeof high === 'number' && high - low > 0.05 * v ? ` <span class="muted small">${num(low, key === 'writing_tps' ? 1 : 0)}–${num(high, key === 'writing_tps' ? 1 : 0)}</span>` : ''}`
    : '');
  const speedRows = rows.map((r) => `<tr>
      ${many ? `<td class="small test-run-cell">${esc(r.run_name)}</td>` : ''}
      <td class="test-config-cell"><strong>${esc(r.config_name || r.config_id)}</strong><br><span class="muted small">${esc(r.model)}${r.build ? ` · ${esc(r.build)}` : ''}</span></td>
      <td>${r.prompt_tokens ? tokensLabel(r.prompt_tokens) : '<span class="muted">—</span>'}</td>
      <td${mark('reading_tps', r.reading_tps)}>${bar('reading_tps', r.reading_tps, r.reading_low, r.reading_high)}</td>
      <td${mark('first_token', r.first_token)}>${secs(r.first_token)}</td>
      <td${mark('warm_first_token', r.warm_first_token)}>${secs(r.warm_first_token)}</td>
      <td${mark('writing_tps', r.writing_tps)}>${bar('writing_tps', r.writing_tps, r.writing_low, r.writing_high)}</td>
      <td>${typeof r.drafts_accepted === 'number' ? `${Math.round(r.drafts_accepted * 100)} %` : ''}</td>
      <td${mark('together_tps', r.together_tps)}>${typeof r.together_tps === 'number' ? `${num(r.together_tps, 1)} tok/s` : ''}</td>
      <td${mark('load_seconds', r.load_seconds)}>${r.load_seconds ? `${num(r.load_seconds)} s` : ''}</td>
      <td class="small">${r.vram_taken ? esc(bytes(r.vram_taken)) : ''}${r.ram_peak ? `<br><span class="muted">RAM ${esc(bytes(r.ram_peak))}</span>` : ''}</td>
      <td>${typeof r.recall_total === 'number' ? `${r.recall_found}/${r.recall_total}` : ''}</td>
      <td>${typeof r.challenge_score === 'number' ? `${num(r.challenge_score, 1)} / 5` : r.challenge_attempts ? '<span class="muted small">not judged</span>' : ''}</td>
      <td class="small">${r.status !== 'done' ? `<span class="status ${testStatusClass(r.status)}"${errorTip(r.error)}>${esc(r.status)}</span> ` : ''}${r.error ? `<span class="error">${esc(r.error)}</span>` : ''}</td>
    </tr>`).join('');
  const results = runs.flatMap((run) => (run.results || []).map((r) => ({ run, r })));
  const label = ({ run, r }) => `${esc(r.config_name || r.config_id)}${many ? `<br><span class="muted small">${esc(run.name)}</span>` : ''}`;
  return `<div class="card">
      <div class="card-head"><h2>${many ? `Comparing ${runs.length} runs` : esc(runs[0].name)}</h2></div>
      ${(compared.warnings || []).map((w) => `<p class="banner warn small">${esc(w)}</p>`).join('')}
      ${runs.map((run) => `<p class="muted small"><strong>${esc(run.name)}</strong>: ${esc(when(run.created_at))} · ${esc(run.plan.version || 'own plan')} · sampling ${esc(samplingText(run.plan.sampling))} · ${esc(machineText(run))}${run.vram_limit ? ` · VRAM limit ${esc(run.vram_limit)}` : ''}${run.notes ? ` · ${esc(run.notes)}` : ''}</p>`).join('')}
      <div class="table-wrap"><table class="test-table">
        <thead><tr>${many ? '<th>Run</th>' : ''}<th>Configuration</th><th>Prompt</th><th title="Prompt tokens read per second, the whole prompt from nothing (read once; in a run that grows one text, the sum of its steps)">Reading tok/s</th><th title="Time to the first token reading the whole prompt">First token</th><th title="The conversation's next turn, from the prompt cache">Warm</th><th title="Tokens written per second after the first (middle, then the range)">Writing tok/s</th><th>Drafts</th><th title="All parallel requests at once, their writing speeds added up">Together</th><th>Load</th><th title="VRAM Ares took, as it logged; most RAM the test Ares held">Memory</th><th title="Hidden facts found">Recall</th><th title="Your mean score of the coding challenge">Challenge</th><th></th></tr></thead>
        <tbody>${speedRows}</tbody></table></div>
    </div>
    ${recallHtml(results, label)}
    ${challengeHtml(results, label)}
    ${answersHtml(results, label)}
    ${differencesHtml(compared.differences, runs)}
    ${detailsHtml(results, label)}`;
}

function samplingText(s) {
  if (!s) return '';
  if (s.mode === 'fixed') return `temperature ${s.temperature}, top-p ${s.top_p}, top-k ${s.top_k}, seed ${s.seed}`;
  return s.mode === 'config' ? 'each configuration\'s own' : 'greedy';
}

function machineText(run) {
  const gpu = (run.hardware?.gpus || []).map((g) => g.name).join(' + ');
  const ram = run.hardware?.ram?.total;
  return [gpu, ram ? `${bytes(ram)} RAM` : ''].filter(Boolean).join(', ') || 'machine unknown';
}

function recallHtml(results, label) {
  const withRecall = results.filter(({ r }) => (r.recall || []).length);
  if (!withRecall.length) return '';
  const keys = [];
  for (const { r } of withRecall) {
    for (const x of r.recall) {
      const key = `${x.target}@${x.depth}`;
      if (!keys.some((k) => k.key === key)) keys.push({ key, target: x.target, depth: x.depth });
    }
  }
  keys.sort((a, b) => a.target - b.target || a.depth - b.depth);
  const cell = (x) => {
    if (!x) return '<td class="muted">—</td>';
    // Only this configuration was tested below the size of the column.
    const at = x.longest ? `<br><span class="recall-at">${x.prompt_tokens ? `at ${Math.round(x.prompt_tokens / 1024).toLocaleString()}K` : 'shorter'}</span>` : '';
    if (x.error) return `<td class="recall-miss" title="${esc(x.error)}">error${at}</td>`;
    const stopped = x.finish_reason === 'length' ? `; ran out of its ${Number(x.generated || 0).toLocaleString()} tokens` : '';
    const cached = x.cached_tokens > 100 ? ' from the prompt cache' : '';
    const title = `Expected ${x.expected}; replied: ${x.reply || '(nothing)'}${stopped}${x.prompt_tokens ? `; a ${Number(x.prompt_tokens).toLocaleString()}-token prompt` : ''}${x.prompt_seconds ? `, read${cached} in ${secs(x.prompt_seconds)}` : ''}`;
    if (x.found) return `<td class="recall-hit" title="${esc(title)}">✓${at}</td>`;
    if (x.found_in_reasoning) return `<td class="recall-half" title="${esc(`Found only while thinking: the reply ran out of tokens or lost it. ${title}`)}">thinking${at}</td>`;
    return `<td class="recall-miss" title="${esc(title)}">✗${at}</td>`;
  };
  return `<div class="card">
    <h2>Recall</h2>
    <p class="muted small">A code hidden at each depth of a prompt of each size, each in a vault of its own, then asked for one vault at a time. ✓ the reply named it, ✗ it did not; hover for the reply. A size under a mark, such as "at 114K", is the longest prompt that configuration\'s context holds, tested in place of the column\'s size.</p>
    <div class="table-wrap"><table class="recall-table">
      <thead><tr><th></th>${keys.map((k) => `<th class="center">${tokensLabel(k.target)}<br><span class="muted">${k.depth} %</span></th>`).join('')}<th>Found</th></tr></thead>
      <tbody>${withRecall.map((item) => `<tr><td>${label(item)}</td>${keys.map((k) => cell(item.r.recall.find((x) => x.target === k.target && x.depth === k.depth))).join('')}<td>${item.r.recall.filter((x) => x.found).length}/${item.r.recall.length}</td></tr>`).join('')}</tbody>
    </table></div></div>`;
}

function answersHtml(results, label) {
  const withAnswers = results.filter(({ r }) => (r.answers || []).length);
  if (!withAnswers.length) return '';
  const questions = [...new Set(withAnswers.flatMap(({ r }) => r.answers.map((a) => a.question)))];
  return `<div class="card">
    <h2>Answers</h2>
    <p class="muted small">The same questions to each configuration; read them side by side. Thinking, where a model wrote any, is folded away.</p>
    ${questions.map((q) => `<details class="answer-group" open><summary><strong>${esc(q)}</strong></summary>
      <div class="answer-grid">${withAnswers.map((item) => {
        const a = item.r.answers.find((x) => x.question === q);
        if (!a) return '';
        return `<div class="answer"><div class="answer-head">${label(item)}<span class="muted small">${a.generated ? `${a.generated} tokens` : ''}${a.decode_tps ? ` · ${num(a.decode_tps, 1)} tok/s` : ''}${a.finish_reason === 'length' ? ' · <span class="tag warn">cut off</span>' : ''}</span></div>
          ${a.error ? `<p class="error small">${esc(a.error)}</p>` : ''}
          ${a.reasoning ? `<details><summary class="muted small">Thinking</summary><pre class="answer-text muted">${esc(a.reasoning)}</pre></details>` : ''}
          <pre class="answer-text">${esc(a.reply || '')}</pre></div>`;
      }).join('')}</div></details>`).join('')}
  </div>`;
}

function differencesHtml(diff, runs) {
  if (!diff || !(diff.rows || []).length) return '';
  const columns = diff.columns || [];
  const many = runs.length > 1;
  const show = (v) => (v === null || v === undefined ? '<span class="muted">default</span>' : esc(typeof v === 'object' ? JSON.stringify(v) : String(v)));
  return `<div class="card">
    <h2>What differs</h2>
    <p class="muted small">Only the settings, builds and machines that are not the same for every configuration compared.</p>
    <div class="table-wrap"><table>
      <thead><tr><th>Setting</th>${columns.map((c) => `<th>${esc(c.config_id)}${many ? `<br><span class="muted small">${esc(c.run_name)}</span>` : ''}</th>`).join('')}</tr></thead>
      <tbody>${diff.rows.map((row) => `<tr><td><code>${esc(row.key)}</code></td>${row.values.map((v) => `<td class="small">${show(v)}</td>`).join('')}</tr>`).join('')}</tbody>
    </table></div></div>`;
}

function detailsHtml(results, label) {
  return `<div class="card">
    <h2>Details</h2>
    ${results.map((item) => {
      const r = item.r;
      const m = r.measured || {};
      const p = r.peaks || {};
      return `<details class="test-detail"><summary>${label(item)} <span class="status ${testStatusClass(r.status)}"${errorTip(r.error)}>${esc(r.status)}</span></summary>
        <dl class="hardware-list">
          <dt>Model</dt><dd>${esc(r.model)}${r.model_size ? ` (${esc(bytes(r.model_size))})` : ''}${r.quant ? ` · ${esc(r.quant)}` : ''}${r.architecture ? ` · ${esc(r.architecture)}` : ''}</dd>
          <dt>Ares build</dt><dd>${r.build ? `${esc(r.build.version || r.build.commit || '')} <code>${esc((r.build.sha256 || '').slice(0, 16))}</code>` : ''}</dd>
          <dt>Context</dt><dd>${r.context ? Number(r.context).toLocaleString() : ''}${r.parallel > 1 ? ` · ${r.parallel} in parallel` : ''}</dd>
          <dt>Load</dt><dd>${r.load_seconds ? secs(r.load_seconds) : ''}${m.taken ? ` · Ares took ${esc(bytes(m.taken))} of VRAM` : ''}${r.vram_after_load ? ` · ${esc(bytes(r.vram_after_load))} in use after the load` : ''}${r.ram_after_load ? ` · ${esc(bytes(r.ram_after_load))} RAM` : ''}</dd>
          <dt>Peaks</dt><dd>${[p.temperature ? `${num(p.temperature)} °C` : '', p.power_w ? `${num(p.power_w)} W` : '', p.vram_used ? `${esc(bytes(p.vram_used))} VRAM` : '', p.ares_ram ? `${esc(bytes(p.ares_ram))} RAM` : ''].filter(Boolean).join(' · ')}</dd>
          ${r.concurrent ? `<dt>Together</dt><dd>${r.concurrent.completed}/${r.concurrent.requests} requests of ${tokensLabel(r.concurrent_tokens)} tokens: ${num(r.concurrent.delivered_tps, 1)} tok/s together, slowest first token ${secs(r.concurrent.slowest_first_token)}</dd>` : ''}
        </dl>
        ${(r.notes || []).map((n) => `<p class="muted small">${esc(n)}</p>`).join('')}
        ${r.error ? `<p class="error small">${esc(r.error)}</p>` : ''}
        <details><summary class="muted small">Preset and command line</summary><pre class="preview">${esc(r.preset || '')}\n\n${esc((r.args || []).join(' '))}</pre></details>
        ${(r.log_tail || []).length ? `<details><summary class="muted small">Ares log</summary><pre class="preview">${esc(r.log_tail.join('\n'))}</pre></details>` : ''}
      </details>`;
    }).join('')}
  </div>`;
}

function testBannerHtml(run) {
  return `<div class="banner warn">
    <span><strong>Test run "${esc(run.name || run.id)}":</strong> ${esc(run.stage || 'running')}. Clients get "503, try again" until it finishes; Ares is then put back.</span>
    <a href="/tests" data-link class="button-link small adv-only">Open</a>
    <button type="button" class="small ghost" id="banner-cancel-test">Cancel</button>
  </div>`;
}

document.addEventListener('click', (event) => {
  if (event.target?.id === 'banner-cancel-test') cancelTestRun();
});

function onTestEvent(run) {
  const t = testsState();
  const was = t.current?.id === run.id ? t.current.status : null;
  t.current = run;
  t.full.set(run.id, run);
  if (run.status === 'running') t.running = run.id;
  if (was === 'running' && run.status !== 'running') {
    t.running = null;
    toast(`Test run ${run.status}${run.error ? `: ${run.error}` : ''}`, run.status === 'done' ? 'success' : 'error');
    refreshAll();
    if (state.page === '/tests') {
      t.selected.add(run.id);
      loadTestRuns().then(() => { renderTestRuns(); renderTestForm(); compareTestRuns(); }).catch(() => {});
    }
  }
  updateSideStatus();
  if (state.page === '/tests') renderTestProgress();
}

// ---------------------------------------------------------------------------
// Coding challenge: each attempt's HTML file plays in a sandboxed frame
// (scripts only: no same origin, so it cannot reach the dashboard or its
// token) with a CSP that blocks every network request.

const CHALLENGE_ELEMENTS = [['ramps', 'Ramps'], ['seesaw', 'See-saw'], ['string', 'String and pulleys'], ['trapdoor', 'Trap door'], ['finale', 'Finale']];
const CHALLENGE_CSP = '<meta http-equiv="Content-Security-Policy" content="default-src \'none\'; script-src \'unsafe-inline\' \'unsafe-eval\'; style-src \'unsafe-inline\'; img-src data: blob:; font-src data:; media-src data: blob:">';
const challengeFiles = new Map();

function challengeKey(run, r, c) { return `${run.id}|${r.config_id}|${c.attempt}`; }

function challengeHtml(results, label) {
  const items = results.flatMap((item) => (item.r.challenge || []).map((c) => ({ ...item, c })));
  if (!items.length) return '';
  challengeFiles.clear();
  return `<div class="card">
    <div class="card-head"><h2>Coding challenge</h2><div class="actions"><button type="button" class="small" data-challenge-all>Play all</button></div></div>
    <p class="muted small">Each file plays in a sandbox with no network. Watch it, then score it and tick what really works. ${esc(items[0].c.version || '')}</p>
    <div class="challenge-grid">${items.map((item) => {
      const { run, r, c } = item;
      const key = challengeKey(run, r, c);
      challengeFiles.set(key, c.html || '');
      const v = c.verdict || {};
      const facts = [
        c.generated ? `${Number(c.generated).toLocaleString()} tokens` : '',
        c.decode_tps ? `${num(c.decode_tps, 1)} tok/s` : '',
        c.seconds ? secs(c.seconds) : '',
        c.html ? `${num(c.html.length / 1024, 1)} KB` : '',
        `room ${Number(c.room || 0).toLocaleString()}`,
      ].filter(Boolean).join(' · ');
      const tags = [
        !c.html ? '<span class="tag bad">no HTML</span>' : '',
        c.html && !c.complete ? '<span class="tag warn">incomplete</span>' : '',
        c.finish_reason === 'length' ? '<span class="tag warn">cut off</span>' : '',
        c.from_thinking ? '<span class="tag warn" title="The reply had no file; this one was written while thinking and never handed over.">taken from thinking</span>' : '',
        c.thinking === false ? '<span class="tag">thinking off</span>' : c.thinking === true ? '<span class="tag">thinking on</span>' : '',
      ].join(' ');
      return `<div class="challenge" data-key="${esc(key)}">
        <div class="answer-head"><span>${label(item)} <span class="muted small">attempt ${c.attempt}</span></span><span>${tags}</span></div>
        <div class="challenge-stage">${c.html ? '<button type="button" class="ghost" data-challenge-play>▶ Play</button>' : `<p class="muted small">${esc(c.error || 'The reply had no HTML file.')}</p>`}</div>
        <p class="muted small">${esc(facts)}</p>
        <div class="actions">${c.html ? '<button type="button" class="small ghost" data-challenge-play>Replay</button><button type="button" class="small ghost" data-challenge-big>Full size</button><button type="button" class="small ghost" data-challenge-save>Download</button>' : ''}
          ${c.reasoning || c.reply ? `<details><summary class="muted small">Reply text</summary><pre class="answer-text muted">${esc([c.reasoning && `Thinking${c.reasoning.length > 20000 ? `, the last 20,000 of ${c.reasoning.length.toLocaleString()} characters (all of it is in the run's file)` : ''}:\n${c.reasoning.length > 20000 ? `…${c.reasoning.slice(-20000)}` : c.reasoning}`, c.reply].filter(Boolean).join('\n\n'))}</pre></details>` : ''}</div>
        <div class="challenge-verdict">
          <label>Score <select data-v-score><option value="">–</option>${[0, 1, 2, 3, 4, 5].map((s) => `<option ${v.score === s ? 'selected' : ''}>${s}</option>`).join('')}</select></label>
          ${CHALLENGE_ELEMENTS.map(([k, l]) => `<label class="check"><input type="checkbox" data-v-works="${k}" ${v.works?.[k] ? 'checked' : ''}> ${l}</label>`).join('')}
          <textarea data-v-note rows="2" placeholder="What worked, what did not">${esc(v.note || '')}</textarea>
          <button type="button" class="small primary" data-v-save data-run="${esc(run.id)}" data-config="${esc(r.config_id)}" data-attempt="${c.attempt}">Save verdict</button>
          ${v.at ? `<span class="muted small">saved ${esc(when(v.at))}</span>` : ''}
        </div>
      </div>`;
    }).join('')}</div></div>`;
}

function challengeFrame(html) {
  const frame = document.createElement('iframe');
  frame.setAttribute('sandbox', 'allow-scripts');
  frame.setAttribute('referrerpolicy', 'no-referrer');
  frame.className = 'challenge-frame';
  frame.srcdoc = `${CHALLENGE_CSP}\n${html}`;
  return frame;
}

function playChallenge(box) {
  const stage = $('.challenge-stage', box);
  const html = challengeFiles.get(box.dataset.key);
  if (!stage || !html) return;
  stage.replaceChildren(challengeFrame(html));
}

function showChallengeLarge(box) {
  const html = challengeFiles.get(box.dataset.key);
  if (!html) return;
  const root = $('#modal-root');
  root.innerHTML = '<div class="modal-backdrop challenge-modal"><div class="modal"><div class="actions"><button type="button" class="small ghost" data-close>Close</button></div></div></div>';
  $('.modal', root).prepend(challengeFrame(html));
  const close = () => { root.innerHTML = ''; };
  $('[data-close]', root).addEventListener('click', close);
  $('.modal-backdrop', root).addEventListener('click', (e) => { if (e.target.classList.contains('modal-backdrop')) close(); });
}

function saveChallenge(box) {
  const html = challengeFiles.get(box.dataset.key);
  if (!html) return;
  // A download, never opened here: as a page of this origin it could read the token.
  const link = document.createElement('a');
  link.href = URL.createObjectURL(new Blob([html], { type: 'application/octet-stream' }));
  link.download = `${box.dataset.key.replace(/[^A-Za-z0-9._-]+/g, '_')}.html`;
  link.click();
  setTimeout(() => URL.revokeObjectURL(link.href), 1000);
}

async function saveVerdict(button) {
  const box = button.closest('.challenge');
  const score = $('[data-v-score]', box).value;
  const works = {};
  $$('[data-v-works]', box).forEach((c) => { works[c.dataset.vWorks] = c.checked; });
  const body = { score: score === '' ? null : Number(score), works, note: $('[data-v-note]', box).value };
  const { run, config, attempt } = button.dataset;
  try {
    await api(`/_easy/api/v1/tests/${encodeURIComponent(run)}/challenge/${encodeURIComponent(config)}/${attempt}`, { method: 'PUT', body });
    testsState().full.delete(run);
    toast('Verdict saved', 'success');
    compareTestRuns();
  } catch (error) { toast(error.message, 'error'); }
}

document.addEventListener('click', (event) => {
  const t = event.target;
  if (!(t instanceof Element)) return;
  const box = t.closest('.challenge');
  if (t.closest('[data-challenge-play]') && box) playChallenge(box);
  else if (t.closest('[data-challenge-big]') && box) showChallengeLarge(box);
  else if (t.closest('[data-challenge-save]') && box) saveChallenge(box);
  else if (t.closest('[data-v-save]')) saveVerdict(t.closest('[data-v-save]'));
  else if (t.closest('[data-challenge-all]')) $$('.challenge').forEach(playChallenge);
});

// Column widths, as in a spreadsheet: drag the right edge of a header to
// resize its column, double-click the edge to fit the column to its widest
// cell. A table once sized keeps fixed widths and wraps its text; the widths
// are kept in this browser per table (its page and headers), and put back
// whenever the page draws the table again.
const COL_EDGE = 6;
const COL_MIN = 36;
const COL_FIT_MAX = 640;
let colDrag = null;

function colRow(table) {
  const head = table?.tHead;
  if (!head || head.rows.length !== 1) return null;
  const row = head.rows[0];
  return [...row.cells].every((c) => c.colSpan === 1) ? row : null;
}

function colKey(table) {
  const heads = [...colRow(table).cells].map((c) => c.textContent.trim());
  return `easy-ares-cols:${location.pathname}:${heads.join('|')}`;
}

// Every column but the last takes its width; the last takes what the window
// leaves, at least its own width, so the table fills a wide screen and
// scrolls only when the columns need more than the window has.
function colApply(table, widths) {
  const cells = [...colRow(table).cells];
  const last = cells.length - 1;
  cells.forEach((th, i) => { th.style.width = i === last ? '' : `${Math.ceil(widths[i])}px`; });
  table.dataset.lastWidth = String(Math.ceil(widths[last]));
  table.style.width = '100%';
  table.style.minWidth = `${widths.reduce((sum, w) => sum + Math.ceil(w), 0)}px`;
  table.classList.add('cols-sized');
}

function colWidths(table) {
  const cells = [...colRow(table).cells];
  return cells.map((th, i) => (i === cells.length - 1 && Number(table.dataset.lastWidth))
    || parseFloat(th.style.width) || th.getBoundingClientRect().width);
}

// Turns the browser's own layout into fixed widths before the first change.
function colFreeze(table) {
  if (table.classList.contains('cols-sized')) return;
  const widths = colWidths(table);
  // The last column may be wide only because the screen is; that is no
  // width to keep.
  widths[widths.length - 1] = Math.min(widths[widths.length - 1], 240);
  colApply(table, widths);
}

function colSave(table) {
  writePref(colKey(table), JSON.stringify(colWidths(table).map(Math.ceil)));
}

function colRestore() {
  $$('table').forEach((table) => {
    if (table.classList.contains('cols-sized') || !colRow(table)) return;
    let widths;
    try { widths = JSON.parse(readPref(colKey(table)) || 'null'); } catch { return; }
    if (Array.isArray(widths) && widths.length === colRow(table).cells.length && widths.every((w) => w > 0)) {
      colApply(table, widths);
    }
  });
}

// The header whose right edge is under the pointer, if any.
function colEdge(event) {
  const th = event.target instanceof Element ? event.target.closest('thead th') : null;
  const table = th?.closest('table');
  if (!th || !colRow(table)) return null;
  const off = th.getBoundingClientRect().right - event.clientX;
  return off >= -2 && off <= COL_EDGE ? { th, table } : null;
}

// The widest cell of a column with its text on one line, measured in a
// hidden copy of the column so the page does not move.
function colFit(table, index) {
  colFreeze(table);
  const probe = document.createElement('table');
  probe.className = table.className.replace('cols-sized', '');
  probe.style.cssText = 'position:absolute;visibility:hidden;left:-10000px;top:0;width:auto;table-layout:auto';
  const body = probe.createTBody();
  for (const row of table.rows) {
    const cell = row.cells[index];
    if (!cell || cell.colSpan !== 1) continue;
    const copy = cell.cloneNode(true);
    copy.style.width = 'auto';
    copy.style.whiteSpace = 'nowrap';
    body.insertRow().appendChild(copy);
  }
  table.parentNode.appendChild(probe);
  const widest = probe.getBoundingClientRect().width;
  probe.parentNode.removeChild(probe);
  const widths = colWidths(table);
  widths[index] = Math.min(COL_FIT_MAX, Math.max(COL_MIN, Math.ceil(widest) + 2));
  colApply(table, widths);
}

document.addEventListener('pointerdown', (event) => {
  if (event.button !== 0) return;
  const hit = colEdge(event);
  if (!hit) return;
  event.preventDefault();
  colFreeze(hit.table);
  colDrag = { key: colKey(hit.table), index: hit.th.cellIndex, x: event.clientX, widths: colWidths(hit.table) };
  document.body.classList.add('col-resizing');
});

document.addEventListener('pointermove', (event) => {
  if (!colDrag) {
    document.body.classList.toggle('col-edge', Boolean(colEdge(event)));
    return;
  }
  // The page may have drawn the table again meanwhile: find it by its key.
  const table = $$('table').find((t) => colRow(t) && colKey(t) === colDrag.key);
  if (!table) return;
  const widths = [...colDrag.widths];
  widths[colDrag.index] = Math.max(COL_MIN, widths[colDrag.index] + event.clientX - colDrag.x);
  colApply(table, widths);
  colSave(table);
});

document.addEventListener('pointerup', () => {
  if (!colDrag) return;
  colDrag = null;
  document.body.classList.remove('col-resizing');
});

document.addEventListener('dblclick', (event) => {
  const hit = colEdge(event);
  if (!hit) return;
  event.preventDefault();
  colFit(hit.table, hit.th.cellIndex);
  colSave(hit.table);
});

// Boxes the user can make taller or shorter by their corner (the list of
// configurations on Tests); the height is kept like the column widths.
function boxRestore() {
  $$('[data-resize-key]').forEach((box) => {
    if (box.dataset.resizeBound) return;
    box.dataset.resizeBound = '1';
    const key = `easy-ares-box:${box.dataset.resizeKey}`;
    const saved = Number(readPref(key));
    const start = Number(box.dataset.resizeStart) || 320;
    if (saved > 0) box.style.height = `${saved}px`;
    else if (box.scrollHeight > start) box.style.height = `${start}px`;
    const initial = box.style.height;
    new ResizeObserver(() => {
      // Only a height the user set by dragging is kept.
      if (box.isConnected && box.style.height && box.style.height !== initial) {
        writePref(key, String(Math.round(box.getBoundingClientRect().height)));
      }
    }).observe(box);
  });
}

let layoutPending = false;
new MutationObserver(() => {
  if (layoutPending) return;
  layoutPending = true;
  queueMicrotask(() => {
    layoutPending = false;
    colRestore();
    boxRestore();
  });
}).observe(document.body, { childList: true, subtree: true });

// ---------------------------------------------------------------------------
// Ares from its releases (docs/simple-mode.md §7): check, download, switch.
// Every mode shows the release Ares runs and one Update button; Advanced
// also shows every release and where they come from.

let releaseTimer = null;
// Set by Update: once the download is stored, offer to switch to it.
let releaseSwitchAfter = false;

function releaseDate(iso) {
  return iso ? iso.slice(0, 10) : '';
}

function releasePercent(job) {
  if (!job) return 0;
  if (job.status === 'done') return 100;
  const p = job.progress;
  if (!p) return 1;
  if (p.phase === 'download') return Math.round(2 + 90 * Math.min(1, p.total ? p.done / p.total : 0));
  return p.phase === 'unpack' ? 94 : 97;
}

function releaseProgressText(job) {
  const p = job?.progress;
  if (!p) return job?.step || 'Starting';
  if (p.phase === 'download') return `Downloading Ares ${job.release || ''}: ${humanBytes(p.done)}${p.total ? ` of ${humanBytes(p.total)}` : ''}`;
  if (p.phase === 'unpack') return 'Unpacking';
  return 'Storing it';
}

// `inUse`: the build this download stored is the one Ares runs now (it was
// switched to since).
function releaseJobHtml(job, inUse = false) {
  if (!job) return '';
  const running = job.status === 'running';
  let head;
  if (running && job.kind === 'download') {
    head = `<div class="wizard-progress-head"><strong>${esc(releaseProgressText(job))}</strong><span class="muted small">${releasePercent(job)} %</span></div>${progressBar(releasePercent(job), 'Ares download')}`;
  } else if (running) head = '<p class="small">Looking for Ares releases…</p>';
  else if (job.status === 'done' && job.kind === 'download') head = `<p class="small"><strong>Ares ${esc(job.release || '')} is installed.</strong> ${job.activated ? 'Ares runs it from its next start.' : inUse ? 'Ares runs it now.' : 'Ares keeps running the release it has until you switch.'}</p>`;
  else if (job.status === 'cancelled') head = '<p class="small">Stopped.</p>';
  else if (job.status === 'failed') head = `<p class="error small">${job.kind === 'download' ? 'The download' : 'The check'} failed: ${esc(job.error || 'unknown error')}</p>`;
  else head = '';
  const log = (job.log || []).slice(-40).join('\n');
  return `<div class="source-job">${head}
    ${log ? `<details class="adv-only" ${job.status === 'failed' ? 'open' : ''}><summary class="muted small">Details</summary><pre class="preview source-log">${esc(log)}</pre></details>` : ''}
  </div>`;
}

async function startRelease(kind, body = {}) {
  try {
    await api(`/_easy/api/v1/ares/releases/${kind}`, { method: 'POST', body });
  } catch (error) {
    toast(error.message, 'error');
  }
  loadReleases();
}

async function loadReleases() {
  const box = $('#release-box');
  clearTimeout(releaseTimer);
  releaseTimer = null;
  if (!box) return;
  let r;
  try { r = await api('/_easy/api/v1/ares/releases'); } catch (error) {
    box.innerHTML = `<p class="error small">${esc(error.message)}</p>`;
    return;
  }
  const job = r.job;
  const running = job?.status === 'running';
  const newest = (r.releases || [])[0];
  const installedTags = new Set((r.installed || []).map((i) => i.tag));
  const now = r.running
    ? `<p class="small">Ares <strong>${esc(r.running.tag)}</strong>${r.running.published_at ? ` <span class="muted">(released ${esc(releaseDate(r.running.published_at))})</span>` : ''}.</p>`
    : r.builds_stored
      ? `<p class="small">Ares runs ${state.build ? `<code>${esc(buildLabel(state.build))}</code>` : 'a build'} that did not come from a release.</p>`
      : '<p class="small">Ares is not installed yet. <strong>Install Ares</strong> downloads the newest release for this machine.</p>';
  let offer = '';
  if (!r.builds_stored && !running) {
    offer = '<button type="button" class="primary" id="release-install">Install Ares</button>';
  } else if (r.update_available && newest && !running) {
    offer = `<span class="small">Ares <strong>${esc(newest.tag)}</strong> is out${newest.published_at ? ` (${esc(releaseDate(newest.published_at))})` : ''}.</span>
      <button type="button" class="primary" id="release-update">Update to ${esc(newest.tag)}</button>`;
  } else if (r.checked_at && !running && !(r.releases || []).length) {
    offer = '<span class="muted small">Ares has published no release yet.</span>';
  } else if (r.checked_at && !running) {
    offer = `<span class="muted small">Up to date, checked ${esc(when(r.checked_at))}.</span>`;
  }
  // What Easy-Ares says now, not the build this page loaded with: a switch
  // since may have made this download's build the one Ares runs.
  const inUse = !!job?.build_id && r.running?.build_id === job.build_id;
  const stored = job?.status === 'done' && job.kind === 'download' && !job.activated && job.build_id && !inUse;
  // A release installed but not run yet: this download, or one before.
  const waiting = stored ? { id: job.build_id, name: `Ares ${job.release}` }
    : state.newBuild ? { id: state.newBuild.id, name: state.newBuild.label || state.newBuild.name || state.newBuild.id } : null;
  box.innerHTML = `
    ${now}
    <div class="actions">
      ${offer}
      <span class="spacer"></span>
      ${running ? '<button type="button" class="ghost danger" id="release-cancel">Stop</button>' : '<button type="button" class="ghost" id="release-check">Check for updates</button>'}
    </div>
    ${releaseJobHtml(job, inUse)}
    ${waiting ? `<div class="actions"><span class="small">Installed, not in use yet: Ares restarts on it when you switch.</span><button type="button" id="release-switch">Switch to ${esc(waiting.name)}</button></div>` : ''}
    <details class="adv-only release-advanced">
      <summary class="muted small">Releases and where they come from</summary>
      <div class="form-grid">
        ${field('Repository', `<input id="release-repo" value="${esc(r.settings.repository)}" ${running ? 'disabled' : ''}>`, 'The GitHub repository whose releases Easy-Ares installs.', 'owner/name, such as prometheion/ares.')}
        ${field('Pre-releases', `<label class="check"><input id="release-pre" type="checkbox" ${r.settings.prereleases ? 'checked' : ''} ${running ? 'disabled' : ''}> Offer pre-releases too</label>`, 'Test versions Ares publishes before a release.')}
      </div>
      <div class="actions"><button type="button" class="small" id="release-save" ${running ? 'disabled' : ''}>Save</button></div>
      ${(r.releases || []).length ? `<ul class="revisions">${r.releases.map((rel) => `<li>
          <span><strong>${esc(rel.tag)}</strong> <span class="muted small">${esc(releaseDate(rel.published_at))}${rel.prerelease ? ' · pre-release' : ''}</span></span>
          <span>${installedTags.has(rel.tag) ? '<span class="tag rec">installed</span>' : `<button type="button" class="small" data-release-tag="${esc(rel.tag)}" ${running ? 'disabled' : ''}>Install</button>`}</span>
        </li>`).join('')}</ul>` : '<p class="muted small">Check for updates to list the releases.</p>'}
    </details>`;
  $('#release-install')?.addEventListener('click', () => startRelease('download'));
  $('#release-update')?.addEventListener('click', () => { releaseSwitchAfter = true; startRelease('download', { tag: newest.tag }); });
  $('#release-check')?.addEventListener('click', () => startRelease('check'));
  $('#release-cancel')?.addEventListener('click', async () => {
    try { await api('/_easy/api/v1/ares/releases/cancel', { method: 'POST' }); } catch (error) { toast(error.message, 'error'); }
    loadReleases();
  });
  $('#release-switch')?.addEventListener('click', () => switchBuild(waiting.id, waiting.name));
  $$('[data-release-tag]', box).forEach((b) => b.addEventListener('click', () => startRelease('download', { tag: b.dataset.releaseTag })));
  // The card sits inside the Settings form: Enter saves the repository, not
  // the whole form.
  $('#release-repo')?.addEventListener('keydown', (event) => {
    if (event.key !== 'Enter') return;
    event.preventDefault();
    $('#release-save')?.click();
  });
  $('#release-save')?.addEventListener('click', async () => {
    try {
      await api('/_easy/api/v1/ares/releases/settings', { method: 'PUT', body: { repository: $('#release-repo').value.trim(), prereleases: $('#release-pre').checked } });
      toast('Saved', 'success');
    } catch (error) { toast(error.message, 'error'); }
    loadReleases();
  });
  if (running) {
    releaseTimer = setTimeout(loadReleases, 1000);
  } else if (releaseSwitchAfter && job?.kind === 'download') {
    releaseSwitchAfter = false;
    if (job.status === 'done' && stored) switchBuild(job.build_id, `Ares ${job.release}`);
  }
}

// ---------------------------------------------------------------------------
// Setup wizard (/welcome): build Ares, find the models, set up the first
// one, tune it and start it. Every step uses the same admin API as the rest
// of the dashboard; the wizard only remembers where it is (localStorage), so
// a reload, or the desktop window closed and opened again, picks it up.

const WIZARD_KEY = 'easy-ares-wizard';
const WIZARD_SKIP_KEY = 'easy-ares-wizard-skipped';
// The wizard's flows: the first run, a new configuration and new settings
// for one that exists. Each is a list of steps.
const WIZARD_FLOWS = {
  first: { title: 'Setup', steps: [['ares', 'Ares'], ['models', 'Models'], ['setup', 'Set up'], ['tune', 'Tune and start']] },
  new: { title: 'New configuration', steps: [['models', 'Model'], ['setup', 'Set up'], ['tune', 'Tune and start']] },
  change: { title: 'Change settings', steps: [['setup', 'Settings'], ['tune', 'Tune and start']] },
};
const WIZARD_LOADS = 8;
// The benchmark prompt: about this many tokens, whatever the context.
const WIZARD_PROMPT_TOKENS = 32768;

const WIZARD_PRESETS = [
  { id: 'chat', name: 'Quick chat', context: 131072, parallel: 1, objective: 'speed', detail: '128K context · 1 request at a time', blurb: 'Fast replies for everyday chat.' },
  { id: 'agent', name: 'Agentic', context: 262144, parallel: 2, objective: 'speed', detail: '256K context · 2 requests at a time', blurb: 'Simple agents and coding tools that read long files.' },
  { id: 'power', name: 'Power user', context: 1048576, parallel: 4, objective: 'context', upTo: true, detail: 'Up to 1M context · 4 requests at a time', blurb: 'The longest context this machine holds, shared by four requests.' },
];

// The fourth choice: the user's own context, parallel requests and K/V
// format, asked for in every mode (docs/simple-mode.md §5).
const WIZARD_CUSTOM = { id: 'custom', name: 'Custom', detail: 'Your own settings', blurb: 'Choose the context length, parallel requests and the quantization of the K/V cache.' };

const WIZARD_GOALS = [
  ['speed', 'Fastest at this context'],
  ['context', 'Longest context that loads'],
  ['balanced', 'Balanced'],
];

// What the wizard keeps between visits.
const wiz = (() => {
  try {
    const saved = JSON.parse(localStorage.getItem(WIZARD_KEY) || 'null');
    if (saved && typeof saved === 'object') {
      // A goal that is gone since the form was filled in.
      if (saved.form && !WIZARD_GOALS.some(([id]) => id === saved.form.objective)) saved.form.objective = 'speed';
      return saved;
    }
  } catch { /* storage blocked or damaged: start over */ }
  return {};
})();
// What it reads from Easy-Ares again on each visit.
const wizLive = { source: null, scan: null, rec: null, fits: {}, estimate: null, job: null, timer: null, busy: false, seq: 0 };

function saveWizard() {
  try { localStorage.setItem(WIZARD_KEY, JSON.stringify(wiz)); } catch { /* not kept: fine */ }
}

function resetWizard() {
  for (const key of Object.keys(wiz)) delete wiz[key];
  saveWizard();
}

function wizardFlow() {
  return WIZARD_FLOWS[wiz.flow] ? wiz.flow : 'first';
}

function wizardSteps() {
  return WIZARD_FLOWS[wizardFlow()].steps;
}

// The page a flow lives on.
function wizardRoute() {
  const flow = wizardFlow();
  if (flow === 'new') return '/configs/new';
  if (flow === 'change' && wiz.target) return `/configs/${encodeURIComponent(wiz.target)}/setup`;
  return '/welcome';
}

function isWizardPage(page = state.page) {
  return page === '/welcome' || page === '/configs/new' || /^\/configs\/[^/]+\/setup$/.test(page);
}

function wizardRunning() {
  return !!(wiz.run && !['done', 'failed'].includes(wiz.run.phase));
}

function wizardEyebrow(step) {
  const steps = wizardSteps();
  const i = steps.findIndex(([id]) => id === step);
  return `Step ${i + 1} of ${steps.length}`;
}

// Starts a flow afresh, unless a run (tuning, an apply) is still going: that
// one is shown instead. The model folders are kept.
function startWizard(flow, configId = null) {
  if (wizardRunning()) {
    toast('A setup is still running; it is shown here.', 'info');
    navigate(wizardRoute());
    return;
  }
  const folders = wiz.folders;
  resetWizard();
  wizLive.rec = null;
  wizLive.job = null;
  wiz.folders = folders;
  wiz.flow = flow;
  if (flow === 'change') {
    const config = (state.configs || []).find((c) => c.id === configId);
    if (!config) { toast(`No configuration "${configId}".`, 'error'); return; }
    const model = (state.models || []).find((m) => samePath(m.path, config.model));
    const o = config.options || {};
    wiz.target = config.id;
    wiz.model = { path: config.model, name: model?.name || config.name, architecture: model?.architecture, quant: model?.quant, size_bytes: model?.size_bytes, context_length: model?.context_length, split_count: model?.split_count };
    // The settings the configuration has: everything else stays as it is.
    wiz.baseOptions = clone(o);
    // Its context, parallel requests and K/V format are the user's own.
    wiz.preset = WIZARD_CUSTOM.id;
    wiz.form = {
      id: config.id,
      name: config.name,
      context: Number(o.context) || '',
      parallel: Number(o.parallel) || 1,
      kv: o.kv || '',
      'max-tokens': o['max-tokens'] ?? '',
      reasoning: o.reasoning || '',
      // Custom keeps the context asked for, whatever it was tuned for before:
      // Auto does not show the goal.
      objective: 'speed',
    };
  }
  wiz.step = wizardSteps()[0][0];
  saveWizard();
  navigate(wizardRoute());
}

// Opens by itself on the first run: no configuration yet and not skipped,
// or a setup it started that has not finished.
function wizardShouldOpen() {
  if (wiz.run && !['done', 'failed'].includes(wiz.run.phase)) return true;
  if (readPref(WIZARD_SKIP_KEY) === 'true') return false;
  return !(state.configs || []).length && !state.bootstrap?.has_configs;
}

function wizardBuilt() {
  const job = wizLive.source?.job;
  return !!(state.bootstrap?.build_stored || (job?.kind === 'download' && job.status === 'done' && job.build_id));
}

function wizardBuilding() {
  const job = wizLive.source?.job;
  return job?.status === 'running' && job.kind === 'download';
}

function wizardStepIndex() {
  return Math.max(0, wizardSteps().findIndex(([id]) => id === wiz.step));
}

function wizardGo(step) {
  wiz.step = step;
  saveWizard();
  renderWizardPage();
}

// The page asked for a flow other than the one remembered: start it, unless
// a run is still going (then that run's page is shown).
function wizardMatchPage() {
  const page = state.page;
  const change = page.match(/^\/configs\/([^/]+)\/setup$/);
  const want = page === '/configs/new' ? 'new' : change ? 'change' : 'first';
  const target = change ? decodeURIComponent(change[1]) : null;
  // A finished setup whose configuration was deleted since has nothing to
  // show ("… is ready" for a configuration that is gone).
  const gone = wiz.run?.phase === 'done' && state.configs && !state.configs.some((c) => c.id === wiz.run.id);
  if (!gone && want === wizardFlow() && (want !== 'change' || wiz.target === target)) return true;
  if (wizardRunning()) {
    history.replaceState({}, '', wizardRoute());
    state.page = wizardRoute();
    return true;
  }
  if (want === 'first') {
    // What another flow left (its model, form and target), or a setup
    // finished before, is not this setup's: start it afresh, keeping the
    // model folders.
    const folders = wiz.folders;
    resetWizard();
    wizLive.rec = null;
    wizLive.job = null;
    wiz.folders = folders;
    wiz.flow = 'first';
    saveWizard();
    return true;
  }
  startWizard(want, target);
  return false;
}

function renderWizardPage() {
  setPageActions();
  if (!wizardMatchPage()) return;
  const flow = wizardFlow();
  if (!wiz.step || !wizardSteps().some(([id]) => id === wiz.step)) {
    wiz.step = flow === 'first' ? (wizardBuilt() ? 'models' : 'ares') : wizardSteps()[0][0];
  }
  const index = wizardStepIndex();
  const view = $('#view');
  const leave = flow === 'first' ? (state.configs?.length ? 'Close' : 'Skip setup') : 'Cancel';
  view.innerHTML = `
    <div class="wizard">
      <header class="wizard-head">
        <div class="wizard-brand"><img src="/_easy/static/logo.png" alt=""><span><strong>Easy-Ares</strong><small>${esc(WIZARD_FLOWS[flow].title)}</small></span></div>
        <ol class="wizard-steps">${wizardSteps().map(([id, label], i) => `
          <li class="${wizardStepDone(i, index) ? 'done' : i === index ? 'on' : ''}"><span class="wizard-dot">${wizardStepDone(i, index) ? '✓' : i + 1}</span>${esc(label)}</li>`).join('')}
        </ol>
        <button type="button" class="ghost small" id="wiz-skip">${leave}</button>
      </header>
      <div id="wiz-build-chip"></div>
      <section class="card wizard-body" id="wiz-body"></section>
    </div>`;
  $('#wiz-skip').addEventListener('click', () => {
    if (wizardRunning() && !confirm('Leave the setup? What runs now carries on; it is shown again when you come back.')) return;
    if (flow === 'first') {
      writePref(WIZARD_SKIP_KEY, 'true');
      navigate('/');
    } else {
      if (!wizardRunning()) resetWizard();
      navigate('/configs');
    }
  });
  renderWizardStep();
  wizardPoll();
}

function renderWizardStep() {
  const body = $('#wiz-body');
  if (!body) return;
  if (wiz.step === 'ares') wizardAresStep(body);
  else if (wiz.step === 'models') wizardModelsStep(body);
  else if (wiz.step === 'setup') wizardSetupStep(body);
  else wizardTuneStep(body);
  renderWizardChip();
}

// One timer for everything the wizard watches: the build, the tuning job and
// the apply. It stops when the page is left.
function wizardPoll() {
  clearTimeout(wizLive.timer);
  wizLive.timer = null;
  if (!isWizardPage()) return;
  const tick = async () => {
    if (!isWizardPage()) return;
    await refreshWizardSource();
    if (wiz.step === 'ares') {
      const body = $('#wiz-body');
      // Drawn again only when the build changes state, so a click is not
      // lost to a refresh; the progress box is updated in place.
      if (body && body.dataset.key !== wizardAresKey()) wizardAresStep(body);
      else if (body) updateWizardBuild(body);
    }
    // The build finished while the settings were open: check them against it.
    if (wiz.step === 'setup' && wizLive.rec && !wizLive.rec.built && wizardBuilt()) {
      const body = $('#wiz-body');
      if (body && !body.contains(document.activeElement)) wizardSetupStep(body);
    }
    renderWizardChip();
    if (wiz.step === 'tune') await wizardAdvance();
    const watching = wizardBuilding() || (wiz.run && !['done', 'failed'].includes(wiz.run.phase));
    if (isWizardPage()) wizLive.timer = setTimeout(tick, watching ? 1500 : 5000);
  };
  tick();
}

async function refreshWizardSource() {
  const was = wizardBuilding();
  try { wizLive.source = await api('/_easy/api/v1/ares/releases'); } catch { return; }
  if (was && !wizardBuilding()) {
    try { state.bootstrap = await fetch('/_easy/api/v1/bootstrap').then((r) => r.json()); } catch { /* next tick */ }
    updateSideStatus();
  }
}

// ---- Step 1: Ares ---------------------------------------------------------

// The download's progress, as the Settings card shows it.
function buildPercent(job) {
  return releasePercent(job);
}

function buildProgressText(job) {
  return releaseProgressText(job);
}

function elapsed(job) {
  const took = Math.max(0, (job.ended_at || Math.floor(Date.now() / 1000)) - job.started_at);
  return took >= 60 ? `${Math.floor(took / 60)} min ${took % 60} s` : `${took} s`;
}

function progressBar(percent, label) {
  return `<div class="progress" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${percent}" aria-label="${esc(label)}">
    <span style="width:${Math.max(0, Math.min(100, percent))}%"></span></div>`;
}

function wizardBuildHtml(job) {
  const percent = buildPercent(job);
  return `<div class="wizard-progress">
      <div class="wizard-progress-head"><strong>${esc(buildProgressText(job))}</strong><span class="muted small">${percent} % · ${esc(elapsed(job))}</span></div>
      ${progressBar(percent, 'Ares download')}
    </div>`;
}

function updateWizardBuild(body) {
  const job = wizLive.source?.job;
  const box = $('#wiz-build-box', body);
  if (!box || !job || job.status !== 'running') return;
  box.innerHTML = wizardBuildHtml(job);
}

function wizardAresStep(body) {
  const s = wizLive.source;
  if (!s) { body.innerHTML = '<p class="muted">Looking at Ares…</p>'; return; }
  body.dataset.key = wizardAresKey();
  const job = s.job?.kind === 'download' ? s.job : null;
  const running = job?.status === 'running';
  let state_;
  if (wizardBuilt() && !running) {
    state_ = `<div class="banner ok-banner"><strong>Ares is installed and ready.</strong>${s.running ? ` <span class="small">Release ${esc(s.running.tag)}</span>` : ''}</div>`;
  } else if (running) {
    state_ = `<div id="wiz-build-box">${wizardBuildHtml(job)}</div>
      <p class="muted small">You can carry on and choose your model while Ares downloads; the tuning starts once it is installed.</p>`;
  } else if (job?.status === 'failed') {
    state_ = `<div class="banner warn"><strong>The download failed.</strong> <span class="small">${esc(job.error || '')}</span></div>`;
  } else if (job?.status === 'cancelled') {
    state_ = '<p class="small">The download was stopped. Start it again when you are ready.</p>';
  } else {
    state_ = '';
  }
  body.innerHTML = `
    <p class="eyebrow">${wizardEyebrow('ares')}</p>
    <h2>First, Ares</h2>
    <p>Ares is the inference server that runs your models. Easy-Ares downloads the official release made for this machine
      (from <code>${esc(s.settings?.repository || '')}</code> on GitHub), checks it and keeps it in its own folder.</p>
    ${state_}
    <div class="actions wizard-actions">
      ${running ? '<button type="button" class="danger" id="wiz-build-cancel">Stop the download</button>' : ''}
      ${!running && !wizardBuilt() ? `<button type="button" class="primary" id="wiz-build">${job?.status === 'failed' ? 'Try again' : 'Download Ares'}</button>` : ''}
      <span class="spacer"></span>
      ${wizardBuilt() || running ? `<button type="button" class="${running ? '' : 'primary'}" id="wiz-next">${running ? 'Carry on while it downloads' : 'Next: your models'} →</button>` : ''}
    </div>`;
  $('#wiz-build')?.addEventListener('click', async () => {
    try {
      await api('/_easy/api/v1/ares/releases/download', { method: 'POST', body: {} });
    } catch (error) { toast(error.message, 'error'); }
    await refreshWizardSource();
    wizardAresStep(body);
    wizardPoll();
  });
  $('#wiz-build-cancel')?.addEventListener('click', async () => {
    try { await api('/_easy/api/v1/ares/releases/cancel', { method: 'POST' }); } catch (error) { toast(error.message, 'error'); }
    await refreshWizardSource();
    wizardAresStep(body);
  });
  $('#wiz-next')?.addEventListener('click', () => wizardGo('models'));
}

// A small line on the later steps while Ares downloads.
function renderWizardChip() {
  const chip = $('#wiz-build-chip');
  if (!chip) return;
  const job = wizLive.source?.job;
  if (wiz.step === 'ares' || !job || job.kind !== 'download' || !['running', 'failed'].includes(job.status)) {
    chip.innerHTML = '';
    return;
  }
  chip.innerHTML = job.status === 'running'
    ? `<div class="wizard-chip"><span>${esc(buildProgressText(job))}</span>${progressBar(buildPercent(job), 'Ares download')}<span class="muted small">${buildPercent(job)} %</span></div>`
    : `<div class="wizard-chip error-chip"><span>The Ares download failed.</span> ${wizardFlow() === 'first' ? '<button type="button" class="small" id="wiz-chip-ares">See why</button>' : '<a href="/settings" data-link>See Settings</a>'}</div>`;
  $('#wiz-chip-ares')?.addEventListener('click', () => wizardGo('ares'));
}

// ---- Step 2: model folders and the model ----------------------------------

function wizardFolders() {
  if (!Array.isArray(wiz.folders) || !wiz.folders.length) {
    wiz.folders = [...(state.settings?.models?.directories || ['~/models'])];
  }
  return wiz.folders;
}

function readWizardFolders() {
  const inputs = $$('[data-wiz-folder]');
  if (inputs.length) wiz.folders = inputs.map((input) => input.value.trim());
  saveWizard();
  return wiz.folders.filter(Boolean);
}

function modelFacts(m) {
  return [m.architecture, m.quant, humanBytes(m.size_bytes), m.context_length ? `trained for ${tokensLabel(m.context_length)}` : null, m.split_count > 1 ? `${m.split_count} files` : null]
    .filter(Boolean).map(esc).join(' · ');
}

function wizardModelsHtml() {
  const scan = wizLive.scan;
  if (!scan) return '';
  if (scan.error) return `<p class="error small">${esc(scan.error)}</p>`;
  const models = scan.models || [];
  const runs = models.filter((m) => m.kind === 'model' && m.ares_runs).sort((a, b) => a.name.localeCompare(b.name));
  const other = models.filter((m) => m.kind === 'model' && !m.ares_runs);
  const companions = models.filter((m) => m.kind !== 'model');
  const folders = (scan.folders || []).map((f) => `<li>${f.exists ? '' : '<span class="tag bad">not found</span> '}<code>${esc(f.path)}</code>
      <span class="muted small">${f.exists ? plural(f.models, 'model') + ' Ares runs' : 'there is no such folder'}</span></li>`).join('');
  if (!runs.length) {
    return `<ul class="wizard-folders-found">${folders}</ul>
      <div class="banner warn"><span><strong>No model Ares runs was found.</strong>
      ${other.length ? `Found ${plural(other.length, 'GGUF model')}, but Ares does not run ${other.length === 1 ? 'its architecture' : 'their architectures'} (${[...new Set(other.map((m) => m.architecture || 'unknown'))].map(esc).join(', ')}).` : 'Add the folder that holds your <code>.gguf</code> files.'}</span></div>`;
  }
  return `<ul class="wizard-folders-found">${folders}</ul>
    <div class="section-label"><h3>Models Ares runs</h3><span class="muted small">Choose the one to set up first</span></div>
    <div class="wizard-models" role="radiogroup" aria-label="Model">
      ${runs.map((m) => `<label class="wizard-model ${wiz.model?.path === m.path ? 'on' : ''}">
        <input type="radio" name="wiz-model" value="${esc(m.path)}" aria-label="${esc(`${m.name} ${m.quant || ''}`)}" ${wiz.model?.path === m.path ? 'checked' : ''}>
        <span><strong>${esc(m.name)}</strong><span class="muted small">${modelFacts(m)}</span><span class="muted small mono">${esc(m.path)}</span></span>
        <span class="tag rec">compatible</span>
      </label>`).join('')}
    </div>
    ${other.length ? `<details class="wizard-other"><summary class="muted small">${plural(other.length, 'model')} Ares does not run</summary>
      <ul class="revisions">${other.map((m) => `<li><span><strong>${esc(m.name)}</strong> <span class="muted small">${modelFacts(m)}</span></span><span class="tag bad">${esc(m.architecture || 'unknown')} not supported</span></li>`).join('')}</ul></details>` : ''}
    ${companions.length ? `<p class="muted small">Also found ${companions.length} drafter and image projector file${companions.length === 1 ? '' : 's'}; the setup adds the ones that help your model.</p>` : ''}`;
}

async function wizardScan() {
  const folders = readWizardFolders();
  const box = $('#wiz-models');
  if (!folders.length) { toast('Add a model folder first.', 'error'); return; }
  if (box) box.innerHTML = '<p class="muted">Scanning…</p>';
  try {
    wizLive.scan = await api('/_easy/api/v1/models/directories', { method: 'PUT', body: { directories: folders } });
    if (state.settings?.models) state.settings.models.directories = folders;
    state.models = wizLive.scan.models || [];
    // The chosen model is kept only while the scan still finds it.
    if (wiz.model && !state.models.some((m) => m.path === wiz.model.path && m.ares_runs)) {
      delete wiz.model;
      saveWizard();
    }
  } catch (error) {
    wizLive.scan = { error: error.message };
  }
  if (wiz.step === 'models') wizardModelsStep($('#wiz-body'));
}

function wizardModelsStep(body) {
  const folders = wizardFolders();
  body.innerHTML = `
    <p class="eyebrow">${wizardEyebrow('models')}</p>
    <h2>${wizardFlow() === 'first' ? 'Where are your models?' : 'Which model?'}</h2>
    <p>Easy-Ares looks for <code>.gguf</code> files in these folders and the folders inside them, and checks which ones Ares can run.</p>
    <div class="wizard-folder-list">
      ${folders.map((f, i) => `<div class="input-row wizard-folder">
        <input data-wiz-folder value="${esc(f)}" placeholder="~/models" aria-label="Model folder ${i + 1}">
        <button type="button" class="small" data-wiz-browse="${i}">Browse…</button>
        <button type="button" class="small ghost" data-wiz-remove="${i}" aria-label="Remove this folder" ${folders.length === 1 ? 'disabled' : ''}>Remove</button>
      </div>`).join('')}
    </div>
    <div class="actions">
      <button type="button" class="small ghost" id="wiz-add-folder">+ Add a folder</button>
      <button type="button" class="small primary" id="wiz-scan">Scan the folders</button>
    </div>
    <div id="wiz-models">${wizardModelsHtml()}</div>
    <div class="actions wizard-actions">
      ${wizardFlow() === 'first' ? '<button type="button" class="ghost" id="wiz-back">← Back</button>' : ''}
      <span class="spacer"></span>
      <button type="button" class="primary" id="wiz-next" ${wiz.model ? '' : 'disabled'}>${wiz.model ? `Next: set up ${esc(wiz.model.name)}` : 'Choose a model'} →</button>
    </div>`;
  $$('[data-wiz-folder]', body).forEach((input) => {
    input.addEventListener('change', readWizardFolders);
    input.addEventListener('keydown', (event) => { if (event.key === 'Enter') { event.preventDefault(); wizardScan(); } });
  });
  $$('[data-wiz-remove]', body).forEach((b) => b.addEventListener('click', () => {
    readWizardFolders();
    wiz.folders.splice(Number(b.dataset.wizRemove), 1);
    saveWizard();
    wizardModelsStep(body);
  }));
  $$('[data-wiz-browse]', body).forEach((b) => b.addEventListener('click', () => {
    const index = Number(b.dataset.wizBrowse);
    readWizardFolders();
    pickFolder(wiz.folders[index] || '', (path) => {
      wiz.folders[index] = path;
      saveWizard();
      wizardModelsStep(body);
      wizardScan();
    });
  }));
  $('#wiz-add-folder').addEventListener('click', () => {
    readWizardFolders();
    wiz.folders.push('');
    saveWizard();
    wizardModelsStep(body);
    $$('[data-wiz-folder]', body).at(-1)?.focus();
  });
  $('#wiz-scan').addEventListener('click', wizardScan);
  $$('input[name="wiz-model"]', body).forEach((radio) => radio.addEventListener('change', () => {
    const m = (wizLive.scan?.models || []).find((x) => x.path === radio.value);
    if (!m) return;
    wiz.model = { path: m.path, name: m.name, architecture: m.architecture, quant: m.quant, size_bytes: m.size_bytes, context_length: m.context_length, split_count: m.split_count };
    // A new model starts its settings afresh.
    delete wiz.form;
    delete wiz.preset;
    saveWizard();
    $$('.wizard-model', body).forEach((label) => label.classList.toggle('on', label.contains(radio)));
    const next = $('#wiz-next', body);
    next.disabled = false;
    next.textContent = `Next: set up ${m.name} →`;
  }));
  $('#wiz-back')?.addEventListener('click', () => wizardGo('ares'));
  $('#wiz-next').addEventListener('click', () => { if (wiz.model) wizardGo('setup'); });
  if (!wizLive.scan) wizardScan();
}

// A read-only folder picker over GET /fs/browse.
async function pickFolder(start, done) {
  const root = $('#modal-root');
  const show = async (path) => {
    let listing;
    try {
      listing = await api(`/_easy/api/v1/fs/browse${path ? `?path=${encodeURIComponent(path)}` : ''}`);
    } catch (error) {
      if (path) return show('');
      toast(error.status === 403 ? 'Folder browsing is turned off in Settings; type the folder instead.' : error.message, 'error');
      root.innerHTML = '';
      return;
    }
    const folders = (listing.entries || []).filter((e) => e.is_dir);
    const ggufs = (listing.entries || []).filter((e) => !e.is_dir && e.name.toLowerCase().endsWith('.gguf')).length;
    root.innerHTML = `<div class="modal-backdrop" id="folder-modal">
      <div class="modal wide-modal">
        <h2>Choose a model folder</h2>
        <div class="input-row"><code class="folder-path">${esc(listing.path)}</code></div>
        <ul class="folder-list">
          ${listing.parent ? `<li><button type="button" class="ghost small" data-folder="${esc(listing.parent)}">↑ Up</button></li>` : ''}
          ${folders.map((f) => `<li><button type="button" class="ghost small" data-folder="${esc(f.path)}">📁 ${esc(f.name)}</button></li>`).join('') || '<li class="muted small">No folders inside.</li>'}
        </ul>
        <p class="muted small">${ggufs ? `${plural(ggufs, 'GGUF file')} directly in this folder.` : 'Folders inside are scanned too, four levels deep.'}</p>
        <div class="actions">
          <button type="button" class="ghost" id="folder-cancel">Cancel</button>
          <button type="button" class="primary" id="folder-use">Use this folder</button>
        </div>
      </div></div>`;
    $$('[data-folder]', root).forEach((b) => b.addEventListener('click', () => show(b.dataset.folder)));
    $('#folder-cancel').addEventListener('click', () => { root.innerHTML = ''; });
    $('#folder-use').addEventListener('click', () => { root.innerHTML = ''; done(listing.path); });
  };
  show(start);
}

// ---- Step 3: the model's settings -----------------------------------------

function presetById(id) {
  return WIZARD_PRESETS.find((p) => p.id === id) || WIZARD_PRESETS[0];
}

function uniqueConfigId(stem) {
  const taken = new Set((state.configs || []).flatMap((c) => [c.id, ...(c.aliases || [])]));
  let id = stem || 'model';
  for (let k = 2; taken.has(id) || taken.has(`${id}-untuned`); k++) id = `${stem}-${k}`;
  return id;
}

// The context a preset asks for on this model: no more than it was trained
// for, and for "up to" presets no more than the estimate says fits.
function presetContext(preset) {
  const trained = wiz.model?.context_length || preset.context;
  let context = Math.min(preset.context, trained);
  const fit = wizLive.fits[preset.id];
  if (preset.upTo && fit?.max_fit) context = Math.min(context, fit.max_fit);
  return Math.max(4096, Math.floor(context / 1024) * 1024);
}

function applyPreset(id) {
  if (id === WIZARD_CUSTOM.id) {
    // Starts from what is on screen. Fastest keeps the context asked for;
    // the other goals look for another one.
    wiz.preset = id;
    wiz.form = { ...(wiz.form || {}), objective: 'speed' };
    saveWizard();
    return;
  }
  // A K/V format chosen under Custom does not stay behind on a preset, where
  // Auto does not show it.
  if (wiz.preset === WIZARD_CUSTOM.id && wiz.form) wiz.form.kv = wizardBaseOptions().kv || '';
  const preset = presetById(id);
  wiz.preset = preset.id;
  wiz.form = {
    ...(wiz.form || {}),
    context: presetContext(preset),
    parallel: preset.parallel,
    objective: preset.objective,
  };
  saveWizard();
}

function wizardBaseOptions() {
  // New settings for a configuration keep everything else it has.
  if (wizardFlow() === 'change' && wiz.baseOptions) return clone(wiz.baseOptions);
  return { ...(wizLive.rec?.options || {}), ...(wizLive.sampling || {}) };
}

// The configuration the form describes.
function wizardConfigBody(id, name, favorite) {
  const f = wiz.form || {};
  const options = wizardBaseOptions();
  options.context = Number(f.context);
  options.parallel = Number(f.parallel);
  for (const key of ['kv', 'max-tokens', 'reasoning']) {
    const value = f[key];
    if (value === undefined || value === '' || value === null) delete options[key];
    else options[key] = key === 'max-tokens' ? Number(value) : value;
  }
  return {
    id,
    name,
    model: wiz.model.path,
    favorite,
    aliases: [],
    load_on_startup: false,
    options,
    recommended: wizLive.rec?.keep || null,
    action: 'recommended',
  };
}

async function wizardEstimate(options) {
  return api('/_easy/api/v1/configs/estimate', { method: 'POST', body: { model: wiz.model.path, options, exclusive_vram: '' } });
}

// What an estimate says of a preset: whether it fits and the memory it takes.
function wizardFitFacts(e) {
  return { status: e.status, max_fit: e.context?.max_fit || null, headline: e.headline, memory: wizardMemory(e) };
}

// The memory a configuration takes: the VRAM Ares plans, and the RAM for the
// context and experts kept there. The prompt cache is left out of the RAM: it
// takes what is free and gives it back.
function wizardMemory(e) {
  const segments = (e.ram?.segments || []).filter((s) => s.key !== 'prompt_cache');
  return {
    vram: e.vram || null,
    ram: e.ram ? { ...e.ram, segments, used: segments.reduce((sum, s) => sum + s.bytes, 0) } : null,
  };
}

// Recommended runtime settings, the model's sampling template and whether
// each preset fits, read once per model.
async function loadWizardModel() {
  const seq = ++wizLive.seq;
  const model = wiz.model.path;
  const [rec, templates] = await Promise.all([
    api('/_easy/api/v1/configs/recommend', { method: 'POST', body: { model } }).catch((error) => ({ error: error.message, options: {} })),
    templatesFor(model),
  ]);
  if (seq !== wizLive.seq) return;
  // Made before Ares was built, it is made again afterwards: it checks
  // the options against the build.
  wizLive.rec = { ...rec, model, built: wizardBuilt() };
  wizLive.sampling = Object.fromEntries(templates[0]?.options || []);
  wizLive.fits = {};
  await Promise.all(WIZARD_PRESETS.map(async (preset) => {
    const options = { ...wizardBaseOptions(), context: Math.min(preset.context, wiz.model.context_length || preset.context), parallel: preset.parallel };
    try {
      wizLive.fits[preset.id] = wizardFitFacts(await wizardEstimate(options));
      // "Up to": the memory is that of the context the preset really gives.
      const context = presetContext(preset);
      if (context < options.context) {
        const { memory } = wizardFitFacts(await wizardEstimate({ ...options, context }));
        wizLive.fits[preset.id].memory = memory;
      }
    } catch {
      wizLive.fits[preset.id] = { status: 'unknown' };
    }
  }));
  if (seq !== wizLive.seq) return;
  if (!wiz.form) {
    const first = WIZARD_PRESETS.find((p) => wizLive.fits[p.id]?.status !== 'over') || WIZARD_PRESETS[0];
    applyPreset(first.id);
    const stem = slug(wiz.model.name) || 'model';
    // Several files of one model (quantizations) share its name.
    const twins = (state.models || []).filter((m) => m.kind === 'model' && m.name === wiz.model.name).length > 1;
    const name = twins && wiz.model.quant ? `${wiz.model.name} ${wiz.model.quant}` : wiz.model.name;
    wiz.form = { ...wiz.form, id: uniqueConfigId(slug(name) || stem), name, kv: wizLive.rec.options?.kv || '' };
    saveWizard();
  } else if (wizardFlow() === 'change' && !(Number(wiz.form.context) >= 4096)) {
    // A configuration saved without a context (through the API or MCP): the
    // one recommended for this machine, else the first preset that fits.
    // Auto hides the field, so it must not start empty.
    const recommended = Number(wizLive.rec?.options?.context);
    const first = WIZARD_PRESETS.find((p) => wizLive.fits[p.id]?.status !== 'over') || WIZARD_PRESETS[0];
    wiz.form.context = recommended >= 4096 ? recommended : presetContext(first);
    saveWizard();
  }
}

function presetFitHtml(preset) {
  const fit = wizLive.fits[preset.id];
  // Custom says what it takes once it is the one chosen.
  if (preset === WIZARD_CUSTOM && (!fit || wiz.preset !== preset.id)) return '';
  const trained = wiz.model?.context_length;
  const capped = trained && trained < preset.context;
  const notes = [];
  if (!fit) notes.push(['', 'Checking the fit…']);
  else if (preset.upTo && fit.max_fit) notes.push(['fits', `About ${tokensLabel(presetContext(preset))} fits here`]);
  else if (fit.status === 'over') notes.push(['over', 'Won’t fit on this machine']);
  else if (fit.status === 'tight') notes.push(['over-trained', 'Fits, with little to spare']);
  else if (fit.status === 'fits') notes.push(['fits', 'Fits on this machine']);
  if (capped && !preset.upTo) notes.push(['over-trained', `Model trained for ${tokensLabel(trained)}`]);
  const { vram, ram } = fit?.memory || {};
  const memory = [vram && `VRAM ${bytes(vram.used)}`, ram && `RAM ${bytes(ram.used)}`].filter(Boolean);
  return `<span class="tier-foot">${memory.map((line) => `<span class="small mono">${esc(line)}</span>`).join('')}
    ${notes.map(([cls, text]) => `<span class="tier-fit ${cls}">${esc(text)}</span>`).join('')}</span>`;
}

function wizardSelect(id, value, choices, defaultLabel) {
  return `<select id="${id}">${defaultLabel !== null ? `<option value="" ${!value ? 'selected' : ''}>${esc(defaultLabel)}</option>` : ''}
    ${choices.map(([v, label]) => `<option value="${esc(v)}" ${String(value) === String(v) ? 'selected' : ''}>${esc(label)}</option>`).join('')}</select>`;
}

function wizardSetupStep(body) {
  if (!wiz.model) { wizardGo('models'); return; }
  if (wizLive.rec?.model !== wiz.model.path || (!wizLive.rec.built && wizardBuilt())) {
    body.innerHTML = `<p class="eyebrow">${wizardEyebrow('setup')}</p><h2>${esc(wiz.model.name)}</h2><p class="muted">Working out what fits on this machine…</p>`;
    loadWizardModel().then(() => { if (wiz.step === 'setup') wizardSetupStep($('#wiz-body')); });
    return;
  }
  const presets = [...WIZARD_PRESETS, WIZARD_CUSTOM];
  if (!presets.some((p) => p.id === wiz.preset)) wiz.preset = WIZARD_CUSTOM.id;
  const f = wiz.form || {};
  // Custom asks for its three settings in every mode, Auto included.
  const custom = wiz.preset === WIZARD_CUSTOM.id;
  const own = custom ? '' : 'basic-up';
  const kvSpec = state.options.find((s) => s.key === 'kv');
  const reasoningSpec = state.options.find((s) => s.key === 'reasoning');
  const kvChoices = (kvSpec?.choices || ['f16', 'q8', 'q7', 'q6', 'q5', 'q4']).filter(Boolean).map((c) => [c, c === 'q8' ? 'q8 (recommended)' : c === 'f16' ? 'f16 (exact, twice the memory)' : `${c} (more context, less accurate)`]);
  const reasoningChoices = (reasoningSpec?.choices || ['on', 'off', 'auto']).filter(Boolean).map((c) => [c, c]);
  const built = wizardBuilt();
  const change = wizardFlow() === 'change';
  const building = wizardBuilding();
  body.innerHTML = `
    <p class="eyebrow">${wizardEyebrow('setup')}</p>
    <h2>${change ? `Change ${esc(f.name || wiz.model.name)}` : `Set up ${esc(wiz.model.name)}`}</h2>
    <p class="muted small">${modelFacts(wiz.model)}</p>
    ${wizLive.rec?.error ? `<div class="banner warn"><span>${esc(wizLive.rec.error)}</span></div>` : ''}
    <div class="section-label"><h3>How will you use it?</h3></div>
    <div class="tier-cards wizard-presets">
      ${presets.map((p) => `<button type="button" class="tier ${wiz.preset === p.id ? 'on' : ''}" data-preset="${p.id}" aria-pressed="${wiz.preset === p.id}">
        <strong>${esc(p.name)}</strong><span class="small">${esc(p.detail)}</span><span class="muted small">${esc(p.blurb)}</span><span class="tier-foot-slot">${presetFitHtml(p)}</span></button>`).join('')}
    </div>
    <div class="section-label wizard-fields-label ${own}"><h3>Settings</h3><span class="muted small">${custom ? 'Set these as you like; the memory they take is below.' : 'The preset fills these in; change anything you like.'}</span></div>
    <div class="form-grid" id="wiz-form">
      ${field('Name', `<input id="wiz-name" value="${esc(f.name || '')}">`, 'Shown in the dashboard.')}
      ${field('Model ID', `<input id="wiz-id" value="${esc(f.id || '')}" spellcheck="false"${change ? " readonly" : ""}>`, 'The name clients ask for in /v1/models.', 'Letters, digits, dots, dashes and underscores.', "basic-up")}
      ${specField('context', `<div class="input-row"><input id="wiz-context" type="number" min="4096" step="1024" value="${esc(f.context ?? '')}"><span class="muted small" id="wiz-context-label">${esc(tokensLabel(Number(f.context)))}</span></div>`, own)}
      ${specField('parallel', `<div class="stepper"><button type="button" data-wiz-step="-1" aria-label="Fewer parallel requests">−</button><input id="wiz-parallel" type="number" min="1" max="16" value="${esc(f.parallel ?? 1)}"><button type="button" data-wiz-step="1" aria-label="More parallel requests">+</button></div>`, own)}
      ${specField('kv', wizardSelect('wiz-kv', f.kv || '', kvChoices, `Default (${kvSpec?.default || 'q8'})`), own)}
      ${specField('max-tokens', `<input id="wiz-max-tokens" type="number" min="1" value="${esc(f['max-tokens'] ?? '')}" placeholder="${esc(state.options.find((s) => s.key === 'max-tokens')?.default || 'none')}">`, 'basic-up')}
      ${specField('reasoning', wizardSelect('wiz-reasoning', f.reasoning || '', reasoningChoices, `Default (${reasoningSpec?.default || 'auto'})`), 'basic-up')}
      ${field('Tuning goal', wizardSelect('wiz-objective', f.objective || 'speed', WIZARD_GOALS, null), 'What auto-tune looks for.', 'Fastest keeps your context and tries what makes replies quicker. Longest context finds the most context that loads, up to what the model was trained for. Balanced weighs writing speed most, then reading speed and context.', 'basic-up')}
    </div>
    <div id="wiz-fit" class="wizard-fit"></div>
    ${(wizLive.rec?.warnings || []).map((w) => `<p class="warnings">${esc(w)}</p>`).join('')}
    <p class="muted small">Auto-tune loads the model on Ares up to ${WIZARD_LOADS} times with settings near these, times its replies and ${change ? 'offers the best if it beats your settings: nothing changes until you choose it' : 'keeps the best as your configuration'}. Each load takes about a minute, so it usually takes a few minutes, up to about 15: mixture-of-experts models such as Flash-Next need 3 or 4 loads, larger dense models up to all ${WIZARD_LOADS}, and a model read from the disk for the first time loads slower. Sampling stays at ${Object.keys(wizLive.sampling || {}).length ? 'the model makers’ recommended settings' : 'the Ares defaults'}, and the context precision stays as you set it.</p>
    <div class="actions wizard-actions">
      ${change ? '' : '<button type="button" class="ghost" id="wiz-back">← Back</button>'}
      <span class="spacer"></span>
      ${!built && !building ? `<span class="error small">${wizardFlow() === 'first' ? 'Install Ares first (step 1).' : 'Ares is not installed yet: see Settings.'}</span>` : ''}
      ${change ? '' : `<button type="button" class="adv-only" id="wiz-editor" title="Save it as a draft, not applied, and open it in the editor with every setting.">Open in the editor</button>`}
      <button type="button" id="wiz-plain" ${built || building ? '' : 'disabled'}>${change ? 'Save and apply' : 'Set up without tuning'}</button>
      <button type="button" class="primary" id="wiz-tune" ${built || building ? '' : 'disabled'}>${change ? 'Auto-tune' : 'Auto-tune and set up'}${building ? ' (after the download)' : ''}</button>
    </div>`;
  const form = $('#wiz-form', body);
  const read = () => {
    const before = wiz.form || {};
    wiz.form = {
      ...wiz.form,
      name: $('#wiz-name').value.trim(),
      id: $('#wiz-id').value.trim(),
      context: Number($('#wiz-context').value) || '',
      parallel: Math.max(1, Number($('#wiz-parallel').value) || 1),
      kv: $('#wiz-kv').value,
      'max-tokens': $('#wiz-max-tokens').value.trim(),
      reasoning: $('#wiz-reasoning').value,
      objective: $('#wiz-objective').value,
    };
    // A context or parallel count of its own is no longer the preset. Only
    // an edit makes it so: what a preset fits can change between visits.
    const preset = presetById(wiz.preset);
    const edited = wiz.form.context !== before.context || wiz.form.parallel !== before.parallel;
    if (wiz.preset !== WIZARD_CUSTOM.id && edited && (wiz.form.context !== presetContext(preset) || wiz.form.parallel !== preset.parallel)) {
      wiz.preset = WIZARD_CUSTOM.id;
      $$('[data-preset]', body).forEach((b) => {
        b.classList.toggle('on', b.dataset.preset === wiz.preset);
        b.setAttribute('aria-pressed', b.dataset.preset === wiz.preset);
      });
      // The preset's own goal goes with it: Custom keeps the context asked
      // for. A goal the user chose stays.
      if (wiz.form.objective === preset.objective) {
        wiz.form.objective = 'speed';
        $('#wiz-objective').value = 'speed';
      }
    }
    $('#wiz-context-label').textContent = tokensLabel(Number(wiz.form.context));
    saveWizard();
    wizardFit();
  };
  form.addEventListener('input', read);
  form.addEventListener('change', read);
  $$('[data-wiz-step]', body).forEach((b) => b.addEventListener('click', () => {
    const input = $('#wiz-parallel');
    input.value = Math.max(1, Math.min(16, (Number(input.value) || 1) + Number(b.dataset.wizStep)));
    read();
  }));
  $$('[data-preset]', body).forEach((b) => b.addEventListener('click', () => {
    applyPreset(b.dataset.preset);
    wizardSetupStep(body);
  }));
  $('#wiz-back')?.addEventListener('click', () => wizardGo('models'));
  $('#wiz-editor')?.addEventListener('click', wizardOpenInEditor);
  $('#wiz-tune').addEventListener('click', () => wizardStart(true));
  $('#wiz-plain').addEventListener('click', () => wizardStart(false));
  wizardFit();
}

let wizFitTimer = null;
let wizFitSeq = 0;

// One memory of the fit under the form: what is taken of the budget, as a bar
// with each part named; `width` is the bar's, in pixels.
function wizardPoolHtml(name, pool, width) {
  if (!pool) return '';
  return `<div class="mem-pool">
    <div class="mem-pool-head"><strong>${name}</strong><span class="mono">about ${esc(bytes(pool.used))}${pool.budget ? ` of ${esc(bytes(pool.budget))}` : ''}</span></div>
    ${pool.segments?.length ? memoryBar(pool) + memoryCallouts(pool, width) : ''}</div>`;
}

// The memory bars of the last estimate, laid out for the room they have:
// again when the window changes size.
function drawWizardPools() {
  const box = $('#wiz-fit .wizard-pools');
  const { vram, ram } = wizLive.pools || {};
  if (!box) return;
  box.innerHTML = `${vram ? '<div></div>' : ''}${ram ? '<div></div>' : ''}`;
  const width = box.firstElementChild?.clientWidth || 0;
  box.innerHTML = wizardPoolHtml('VRAM', vram, width) + wizardPoolHtml('RAM', ram, width);
}
window.addEventListener('resize', drawWizardPools);

function wizardFit() {
  clearTimeout(wizFitTimer);
  // An answer to earlier settings must not replace a later one.
  const seq = ++wizFitSeq;
  wizFitTimer = setTimeout(async () => {
    const box = $('#wiz-fit');
    if (!box || !wiz.model) return;
    const options = wizardConfigBody('x', 'x', false).options;
    if (!options.context) { box.innerHTML = ''; return; }
    try {
      const e = await wizardEstimate(options);
      if (seq !== wizFitSeq || !$('#wiz-fit')) return;
      const facts = wizardFitFacts(e);
      box.innerHTML = `<span class="tier-fit ${e.status === 'over' ? 'over' : e.status === 'tight' ? 'over-trained' : 'fits'}">${esc(e.headline || '')}</span>
        <div class="wizard-pools"></div>
        ${facts.memory.ram ? '<p class="muted small">Estimates. RAM leaves out the prompt cache, which uses what is free and gives it back when other programs need it.</p>' : ''}`;
      wizLive.pools = facts.memory;
      drawWizardPools();
      wizLive.fits[WIZARD_CUSTOM.id] = facts;
      const slot = $('[data-preset="custom"] .tier-foot-slot');
      if (slot) slot.innerHTML = presetFitHtml(WIZARD_CUSTOM);
    } catch (error) {
      if (seq !== wizFitSeq) return;
      box.innerHTML = `<p class="muted small">${esc(error.message)}</p>`;
    }
  }, 250);
}

function wizardFormError() {
  const f = wiz.form || {};
  if (!f.name) return 'Give the configuration a name.';
  if (!/^[A-Za-z0-9._-]+$/.test(f.id || '')) return 'The model ID may hold only letters, digits, dots, dashes and underscores.';
  if (!(Number(f.context) >= 4096)) return 'The context length is at least 4096 tokens.';
  if (!(Number(f.parallel) >= 1)) return 'Parallel requests is at least 1.';
  if (f['max-tokens'] && !(Number(f['max-tokens']) >= 1)) return 'The default reply limit is at least 1, or empty.';
  const taken = (state.configs || []).find((c) => c.id === f.id || (c.aliases || []).includes(f.id));
  if (taken && taken.id !== wiz.target && !(wiz.created || []).includes(taken.id)) return `A configuration named "${f.id}" exists already; choose another model ID.`;
  return null;
}

function wizardStart(tune) {
  const problem = wizardFormError();
  if (problem) { toast(problem, 'error'); return; }
  const change = wizardFlow() === 'change';
  // New settings for a configuration are tuned on the configuration itself.
  const baseId = tune && !change ? `${wiz.form.id}-untuned` : tune ? wiz.form.id : null;
  wiz.run = { tune, change, phase: 'waiting', id: wiz.form.id, baseId, started: Date.now() };
  wizardGo('tune');
}

// Advanced: the configuration saved as a draft (not applied, not a favorite)
// and opened in the editor, where every setting is shown.
async function wizardOpenInEditor() {
  const problem = wizardFormError();
  if (problem) { toast(problem, 'error'); return; }
  try {
    await api('/_easy/api/v1/configs', { method: 'POST', body: wizardConfigBody(wiz.form.id, wiz.form.name, false) });
  } catch (error) { toast(error.message, 'error'); return; }
  const id = wiz.form.id;
  const folders = wiz.folders;
  resetWizard();
  wiz.folders = folders;
  saveWizard();
  await loadConfigs().catch(() => {});
  state.selectedModel = '';
  state.selectedConfig = id;
  state.configDraft = null;
  state.configIsNew = false;
  navigate('/configs');
}

// ---- Step 4: tune, save and start -----------------------------------------

const WIZARD_PHASES = {
  waiting: 'Waiting for the Ares download to finish',
  creating: 'Saving the configuration',
  tuning: 'Tuning: loading the model and timing replies',
  saving: 'Keeping the best settings',
  choosing: 'Tuning finished',
  applying: 'Starting Ares with your model',
};

function wizardTuneStep(body) {
  const run = wiz.run;
  if (!run) { wizardGo(wiz.model ? 'setup' : 'models'); return; }
  // Drawn again only when something shown changed.
  const job_ = wizLive.job;
  const key = JSON.stringify([run.phase, job_?.stage, (job_?.candidates || []).map((c) => [c.status, c.decode_tps]), wizardBuilding() ? buildPercent(wizLive.source.job) : null]);
  if (body.dataset.key === key) return;
  body.dataset.key = key;
  if (run.phase === 'done') { body.innerHTML = wizardDoneHtml(); bindWizardDone(body); return; }
  if (run.phase === 'failed') { body.innerHTML = wizardFailedHtml(); bindWizardFailed(body); return; }
  if (run.phase === 'choosing') { body.innerHTML = wizardChoiceHtml(); bindWizardChoice(); return; }
  const job = wizLive.job;
  const order = ['waiting', 'creating', 'tuning', 'saving', 'applying'];
  const at = order.indexOf(run.phase);
  let percent;
  if (run.phase === 'tuning' && job) {
    const done = (job.candidates || []).filter((c) => ['done', 'failed', 'cancelled', 'stopped', 'skipped'].includes(c.status)).length;
    percent = 8 + Math.round(80 * Math.min(1, done / WIZARD_LOADS));
  } else {
    percent = [3, 6, 8, 90, 95][at] ?? 0;
  }
  if (!run.tune && run.phase === 'applying') percent = 60;
  const rows = (job?.candidates || []).map((c) => `<li>
      <span><strong>#${c.n}</strong> ${esc(candidateLabel(c))}${c.purpose ? `<br><span class="muted small">${esc(c.purpose)}</span>` : ''}</span>
      <span class="small">${c.status === 'done' ? `<span class="status loaded">loaded</span> ${c.decode_tps ? `${c.decode_tps.toFixed(1)} tok/s` : ''}` : c.status === 'failed' ? '<span class="status failed">did not load</span>' : `<span class="status loading">${esc(c.status)}</span>`}</span>
    </li>`).join('');
  body.innerHTML = `
    <p class="eyebrow">${wizardEyebrow('tune')}</p>
    <h2>${run.tune ? 'Tuning' : 'Setting up'} ${esc(wiz.form?.name || run.id)}</h2>
    <div class="wizard-progress">
      <div class="wizard-progress-head"><strong>${esc(WIZARD_PHASES[run.phase] || run.phase)}</strong><span class="muted small">${percent} %</span></div>
      ${progressBar(percent, 'Setup')}
      ${run.phase === 'tuning' && job?.stage ? `<p class="muted small">${esc(job.stage)}</p>` : ''}
      ${run.phase === 'waiting' && wizardBuilding() ? `<p class="muted small">${esc(buildProgressText(wizLive.source.job))}, ${buildPercent(wizLive.source.job)} %</p>` : ''}
    </div>
    ${rows ? `<ul class="revisions wizard-candidates">${rows}</ul>` : ''}
    ${run.tune ? '<p class="muted small">Each load takes a minute or two. Ares serves nothing else while this runs.</p>' : ''}
    <div class="actions wizard-actions">
      <span class="spacer"></span>
      ${run.phase === 'tuning' ? '<button type="button" class="danger" id="wiz-cancel">Stop tuning</button>' : ''}
      ${run.phase === 'waiting' ? '<button type="button" class="ghost" id="wiz-cancel-wait">Back to the settings</button>' : ''}
    </div>`;
  $('#wiz-cancel')?.addEventListener('click', async () => {
    if (!confirm('Stop tuning? The loads measured so far are kept, and the best of them is used.')) return;
    try { await api(`/_easy/api/v1/tuning/jobs/${encodeURIComponent(run.jobId)}/cancel`, { method: 'POST', body: {} }); } catch (error) { toast(error.message, 'error'); }
  });
  $('#wiz-cancel-wait')?.addEventListener('click', () => { delete wiz.run; wizardGo('setup'); });
}

// New settings for a configuration, tuned: the best result against the
// settings as saved. Tuning never writes a configuration by itself, so the
// user picks (docs/auto-tune.md §2).
function wizardChoiceHtml() {
  const run = wiz.run;
  const job = wizLive.job || {};
  const candidates = job.candidates || [];
  const winner = candidates.find((c) => c.n === job.winner);
  const baseline = candidates.find((c) => c.n === 1);
  const yours = baseline?.status === 'done' && baseline.decode_tps ? `${baseline.decode_tps.toFixed(1)} tok/s` : 'did not load';
  return `
    <p class="eyebrow">${wizardEyebrow('tune')}</p>
    <h2>Tuning ${esc(wiz.form?.name || run.id)} finished</h2>
    <div class="banner ok-banner"><span><strong>Best:</strong> ${esc(winner ? candidateLabel(winner) : '')}${winner?.decode_tps ? `, ${winner.decode_tps.toFixed(1)} tok/s` : ''}. Your settings: ${esc(yours)}.</span></div>
    ${run.verdict ? `<p class="muted small">${esc(run.verdict)}</p>` : ''}
    <p class="small">Use these settings writes them into ${esc(wiz.form?.name || run.id)}; Undo in its history puts yours back. Keep mine starts Ares with your settings as saved.</p>
    <div class="actions wizard-actions">
      <span class="spacer"></span>
      <button type="button" id="wiz-keep">Keep mine</button>
      <button type="button" class="primary" id="wiz-use">Use these settings</button>
    </div>`;
}

function bindWizardChoice() {
  const run = wiz.run;
  const go = () => { run.phase = 'applying'; saveWizard(); wizardAdvance(); };
  $('#wiz-keep')?.addEventListener('click', go);
  $('#wiz-use')?.addEventListener('click', async () => {
    const job = wizLive.job || {};
    const margin = retuneMargin(job, (job.candidates || []).find((c) => c.n === job.winner));
    try {
      await api(`/_easy/api/v1/tuning/jobs/${encodeURIComponent(run.jobId)}/use`, { method: 'POST', body: { candidate: job.winner, context_margin: margin } });
    } catch (error) { toast(error.message, 'error'); return; }
    run.used = true;
    go();
  });
}

function wizardFail(message, detail = '') {
  wiz.run.phase = 'failed';
  wiz.run.error = message;
  wiz.run.detail = detail;
  saveWizard();
}

function wizardFailedHtml() {
  const run = wiz.run;
  const job = wizLive.job;
  const errors = (job?.candidates || []).filter((c) => c.error).slice(-3);
  return `
    <p class="eyebrow">${wizardEyebrow('tune')}</p>
    <h2>The setup did not finish</h2>
    <div class="banner warn"><span><strong>${esc(run.error || 'Something went wrong.')}</strong>${run.detail ? `<br><span class="small">${esc(run.detail)}</span>` : ''}</span></div>
    ${errors.length ? `<ul class="revisions">${errors.map((c) => `<li><span><strong>#${c.n}</strong> ${esc(candidateLabel(c))}</span><span class="small error">${esc(c.error)}</span></li>`).join('')}</ul>` : ''}
    <p class="small">A shorter context, fewer parallel requests or a lower context precision leaves more room. The <a href="/logs" data-link>logs</a> have Ares' own messages.</p>
    <div class="actions wizard-actions">
      <button type="button" class="ghost" id="wiz-retry-settings">← Change the settings</button>
      <span class="spacer"></span>
      ${run.tune ? '<button type="button" id="wiz-retry-plain">Set up without tuning</button>' : ''}
      <button type="button" class="primary" id="wiz-retry">Try again</button>
    </div>`;
}

function bindWizardFailed() {
  const again = (tune) => {
    const { id, change } = wiz.run;
    const baseId = tune && !change ? `${id}-untuned` : tune ? id : null;
    wiz.run = { tune, change, phase: 'waiting', id, baseId, started: Date.now() };
    wizLive.job = null;
    saveWizard();
    renderWizardStep();
    wizardPoll();
  };
  $('#wiz-retry-settings')?.addEventListener('click', () => { delete wiz.run; wizardGo('setup'); });
  $('#wiz-retry-plain')?.addEventListener('click', () => again(false));
  $('#wiz-retry')?.addEventListener('click', () => again(wiz.run.tune));
}

function wizardDoneHtml() {
  const run = wiz.run;
  const base = `${location.origin}/v1`;
  const key = state.settings?.server?.api_key_set;
  const curl = `curl ${base}/chat/completions \\\n  -H "Content-Type: application/json" \\\n${key ? '  -H "Authorization: Bearer YOUR_API_KEY" \\\n' : ''}  -d '{"model": "${run.id}", "messages": [{"role": "user", "content": "Hello!"}]}'`;
  return `
    <p class="eyebrow">All set</p>
    <h2>${esc(wiz.form?.name || run.id)} is ready</h2>
    <div class="banner ok-banner"><span>${run.tune && run.verdict ? `<strong>Tuned:</strong> ${esc(run.verdict)}` : 'Ares is running your model.'}</span></div>
    <div class="form-grid">
      ${field('API address', `<code class="copyable">${esc(base)}</code>`, 'OpenAI- and Anthropic-compatible.')}
      ${field('Model', `<code class="copyable">${esc(run.id)}</code>`, 'Listed in /v1/models.')}
    </div>
    <p class="small">Try it from a terminal:</p>
    <pre class="preview">${esc(curl)}</pre>
    ${key ? '<p class="muted small">This Easy-Ares asks for an API key; it is under Settings.</p>' : ''}
    <div class="actions wizard-actions">
      ${wizardFlow() === 'first' ? '<button type="button" class="ghost" id="wiz-another">Set up another model</button>' : ''}
      <span class="spacer"></span>
      <button type="button" class="primary" id="wiz-finish">${wizardFlow() === 'first' ? 'Open the dashboard' : 'Done'}</button>
    </div>`;
}

function bindWizardDone() {
  $('#wiz-finish')?.addEventListener('click', () => {
    const first = wizardFlow() === 'first';
    if (first) writePref(WIZARD_SKIP_KEY, 'true');
    const folders = wiz.folders;
    resetWizard();
    wiz.folders = folders;
    saveWizard();
    navigate(first ? '/' : '/configs');
  });
  $('#wiz-another')?.addEventListener('click', () => {
    const folders = wiz.folders;
    resetWizard();
    wiz.folders = folders;
    wizLive.rec = null;
    wizardGo('models');
  });
}

// Moves the run one phase on. Each phase can be repeated after a reload:
// what was made already is found and not made twice.
async function wizardAdvance() {
  const run = wiz.run;
  if (!run || wizLive.busy || ['done', 'failed'].includes(run.phase)) {
    if (wiz.step === 'tune' && run?.phase === 'tuning') renderWizardStep();
    return;
  }
  wizLive.busy = true;
  const before = run.phase;
  try {
    if (run.phase === 'waiting') {
      if (wizardBuilt()) run.phase = 'creating';
      else if (!wizardBuilding()) wizardFail('Ares is not installed yet.', wizardFlow() === 'first' ? 'Download it in step 1, then try again.' : 'Install it in Settings, then try again.');
    } else if (run.phase === 'creating') {
      await loadConfigs();
      // After a reload, or made before the build: the recommendation again.
      if (wizLive.rec?.model !== wiz.model.path || !wizLive.rec.built) await loadWizardModel();
      const has = (id) => (state.configs || []).some((c) => c.id === id);
      wiz.created = wiz.created || [];
      const make = async (id, name, favorite) => {
        const body = wizardConfigBody(id, name, favorite);
        if (has(id) && wiz.created.includes(id)) {
          await api(`/_easy/api/v1/configs/${encodeURIComponent(id)}`, { method: 'PUT', body });
        } else {
          await api('/_easy/api/v1/configs', { method: 'POST', body });
          wiz.created.push(id);
        }
        saveWizard();
      };
      if (run.change) {
        // The user's new settings, saved as a revision of the configuration.
        const config = (state.configs || []).find((c) => c.id === run.id);
        if (!config) throw new Error(`The configuration "${run.id}" is gone.`);
        if (!run.saved) {
          const options = wizardConfigBody(run.id, wiz.form.name, config.favorite).options;
          await api(`/_easy/api/v1/configs/${encodeURIComponent(run.id)}`, { method: 'PUT', body: { ...config, name: wiz.form.name, options, action: 'edit' } });
          run.saved = true;
          saveWizard();
        }
      }
      if (run.tune) {
        if (!run.change) await make(run.baseId, `${wiz.form.name} (before tuning)`, false);
        const fill = Math.max(0.01, Math.min(0.25, WIZARD_PROMPT_TOKENS / (Number(wiz.form.context) || WIZARD_PROMPT_TOKENS)));
        const { job_id: jobId } = await api('/_easy/api/v1/tuning/jobs', {
          method: 'POST',
          body: {
            base_config_id: run.baseId,
            search: true,
            objective: wiz.form.objective || 'speed',
            max_loads: WIZARD_LOADS,
            repeats: 1,
            benchmark: true,
            fill,
            runs: 'cold_warm',
            allow_downtime: true,
          },
        });
        run.jobId = jobId;
        run.phase = 'tuning';
      } else {
        if (!run.change) await make(run.id, wiz.form.name, true);
        run.phase = 'applying';
      }
    } else if (run.phase === 'tuning') {
      const job = await api(`/_easy/api/v1/tuning/jobs/${encodeURIComponent(run.jobId)}`);
      wizLive.job = job;
      if (job.status !== 'running') {
        const winner = (job.candidates || []).find((c) => c.n === job.winner);
        if (job.winner && run.change) {
          run.verdict = job.verdict || '';
          // Candidate options are what differs from the saved settings:
          // none means the user's settings were already the best.
          if (Object.keys(winner?.options || {}).length) run.phase = 'choosing';
          else { run.verdict = 'Your settings were already the best.'; run.phase = 'applying'; }
        } else if (job.winner) {
          run.verdict = job.verdict || '';
          run.margin = tunedMargin(job);
          run.phase = 'saving';
        } else {
          wizardFail(job.status === 'cancelled' ? 'Tuning was stopped before anything loaded.' : 'None of the settings tried loaded.', job.error || '');
        }
      }
    } else if (run.phase === 'saving') {
      await loadConfigs();
      if (!(state.configs || []).some((c) => c.id === run.id)) {
        await api(`/_easy/api/v1/tuning/jobs/${encodeURIComponent(run.jobId)}/configs`, {
          method: 'POST',
          body: { id: run.id, name: wiz.form.name, context_margin: run.margin ?? (wiz.form.objective === 'context' ? 5 : 0) },
        });
        wiz.created = [...(wiz.created || []), run.id];
      }
      await api(`/_easy/api/v1/configs/${encodeURIComponent(run.id)}/favorite`, { method: 'PUT', body: { favorite: true } });
      run.phase = 'applying';
    } else if (run.phase === 'applying') {
      if (!run.operation) {
        const { operation_id: operation } = await api('/_easy/api/v1/apply', { method: 'POST', body: { config_id: run.id } });
        run.operation = operation;
      } else {
        const op = await api(`/_easy/api/v1/operations/${encodeURIComponent(run.operation)}`);
        if (op.status === 'done') {
          run.phase = 'done';
          await loadConfigs().catch(() => {});
          refreshAll();
        } else if (op.status === 'failed') {
          wizardFail('Ares did not start with the new configuration; the previous state was put back.', op.error || '');
        }
      }
    }
  } catch (error) {
    if (error.status === 404 && run.phase === 'applying') delete run.operation;
    else wizardFail(error.message);
  } finally {
    saveWizard();
    wizLive.busy = false;
  }
  if (wiz.step === 'tune') renderWizardStep();
  if (run.phase !== before && !['done', 'failed'].includes(run.phase)) setTimeout(wizardAdvance, 0);
}

// What step 1 shows depends on: the build job and its state, whether a build
// is stored, and the tools found.
function wizardAresKey() {
  const s = wizLive.source;
  const job = s?.job;
  return `${job?.id}|${job?.kind}|${job?.status}|${wizardBuilt()}|${s?.running?.tag}`;
}

// A step is ticked once passed, and the first only once Ares is built.
function wizardStepDone(i, index) {
  return i < index && (i > 0 || wizardBuilt());
}

// ---------------------------------------------------------------------------
// Auto-tune again: the editor's button. A tuning search of the saved
// configuration; its result can go into the same configuration ("Use these
// settings", a saved revision Undo reverses) or become a new one.

// The goal a configuration was last tuned for, from the label it keeps.
const GOAL_BY_LABEL = { balanced: 'balanced', 'longest context': 'context', fastest: 'speed' };

// Jobs started from this button in this tab: their results are offered
// here; older jobs stay in the Test loads card.
const retune = { jobs: new Set(), dismissed: new Set(), used: new Map() };

function retuneFill(config) {
  const context = Number(config.options?.context) || 0;
  return context ? Math.max(0.01, Math.min(0.25, WIZARD_PROMPT_TOKENS / context)) : 0.1;
}

function retuneConfig() {
  const config = state.configDraft;
  if (!config?.id || state.configIsNew) return;
  if ($('#dirty-note')?.textContent === 'You have unsaved changes.') {
    toast('Save your changes first: auto-tune measures the saved configuration.', 'error');
    return;
  }
  if (state.tuningJob?.status === 'running') {
    toast(`A tuning job of "${state.tuningJob.base_config_id}" is running; wait for it or cancel it.`, 'error');
    return;
  }
  const last = GOAL_BY_LABEL[config.tuned?.objective] || 'balanced';
  const root = $('#modal-root');
  root.innerHTML = `<div class="modal-backdrop" id="retune-modal">
    <div class="modal">
      <h2>Auto-tune "${esc(config.name || config.id)}" again</h2>
      <p class="small">Easy-Ares loads the saved configuration on Ares up to ${WIZARD_LOADS} times with settings near it and times its replies. Each load takes about a minute. <strong>Ares stops serving while this runs</strong> (clients get "503, try again") and is put back afterwards.</p>
      ${field('Goal', wizardSelect('retune-goal', last, WIZARD_GOALS, null), config.tuned ? `Last tuned for: ${config.tuned.objective}.` : 'What the best settings are best at.', 'Fastest keeps the context and tries what makes replies quicker. Longest context finds the most context that loads. Balanced weighs writing speed most, then reading speed and context.')}
      <p class="muted small">Nothing changes until you choose what to do with the result. Sampling and the context precision stay as they are.</p>
      <div class="actions">
        <button type="button" class="ghost" id="retune-cancel">Cancel</button>
        <button type="button" class="primary" id="retune-start">Start</button>
      </div>
    </div></div>`;
  $('#retune-cancel').addEventListener('click', () => { root.innerHTML = ''; });
  $('#retune-start').addEventListener('click', async () => {
    const objective = $('#retune-goal').value;
    root.innerHTML = '';
    try {
      const { job_id: job } = await api('/_easy/api/v1/tuning/jobs', {
        method: 'POST',
        body: {
          base_config_id: config.id,
          search: true,
          objective,
          max_loads: WIZARD_LOADS,
          repeats: 1,
          benchmark: true,
          fill: retuneFill(config),
          runs: 'cold_warm',
          allow_downtime: true,
        },
      });
      retune.jobs.add(job);
      state.tuningJob = { id: job, status: 'running', stage: 'starting', base_config_id: config.id, objective, search: true, candidates: [] };
      renderRetune();
      renderTuning();
      updateSideStatus();
    } catch (error) { toast(error.message, 'error'); }
  });
}

function retuneMargin(job, winner) {
  return winner?.options && 'context' in winner.options ? tunedMargin(job) : 0;
}

function renderRetune() {
  const box = $('#retune-box');
  if (!box) return;
  const job = state.tuningJob;
  const id = state.configDraft?.id;
  const ours = job && job.base_config_id === id && (job.status === 'running' || retune.jobs.has(job.id)) && !retune.dismissed.has(job.id);
  if (!ours) { box.innerHTML = ''; return; }
  const candidates = job.candidates || [];
  const ended = candidates.filter((c) => ['done', 'failed', 'cancelled', 'stopped', 'skipped'].includes(c.status)).length;
  const goal = Object.fromEntries(WIZARD_GOALS)[job.objective] || job.objective;
  if (job.status === 'running') {
    const percent = Math.round(100 * Math.min(1, ended / WIZARD_LOADS));
    box.innerHTML = `<div class="retune-panel">
      <div class="wizard-progress-head"><strong>Auto-tuning: ${esc(goal)}</strong><span class="muted small">${esc(job.stage || 'starting')}</span></div>
      ${progressBar(percent, 'Auto-tune')}
      <ul class="revisions wizard-candidates">${candidates.map((c) => `<li><span><strong>#${c.n}</strong> ${esc(candidateLabel(c))}</span>
        <span class="small">${c.status === 'done' ? `<span class="status loaded">loaded</span> ${c.decode_tps ? `${c.decode_tps.toFixed(1)} tok/s` : ''}` : c.status === 'failed' ? '<span class="status failed">did not load</span>' : `<span class="status loading">${esc(c.status)}</span>`}</span></li>`).join('')}</ul>
      <div class="actions"><span class="muted small">Ares is not serving until this ends.</span><span class="spacer"></span><button type="button" class="small ghost danger" id="retune-stop">Stop</button></div>
    </div>`;
    $('#retune-stop').addEventListener('click', cancelTuning);
    return;
  }
  const winner = candidates.find((c) => c.n === job.winner);
  const baseline = candidates.find((c) => c.n === 1);
  const used = retune.used.get(job.id);
  let body;
  if (!winner) {
    body = `<p class="error small">${esc(job.error || (job.status === 'cancelled' ? 'Stopped before anything loaded.' : 'None of the settings tried loaded.'))}</p>`;
  } else if (used) {
    body = `<p class="small"><strong>Saved.</strong> ${esc(used)} uses the tuned settings as a draft; Ares keeps the applied version until you apply.</p>
      <div class="actions"><span class="spacer"></span><button type="button" class="small ghost" id="retune-undo">Undo</button><button type="button" class="small primary" id="retune-apply">Apply &amp; restart</button></div>`;
  } else if (!Object.keys(winner.options || {}).length) {
    body = `<p class="small"><strong>Your saved settings are still the best</strong> of ${plural(ended, 'load')}${winner.decode_tps ? `: ${winner.decode_tps.toFixed(1)} tok/s` : ''}. Nothing to change.</p>`;
  } else {
    const gain = baseline?.decode_tps && winner.decode_tps ? ` (yours as saved: ${baseline.decode_tps.toFixed(1)} tok/s${baseline.status !== 'done' ? ', did not load' : ''})` : baseline && baseline.status !== 'done' ? ' (yours as saved did not load)' : '';
    body = `<p class="small"><strong>Best:</strong> #${winner.n}, ${esc(candidateLabel(winner))}${winner.decode_tps ? `, ${winner.decode_tps.toFixed(1)} tok/s` : ''}${esc(gain)}.</p>
      ${job.verdict ? `<p class="muted small">${esc(job.verdict)}</p>` : ''}
      ${retuneMargin(job, winner) ? '<p class="muted small">5 % of the context is left free, so it still loads, and keeps its drafter, on a day the desktop takes more VRAM.</p>' : ''}
      <div class="actions"><span class="spacer"></span>
        <button type="button" class="small" id="retune-new" title="Keep this configuration as it is and make a new one with the tuned settings.">Keep as a new configuration</button>
        <button type="button" class="small primary" id="retune-use" title="Write the tuned settings into this configuration as a saved draft; Undo puts the previous one back.">Use these settings</button>
      </div>`;
  }
  box.innerHTML = `<div class="retune-panel">
    <div class="wizard-progress-head"><strong>Auto-tune ${esc(job.status === 'done' ? 'finished' : job.status)}: ${esc(goal)}</strong>
      <button type="button" class="small ghost" id="retune-dismiss" aria-label="Close">Close</button></div>
    ${body}
  </div>`;
  $('#retune-dismiss').addEventListener('click', () => { retune.dismissed.add(job.id); renderRetune(); });
  $('#retune-use')?.addEventListener('click', () => useRetune(job, winner));
  $('#retune-new')?.addEventListener('click', () => keepRetune(job, winner));
  $('#retune-undo')?.addEventListener('click', async () => {
    await undoLastSave(job.base_config_id);
    retune.used.delete(job.id);
    renderRetune();
  });
  $('#retune-apply')?.addEventListener('click', () => { retune.dismissed.add(job.id); renderRetune(); applyConfig(job.base_config_id); });
}

async function useRetune(job, winner) {
  try {
    const updated = await api(`/_easy/api/v1/tuning/jobs/${encodeURIComponent(job.id)}/use`, {
      method: 'POST',
      body: { candidate: winner.n, context_margin: retuneMargin(job, winner) },
    });
    retune.used.set(job.id, updated.name || updated.id);
    await afterConfigChange(updated, 'Tuned settings saved. Apply & restart makes Ares use them.');
  } catch (error) { toast(error.message, 'error'); }
}

async function keepRetune(job, winner) {
  try {
    const config = await api(`/_easy/api/v1/tuning/jobs/${encodeURIComponent(job.id)}/configs`, {
      method: 'POST',
      body: { candidate: winner.n, context_margin: retuneMargin(job, winner) },
    });
    retune.dismissed.add(job.id);
    toast(`Made "${config.id}" with the tuned settings. It is not a favorite or applied yet.`, 'success');
    await loadConfigs();
    renderConfigs();
  } catch (error) { toast(error.message, 'error'); }
}
