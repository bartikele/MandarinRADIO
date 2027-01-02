// MandarinSDR Frontend — Apple/Google Minimalist WebSDR, Native iOS Mobile App, Auth Gate & RF Distance Map
(() => {
  'use strict';

  const ico = (id, cls = '') => `<svg class="ico ${cls}"><use href="#${id}"/></svg>`;

  const MIN_FREQ_HZ = 50;
  const MAX_FREQ_HZ = 6_000_000_000;

  const state = {
    ws: null,
    wsReconnectTimer: null,
    clientId: 0,
    activeView: 'sdr',
    centerFreqHz: 100_000_000,
    sampleRate: 2_048_000,
    tuneFreqHz: 100_000_000,
    mode: 'wfm',
    iptvLocalMode: false,
    iptvSavedAudioActive: false,
    lowCutHz: -110000,
    highCutHz: 110000,
    modes: [],
    presets: [],
    favoriteBands: [],
    activeBandId: '',
    decoders: [],
    ctcssTones: [],
    dcsCodes: [],
    toneMode: 'off',
    ctcssHz: 88.5,
    dcsCode: 23,
    dcsInverted: false,
    detectedTone: { ctcss_hz: null, dcs_code: null, dcs_inverted: false, dcs_label: null },
    dabChannels: [],
    ism433Sensors: [],
    advancedOpen: localStorage.getItem('mandarinsdr_adv_mode') === '1',
    advCatalog: { categories: [], features: [], custom_modes: [] },
    advCodecs: [],
    advSelectedCat: '__all__',
    advActiveFeatureId: null,
    advParamsByFeature: {},
    advFrames: [],
    config: null,
    hardware: null,
    rtltcpServer: null,
    authToken: localStorage.getItem('mandarinsdr_token') || '',
    user: null,
    rds: null,
    lastRdsLogoKey: '',
    fmStations: [],
    dabEnsembles: {},
    dabScanList: [],
    activeDabChannel: null,
    lastAutoProbedDabCh: null,
    // Map state
    mapQth: { lat: null, lon: null, name: 'MandarinSDR QTH', grid: null },
    mapStations: [],
    mapFilter: 'all',
    mapVerifiedOnly: false,
    mapShowRfLines: true,
    mapShowLabels: true,
    mapTileStyle: localStorage.getItem('rs_map_tile_style') || 'dark',
    mapTileLayer: null,
    mapHighlightCall: null,
    mapMarkersByCall: {},
    sstvImages: [],
    sstvActiveId: null,
    sstvLoaded: false,
    mapPickMode: false,
    leafletMap: null,
    leafletLayer: null,
    // Live text decoder window state
    tdAutoScroll: true,
    tdStreamText: '',
    tdItems: [],
    tdLastMode: '',
    // Waterfall & audio
    stepHz: 1000,
    zoom: 1.0,
    viewCenterOffsetHz: 0,
    wfMinDb: -98,
    wfMaxDb: -25,
    colormapName: 'turbo',
    colormap: new Uint8Array(256 * 3),
    lastSpectrum: null,
    lastFftMinDb: -115,
    lastFftMaxDb: -5,
    showSpecBookmarks: localStorage.getItem('rs_spec_bookmarks') !== '0',
    netTier: 'high',
    netMode: 'auto', // 'auto' | 'high' | 'medium' | 'low'
    netRttMs: 0,
    netEmaRttMs: 0,
    netSlowStreak: 0,
    netLastChangeTs: 0,
    lastPingSentTs: 0,
    activeRecordingCh: null,
    wfFrameCount: 0,
    wfFps: 0,
    lastWfDrawTs: 0,
    lastRulerKey: '',
    slowLinkMinFrameMs: (() => {
      const conn = navigator.connection || navigator.mozConnection || navigator.webkitConnection;
      if (!conn) return 0;
      if (conn.saveData || conn.effectiveType === 'slow-2g' || conn.effectiveType === '2g') return 120;
      if (conn.effectiveType === '3g') return 66;
      return 0;
    })(),
    wizardShownOnce: false,
    cpuHist: [],
    ramHist: [],
    audioCtx: null,
    audioNode: null,
    audioMode: null, // 'worklet' | 'script'
    scriptBuf: null,
    scriptRead: 0,
    scriptWrite: 0,
    scriptAvail: 0,
    scriptStarted: false,
    scriptPhase: 0,
    audioActive: false,
    dragging: false,
    dragStartX: 0,
    dragStartCenterFreq: 0,
    dragMoved: false,
    pinchStartDist: 0,
    pinchStartZoom: 1.0,
    lastTuneSendMs: 0,
  };

  const $ = (id) => document.getElementById(id);
  const specCanvas = $('spectrum-canvas');
  const rulerCanvas = $('ruler-canvas');
  const wfCanvas = $('waterfall-canvas');
  const specCtx = specCanvas.getContext('2d');
  const rulerCtx = rulerCanvas.getContext('2d');
  const wfCtx = wfCanvas.getContext('2d', { alpha: false });
  const canvasStack = $('canvas-stack');
  const monCanvas = $('mon-history-canvas');
  const monCtx = monCanvas.getContext('2d');

  // ---- Auth Helpers & Authorized Fetch ----
  function authHeaders(json = true) {
    const h = {};
    if (json) h['Content-Type'] = 'application/json';
    if (state.authToken) h['X-Auth-Token'] = state.authToken;
    return h;
  }

  async function apiFetch(url, opts = {}) {
    const merged = {
      credentials: 'same-origin',
      ...opts,
      headers: { ...authHeaders(!!opts.body), ...(opts.headers || {}) },
    };
    const resp = await fetch(url, merged);
    if (resp.status === 401 && !url.startsWith('/api/auth/')) {
      showAuthGate('Sesja wygasła. Zaloguj się ponownie.');
    }
    return resp;
  }

  const authIntroStartedAt = performance.now();
  let authIntroTimer = null;

  const oobe = {
    step: 1,
    pollTimer: null,
    provTimer: null,
    usbIndex: 0,
    lat: null,
    lon: null,
    map: null,
    marker: null,
    pendingUser: null,
  };

  function currentCopyrightYear() {
    return new Date().getFullYear();
  }

  function syncCopyrightYearUi() {
    const yr = String(currentCopyrightYear());
    document.querySelectorAll('.rs-copy-year').forEach((el) => {
      el.textContent = yr;
    });
  }
  syncCopyrightYearUi();

  function setFooterVersion(version) {
    if (!version) return;
    state.appVersion = String(version).trim().replace(/^[vV]/, '');
    const yr = currentCopyrightYear();
    const el = $('rs-footer-ver');
    if (el) {
      el.innerHTML = `RadioServer V${escapeHtml(state.appVersion)} - by Mandarin<sup>&copy;</sup> <span class="rs-copy-year">${yr}</span>`;
    }
    const sideVer = $('set-sidebar-ver');
    if (sideVer) {
      sideVer.textContent = `v${state.appVersion}`;
    }
    const updVer = $('upd-cur-ver');
    if (updVer) {
      updVer.textContent = `v${state.appVersion}`;
    }
  }

  function setAuthStage(stageName) {
    const gate = $('auth-gate');
    if (!gate) return;
    gate.classList.remove('hidden', 'auth-gate-leaving', 'auth-stage-splash', 'auth-stage-login', 'auth-stage-oobe', 'auth-stage-provision');
    gate.classList.add('auth-stage-' + stageName);
    if ($('auth-card')) $('auth-card').setAttribute('aria-hidden', stageName !== 'login' ? 'true' : 'false');
    if ($('oobe-card')) $('oobe-card').setAttribute('aria-hidden', stageName !== 'oobe' ? 'true' : 'false');
    if ($('provision-screen')) $('provision-screen').setAttribute('aria-hidden', stageName !== 'provision' ? 'true' : 'false');
  }

  function stopOobeTimers() {
    if (oobe.pollTimer) { clearInterval(oobe.pollTimer); oobe.pollTimer = null; }
    if (oobe.provTimer) { clearInterval(oobe.provTimer); oobe.provTimer = null; }
  }

  function latLonToMaidenheadJs(lat, lon) {
    const adjLon = lon + 180;
    const adjLat = lat + 90;
    const A = 'A'.charCodeAt(0);
    const a = 'a'.charCodeAt(0);
    const f1 = String.fromCharCode(A + Math.min(17, Math.max(0, Math.floor(adjLon / 20))));
    const f2 = String.fromCharCode(A + Math.min(17, Math.max(0, Math.floor(adjLat / 10))));
    const s1 = Math.min(9, Math.max(0, Math.floor((adjLon % 20) / 2)));
    const s2 = Math.min(9, Math.max(0, Math.floor(adjLat % 10)));
    const sub1 = String.fromCharCode(a + Math.min(23, Math.max(0, Math.floor(((adjLon % 2) / 2) * 24))));
    const sub2 = String.fromCharCode(a + Math.min(23, Math.max(0, Math.floor((adjLat % 1) * 24))));
    return `${f1}${f2}${s1}${s2}${sub1}${sub2}`;
  }

  function updateOobeCoordsDisplay(lat, lon) {
    oobe.lat = lat;
    oobe.lon = lon;
    const grid = latLonToMaidenheadJs(lat, lon);
    const pill = $('oobe-coords-pill');
    if (pill) {
      pill.innerHTML = `<svg class="ico"><use href="#i-pin"/></svg> ${lat.toFixed(4)}°, ${lon.toFixed(4)}° • QTH ${grid}`;
    }
    if ($('oobe-map-msg')) $('oobe-map-msg').textContent = '';
  }

  function placeOobeMarker(lat, lon, pan = false) {
    updateOobeCoordsDisplay(lat, lon);
    if (!oobe.map || !window.L) return;
    if (!oobe.marker) {
      oobe.marker = L.circleMarker([lat, lon], {
        radius: 9,
        color: '#ffb800',
        weight: 3,
        fillColor: '#ff8c00',
        fillOpacity: 0.9,
      }).addTo(oobe.map);
    } else {
      oobe.marker.setLatLng([lat, lon]);
    }
    if (pan) oobe.map.setView([lat, lon], Math.max(oobe.map.getZoom(), 10));
  }

  let leafletLoadPromise = null;
  function ensureLeafletLoaded() {
    if (window.L) return Promise.resolve(true);
    if (leafletLoadPromise) return leafletLoadPromise;
    leafletLoadPromise = new Promise((resolve) => {
      if (!document.querySelector('link[data-leaflet-css]')) {
        const link = document.createElement('link');
        link.rel = 'stylesheet';
        link.href = 'https://unpkg.com/leaflet@1.9.4/dist/leaflet.css';
        link.crossOrigin = '';
        link.setAttribute('data-leaflet-css', '1');
        document.head.appendChild(link);
      }
      const script = document.createElement('script');
      script.src = 'https://unpkg.com/leaflet@1.9.4/dist/leaflet.js';
      script.crossOrigin = '';
      script.async = true;
      script.onload = () => resolve(!!window.L);
      script.onerror = () => resolve(false);
      document.head.appendChild(script);
    });
    return leafletLoadPromise;
  }

  function ensureOobeMapInit() {
    const box = $('oobe-map');
    if (!box) return;
    if (!window.L) {
      ensureLeafletLoaded().then((ok) => { if (ok) ensureOobeMapInit(); });
      return;
    }
    if (!oobe.map) {
      const map = L.map(box, { zoomControl: true, attributionControl: true }).setView([52.069, 19.480], 6);
      map.getContainer().classList.add('osm-dark-tiles');
      L.tileLayer('https://tile.openstreetmap.org/{z}/{x}/{y}.png', {
        maxZoom: 19,
        attribution: '&copy; <a href="https://www.openstreetmap.org/copyright" target="_blank" rel="noopener">OpenStreetMap</a>',
      }).addTo(map);
      map.on('click', (e) => placeOobeMarker(e.latlng.lat, e.latlng.lng, false));
      oobe.map = map;
      if (oobe.lat != null && oobe.lon != null) placeOobeMarker(oobe.lat, oobe.lon, true);
    }
    setTimeout(() => { if (oobe.map) oobe.map.invalidateSize(); }, 180);
  }

  async function pollOobeDevicesOnce() {
    try {
      const res = await fetch('/api/oobe/devices', { credentials: 'same-origin' }).then((r) => r.json());
      if (!res || !res.ok) return;
      const searching = $('oobe-dev-searching');
      const found = $('oobe-dev-found');
      if (res.detected) {
        const first = Array.isArray(res.devices) && res.devices.length ? res.devices[0] : null;
        oobe.usbIndex = first ? first.index : 0;
        const modelTag = first && first.detected_model === 'v4' ? ' (Blog V4)' : first && first.detected_model === 'v3' ? ' (Blog V3)' : '';
        const name = first
          ? `${first.manufacturer || ''} ${first.name || 'RTL-SDR'}${modelTag}`.trim()
          : (res.hw_name || 'RTL-SDR USB');
        const detail = first
          ? `USB #${first.index} • SN: ${first.serial || '—'} • Gotowe do konfiguracji`
          : 'Odbiornik podłączony i gotowy do konfiguracji';
        if ($('oobe-dev-name')) $('oobe-dev-name').textContent = name;
        if ($('oobe-dev-detail')) $('oobe-dev-detail').textContent = detail;
        if (searching) searching.classList.add('hidden');
        if (found) found.classList.remove('hidden');
      } else {
        if (searching) searching.classList.remove('hidden');
        if (found) found.classList.add('hidden');
      }
    } catch (_) { }
  }

  function goToOobeStep(step) {
    oobe.step = step;
    for (const s of [1, 2, 3, 4]) {
      const pane = $('oobe-step-' + s);
      if (pane) pane.classList.toggle('hidden', s !== step);
      const dot = document.querySelector(`.oobe-step-dot[data-step="${s}"]`);
      if (dot) {
        dot.classList.toggle('active', s === step);
        dot.classList.toggle('done', s < step);
      }
    }
    if (step === 1) {
      pollOobeDevicesOnce();
      if (!oobe.pollTimer) {
        oobe.pollTimer = setInterval(pollOobeDevicesOnce, 1600);
      }
    } else {
      if (oobe.pollTimer) { clearInterval(oobe.pollTimer); oobe.pollTimer = null; }
    }
    if (step === 2) {
      if ($('oobe-admin-msg')) $('oobe-admin-msg').textContent = '';
      if (window.matchMedia && !window.matchMedia('(pointer: coarse)').matches) {
        setTimeout(() => { const u = $('oobe-admin-user'); if (u) u.focus(); }, 180);
      }
    } else if (step === 3) {
      if ($('oobe-user-msg')) $('oobe-user-msg').textContent = '';
      if (window.matchMedia && !window.matchMedia('(pointer: coarse)').matches) {
        setTimeout(() => { const u = $('oobe-first-user'); if (u) u.focus(); }, 180);
      }
    } else if (step === 4) {
      ensureOobeMapInit();
    }
  }

  function showOobeWizard(withIntro = false) {
    state.user = null;
    stopOobeTimers();
    if (authIntroTimer) { clearTimeout(authIntroTimer); authIntroTimer = null; }
    document.body.classList.add('locked-auth');
    $('app-shell').classList.add('hidden');

    const reducedMotion = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (withIntro && !reducedMotion) {
      setAuthStage('splash');
      const elapsed = performance.now() - authIntroStartedAt;
      const waitMs = Math.max(0, 1380 - elapsed);
      authIntroTimer = setTimeout(() => {
        authIntroTimer = null;
        setAuthStage('oobe');
        goToOobeStep(1);
      }, waitMs);
    } else {
      setAuthStage('oobe');
      goToOobeStep(1);
    }
  }

  function applyProvisionStatusUi(st) {
    if (!st) return;
    if ($('prov-step-msg') && st.message) $('prov-step-msg').textContent = st.message;
    if ($('prov-progress-fill')) $('prov-progress-fill').style.width = `${Math.max(8, Math.min(100, st.progress_pct || 0))}%`;
  }

  function showProvisionScreen(initialUser = null) {
    stopOobeTimers();
    if (authIntroTimer) { clearTimeout(authIntroTimer); authIntroTimer = null; }
    if (initialUser) oobe.pendingUser = initialUser;
    document.body.classList.add('locked-auth');
    $('app-shell').classList.add('hidden');
    setAuthStage('provision');

    const pollProv = async () => {
      try {
        const st = await fetch('/api/oobe/provision-status', { credentials: 'same-origin' }).then((r) => r.json());
        applyProvisionStatusUi(st);
        if (st && st.done) {
          if (oobe.provTimer) { clearInterval(oobe.provTimer); oobe.provTimer = null; }
          setTimeout(async () => {
            let user = oobe.pendingUser;
            if (!user) {
              try {
                const me = await fetch('/api/auth/me', {
                  credentials: 'same-origin',
                  headers: authHeaders(false),
                }).then((r) => r.json());
                if (me && me.user) user = me.user;
              } catch (_) { }
            }
            if (user) {
              unlockAppShell(user);
            } else {
              revealLoginCard('');
            }
          }, 650);
        }
      } catch (_) { }
    };
    pollProv();
    oobe.provTimer = setInterval(pollProv, 650);
  }

  function revealLoginCard(message = '') {
    stopOobeTimers();
    setAuthStage('login');
    if ($('gate-msg')) $('gate-msg').textContent = message;
    if (window.matchMedia && !window.matchMedia('(pointer: coarse)').matches) {
      setTimeout(() => {
        const u = $('gate-user');
        if (u && !u.value) u.focus();
      }, 260);
    }
  }

  function triggerLoginShake() {
    const card = $('auth-card');
    if (!card) return;
    card.classList.remove('rs-shake');
    void card.offsetWidth;
    card.classList.add('rs-shake');
  }

  function showAuthGate(message = '', opts = {}) {
    state.user = null;
    stopOobeTimers();
    if (state.ws) {
      try { state.ws.close(); } catch (_) { }
      state.ws = null;
    }
    if (state.wsReconnectTimer) {
      clearTimeout(state.wsReconnectTimer);
      state.wsReconnectTimer = null;
    }
    if (authIntroTimer) {
      clearTimeout(authIntroTimer);
      authIntroTimer = null;
    }
    document.body.classList.add('locked-auth');
    $('app-shell').classList.add('hidden');

    const reducedMotion = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (opts.withIntro && !reducedMotion) {
      setAuthStage('splash');
      const elapsed = performance.now() - authIntroStartedAt;
      const waitMs = Math.max(0, 1380 - elapsed);
      authIntroTimer = setTimeout(() => {
        authIntroTimer = null;
        revealLoginCard(message);
      }, waitMs);
    } else {
      revealLoginCard(message);
    }
  }

  async function loadSavedBroadcastLists() {
    try {
      const fm = await apiFetch('/api/scan/fm').then((r) => r.json());
      if (fm && Array.isArray(fm.stations) && fm.stations.length) {
        renderFmScanList(fm.stations);
        const named = fm.stations.filter((s) => s.rds_ps).length;
        if ($('fm-scan-status')) $('fm-scan-status').textContent = `Wczytano ${fm.stations.length} zapisanych stacji FM (${named} z nazwą).`;
      }
    } catch (_) { }
    try {
      const dab = await apiFetch('/api/scan/dab').then((r) => r.json());
      if (dab && Array.isArray(dab.ensembles) && dab.ensembles.length) {
        for (const e of dab.ensembles) {
          state.dabEnsembles[e.channel] = e;
        }
        renderDabScanList(dab.ensembles);
        const totalSvcs = dab.ensembles.reduce((acc, e) => acc + ((e.services && e.services.length) || 0), 0);
        if ($('dab-scan-status')) $('dab-scan-status').textContent = `Wczytano ${dab.ensembles.length} zapisanych kanałów DAB/DAB+ (${totalSvcs} stacji).`;
      }
    } catch (_) { }
  }

  function unlockAppShell(user) {
    stopOobeTimers();
    if (authIntroTimer) {
      clearTimeout(authIntroTimer);
      authIntroTimer = null;
    }
    const gate = $('auth-gate');
    const finishUnlock = () => {
      document.body.classList.remove('locked-auth');
      gate.classList.add('hidden');
      gate.classList.remove('auth-gate-leaving');
      $('app-shell').classList.remove('hidden');
      applyAuthUi(user);
      requestAnimationFrame(resizeCanvases);
      if (!state.ws || state.ws.readyState > 1) {
        connectWs();
      }
      loadSavedBroadcastLists();
      setTimeout(() => maybeShowWhatsNew(user), 360);
    };
    const reducedMotion = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    if (!gate.classList.contains('hidden') && !reducedMotion) {
      gate.classList.add('auth-gate-leaving');
      setTimeout(finishUnlock, 280);
    } else {
      finishUnlock();
    }
  }

  async function checkSession() {
    try {
      const res = await fetch('/api/auth/me', {
        credentials: 'same-origin',
        headers: authHeaders(false),
      }).then((r) => r.json());
      if (res && res.version) {
        setFooterVersion(res.version);
      }
      if (res && res.provisioning && res.provisioning.running) {
        applyProvisionStatusUi(res.provisioning);
        showProvisionScreen(res.user || null);
      } else if (res && res.setup_completed === false) {
        showOobeWizard(true);
      } else if (res && res.user) {
        unlockAppShell(res.user);
      } else {
        showAuthGate('', { withIntro: true });
      }
    } catch (_) {
      showAuthGate('Błąd połączenia z serwerem.', { withIntro: true });
    }
  }

  // ---- Navigation (Desktop Tabs + Mobile Bottom Bar + UniFi Right-Sidebar Settings) ----
  state.activeSettingsPane = 'my-channels';
  state.activeGroupId = '__fav__';
  state.presetsCatalog = [];
  state.userGroups = [];
  state.recordingsData = null;
  state.replayActiveSeg = null;
  state.dmrHotspot = null;
  state.adminDabSubs = [];
  state.adminFeedback = [];
  state.ntp = null;
  state.ntpClientDeltaMs = 0;
  state.nxdnScramblerKey = 0;
  state.p25Trunking = false;
  state.p25TgFilter = 0;
  state.admUsersCache = [];
  state.admPermCatalog = [];
  state.admPermEditingUser = null;
  state.admPermDraft = {};

  const PANE_PERM_MAP = {
    'my-channels': 'tab_my_channels',
    display: 'tab_display',
    recording: 'tab_recording',
    account: 'tab_account',
    presets: 'tab_presets',
    'iptv-admin': 'tab_iptv_admin',
    'dmr-hotspot': 'tab_dmr_hotspot',
    users: 'tab_users',
    feedback: 'tab_feedback',
    receiver: 'tab_receiver',
    fft: 'tab_fft',
    opmode: 'tab_opmode',
    resources: 'tab_resources',
    manage: 'tab_manage',
  };

  const ADMIN_PANES_ORDER = ['presets', 'iptv-admin', 'dmr-hotspot', 'users', 'feedback', 'receiver', 'fft', 'opmode', 'resources', 'manage'];
  const USER_PANES_ORDER = ['my-channels', 'display', 'recording', 'account'];

  function hasPerm(permKey) {
    const u = state.user;
    if (!u) return false;
    if (u.effective_permissions && typeof u.effective_permissions[permKey] === 'boolean') {
      return u.effective_permissions[permKey];
    }
    const isAdmin = u.role === 'admin';
    if (isAdmin) return true;
    return [
      'tab_my_channels', 'tab_display', 'tab_recording', 'tab_account',
      'feat_tuner', 'feat_advanced_mode', 'feat_iptv', 'feat_map',
      'feat_recording', 'feat_scanner', 'feat_fm_dab_scan', 'feat_sstv_clear', 'feat_feedback',
    ].includes(permKey);
  }

  function hasPanePerm(paneName) {
    const key = PANE_PERM_MAP[paneName];
    return key ? hasPerm(key) : true;
  }

  function firstAllowedSettingsPane() {
    for (const p of [...USER_PANES_ORDER, ...ADMIN_PANES_ORDER]) {
      if (hasPanePerm(p)) return p;
    }
    return 'account';
  }

  const SETTINGS_MOB_PANE_META = [
    { pane: 'my-channels', label: 'Moje grupy i kanały', icon: 'i-star', group: 'user' },
    { pane: 'display', label: 'Spektrogram i Widok', icon: 'i-sliders', group: 'user' },
    { pane: 'recording', label: 'Nagrywanie', icon: 'i-disc', group: 'user' },
    { pane: 'account', label: 'Konto', icon: 'i-user', group: 'user' },
    { pane: 'presets', label: 'Predefiniowane kanały', icon: 'i-layers', group: 'admin' },
    { pane: 'iptv-admin', label: 'Kanały IPTV', icon: 'i-radio', group: 'admin' },
    { pane: 'dmr-hotspot', label: 'DMR Virtual Hotspot', icon: 'i-globe', group: 'admin' },
    { pane: 'users', label: 'Użytkownicy', icon: 'i-users', group: 'admin' },
    { pane: 'feedback', label: 'Zgłoszenia', icon: 'i-message', group: 'admin' },
    { pane: 'receiver', label: 'Konfiguracja odbiornika', icon: 'i-antenna', group: 'admin' },
    { pane: 'fft', label: 'Silnik FFT i Waterfall', icon: 'i-sliders', group: 'admin' },
    { pane: 'opmode', label: 'Tryb pracy odbiornika', icon: 'i-network', group: 'admin' },
    { pane: 'resources', label: 'Zasoby', icon: 'i-activity', group: 'admin' },
    { pane: 'manage', label: 'Zarządzanie', icon: 'i-wrench', group: 'admin' },
  ];

  function setMobileSettingsDropdownOpen(open) {
    const dd = $('unifi-set-mob-dd');
    const menu = $('unifi-set-mob-menu');
    const btn = $('btn-unifi-mob-dd');
    if (!dd || !menu || !btn) return;
    const isOpen = !!open;
    dd.classList.toggle('is-open', isOpen);
    menu.classList.toggle('hidden', !isOpen);
    btn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
  }

  function syncMobileSettingsDropdown(paneName) {
    const meta = SETTINGS_MOB_PANE_META.find((m) => m.pane === paneName) || SETTINGS_MOB_PANE_META[0];
    if ($('unifi-mob-dd-label')) $('unifi-mob-dd-label').textContent = meta.label;
    const icoEl = $('unifi-mob-dd-ico');
    if (icoEl) {
      const useEl = icoEl.querySelector('use');
      if (useEl) useEl.setAttribute('href', `#${meta.icon}`);
    }
    const menu = $('unifi-set-mob-menu');
    if (menu) {
      menu.querySelectorAll('.unifi-mob-dd-item').forEach((item) => {
        const active = item.dataset.pane === paneName;
        item.classList.toggle('active', active);
        item.setAttribute('aria-selected', active ? 'true' : 'false');
      });
    }
    const trigBadge = $('unifi-mob-dd-badge');
    if (trigBadge) {
      const fbCnt = Number(($('adm-fb-nav-badge') && $('adm-fb-nav-badge').textContent) || 0);
      trigBadge.textContent = String(fbCnt);
      trigBadge.classList.toggle('hidden', !(paneName === 'feedback' && fbCnt > 0));
    }
  }

  function openSettingsPane(paneName) {
    if (!hasPanePerm(paneName)) {
      paneName = firstAllowedSettingsPane();
    }
    state.activeSettingsPane = paneName;

    document.querySelectorAll('.unifi-set-pane').forEach((p) => {
      p.classList.toggle('hidden', p.id !== 'set-pane-' + paneName);
    });
    document.querySelectorAll('.unifi-nav-item').forEach((b) => {
      b.classList.toggle('active', b.dataset.pane === paneName);
    });
    syncMobileSettingsDropdown(paneName);
    setMobileSettingsDropdownOpen(false);

    if (paneName === 'presets' || paneName === 'my-channels') {
      loadPresetsCatalog();
      loadUserGroups();
    } else if (paneName === 'dmr-hotspot') {
      loadDmrHotspotStatus();
    } else if (paneName === 'users' && hasPerm('tab_users')) {
      loadAdminUsers();
    } else if (paneName === 'feedback' && hasPerm('tab_feedback')) {
      loadAdminFeedback();
    } else if (paneName === 'iptv-admin' && hasPerm('tab_iptv_admin')) {
      loadAdminIptvManager(true);
    } else if (paneName === 'receiver') {
      refreshUsbDevices();
    } else if (paneName === 'resources') {
      requestAnimationFrame(drawMonitorHistory);
    } else if (paneName === 'manage') {
      refreshDriverStatus();
      if (state.config && $('adm-rec-enabled')) {
        $('adm-rec-enabled').checked = state.config.recording_enabled !== false;
        if ($('adm-rec-pill')) {
          $('adm-rec-pill').textContent = $('adm-rec-enabled').checked ? 'Włączone' : 'Wyłączone';
          $('adm-rec-pill').className = $('adm-rec-enabled').checked ? 'ind on' : 'ind';
        }
      }
    } else if (paneName === 'recording') {
      loadRecordingsData();
      initDefaultRecordingWindow();
    }
  }

  function rebuildMobileSettingsSelect() {
    const menu = $('unifi-set-mob-menu');
    if (!menu) return;
    const allowed = SETTINGS_MOB_PANE_META.filter((m) => hasPanePerm(m.pane));
    const userItems = allowed.filter((m) => m.group === 'user');
    const adminItems = allowed.filter((m) => m.group === 'admin');
    const fbCnt = Number(($('adm-fb-nav-badge') && $('adm-fb-nav-badge').textContent) || 0);
    const renderItem = (m) => {
      const fbBadge = m.pane === 'feedback'
        ? `<span id="unifi-mob-dd-fb-badge" class="fb-nav-badge tnum${fbCnt > 0 ? '' : ' hidden'}">${fbCnt}</span>`
        : '';
      return `<button type="button" class="unifi-mob-dd-item" role="option" data-pane="${m.pane}" aria-selected="false">`
        + `<svg class="ico"><use href="#${m.icon}"/></svg>`
        + `<span class="unifi-mob-dd-item-label">${escapeHtml(m.label)}</span>`
        + fbBadge
        + `<svg class="ico unifi-mob-dd-item-check"><use href="#i-check"/></svg>`
        + `</button>`;
    };
    let html = '';
    if (userItems.length) {
      html += `<div class="unifi-mob-dd-group">Użytkownik</div>` + userItems.map(renderItem).join('');
    }
    if (adminItems.length) {
      html += `<div class="unifi-mob-dd-group">Administracja</div>` + adminItems.map(renderItem).join('');
    }
    menu.innerHTML = html;
    menu.querySelectorAll('.unifi-mob-dd-item').forEach((btn) => {
      btn.onclick = () => openSettingsPane(btn.dataset.pane);
    });
    if (!hasPanePerm(state.activeSettingsPane)) {
      state.activeSettingsPane = firstAllowedSettingsPane();
    }
    syncMobileSettingsDropdown(state.activeSettingsPane);
  }

  function switchView(viewName, settingsPane = null) {
    if (viewName === 'accounts') { viewName = 'settings'; settingsPane = settingsPane || 'account'; }
    if (viewName === 'monitor') { viewName = 'settings'; settingsPane = settingsPane || 'resources'; }
    if (viewName === 'map' && state.user && !hasPerm('feat_map')) viewName = 'sdr';
    if (viewName === 'replay' && state.user && !hasPerm('feat_recording')) viewName = 'sdr';
    if (typeof setMobileDeckOpen === 'function') setMobileDeckOpen(false);
    state.activeView = viewName;
    document.querySelectorAll('.nav-tab').forEach((b) => {
      b.classList.toggle('active', b.dataset.view === viewName);
    });
    document.querySelectorAll('.mnav-tab').forEach((b) => {
      b.classList.toggle('active', b.dataset.view === viewName);
    });

    for (const id of ['sdr', 'replay', 'stations', 'map', 'settings']) {
      const el = $('view-' + id);
      if (el) el.classList.toggle('hidden', id !== viewName);
    }

    if (viewName === 'sdr') {
      requestAnimationFrame(resizeCanvases);
      renderUserChannelsCard();
    } else if (viewName === 'replay') {
      loadRecordingsData();
    } else if (viewName === 'stations') {
      renderMobileStationsView();
    } else if (viewName === 'map') {
      requestAnimationFrame(() => {
        ensureMapInit();
        renderMap();
      });
    } else if (viewName === 'settings') {
      const targetPane = settingsPane || state.activeSettingsPane || firstAllowedSettingsPane();
      openSettingsPane(targetPane);
    }
  }

  document.querySelectorAll('.nav-tab, .mnav-tab').forEach((btn) => {
    btn.onclick = () => switchView(btn.dataset.view);
  });

  // Mobile System segmented switch (Settings <-> Monitor)
  document.querySelectorAll('[data-sys-sub]').forEach((btn) => {
    btn.onclick = () => switchView(btn.dataset.sysSub);
  });

  // ---- Scientific Colormaps (Neutral Turbo default) ----
  function buildColormap(name) {
    const lut = new Uint8Array(256 * 3);
    for (let i = 0; i < 256; i++) {
      const t = i / 255;
      let r = 0, g = 0, b = 0;
      if (name === 'turbo') {
        r = Math.max(0, Math.min(1, 0.1357 + t * (4.615 + t * (-42.66 + t * (132.13 + t * (-152.94 + t * 59.28))))));
        g = Math.max(0, Math.min(1, 0.0914 + t * (2.264 + t * (4.164 + t * (-34.10 + t * (51.20 - t * 23.62))))));
        b = Math.max(0, Math.min(1, 0.1066 + t * (12.64 + t * (-60.58 + t * (110.36 + t * (-89.90 + t * 27.34))))));
      } else if (name === 'openwebrx') {
        if (t < 0.25) { b = t * 4 * 0.7; }
        else if (t < 0.5) { g = (t - 0.25) * 4; b = 0.7 + (t - 0.25) * 1.2; }
        else if (t < 0.75) { r = (t - 0.5) * 4; g = 1.0; b = 1.0 - (t - 0.5) * 4; }
        else { r = 1.0; g = 1.0 - (t - 0.75) * 3.2; b = (t - 0.75) * 3.0; }
      } else if (name === 'viridis') {
        r = Math.max(0, Math.min(1, 0.267 + t * (-0.005 + t * (1.28 + t * -0.55))));
        g = Math.max(0, Math.min(1, 0.005 + t * (1.42 + t * -0.52)));
        b = Math.max(0, Math.min(1, 0.329 + t * (1.44 + t * (-2.75 + t * 1.12))));
      } else if (name === 'magma') {
        r = Math.max(0, Math.min(1, t * 1.5));
        g = Math.max(0, Math.min(1, Math.pow(t, 2.2)));
        b = Math.max(0, Math.min(1, Math.sin(t * Math.PI) * 0.75 + t * 0.3));
      } else {
        r = g = b = t;
      }
      lut[i * 3] = Math.round(r * 255);
      lut[i * 3 + 1] = Math.round(g * 255);
      lut[i * 3 + 2] = Math.round(b * 255);
    }
    state.colormap = lut;
  }
  buildColormap('turbo');

  // ---- Responsive Canvas Resize ----
  let wfRowImg = null;
  function resizeCanvases() {
    if (!canvasStack) return;
    const w = Math.max(260, Math.floor(canvasStack.clientWidth || window.innerWidth - 24));
    const isMobile = window.innerWidth <= 820;
    const specH = isMobile ? 74 : 112;
    const wfH = isMobile ? 155 : 270;
    specCanvas.width = w;
    specCanvas.height = specH;
    rulerCanvas.width = w;
    rulerCanvas.height = 24;
    if (wfCanvas.width !== w || wfCanvas.height !== wfH) {
      wfCanvas.width = w;
      wfCanvas.height = wfH;
      wfCtx.fillStyle = '#050507';
      wfCtx.fillRect(0, 0, w, wfH);
      wfRowImg = wfCtx.createImageData(w, 1);
    }
    drawRuler();
  }
  window.addEventListener('resize', () => {
    if (state.activeView === 'sdr') resizeCanvases();
    if (state.activeView === 'monitor') drawMonitorHistory();
    if (state.activeView === 'map') {
      if (state.leafletMap) state.leafletMap.invalidateSize();
      else renderFallbackMap();
    }
  });

  function visibleSpanHz() { return state.sampleRate / state.zoom; }
  function viewStartHz() {
    const span = visibleSpanHz();
    const maxOffset = (state.sampleRate - span) * 0.5;
    state.viewCenterOffsetHz = Math.max(-maxOffset, Math.min(maxOffset, state.viewCenterOffsetHz));
    return state.centerFreqHz + state.viewCenterOffsetHz - span * 0.5;
  }
  function freqToX(freqHz, width) { return ((freqHz - viewStartHz()) / visibleSpanHz()) * width; }
  function xToFreq(x, width) { return Math.round(viewStartHz() + (x / width) * visibleSpanHz()); }

  function defaultOutputsForMode(mode) {
    const m = String(mode || '').toLowerCase();
    if (['sstv', 'noaa_apt', 'meteor'].includes(m)) return ['image'];
    if (['dmr', 'ysf', 'dstar', 'm17', 'p25', 'nxdn', 'ism433', 'stqc'].includes(m)) return ['voice', 'data'];
    if (['aprs', 'ft8', 'ft4', 'rtty', 'psk31', 'pocsag', 'wspr', 'adsb', 'acars', 'ais', 'dig', 'data'].includes(m)) return ['data'];
    return ['voice'];
  }

  function findSavedChannelForFreq(freqHz) {
    const groups = state.userGroups || [];
    const tol = (state.mode === 'wfm' || state.mode === 'dab') ? 25_000 : 3_000;
    for (const g of groups) {
      for (const c of (g.channels || [])) {
        if (Math.abs((c.freq_hz || 0) - freqHz) <= tol) {
          return { group: g, channel: c };
        }
      }
    }
    return null;
  }

  function updateTunerFavStar() {
    const match = findSavedChannelForFreq(state.tuneFreqHz);
    const saved = !!match;
    if ($('btn-quick-bookmark')) {
      $('btn-quick-bookmark').classList.toggle('is-saved', saved);
      $('btn-quick-bookmark').title = saved
        ? `Zapisany kanał: ${match.channel.name} — kliknij, aby usunąć`
        : 'Zapisz kanał do grupy';
    }
    if ($('btn-mob-fav')) {
      $('btn-mob-fav').classList.toggle('is-saved', saved);
      $('btn-mob-fav').title = saved
        ? `Zapisany kanał: ${match.channel.name} — kliknij, aby usunąć`
        : 'Zapisz kanał do grupy';
    }
  }

  function adjustSingleDigit(pos, delta) {
    const digits = Math.max(0, Math.round(state.tuneFreqHz)).toString().padStart(10, '0').split('');
    const cur = Number(digits[pos]) || 0;
    // Manipulate ONLY this single digit (9 -> 0 on +1, 0 -> 9 on -1, zero carry/borrow!)
    digits[pos] = String((cur + (delta > 0 ? 1 : 9)) % 10);
    const nextHz = Math.max(MIN_FREQ_HZ, Math.min(MAX_FREQ_HZ, Number(digits.join(''))));
    setTuneFreq(nextHz, false);
  }

  // ---- Frequency Display & Mobile Player Sync ----
  function renderFreqDigits(previewHz = null) {
    const container = $('freq-digits');
    if (!container) return;
    const valHz = previewHz != null ? previewHz : state.tuneFreqHz;
    const rounded = Math.max(0, Math.round(valHz));
    const str = rounded.toString().padStart(10, '0');
    const sigLen = String(rounded).length;
    let html = '';
    for (let i = 0; i < 10; i++) {
      if (i === 1 || i === 4 || i === 7) html += '<span class="fsep">.</span>';
      const dim = i < 10 - sigLen ? ' style="opacity:0.26"' : '';
      html += `<span class="fdigit" data-pos="${i}"${dim}>`
        + `<span class="fdigit-zone fdigit-up" data-pos="${i}" data-dir="1" title="+1"><span class="fdigit-sign">+</span></span>`
        + `<span class="fdigit-val">${str[i]}</span>`
        + `<span class="fdigit-zone fdigit-dn" data-pos="${i}" data-dir="-1" title="-1"><span class="fdigit-sign">&minus;</span></span>`
        + `</span>`;
    }
    html += '<span class="funit">Hz</span>';
    container.innerHTML = html;

    container.querySelectorAll('.fdigit').forEach((el) => {
      el.addEventListener('wheel', (e) => {
        e.preventDefault();
        adjustSingleDigit(Number(el.dataset.pos), e.deltaY < 0 ? 1 : -1);
      }, { passive: false });
    });
    container.querySelectorAll('.fdigit-zone').forEach((zone) => {
      zone.onclick = (e) => {
        e.stopPropagation();
        adjustSingleDigit(Number(zone.dataset.pos), Number(zone.dataset.dir));
      };
    });

    if (previewHz == null) {
      updateTunerFavStar();
      updateMobileNowPlaying();
    }
  }

  function formatFreqMhzExact(hz, minDecimals = 3) {
    const n = Math.max(0, Math.round(Number(hz) || 0));
    const mhzInt = Math.floor(n / 1_000_000);
    const fracFull = String(n % 1_000_000).padStart(6, '0');
    let frac = fracFull.replace(/0+$/, '');
    if (frac.length < minDecimals) frac = fracFull.slice(0, minDecimals);
    return frac ? `${mhzInt}.${frac}` : String(mhzInt);
  }

  function formatFreqKhzExact(hz, minDecimals = 3) {
    const n = Math.max(0, Math.round(Number(hz) || 0));
    const khzInt = Math.floor(n / 1_000);
    const fracFull = String(n % 1_000).padStart(3, '0');
    let frac = fracFull.replace(/0+$/, '');
    if (frac.length < minDecimals) frac = fracFull.slice(0, minDecimals);
    return frac ? `${khzInt}.${frac}` : String(khzInt);
  }

  function formatFreqDisplayExact(hz, fullHzDigits = false) {
    const n = Math.max(0, Math.round(Number(hz) || 0));
    if (n >= 1_000_000) return `${formatFreqMhzExact(n, fullHzDigits ? 6 : 3)} MHz`;
    if (n >= 1_000) return `${formatFreqKhzExact(n, fullHzDigits ? 3 : 1)} kHz`;
    return `${n} Hz`;
  }

  function updateMobileNowPlaying() {
    const mFreq = $('mob-freq-inline');
    if (mFreq && document.activeElement !== mFreq) {
      mFreq.value = formatFreqDisplayExact(state.tuneFreqHz, true);
    }

    const titleEl = $('mob-station-title');
    const subEl = $('mob-station-sub');
    const logoEl = $('mob-station-logo');
    if (!titleEl || !subEl) return;

    const savedMatch = findSavedChannelForFreq(state.tuneFreqHz);
    if (savedMatch && savedMatch.channel) {
      const ch = savedMatch.channel;
      titleEl.textContent = ch.name;
      const rdsTxt = (state.mode === 'wfm' && state.lastRds && (state.lastRds.rt || state.lastRds.ps))
        ? `${state.lastRds.ps ? state.lastRds.ps.trim() + ' — ' : ''}${state.lastRds.rt || ''}`.trim()
        : '';
      subEl.textContent = rdsTxt || `${savedMatch.group.name} • ${String(ch.mode === 'fm' ? 'NFM' : ch.mode).toUpperCase()}`;
      if (logoEl) {
        if (ch.logo_url) {
          logoEl.src = ch.logo_url;
          logoEl.classList.remove('hidden');
        } else {
          logoEl.classList.add('hidden');
        }
      }
      return;
    }

    if (state.mode === 'dab') {
      const ens = state.activeDabChannel ? state.dabEnsembles[state.activeDabChannel] : null;
      const activeSvc = ens && ens.services ? ens.services.find((s) => s.sid === ens.active_sid) : null;
      if (activeSvc) {
        titleEl.textContent = activeSvc.name;
        subEl.textContent = activeSvc.dls || `${ens.ensemble_name} • ${activeSvc.codec} ${activeSvc.bitrate_kbps}k`;
        if (logoEl) {
          if (logoEl.dataset.srcKey !== activeSvc.icon_url) {
            logoEl.dataset.srcKey = activeSvc.icon_url;
            logoEl.src = activeSvc.icon_url;
          }
          logoEl.classList.remove('hidden');
        }
        return;
      }
      titleEl.textContent = ens ? ens.ensemble_name : 'Radio cyfrowe DAB+';
      subEl.textContent = ens ? ens.status_note : 'Wybierz kanał w zakładce Stacje';
      if (logoEl) logoEl.classList.add('hidden');
    } else if (state.mode === 'wfm') {
      const matchFm = state.fmStations.find((s) => Math.abs(s.freq_hz - state.tuneFreqHz) <= 55_000);
      const rdsPs = (state.rds && state.rds.ps && state.rds.ps.trim().length >= 2) ? state.rds.ps.trim() : '';
      const rdsPi = (state.rds && state.rds.pi) || (matchFm && matchFm.rds_pi) || '';
      const name = (matchFm && matchFm.rds_ps) || rdsPs || 'Radio FM';
      titleEl.textContent = name;
      subEl.textContent = (state.rds && state.rds.rt) || (state.rds && state.rds.pty_name && state.rds.pty_name !== 'Brak' ? state.rds.pty_name : 'Wideband FM Stereo / RDS');
      if (logoEl) {
        const key = rdsPi ? `pi:${rdsPi}` : (name !== 'Radio FM' ? `nm:${name}` : '');
        if (key) {
          if (logoEl.dataset.srcKey !== key) {
            logoEl.dataset.srcKey = key;
            logoEl.src = `/api/station/logo?name=${encodeURIComponent(name)}&pi=${encodeURIComponent(rdsPi)}`;
          }
          logoEl.classList.remove('hidden');
        } else {
          logoEl.classList.add('hidden');
        }
      }
    } else {
      const spec = state.modes.find((m) => m.id === state.mode);
      titleEl.textContent = spec ? spec.label : state.mode.toUpperCase();
      let subText = spec ? spec.description : '';
      if (state.mode === 'fm' && state.detectedTone) {
        if (state.detectedTone.ctcss_hz != null) {
          subText = `Wykryto CTCSS ${Number(state.detectedTone.ctcss_hz).toFixed(1)} Hz`;
        } else if (state.detectedTone.dcs_label) {
          subText = `Wykryto DCS ${state.detectedTone.dcs_label}`;
        } else if (state.toneMode === 'ctcss') {
          subText = `Blokada CTCSS ${Number(state.ctcssHz).toFixed(1)} Hz`;
        } else if (state.toneMode === 'dcs') {
          subText = `Blokada DCS ${String(state.dcsCode).padStart(3, '0')}${state.dcsInverted ? 'I' : 'N'}`;
        }
      }
      subEl.textContent = subText;
      if (logoEl) logoEl.classList.add('hidden');
    }
  }

  function parseFreqInput(raw) {
    const s = String(raw).trim().toLowerCase().replace(/,/g, '.').replace(/\s+/g, '');
    if (!s) return null;
    let mult = 1, numStr = s;
    if (s.endsWith('ghz') || s.endsWith('g')) { mult = 1e9; numStr = s.replace(/g(hz)?$/, ''); }
    else if (s.endsWith('mhz') || s.endsWith('m')) { mult = 1e6; numStr = s.replace(/m(hz)?$/, ''); }
    else if (s.endsWith('khz') || s.endsWith('k')) { mult = 1e3; numStr = s.replace(/k(hz)?$/, ''); }
    else if (s.endsWith('hz')) {
      mult = 1;
      numStr = s.replace(/hz$/, '');
      if ((numStr.match(/\./g) || []).length >= 2) numStr = numStr.replace(/\./g, '');
    } else {
      // Allow PC-style multi-dot Hz input (e.g. 0.446.006.250 or 446.006.250)
      if ((s.match(/\./g) || []).length >= 2 && /^\d+(\.\d+)+$/.test(s)) {
        const hzVal = Number(s.replace(/\./g, ''));
        return Number.isFinite(hzVal) ? Math.round(hzVal) : null;
      }
      const n = Number(s);
      if (!Number.isFinite(n)) return null;
      if (n <= 6000) return Math.round(n * 1e6);
      if (n < 30000) return Math.round(n * 1e3);
      return Math.round(n);
    }
    const val = Number(numStr);
    return Number.isFinite(val) ? Math.round(val * mult) : null;
  }

  function formatFreqShort(hz) {
    const n = Math.max(0, Math.round(Number(hz) || 0));
    if (n >= 1_000_000) return formatFreqMhzExact(n, 0) + 'M';
    if (n >= 1_000) return formatFreqKhzExact(n, 0) + 'k';
    return n + 'Hz';
  }

  function formatFreqEditExact(hz) {
    const n = Math.max(0, Math.round(Number(hz) || 0));
    if (n >= 1_000_000) return formatFreqMhzExact(n, 0);
    if (n >= 1_000) return formatFreqKhzExact(n, 0) + 'k';
    return n + 'Hz';
  }

  function sendJson(obj) {
    if (state.ws && state.ws.readyState === WebSocket.OPEN) {
      state.ws.send(JSON.stringify(obj));
    }
  }

  function detectBroadcastAutoMode(freqHz) {
    const f = Math.round(Number(freqHz) || 0);
    if (!Number.isFinite(f) || f <= 0) return null;
    // DAB / DAB+ Band III (174–240 MHz), DAB L-Band (1452–1492 MHz), or exact DAB channel
    const matchesDabCh = Array.isArray(state.dabChannels)
      && state.dabChannels.some(([, cf]) => Math.abs(cf - f) <= 768_000);
    if (matchesDabCh || (f >= 174_000_000 && f <= 240_000_000) || (f >= 1_452_000_000 && f <= 1_492_000_000)) {
      return 'dab';
    }
    // Commercial FM Broadcast UKF (87.5–108 MHz)
    if (f >= 87_500_000 && f <= 108_000_000) return 'wfm';
    // FM OIRT Dolny UKF (65.8–74 MHz, excluding 4m amateur band 70.0–70.5 MHz)
    if (f >= 65_800_000 && f <= 74_000_000 && (f < 70_000_000 || f > 70_500_000)) return 'wfm';
    // TV UHF Broadcast (470–694 MHz)
    if (f >= 470_000_000 && f <= 694_000_000) return 'wfm';
    return null;
  }

  function autoApplyBroadcastMode(freqHz, prevFreqHz, opts = {}) {
    const targetMode = detectBroadcastAutoMode(freqHz);
    if (!targetMode) return false;
    const prevTarget = detectBroadcastAutoMode(prevFreqHz);
    const shouldTrigger = !!opts.force || targetMode !== prevTarget;
    if (!shouldTrigger) return false;
    // Preserve HD Radio if user explicitly listens to HDR inside FM Broadcast
    if (targetMode === 'wfm' && state.mode === 'hdr' && !opts.force) return false;
    const spec = (state.modes || []).find((m) => m.id === targetMode);
    if (!spec) return false;
    const bwChanged = Math.abs(state.lowCutHz - spec.default_low_cut) > 50
      || Math.abs(state.highCutHz - spec.default_high_cut) > 50;
    if (state.mode !== targetMode || bwChanged) {
      selectMode(targetMode, { autoTune: false });
      return true;
    }
    return false;
  }

  function setTuneFreq(freqHz, alsoCenterHw = false, opts = {}) {
    if (state.user && !hasPerm('feat_tuner') && !opts.fromServer) {
      return;
    }
    freqHz = Math.max(MIN_FREQ_HZ, Math.min(MAX_FREQ_HZ, Math.round(freqHz)));
    const prevCenter = state.centerFreqHz;
    const nextCenter = alsoCenterHw ? freqHz : prevCenter;
    const prevFreq = state.tuneFreqHz;
    state.tuneFreqHz = freqHz;
    state.rds = null;
    state.voiceMeta = null;
    state.lastRdsLogoKey = '';
    applyToneDetectUi({ ctcss_hz: null, dcs_code: null, dcs_inverted: false, dcs_label: null });
    renderFreqDigits();

    // SSTV automatically switches between HF USB (< 30 MHz) and VHF/UHF NFM (>= 30 MHz)
    if (state.mode === 'sstv' && (prevFreq >= 30_000_000) !== (freqHz >= 30_000_000)) {
      if (freqHz >= 30_000_000) {
        state.lowCutHz = -6_250;
        state.highCutHz = 6_250;
      } else {
        state.lowCutHz = 200;
        state.highCutHz = 2_800;
      }
      if ($('ctl-lowcut')) $('ctl-lowcut').value = Math.max(-110000, Math.min(15000, state.lowCutHz));
      if ($('ctl-highcut')) $('ctl-highcut').value = Math.max(-15000, Math.min(110000, state.highCutHz));
      updateFilterLabels();
      sendJson({ type: 'filter', low_cut_hz: state.lowCutHz, high_cut_hz: state.highCutHz });
      updateModeButtonsUi();
    }

    const payload = { type: 'tune', tune_freq_hz: freqHz };
    if (alsoCenterHw) {
      state.centerFreqHz = freqHz;
      state.viewCenterOffsetHz = 0;
      payload.center_freq_hz = freqHz;
    } else {
      const start = viewStartHz();
      const span = visibleSpanHz();
      if (freqHz < start + span * 0.08 || freqHz > start + span * 0.92) {
        state.viewCenterOffsetHz = freqHz - state.centerFreqHz;
      }
    }
    sendJson(payload);

    // Automatically apply WFM (±110 kHz) or DAB (±768 kHz) mode & channel bandwidth for broadcast bands
    if (!opts.skipBroadcastAutoMode) {
      autoApplyBroadcastMode(freqHz, prevFreq, { force: !!opts.manualInput });
    }

    drawRuler();
    updateBroadcastBars();
    if (alsoCenterHw && nextCenter !== prevCenter) {
      checkRecordingPausedOnTune(nextCenter);
    }
  }

  function tuneSmart(freqHz, opts = {}) {
    const inBand = Math.abs(freqHz - state.centerFreqHz) <= state.sampleRate * 0.42;
    setTuneFreq(freqHz, !inBand, opts);
  }

  // ---- Live Text Decoder Window (for CW, RTTY, PSK31, APRS, POCSAG, FT8, WSPR, DATA, DIG, ADS-B, etc.) ----
  const TEXT_DECODER_MODES = {
    cw: { stream: true, title: 'Dekoder tekstu — CW (Morse)', placeholder: 'Nasłuchiwanie kodu Morse’a (CW) — dekodowane litery i słowa pojawią się tutaj na żywo...' },
    rtty: { stream: true, title: 'Dekoder tekstu — RTTY (45.45 Baudot)', placeholder: 'Nasłuchiwanie RTTY (170 Hz shift) — przesyłany tekst pojawi się tutaj na żywo...' },
    psk31: { stream: true, title: 'Dekoder tekstu — PSK31 (Varicode)', placeholder: 'Nasłuchiwanie BPSK31 — przesyłany tekst pojawi się tutaj na żywo...' },
    data: { stream: true, title: 'Dekoder tekstu — DATA', placeholder: 'Odbiór transmisji tekstowych / danych...' },
    dig: { stream: true, title: 'Dekoder tekstu — DIG', placeholder: 'Odbiór cyfrowych transmisji tekstowych...' },
    aprs: { stream: false, title: 'Odbiór pakietów i tekstu — APRS 2m', placeholder: 'Nasłuchiwanie APRS (144.800 MHz, 1200 baud AFSK) — odebrane znaki, trasy i wiadomości tekstowe pojawią się tutaj...' },
    pocsag: { stream: false, title: 'Odbiór wiadomości — POCSAG Pager', placeholder: 'Nasłuchiwanie POCSAG (512/1200/2400 baud) — odebrane wiadomości pagerowe (RIC + tekst) pojawią się tutaj...' },
    stqc: { stream: false, title: 'Selektywne wywołanie — STQC / DSP-50 (OSP/PSP)', placeholder: 'Nasłuchiwanie STQC / Digitex DSP-50 (tony 980 / 1197 / 1446 / 1795 / 2105 Hz, NFM 148–150 MHz) — odebrane adresy stacji i rozkazy alarmowe pojawią się tutaj...' },
    ft8: { stream: false, title: 'Odbiór komunikatów — FT8 (15 s + Mapa QTH)', placeholder: 'Nasłuchiwanie ramek FT8 (cykle UTC 15 s) — odebrane znaki, raporty SNR i lokatory pojawią się tutaj oraz na Mapie...' },
    ft4: { stream: false, title: 'Odbiór komunikatów — FT4 (7.5 s + Mapa QTH)', placeholder: 'Nasłuchiwanie ramek FT4 (cykle UTC 7.5 s) — odebrane znaki, raporty SNR i lokatory pojawią się tutaj oraz na Mapie...' },
    wspr: { stream: false, title: 'Odbiór beaconów — WSPR', placeholder: 'Nasłuchiwanie WSPR (cykle 2 min) — odebrane stacje i lokatory pojawią się tutaj...' },
    sstv: { stream: false, title: 'Log odbioru — SSTV', placeholder: 'Nasłuchiwanie nagłówków VIS (Martin / Scottie / Robot / PD120) — odebrane obrazy wyświetlą się w oknie SSTV powyżej...' },
    adsb: { stream: false, title: 'Odbiór ramek — ADS-B (1090 MHz)', placeholder: 'Nasłuchiwanie ADS-B 1090 MHz — odebrane ICAO, callsigny i dane lotu pojawią się tutaj...' },
    acars: { stream: false, title: 'Depesze lotnicze — ACARS VHF (AM-MSK 2400 bps)', placeholder: 'Nasłuchiwanie ACARS 131.550 / 131.725 MHz (AM-MSK 2400 bps) — rejestracje samolotów, numery lotów, etykiety i wiadomości tekstowe pojawią się tutaj...' },
    ais: { stream: false, title: 'Ruch morski — AIS (161.975 / 162.025 MHz, GMSK/FM)', placeholder: 'Nasłuchiwanie AIS 9600 bps GMSK/FM — nazwy statków, MMSI, pozycje GPS, kursy (COG), prędkości (SOG) i porty docelowe pojawią się tutaj oraz na Mapie...' },
    noaa_apt: { stream: false, title: 'Satelity pogodowe — NOAA 15/18/19 APT (137 MHz FM)', placeholder: 'Nasłuchiwanie NOAA APT (137.620 / 137.9125 / 137.100 MHz, FM ±20 kHz, podnośna 2400 Hz) — obrazy Ziemi PNG pojawią się automatycznie w oknie obrazów powyżej...' },
    meteor: { stream: false, title: 'Satelity pogodowe — METEOR-M2-3 / M2-4 LRPT (137.900 MHz FM)', placeholder: 'Nasłuchiwanie METEOR-M2 LRPT (137.900 / 137.100 MHz, FM/OQPSK ±65 kHz, 72 ksps) — status synchronizacji CADU i podgląd obrazów Ziemi pojawią się powyżej...' },
    ism433: { stream: false, title: 'Czujniki pogodowe i telemetria — ISM 433 / LPD433', placeholder: 'Nasłuchiwanie czujników 433.920 MHz / LPD433 (OOK/ASK: Nexus, TFA, Prologue, Auriol, Alecto, Bresser, Oregon, EV1527)...' },
    m17: { stream: false, title: 'Dane i znaki — M17', placeholder: 'Nasłuchiwanie M17 4FSK — znaki SRC/DST i metadane pojawią się tutaj...' },
    dmr: { stream: false, title: 'Ramki i metadane — DMR', placeholder: 'Nasłuchiwanie DMR 4FSK — Color Code, szczelina (TS1/TS2), TalkGroup i ID pojawią się tutaj...' },
    ysf: { stream: false, title: 'Ramki i metadane — YSF', placeholder: 'Nasłuchiwanie Yaesu System Fusion — odebrane znaki i dane pojawią się tutaj...' },
    dstar: { stream: false, title: 'Ramki i tekst — D-STAR', placeholder: 'Nasłuchiwanie D-STAR — odebrane znaki i wiadomości pojawią się tutaj...' },
    p25: { stream: false, title: 'Ramki i metadane — P25', placeholder: 'Nasłuchiwanie APCO P25 — odebrane ID i komunikaty pojawią się tutaj...' },
    nxdn: { stream: false, title: 'Ramki i metadane — NXDN', placeholder: 'Nasłuchiwanie NXDN — odebrane ramki i komunikaty pojawią się tutaj...' },
    tetra: { stream: false, title: 'Analiza i ramki — TETRA', placeholder: 'Nasłuchiwanie TETRA — wykryte ramki i informacje sieciowe pojawią się tutaj...' },
    freedv: { stream: false, title: 'Dane i tekst — FreeDV', placeholder: 'Nasłuchiwanie FreeDV — odebrane teksty i status synchronizacji pojawią się tutaj...' },
    radel: { stream: false, title: 'Dane i status — RADE-L', placeholder: 'Nasłuchiwanie RADE-L — status i odebrane komunikaty pojawią się tutaj...' },
    radeu: { stream: false, title: 'Dane i status — RADE-U', placeholder: 'Nasłuchiwanie RADE-U — status i odebrane komunikaty pojawią się tutaj...' },
    drm: { stream: false, title: 'Tekst i stacje — DRM', placeholder: 'Nasłuchiwanie DRM — komunikaty tekstowe stacji pojawią się tutaj...' },
  };

  const FTX_FREQ_PRESETS = {
    ft8: [
      { band: '160m', freq: 1_840_000, label: '1.840 MHz' },
      { band: '80m', freq: 3_573_000, label: '3.573 MHz' },
      { band: '60m', freq: 5_357_000, label: '5.357 MHz' },
      { band: '40m', freq: 7_074_000, label: '7.074 MHz' },
      { band: '30m', freq: 10_136_000, label: '10.136 MHz' },
      { band: '20m', freq: 14_074_000, label: '14.074 MHz' },
      { band: '17m', freq: 18_100_000, label: '18.100 MHz' },
      { band: '15m', freq: 21_074_000, label: '21.074 MHz' },
      { band: '12m', freq: 24_915_000, label: '24.915 MHz' },
      { band: '10m', freq: 28_074_000, label: '28.074 MHz' },
      { band: '6m', freq: 50_313_000, label: '50.313 MHz' },
      { band: '4m', freq: 70_154_000, label: '70.154 MHz' },
      { band: '2m', freq: 144_174_000, label: '144.174 MHz' },
      { band: '70cm', freq: 432_174_000, label: '432.174 MHz' },
    ],
    ft4: [
      { band: '80m', freq: 3_575_000, label: '3.575 MHz' },
      { band: '40m', freq: 7_047_500, label: '7.0475 MHz' },
      { band: '30m', freq: 10_140_000, label: '10.140 MHz' },
      { band: '20m', freq: 14_080_000, label: '14.080 MHz' },
      { band: '17m', freq: 18_104_000, label: '18.104 MHz' },
      { band: '15m', freq: 21_140_000, label: '21.140 MHz' },
      { band: '12m', freq: 24_919_000, label: '24.919 MHz' },
      { band: '10m', freq: 28_180_000, label: '28.180 MHz' },
      { band: '6m', freq: 50_318_000, label: '50.318 MHz' },
      { band: '2m', freq: 144_170_000, label: '144.170 MHz' },
      { band: '70cm', freq: 432_170_000, label: '432.170 MHz' },
    ],
    wspr: [
      { band: '2200m', freq: 136_000, label: '136.0 kHz' },
      { band: '630m', freq: 474_200, label: '474.2 kHz' },
      { band: '160m', freq: 1_836_600, label: '1.8366 MHz' },
      { band: '80m', freq: 3_568_600, label: '3.5686 MHz' },
      { band: '60m', freq: 5_287_200, label: '5.2872 MHz' },
      { band: '60m EU', freq: 5_364_700, label: '5.3647 MHz' },
      { band: '40m', freq: 7_038_600, label: '7.0386 MHz' },
      { band: '30m', freq: 10_138_700, label: '10.1387 MHz' },
      { band: '20m', freq: 14_095_600, label: '14.0956 MHz' },
      { band: '17m', freq: 18_104_600, label: '18.1046 MHz' },
      { band: '15m', freq: 21_094_600, label: '21.0946 MHz' },
      { band: '12m', freq: 24_924_600, label: '24.9246 MHz' },
      { band: '10m', freq: 28_124_600, label: '28.1246 MHz' },
      { band: '6m', freq: 50_293_000, label: '50.293 MHz' },
      { band: '4m', freq: 70_091_000, label: '70.091 MHz' },
      { band: '2m', freq: 144_489_000, label: '144.489 MHz' },
      { band: '70cm', freq: 432_300_000, label: '432.300 MHz' },
      { band: '23cm', freq: 1_296_500_000, label: '1296.500 MHz' },
    ],
    rtty: [
      { band: '160m', freq: 1_838_000, label: '1.838 MHz' },
      { band: '80m', freq: 3_585_000, label: '3.585 MHz' },
      { band: '40m EU', freq: 7_043_000, label: '7.043 MHz' },
      { band: '40m DX', freq: 7_080_000, label: '7.080 MHz' },
      { band: '30m', freq: 10_143_000, label: '10.143 MHz' },
      { band: '20m', freq: 14_085_000, label: '14.085 MHz' },
      { band: '17m', freq: 18_105_000, label: '18.105 MHz' },
      { band: '15m', freq: 21_085_000, label: '21.085 MHz' },
      { band: '12m', freq: 24_925_000, label: '24.925 MHz' },
      { band: '10m', freq: 28_085_000, label: '28.085 MHz' },
      { band: '6m', freq: 50_600_000, label: '50.600 MHz' },
      { band: '2m', freq: 144_600_000, label: '144.600 MHz' },
    ],
    psk31: [
      { band: '160m', freq: 1_838_000, label: '1.838 MHz' },
      { band: '80m', freq: 3_580_000, label: '3.580 MHz' },
      { band: '60m EU', freq: 5_354_000, label: '5.354 MHz' },
      { band: '40m EU', freq: 7_035_000, label: '7.035 MHz' },
      { band: '40m DX', freq: 7_070_000, label: '7.070 MHz' },
      { band: '30m', freq: 10_142_000, label: '10.142 MHz' },
      { band: '20m', freq: 14_070_000, label: '14.070 MHz' },
      { band: '17m', freq: 18_100_000, label: '18.100 MHz' },
      { band: '15m', freq: 21_070_000, label: '21.070 MHz' },
      { band: '12m', freq: 24_920_000, label: '24.920 MHz' },
      { band: '10m', freq: 28_120_000, label: '28.120 MHz' },
      { band: '6m', freq: 50_290_000, label: '50.290 MHz' },
      { band: '2m', freq: 144_144_000, label: '144.144 MHz' },
    ],
    acars: [
      { band: 'Świat', freq: 131_550_000, label: '131.550 MHz' },
      { band: 'EU 1', freq: 131_725_000, label: '131.725 MHz' },
      { band: 'EU 2', freq: 131_525_000, label: '131.525 MHz' },
      { band: 'EU 3', freq: 131_825_000, label: '131.825 MHz' },
      { band: 'EU 4', freq: 131_450_000, label: '131.450 MHz' },
      { band: 'EU 5', freq: 131_475_000, label: '131.475 MHz' },
      { band: 'VHF', freq: 136_900_000, label: '136.900 MHz' },
    ],
    ais: [
      { band: 'AIS A (87B)', freq: 161_975_000, label: '161.975 MHz' },
      { band: 'AIS B (88B)', freq: 162_025_000, label: '162.025 MHz' },
    ],
    noaa_apt: [
      { band: 'NOAA-15', freq: 137_620_000, label: '137.620 MHz' },
      { band: 'NOAA-18', freq: 137_912_500, label: '137.9125 MHz' },
      { band: 'NOAA-19', freq: 137_100_000, label: '137.100 MHz' },
    ],
    meteor: [
      { band: 'METEOR-M2-3', freq: 137_900_000, label: '137.900 MHz' },
      { band: 'METEOR-M2-4', freq: 137_900_000, label: '137.900 MHz' },
      { band: 'METEOR Alt', freq: 137_100_000, label: '137.100 MHz' },
    ],
  };

  const FREQ_RIBBON_META = {
    ft8: { label: 'FT8', mod: 'USB' },
    ft4: { label: 'FT4', mod: 'USB' },
    wspr: { label: 'WSPR', mod: 'USB' },
    rtty: { label: 'RTTY', mod: 'USB' },
    psk31: { label: 'PSK31', mod: 'USB' },
    acars: { label: 'ACARS', mod: 'AM-MSK' },
    ais: { label: 'AIS', mod: 'GMSK/FM' },
    noaa_apt: { label: 'NOAA APT', mod: 'FM 40 kHz' },
    meteor: { label: 'METEOR-M2', mod: 'FM/LRPT' },
  };

  function tuneFtxPreset(modeId, item) {
    if (!item) return;
    setTuneFreq(item.freq, true);
    if (state.mode !== modeId) {
      selectMode(modeId, { autoTune: false });
    } else {
      updateFtxFreqBar();
    }
    const meta = FREQ_RIBBON_META[modeId] || { label: modeId.toUpperCase(), mod: 'USB' };
    appendDigitalLog({
      protocol: meta.label,
      kind: 'status',
      text: `Nastrojono ${item.band} ${meta.label}: ${item.label} (${meta.mod}).`,
    });
  }

  function updateFtxFreqBar() {
    const bar = $('ftx-freq-bar');
    if (!bar) return;
    const list = FTX_FREQ_PRESETS[state.mode];
    bar.classList.toggle('hidden', !list);
    if (!list) return;

    const meta = FREQ_RIBBON_META[state.mode] || { label: state.mode.toUpperCase(), mod: 'USB' };
    if ($('ftx-freq-label')) {
      $('ftx-freq-label').textContent = `Częstotliwości ${meta.label} (${meta.mod}):`;
    }

    const activeItem = list.find((x) => Math.abs(state.tuneFreqHz - x.freq) <= 2_500) || null;
    const sel = $('ftx-freq-select');
    if (sel) {
      if (sel.dataset.mode !== state.mode) {
        sel.dataset.mode = state.mode;
        sel.innerHTML = `<option value="">— Wybierz kanał ${meta.label} —</option>` + list.map(
          (x) => `<option value="${x.freq}">${x.band} — ${x.label} (${meta.mod})</option>`
        ).join('');
      }
      sel.value = activeItem ? String(activeItem.freq) : '';
    }

    const pills = $('ftx-freq-pills');
    if (pills) {
      if (pills.dataset.mode !== state.mode) {
        pills.dataset.mode = state.mode;
        pills.innerHTML = list.map((x) => (
          `<button type="button" class="ftx-freq-pill tnum" data-freq="${x.freq}" title="${x.band} ${meta.label} (${x.label} ${meta.mod})">`
          + `<span class="ftx-band">${x.band}</span><span>${x.label}</span></button>`
        )).join('');
        pills.querySelectorAll('.ftx-freq-pill').forEach((btn) => {
          btn.onclick = () => {
            const f = Number(btn.dataset.freq);
            const curList = FTX_FREQ_PRESETS[state.mode] || [];
            const item = curList.find((x) => x.freq === f);
            if (item) tuneFtxPreset(state.mode, item);
          };
        });
      }
      pills.querySelectorAll('.ftx-freq-pill').forEach((btn) => {
        const f = Number(btn.dataset.freq);
        btn.classList.toggle('active', !!activeItem && activeItem.freq === f);
      });
    }
  }

  function clearTextDecoderWindow() {
    state.tdStreamText = '';
    state.tdItems = [];
    renderTextDecoderOutput();
  }

  function updateTextDecoderBar() {
    const bar = $('text-decoder-bar');
    if (!bar) return;
    const cfg = TEXT_DECODER_MODES[state.mode];
    bar.classList.toggle('hidden', !cfg);
    if (!cfg) return;

    if (state.tdLastMode !== state.mode) {
      state.tdLastMode = state.mode;
      state.tdStreamText = '';
      state.tdItems = [];
      const stEl = $('td-status');
      if (stEl) stEl.textContent = 'Nasłuchiwanie sygnału...';
    }

    const spec = state.modes.find((m) => m.id === state.mode);
    const badge = $('td-proto-badge');
    const title = $('td-title');
    if (badge) badge.textContent = spec ? spec.label : state.mode.toUpperCase();
    if (title) title.textContent = cfg.title;
    updateFtxFreqBar();
    updateVoiceMetaBar();
    renderTextDecoderOutput();
  }

  function applyVoiceMetaUi(meta) {
    if (!meta || meta.mode !== state.mode) return;
    state.voiceMeta = meta;
    updateVoiceMetaBar();
  }

  function updateVoiceMetaBar() {
    const bar = $('dv-meta-bar');
    if (!bar) return;
    const isDvMode = state.mode === 'dmr' || state.mode === 'tetra' || state.mode === 'p25';
    bar.classList.toggle('hidden', !isDvMode);
    if (!isDvMode) return;

    const meta = (state.voiceMeta && state.voiceMeta.mode === state.mode) ? state.voiceMeta : null;
    const synced = !!(meta && meta.synced);

    const syncEl = $('dv-meta-sync');
    if (syncEl) {
      syncEl.classList.toggle('synced', synced);
      syncEl.textContent = synced ? 'SYNC' : 'NASŁUCH';
    }

    const ccLbl = $('dv-meta-cc-label');
    const ccEl = $('dv-meta-cc');
    if (ccLbl) {
      ccLbl.textContent = state.mode === 'p25' ? 'NAC (Color Code)' : 'Color Code';
    }
    if (ccEl) {
      if (meta && meta.cc_value) {
        if (state.mode === 'p25' && typeof meta.cc_num === 'number') {
          ccEl.innerHTML = `${escapeHtml(meta.cc_value)}<span class="dv-meta-dec">(${meta.cc_num})</span>`;
        } else {
          ccEl.textContent = meta.cc_value;
        }
      } else {
        ccEl.textContent = '—';
      }
    }

    const slotsEl = $('dv-meta-slots');
    if (slotsEl) {
      let slots = meta && Array.isArray(meta.slots) && meta.slots.length ? meta.slots : null;
      if (!slots) {
        if (state.mode === 'dmr') {
          slots = [
            { slot: 1, label: 'TS1', active: false, audible: false, encrypted: false },
            { slot: 2, label: 'TS2', active: false, audible: false, encrypted: false },
          ];
        } else if (state.mode === 'tetra') {
          slots = [1, 2, 3, 4].map((n) => ({
            slot: n, label: `TS${n}`, active: false, audible: false, encrypted: false,
          }));
        } else {
          slots = [{ slot: 1, label: 'FDMA', active: false, audible: false, encrypted: false }];
        }
      }
      slotsEl.innerHTML = slots.map((s) => {
        const cls = ['dv-slot-chip'];
        if (s.active) cls.push('active');
        if (s.audible) cls.push('audible');
        if (s.encrypted) cls.push('enc');
        const tipParts = [s.label];
        if (s.state) tipParts.push(s.state);
        if (s.tg) tipParts.push(s.tg);
        if (s.src) tipParts.push(`SRC ${s.src}`);
        if (s.encrypted) tipParts.push('SZYFROWANA');
        return `<span class="${cls.join(' ')}" title="${escapeHtml(tipParts.join(' • '))}">${escapeHtml(s.label)}</span>`;
      }).join('');
    }

    const tgLbl = $('dv-meta-tg-label');
    const srcLbl = $('dv-meta-src-label');
    if (tgLbl) tgLbl.textContent = state.mode === 'tetra' ? 'GSSI / TG' : 'TalkGroup';
    if (srcLbl) srcLbl.textContent = state.mode === 'tetra' ? 'SSI / SRC' : 'ID / SRC';

    const tgEl = $('dv-meta-tg');
    if (tgEl) {
      if (meta && meta.talkgroup) {
        const encHtml = meta.encrypted ? '<span class="dv-enc-tag">ENC</span>' : '';
        tgEl.innerHTML = `${escapeHtml(meta.talkgroup)}${encHtml}`;
      } else if (meta && meta.encrypted) {
        tgEl.innerHTML = `<span class="dv-enc-tag">ENC</span>`;
      } else {
        tgEl.textContent = '—';
      }
    }

    const srcEl = $('dv-meta-src');
    if (srcEl) {
      srcEl.textContent = (meta && meta.source_id) ? meta.source_id : '—';
    }

    const modeEl = $('dv-meta-mode');
    if (modeEl) {
      modeEl.textContent = (meta && meta.call_mode)
        ? meta.call_mode
        : (state.mode === 'dmr' ? '4FSK TDMA' : state.mode === 'tetra' ? 'π/4-DQPSK TDMA' : 'C4FM Phase 1');
    }

    const netCell = $('dv-meta-net-cell');
    const netEl = $('dv-meta-net');
    if (netCell && netEl) {
      const hasNet = !!(meta && meta.network);
      netCell.classList.toggle('hidden', !hasNet);
      if (hasNet) netEl.textContent = meta.network;
    }
  }

  function renderTextDecoderOutput() {
    const out = $('td-output');
    const cnt = $('td-count');
    const cfg = TEXT_DECODER_MODES[state.mode];
    if (!out || !cfg) return;

    out.classList.toggle('td-stream-mode', !!cfg.stream);

    if (cfg.stream) {
      const len = state.tdStreamText.length;
      if (cnt) cnt.textContent = `${len} znaków`;
      if (!len) {
        out.innerHTML = `<span class="td-placeholder">${escapeHtml(cfg.placeholder)}</span><span class="td-cursor"></span>`;
      } else {
        out.innerHTML = `${escapeHtml(state.tdStreamText)}<span class="td-cursor"></span>`;
      }
    } else {
      const n = state.tdItems.length;
      if (cnt) cnt.textContent = n === 1 ? '1 wiadomość' : `${n} wiadomości`;
      if (!n) {
        out.innerHTML = `<div class="td-placeholder">${escapeHtml(cfg.placeholder)}</div>`;
      } else {
        out.innerHTML = state.tdItems.map((it) => {
          const meta = it.meta ? `<span class="td-meta">${escapeHtml(it.meta)}</span>` : '';
          return `<div class="td-row"><span class="td-ts">${escapeHtml(it.ts)}</span>${meta}<span class="td-text">${escapeHtml(it.text)}</span></div>`;
        }).join('');
      }
    }

    if (state.tdAutoScroll) {
      out.scrollTop = out.scrollHeight;
    }
  }

  function feedTextDecoderMessage(msg) {
    const cfg = TEXT_DECODER_MODES[state.mode];
    if (!cfg || !msg) return;
    const proto = String(msg.protocol || '').toUpperCase();
    // Ignore unrelated system / broadcast / tone notifications
    if (proto === 'SYS' || proto === 'AUDIO' || proto === 'FAV' || proto === 'CTCSS' || proto === 'DCS' || proto === 'RDS' || proto.startsWith('DAB')) {
      return;
    }

    if (msg.kind === 'status') {
      const stEl = $('td-status');
      if (stEl && msg.text) stEl.textContent = msg.text;
      return;
    }

    const txt = String(msg.text || '');
    if (!txt.trim()) return;

    if (cfg.stream) {
      if (msg.source && $('td-status')) {
        $('td-status').textContent = `Odbiór aktywny (${msg.source})`;
      } else if ($('td-status')) {
        $('td-status').textContent = 'Odbiór tekstu aktywny';
      }
      const sep = state.tdStreamText && !state.tdStreamText.endsWith(' ') && !state.tdStreamText.endsWith('\n') && !txt.startsWith(' ') ? ' ' : '';
      state.tdStreamText += sep + txt;
      if (state.tdStreamText.length > 8000) {
        state.tdStreamText = state.tdStreamText.slice(-6500);
      }
    } else {
      const ts = new Date(msg.timestamp_ms || Date.now()).toTimeString().slice(0, 8);
      const meta = msg.source
        ? `${msg.source}${msg.target ? ' → ' + msg.target : ''}`
        : proto;
      state.tdItems.push({ ts, meta, text: txt });
      if (state.tdItems.length > 120) state.tdItems.shift();
      if ($('td-status')) $('td-status').textContent = `Ostatni odbiór: ${ts}`;
    }
    renderTextDecoderOutput();
  }

  // ---- Broadcast Bars (FM RDS + DAB+ + Live Text Decoder + ISM 433 Sensors) ----
  function updateBroadcastBars() {
    const f = state.tuneFreqHz;
    const isFmBand = state.mode === 'wfm' || (f >= 87_400_000 && f <= 108_100_000);
    const isDabBand = state.mode === 'dab' || (f >= 174_000_000 && f <= 240_000_000);
    $('fm-broadcast-bar').classList.toggle('hidden', !isFmBand);
    $('dab-ensemble-bar').classList.toggle('hidden', !isDabBand);
    updateTextDecoderBar();
    updateSstvViewerBar();
    updateAprsStationBar();
    updateIsm433SensorBar();
    syncActiveBandForFreq(f, state.mode);

    if (isDabBand && state.dabChannels.length) {
      const match = state.dabChannels.find(([_, cf]) => Math.abs(cf - f) <= 400_000);
      if (match) {
        const [chName, chFreq] = match;
        state.activeDabChannel = chName;
        $('dab-quick-ch').value = chName;
        if ($('mob-dab-ch-sel')) $('mob-dab-ch-sel').value = chName;
        $('dab-ens-ch').textContent = `DAB+ ${chName}`;
        if (state.dabEnsembles[chName]) {
          renderDabEnsemble(state.dabEnsembles[chName]);
        } else if (state.mode === 'dab' && state.lastAutoProbedDabCh !== chName) {
          state.lastAutoProbedDabCh = chName;
          probeDabChannel(chName, chFreq);
        }
      }
    }
    updateBookmarkPreview();
    updateMobileNowPlaying();
  }

  function applyRdsUi(rds) {
    state.rds = rds;
    const tag = $('rds-sync-badge');
    tag.classList.toggle('locked', !!rds.synced);
    tag.textContent = rds.synced ? 'RDS LOCK' : 'RDS';
    $('rds-ps').textContent = rds.ps ? rds.ps.padEnd(8, ' ') : '--------';
    $('rds-pi').textContent = rds.pi ? `PI:${rds.pi}` : 'PI:----';
    $('rds-pty').textContent = rds.pty_name || 'Brak PTY';
    $('rds-tp').className = rds.tp ? 'ind on' : 'ind';
    $('rds-ta').className = rds.ta ? 'ind stereo-on' : 'ind';
    $('rds-rt').textContent = rds.rt ? rds.rt : (rds.synced ? `RDS aktywny (${rds.groups_ok} grup)` : 'Oczekiwanie na sygnał RDS (57 kHz)...');

    const logoEl = $('rds-station-logo');
    const logoName = (rds.ps || '').trim();
    const logoPi = rds.pi || '';
    const logoKey = logoPi ? `pi:${logoPi}` : (logoName.length >= 2 ? `ps:${logoName}` : '');
    if (logoEl) {
      if (logoKey) {
        if (state.lastRdsLogoKey !== logoKey) {
          state.lastRdsLogoKey = logoKey;
          logoEl.src = `/api/station/logo?name=${encodeURIComponent(logoName)}&pi=${encodeURIComponent(logoPi)}`;
        }
        logoEl.classList.remove('hidden');
      } else {
        state.lastRdsLogoKey = '';
        logoEl.classList.add('hidden');
      }
    }

    const afEl = $('rds-af');
    if (rds.af_mhz && rds.af_mhz.length) {
      afEl.innerHTML = '<span style="font-size:10px;color:var(--text-3)">AF:</span> ' +
        rds.af_mhz.map((m) => `<button class="af-chip" data-mhz="${m}">${m.toFixed(1)} MHz</button>`).join('');
      afEl.querySelectorAll('.af-chip').forEach((b) => {
        b.onclick = () => {
          selectMode('wfm');
          tuneSmart(Math.round(Number(b.dataset.mhz) * 1e6));
        };
      });
    } else {
      afEl.innerHTML = '';
    }

    updateMobileNowPlaying();
  }

  function renderDabEnsemble(ens) {
    state.dabEnsembles[ens.channel] = ens;
    state.activeDabChannel = ens.channel;
    $('dab-ens-ch').textContent = `DAB+ ${ens.channel}`;
    $('dab-ens-name').textContent = ens.ensemble_name || `Multipleks ${ens.channel}`;
    $('dab-ens-note').textContent = ens.status_note || '';

    const grid = $('dab-services-grid');
    if (!ens.services || !ens.services.length) {
      grid.innerHTML = `<div class="mode-desc">${escapeHtml(ens.status_note || 'Brak wczytanych stacji.')}</div>`;
    } else {
      grid.innerHTML = ens.services.map((s) => `
        <div class="dab-svc-card ${ens.active_sid === s.sid ? 'active' : ''}" data-sid="${escapeHtml(s.sid)}">
          <img class="dab-svc-icon" src="${escapeHtml(s.icon_url)}" alt="${escapeHtml(s.name)}" />
          <div class="dab-svc-meta">
            <div class="dab-svc-name">${escapeHtml(s.name)}</div>
            <div class="dab-svc-sub">${escapeHtml(s.codec)} • ${s.bitrate_kbps}k ${s.has_mot_icon ? ico('i-image') + ' MOT' : ''}</div>
            ${s.dls ? `<div class="dab-svc-sub">${escapeHtml(s.dls)}</div>` : ''}
          </div>
          <button class="btn btn-icon btn-sm btn-save-dab" data-name="${escapeHtml(s.name)}" data-freq="${ens.freq_hz}" title="Zapisz">${ico('i-star')}</button>
        </div>
      `).join('');

      grid.querySelectorAll('.dab-svc-card').forEach((card) => {
        card.onclick = (e) => {
          if (e.target.closest('.btn-save-dab')) return;
          selectDabService(ens, card.dataset.sid);
        };
      });
      grid.querySelectorAll('.btn-save-dab').forEach((btn) => {
        btn.onclick = (e) => {
          e.stopPropagation();
          quickSaveChannel(btn.dataset.name, Number(btn.dataset.freq), 'dab', `DAB+ ${ens.channel}`);
        };
      });
    }

    updateMobileNowPlaying();
    if (state.activeView === 'stations') renderMobileDabPanel();
  }

  function selectDabService(ens, sidStr) {
    ens.active_sid = sidStr;
    const sidNum = Number(sidStr);
    if (Number.isFinite(sidNum)) {
      sendJson({ type: 'dab_select', sid: sidNum });
    }
    renderDabEnsemble(ens);
    const svc = (ens.services || []).find((s) => s.sid === sidStr);
    if (svc) {
      appendDigitalLog({ protocol: 'DAB+', kind: 'status', text: `Odtwarzanie: ${svc.name} (${ens.channel})` });
    }
  }

  async function probeDabChannel(chName, freqHz) {
    const f = Number(freqHz) || 0;
    const inDabBand = (f >= 174_000_000 && f <= 240_000_000) || (f >= 1_452_000_000 && f <= 1_492_000_000);
    if (!inDabBand) {
      if ($('dab-ens-note')) $('dab-ens-note').textContent = 'Częstotliwość poza pasmem DAB+ (174–240 MHz). Wybierz kanał DAB+ z listy.';
      return;
    }
    if (state.dabProbeInFlight) return;
    state.dabProbeInFlight = true;
    $('dab-ens-note').textContent = `Synchronizacja OFDM/FIC dla kanału ${chName}...`;
    if ($('mob-dab-status')) $('mob-dab-status').textContent = `Pobieranie stacji dla kanału ${chName}...`;
    try {
      const ens = await apiFetch('/api/dab/probe', {
        method: 'POST',
        body: JSON.stringify({ freq_hz: freqHz, channel: chName }),
      }).then((r) => r.json());
      if (ens && ens.channel) renderDabEnsemble(ens);
    } catch (e) {
      $('dab-ens-note').textContent = 'Błąd pobierania multipleksu DAB+: ' + e;
    } finally {
      state.dabProbeInFlight = false;
    }
  }

  // ---- Auth UI, Admin Users & Saved Channels ----
  function applyAuthUi(user) {
    state.user = user;
    state.favoriteBands = (user && Array.isArray(user.favorite_bands)) ? [...user.favorite_bands] : [];
    const pillLbl = $('user-pill-label');
    if (state.presets && state.presets.length) renderPresets(state.presets);
    if (user) {
      if (pillLbl) pillLbl.textContent = user.username;
      if ($('acc-role-badge')) $('acc-role-badge').textContent = user.role === 'admin' ? 'Administrator' : 'Użytkownik';
      if ($('acc-logged-name')) $('acc-logged-name').textContent = user.username;
      if ($('acc-logged-role')) $('acc-logged-role').textContent = `Rola: ${user.role === 'admin' ? 'Administrator' : 'Użytkownik'} • Sesja 90 dni`;
      const canMapAdmin = hasPerm('feat_map_admin');
      const canUsers = hasPerm('tab_users');
      const canFeedback = hasPerm('tab_feedback');
      const canManage = hasPerm('tab_manage');

      // Enforce per-tab granular visibility on desktop Settings sidebar
      document.querySelectorAll('.unifi-nav-item[data-pane]').forEach((btn) => {
        btn.classList.toggle('hidden', !hasPanePerm(btn.dataset.pane));
      });
      const anyAdminPane = ADMIN_PANES_ORDER.some((p) => hasPanePerm(p));
      if ($('unifi-nav-admin-group')) $('unifi-nav-admin-group').classList.toggle('hidden', !anyAdminPane);
      if ($('admin-users-card')) $('admin-users-card').classList.toggle('hidden', !canUsers);
      if ($('admin-feedback-card')) $('admin-feedback-card').classList.toggle('hidden', !canFeedback);
      if ($('map-admin-qth-card')) $('map-admin-qth-card').classList.toggle('hidden', !canMapAdmin);
      if ($('btn-map-clear')) $('btn-map-clear').classList.toggle('hidden', !canMapAdmin);
      if ($('admin-danger-zone')) $('admin-danger-zone').classList.toggle('hidden', !canManage);

      // Enforce per-feature granular visibility across app
      document.querySelectorAll('.nav-tab[data-view="map"], .mnav-tab[data-view="map"]').forEach((b) => {
        b.classList.toggle('hidden', !hasPerm('feat_map'));
      });
      document.querySelectorAll('.nav-tab[data-view="replay"], .mnav-tab[data-view="replay"]').forEach((b) => {
        b.classList.toggle('hidden', !hasPerm('feat_recording'));
      });
      if ($('btn-advanced-mode')) $('btn-advanced-mode').classList.toggle('hidden', !hasPerm('feat_advanced_mode'));
      if ($('btn-feedback-open')) $('btn-feedback-open').classList.toggle('hidden', !hasPerm('feat_feedback'));
      if ($('btn-iptv-decoder-mode')) $('btn-iptv-decoder-mode').classList.toggle('hidden', !hasPerm('feat_iptv'));
      document.querySelectorAll('[data-mode="iptv"]').forEach((b) => b.classList.toggle('hidden', !hasPerm('feat_iptv')));
      if ($('bank-scanner-bar')) $('bank-scanner-bar').classList.toggle('hidden', !hasPerm('feat_scanner'));
      if ($('btn-scan-toggle')) $('btn-scan-toggle').classList.toggle('hidden', !hasPerm('feat_scanner'));
      if ($('btn-scan-manage')) $('btn-scan-manage').classList.toggle('hidden', !hasPerm('feat_scanner'));
      if ($('btn-scan-manage-inline')) $('btn-scan-manage-inline').classList.toggle('hidden', !hasPerm('feat_scanner'));
      for (const id of ['btn-mob-scan-fm', 'btn-mob-scan-dab', 'btn-fm-scan', 'btn-dab-scan']) {
        if ($(id)) $(id).classList.toggle('hidden', !hasPerm('feat_fm_dab_scan'));
      }
      if ($('btn-sstv-clear')) $('btn-sstv-clear').classList.toggle('hidden', !hasPerm('feat_sstv_clear'));
      if ($('btn-ism433-clear')) $('btn-ism433-clear').classList.toggle('hidden', !hasPerm('feat_sstv_clear'));

      state.userGroups = Array.isArray(user.groups) ? user.groups : [];
      state.scanLists = Array.isArray(user.scan_lists) ? user.scan_lists : [];
      state.activeSettingsPane = firstAllowedSettingsPane();
      rebuildMobileSettingsSelect();
      renderUserChannelsCard();
      refreshScanListSelector();
      renderBookmarks(user.bookmarks || []);
      loadPresetsCatalog();
      loadDmrHotspotStatus();
      loadRecordingsData();
      if (canUsers) loadAdminUsers();
      if (canFeedback) loadAdminFeedback();
    }
    updateBookmarkPreview();
  }

  function updateBookmarkPreview() {
    const el = $('bm-cur-preview');
    if (!el) return;
    const rdsHint = state.rds && state.rds.ps ? ` • ${state.rds.ps}` : '';
    const modeSpec = state.modes.find((m) => m.id === state.mode);
    const modeLabel = modeSpec ? modeSpec.label : state.mode.toUpperCase();
    el.textContent = `${(state.tuneFreqHz / 1e6).toFixed(4)} MHz [${modeLabel}]${rdsHint}`;
  }

  function renderBookmarks(list) {
    if ($('bm-count-badge')) $('bm-count-badge').textContent = `${list.length} kanałów`;
    const el = $('bm-list');
    if (!el) {
      if (state.activeView === 'stations') renderMobileFavPanel();
      return;
    }
    if (!list.length) {
      el.innerHTML = '<div class="mode-desc">Brak zapisanych kanałów. Kliknij gwiazdkę przy częstotliwości lub zapisz powyżej.</div>';
    } else {
      el.innerHTML = list.map((b) => `
        <div class="scan-row">
          <div class="scan-info">
            <div><span class="scan-freq">${escapeHtml(b.name)}</span> <span class="pill">${escapeHtml(b.mode).toUpperCase()}</span></div>
            <div class="scan-sub">${(b.freq_hz / 1e6).toFixed(4)} MHz${b.station_tag ? ' • ' + escapeHtml(b.station_tag) : ''}${b.notes ? ' — ' + escapeHtml(b.notes) : ''}</div>
          </div>
          <div class="tab-btns">
            <button class="btn btn-sm btn-primary bm-tune" data-id="${b.id}">${ico('i-play')} Słuchaj</button>
            <button class="btn btn-icon btn-sm bm-del" data-id="${b.id}" title="Usuń">${ico('i-trash')}</button>
          </div>
        </div>
      `).join('');
      el.querySelectorAll('.bm-tune').forEach((btn) => {
        btn.onclick = () => {
          const b = list.find((x) => x.id === btn.dataset.id);
          if (!b) return;
          switchView('sdr');
          selectMode(b.mode, { autoTune: false });
          state.lowCutHz = b.low_cut_hz;
          state.highCutHz = b.high_cut_hz;
          sendJson({ type: 'filter', low_cut_hz: b.low_cut_hz, high_cut_hz: b.high_cut_hz });
          tuneSmart(b.freq_hz);
          if (!state.audioActive) toggleAudio();
        };
      });
      el.querySelectorAll('.bm-del').forEach((btn) => {
        btn.onclick = async () => {
          await apiFetch(`/api/bookmarks/${btn.dataset.id}`, { method: 'DELETE' });
          await refreshUserMe();
        };
      });
    }
    if (state.activeView === 'stations') renderMobileFavPanel();
  }

  async function refreshUserMe() {
    const res = await apiFetch('/api/auth/me').then((r) => r.json());
    if (res && res.user) applyAuthUi(res.user);
  }

  async function quickSaveChannel(defaultName, freqHz, mode, tag) {
    const suggested = defaultName || (state.rds && state.rds.ps ? state.rds.ps : `${(freqHz / 1e6).toFixed(3)} MHz`);
    const name = prompt('Nazwa zapisywanego kanału:', suggested);
    if (!name || !name.trim()) return;
    const res = await apiFetch('/api/bookmarks', {
      method: 'POST',
      body: JSON.stringify({
        name: name.trim(),
        freq_hz: freqHz,
        mode,
        low_cut_hz: state.lowCutHz,
        high_cut_hz: state.highCutHz,
        notes: '',
        station_tag: tag || (state.rds && state.rds.ps ? `RDS:${state.rds.ps}` : null),
      }),
    }).then((r) => r.json());
    if (res.ok) {
      await refreshUserMe();
      appendDigitalLog({ protocol: 'FAV', kind: 'status', text: `Zapisano kanał '${name.trim()}'.` });
    }
  }

  function openUserPermissionEditor(username) {
    const u = (state.admUsersCache || []).find((x) => x.username === username);
    if (!u) return;
    state.admPermEditingUser = u.username;
    state.admPermDraft = { ...(u.permissions || {}) };
    renderAdminUsersList();
    renderUserPermissionEditor();
  }

  function renderUserPermissionEditor() {
    const panel = $('adm-perm-panel');
    if (!panel) return;
    const u = (state.admUsersCache || []).find((x) => x.username === state.admPermEditingUser);
    if (!u) {
      panel.classList.add('hidden');
      return;
    }
    panel.classList.remove('hidden');
    const isAdm = u.role === 'admin';
    if ($('adm-perm-title')) $('adm-perm-title').textContent = `Uprawnienia: ${u.username}`;
    if ($('adm-perm-role-pill')) {
      $('adm-perm-role-pill').textContent = isAdm ? 'Administrator' : 'Użytkownik';
      $('adm-perm-role-pill').className = isAdm ? 'pill pill-accent' : 'pill';
    }
    const ovCount = Object.values(state.admPermDraft || {}).filter((v) => v === 'allow' || v === 'deny').length;
    if ($('adm-perm-ov-count')) {
      $('adm-perm-ov-count').textContent = ovCount === 0 ? 'Wszystkie domyślne z rangi' : `Nadpisania: ${ovCount}`;
    }

    const catalog = state.admPermCatalog || [];
    const groups = [
      { id: 'settings', title: 'Zakładki Ustawień (osobny dostęp do każdej zakładki)' },
      { id: 'features', title: 'Funkcje Aplikacji (osobny dostęp do każdej funkcji)' },
    ];
    const wrap = $('adm-perm-groups');
    if (!wrap) return;
    wrap.innerHTML = groups.map((g) => {
      const items = catalog.filter((p) => p.group === g.id);
      return `<div>
        <div class="perm-group-title">${escapeHtml(g.title)}</div>
        ${items.map((p) => {
        const cur = state.admPermDraft[p.key] || 'default';
        const roleDef = isAdm ? !!p.default_admin : !!p.default_user;
        const eff = cur === 'allow' ? true : cur === 'deny' ? false : roleDef;
        const effHint = cur === 'default'
          ? `Domyślnie → ${roleDef ? 'Zezwolono' : 'Odmówiono'}`
          : (cur === 'allow' ? 'Zezwolono (nadpisane)' : 'Odmówiono (nadpisane)');
        return `<div class="perm-row">
            <div class="perm-row-info">
              <div class="perm-row-name">
                <span>${escapeHtml(p.label)}</span>
                <span class="perm-eff-hint ${eff ? 'is-allow' : 'is-deny'}">${escapeHtml(effHint)}</span>
              </div>
              <div class="perm-row-desc">${escapeHtml(p.description)}</div>
            </div>
            <div class="perm-tri" role="group" aria-label="${escapeHtml(p.label)}">
              <button type="button" class="perm-tri-btn is-deny${cur === 'deny' ? ' active' : ''}" data-pkey="${escapeHtml(p.key)}" data-pval="deny" title="Odmówiono">✕</button>
              <button type="button" class="perm-tri-btn is-default${cur === 'default' ? ' active' : ''}" data-pkey="${escapeHtml(p.key)}" data-pval="default" title="Domyślnie (z rangi: ${roleDef ? 'Zezwolono' : 'Odmówiono'})">/</button>
              <button type="button" class="perm-tri-btn is-allow${cur === 'allow' ? ' active' : ''}" data-pkey="${escapeHtml(p.key)}" data-pval="allow" title="Zezwolono">✓</button>
            </div>
          </div>`;
      }).join('')}
      </div>`;
    }).join('');

    wrap.querySelectorAll('.perm-tri-btn').forEach((btn) => {
      btn.onclick = () => {
        const k = btn.dataset.pkey;
        const v = btn.dataset.pval;
        if (v === 'default') delete state.admPermDraft[k];
        else state.admPermDraft[k] = v;
        if ($('adm-perm-msg')) $('adm-perm-msg').textContent = 'Niezapisane zmiany';
        renderUserPermissionEditor();
      };
    });
  }

  function renderAdminUsersList() {
    const el = $('adm-users-list');
    if (!el) return;
    const users = state.admUsersCache || [];
    const adminCount = users.filter((u) => u.role === 'admin').length;
    const curUser = state.user ? String(state.user.username || '').toLowerCase() : '';
    el.innerHTML = users.map((u) => {
      const isAdm = u.role === 'admin';
      const isSoleAdmin = isAdm && adminCount <= 1;
      const isSel = state.admPermEditingUser === u.username;
      const ovCnt = Object.keys(u.permissions || {}).length;
      const grpTxt = u.groups_count ? ` (${u.groups_count} gr.)` : '';
      const ovBadge = ovCnt > 0 ? `<span class="pill" title="Indywidualne nadpisania uprawnień">Permisje: ${ovCnt}</span>` : '';
      const roleBtn = isAdm
        ? `<button type="button" class="btn btn-sm adm-role-user" data-u="${escapeHtml(u.username)}" data-role="user" ${isSoleAdmin ? 'disabled title="Nie można odebrać uprawnień jedynemu administratorowi"' : 'title="Zmień rolę na zwykłego użytkownika"'}>Odbierz Admina</button>`
        : `<button type="button" class="btn btn-sm btn-primary adm-role-user" data-u="${escapeHtml(u.username)}" data-role="admin" title="Nadaj pełne uprawnienia administratora">Nadaj Admina</button>`;
      const delDisabled = isSoleAdmin ? 'disabled title="Nie można usunąć jedynego administratora"' : '';
      return `
        <div class="drv-item adm-user-row${isSel ? ' is-selected' : ''}" data-u="${escapeHtml(u.username)}" title="Kliknij, aby edytować uprawnienia konta">
          <div>
            <strong>${escapeHtml(u.username)}</strong>
            <span class="pill${isAdm ? ' pill-accent' : ''}">${isAdm ? 'Admin' : 'Użytkownik'}</span>
            ${ovBadge}
            <span class="tool-hint"> • Kanały: ${u.bookmarks_count}${grpTxt}</span>
          </div>
          <div style="display:flex;gap:6px;flex-wrap:wrap">
            <button type="button" class="btn btn-sm adm-perm-open" data-u="${escapeHtml(u.username)}" title="Zarządzaj uprawnieniami zakładek i funkcji">${ico('i-sliders')} Permisje</button>
            ${roleBtn}
            <button type="button" class="btn btn-sm btn-danger adm-del-user" data-u="${escapeHtml(u.username)}" ${delDisabled}>${ico('i-trash')} Usuń</button>
          </div>
        </div>
      `;
    }).join('');

    el.querySelectorAll('.adm-user-row').forEach((row) => {
      row.onclick = (e) => {
        if (e.target && e.target.closest && e.target.closest('button')) return;
        openUserPermissionEditor(row.dataset.u);
      };
    });
    el.querySelectorAll('.adm-perm-open').forEach((btn) => {
      btn.onclick = (e) => {
        e.stopPropagation();
        openUserPermissionEditor(btn.dataset.u);
      };
    });
    el.querySelectorAll('.adm-role-user').forEach((btn) => {
      btn.onclick = async (e) => {
        e.stopPropagation();
        const target = btn.dataset.u;
        const nextRole = btn.dataset.role;
        const ask = nextRole === 'admin'
          ? `Nadać kontu '${target}' uprawnienia administratora?`
          : `Odebrać kontu '${target}' uprawnienia administratora?`;
        if (!confirm(ask)) return;
        const r = await apiFetch(`/api/admin/users/${encodeURIComponent(target)}/role`, {
          method: 'POST',
          body: JSON.stringify({ role: nextRole }),
        }).then((x) => x.json());
        $('adm-msg').textContent = r.message || '';
        if (r.ok && String(target || '').toLowerCase() === curUser) {
          await refreshUserMe();
        } else {
          await loadAdminUsers();
        }
      };
    });
    el.querySelectorAll('.adm-del-user').forEach((btn) => {
      btn.onclick = async (e) => {
        e.stopPropagation();
        if (!confirm(`Usunąć konto '${btn.dataset.u}'?`)) return;
        const r = await apiFetch(`/api/admin/users/${encodeURIComponent(btn.dataset.u)}`, { method: 'DELETE' }).then((x) => x.json());
        $('adm-msg').textContent = r.message || '';
        if (state.admPermEditingUser === btn.dataset.u) state.admPermEditingUser = null;
        await loadAdminUsers();
      };
    });
  }

  async function loadAdminUsers() {
    try {
      const res = await apiFetch('/api/admin/users').then((r) => r.json());
      if (!res.ok) return;
      state.admUsersCache = Array.isArray(res.users) ? res.users : [];
      if (Array.isArray(res.catalog)) state.admPermCatalog = res.catalog;
      renderAdminUsersList();
      if (state.admPermEditingUser) {
        const stillExists = state.admUsersCache.find((x) => x.username === state.admPermEditingUser);
        if (stillExists) {
          state.admPermDraft = { ...(stillExists.permissions || {}) };
          renderUserPermissionEditor();
        } else {
          state.admPermEditingUser = null;
          renderUserPermissionEditor();
        }
      }
    } catch (_) { }
  }

  if ($('btn-adm-perm-close')) $('btn-adm-perm-close').onclick = () => {
    state.admPermEditingUser = null;
    renderAdminUsersList();
    renderUserPermissionEditor();
  };
  if ($('btn-adm-perm-reset')) $('btn-adm-perm-reset').onclick = () => {
    state.admPermDraft = {};
    if ($('adm-perm-msg')) $('adm-perm-msg').textContent = 'Przywrócono domyślne (kliknij Zapisz)';
    renderUserPermissionEditor();
  };
  if ($('btn-adm-perm-save')) $('btn-adm-perm-save').onclick = async () => {
    const target = state.admPermEditingUser;
    if (!target) return;
    const payload = {};
    for (const p of (state.admPermCatalog || [])) {
      const v = state.admPermDraft[p.key];
      payload[p.key] = (v === 'allow' || v === 'deny') ? v : null;
    }
    try {
      const r = await apiFetch(`/api/admin/users/${encodeURIComponent(target)}/permissions`, {
        method: 'POST',
        body: JSON.stringify({ permissions: payload }),
      }).then((x) => x.json());
      if ($('adm-perm-msg')) $('adm-perm-msg').textContent = r.message || '';
      if (r.ok) {
        const curUser = state.user ? String(state.user.username || '').toLowerCase() : '';
        await loadAdminUsers();
        if (String(target).toLowerCase() === curUser) {
          await refreshUserMe();
        }
      }
    } catch (err) {
      if ($('adm-perm-msg')) $('adm-perm-msg').textContent = 'Błąd zapisu uprawnień.';
    }
  };

  function formatFeedbackTime(unixSec) {
    if (!unixSec) return '—';
    try {
      return new Date(unixSec * 1000).toLocaleString('pl-PL', {
        year: 'numeric',
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
      });
    } catch (_) {
      return String(unixSec);
    }
  }

  function updateFeedbackBadge(count) {
    const badge = $('adm-fb-nav-badge');
    if (badge) {
      badge.textContent = String(count);
      badge.classList.toggle('hidden', count <= 0);
    }
    const mobFbBadge = $('unifi-mob-dd-fb-badge');
    if (mobFbBadge) {
      mobFbBadge.textContent = String(count);
      mobFbBadge.classList.toggle('hidden', count <= 0);
    }
    const mobTrigBadge = $('unifi-mob-dd-badge');
    if (mobTrigBadge) {
      mobTrigBadge.textContent = String(count);
      mobTrigBadge.classList.toggle('hidden', !(state.activeSettingsPane === 'feedback' && count > 0));
    }
    if ($('adm-fb-count')) {
      $('adm-fb-count').textContent = String(count);
    }
  }

  function renderAdminFeedback() {
    const el = $('adm-fb-list');
    if (!el) return;
    const filter = $('adm-fb-filter') ? $('adm-fb-filter').value : 'all';
    const allItems = Array.isArray(state.adminFeedback) ? state.adminFeedback : [];
    updateFeedbackBadge(allItems.length);

    const items = filter === 'all' ? allItems : allItems.filter((it) => it.kind === filter);
    if (!items.length) {
      const emptyTxt = filter === 'bug'
        ? 'Brak zgłoszonych błędów.'
        : filter === 'suggestion'
          ? 'Brak propozycji zmian.'
          : 'Brak zgłoszeń od użytkowników.';
      el.innerHTML = `<div class="mode-desc" style="padding:12px 0">${emptyTxt}</div>`;
      return;
    }

    el.innerHTML = items.map((it) => {
      const isBug = it.kind === 'bug';
      const kindCls = isBug ? 'is-bug' : 'is-suggestion';
      const kindIco = isBug ? 'i-bug' : 'i-lightbulb';
      const kindLbl = isBug ? 'Błąd' : 'Propozycja zmiany';
      const titleHtml = it.title ? `<div class="fb-item-title">${escapeHtml(it.title)}</div>` : '';
      const deviceChip = it.device
        ? `<span class="fb-meta-chip">${escapeHtml(it.device)}</span>`
        : '';
      const verChip = it.app_version
        ? `<span class="fb-meta-chip tnum">v${escapeHtml(it.app_version)}</span>`
        : '';
      return `
        <article class="fb-item-card">
          <div class="fb-item-head">
            <div class="fb-item-head-left">
              <div class="fb-item-top-row">
                <span class="fb-kind-pill ${kindCls}">${ico(kindIco)} ${kindLbl}</span>
                ${titleHtml}
              </div>
              <div class="fb-item-meta">
                <span class="fb-meta-chip">${ico('i-user')} <strong>${escapeHtml(it.username || '—')}</strong></span>
                <span class="fb-meta-chip tnum">${ico('i-clock')} ${escapeHtml(formatFeedbackTime(it.created_at))}</span>
                ${deviceChip}
                ${verChip}
              </div>
            </div>
            <button type="button" class="btn btn-sm btn-danger adm-del-fb" data-id="${escapeHtml(it.id)}" title="Usuń zgłoszenie">${ico('i-trash')} Usuń</button>
          </div>
          <div class="fb-item-body">${escapeHtml(it.message || '')}</div>
        </article>
      `;
    }).join('');

    el.querySelectorAll('.adm-del-fb').forEach((btn) => {
      btn.onclick = async () => {
        if (!confirm('Czy na pewno usunąć to zgłoszenie?')) return;
        btn.disabled = true;
        try {
          const r = await apiFetch(`/api/admin/feedback/${encodeURIComponent(btn.dataset.id)}`, {
            method: 'DELETE',
          }).then((x) => x.json());
          if ($('adm-fb-msg')) $('adm-fb-msg').textContent = (r && r.message) || '';
          await loadAdminFeedback();
        } catch (_) {
          btn.disabled = false;
          if ($('adm-fb-msg')) $('adm-fb-msg').textContent = 'Nie udało się usunąć zgłoszenia.';
        }
      };
    });
  }

  async function loadAdminFeedback() {
    if (!state.user || state.user.role !== 'admin') return;
    try {
      const res = await apiFetch('/api/admin/feedback').then((r) => r.json());
      if (!res || !res.ok) return;
      state.adminFeedback = Array.isArray(res.items) ? res.items : [];
      renderAdminFeedback();
    } catch (_) { }
  }

  // ---- FM & DAB+ Scanners UI (Desktop + Mobile Sync) ----
  async function runFmScan() {
    const btn = $('btn-scan-fm');
    const mbtn = $('btn-mob-scan-fm');
    if (btn) btn.disabled = true;
    if (mbtn) mbtn.disabled = true;
    const txt = 'Skanowanie 87.5–108.0 MHz + odczyt RDS...';
    $('fm-scan-status').textContent = txt;
    if ($('mob-fm-status')) $('mob-fm-status').textContent = txt;
    try {
      const res = await apiFetch('/api/scan/fm', { method: 'POST' }).then((r) => r.json());
      $('fm-scan-status').textContent = res.message;
      if ($('mob-fm-status')) $('mob-fm-status').textContent = res.message;
      renderFmScanList(res.stations || []);
    } catch (e) {
      $('fm-scan-status').textContent = 'Błąd skanowania FM: ' + e;
    } finally {
      if (btn) btn.disabled = false;
      if (mbtn) mbtn.disabled = false;
    }
  }

  function renderFmScanList(stations) {
    state.fmStations = stations || [];
    const saveAllBtn = $('btn-save-all-fm');
    if (saveAllBtn) saveAllBtn.classList.toggle('hidden', !state.fmStations.length);

    const el = $('fm-scan-list');
    if (!state.fmStations.length) {
      el.innerHTML = '<div class="mode-desc">Brak znalezionych stacji FM.</div>';
    } else {
      el.innerHTML = state.fmStations.map((s) => {
        const title = s.rds_ps ? `${escapeHtml(s.rds_ps)} (${s.freq_mhz.toFixed(1)} MHz)` : `${s.freq_mhz.toFixed(1)} MHz`;
        const metaParts = [`+${s.snr_db.toFixed(1)} dB`];
        if (s.rds_pty) metaParts.push(escapeHtml(s.rds_pty));
        if (s.rds_pi) metaParts.push(`PI:${escapeHtml(s.rds_pi)}`);
        const favName = s.rds_ps ? `${s.rds_ps} (${s.freq_mhz.toFixed(1)} MHz)` : `FM ${s.freq_mhz.toFixed(1)} MHz`;
        const favTag = s.rds_ps ? `RDS:${s.rds_ps}` : 'FM';
        const logoHtml = (s.rds_ps || s.rds_pi)
          ? `<img class="fm-scan-logo" loading="lazy" src="/api/station/logo?name=${encodeURIComponent(s.rds_ps || '')}&pi=${encodeURIComponent(s.rds_pi || '')}" alt="" />`
          : '';
        return `
        <div class="scan-row">
          <div class="scan-left">
            ${logoHtml}
            <div class="scan-info">
              <span class="scan-freq">${title}</span>
              <span class="scan-sub">${metaParts.join(' • ')}</span>
            </div>
          </div>
          <div class="tab-btns">
            <button class="btn btn-icon btn-sm btn-primary fm-go" data-f="${s.freq_hz}" title="Słuchaj">${ico('i-play')}</button>
            <button class="btn btn-icon btn-sm fm-fav" data-f="${s.freq_hz}" data-n="${escapeHtml(favName)}" data-tag="${escapeHtml(favTag)}" title="Zapisz">${ico('i-star')}</button>
          </div>
        </div>`;
      }).join('');
      el.querySelectorAll('.fm-go').forEach((b) => {
        b.onclick = () => {
          selectMode('wfm');
          tuneSmart(Number(b.dataset.f));
        };
      });
      el.querySelectorAll('.fm-fav').forEach((b) => {
        b.onclick = () => quickSaveChannel(b.dataset.n, Number(b.dataset.f), 'wfm', b.dataset.tag || 'FM');
      });
    }

    if (state.activeView === 'stations') renderMobileFmPanel();
    updateMobileNowPlaying();
  }

  async function saveAllFmToBookmarks() {
    if (!state.fmStations.length || !state.user) return;
    const existing = state.user.bookmarks || [];
    let added = 0;
    for (const s of state.fmStations) {
      if (existing.some((b) => b.mode === 'wfm' && Math.abs(b.freq_hz - s.freq_hz) <= 50_000)) continue;
      const name = s.rds_ps ? `${s.rds_ps} (${s.freq_mhz.toFixed(1)} MHz)` : `FM ${s.freq_mhz.toFixed(1)} MHz`;
      const res = await apiFetch('/api/bookmarks', {
        method: 'POST',
        body: JSON.stringify({
          name, freq_hz: s.freq_hz, mode: 'wfm', low_cut_hz: -110000, high_cut_hz: 110000,
          notes: s.rds_pty ? `RDS PTY: ${s.rds_pty}` : '',
          station_tag: s.rds_ps ? `RDS:${s.rds_ps}` : 'FM',
        }),
      }).then((r) => r.json());
      if (res.ok) added++;
    }
    await refreshUserMe();
    const msg = added > 0 ? `Zapisano ${added} stacji FM do konta.` : 'Wszystkie stacje FM są już zapisane.';
    $('fm-scan-status').textContent = msg;
    appendDigitalLog({ protocol: 'FAV', kind: 'status', text: msg });
  }

  async function runDabScan() {
    const btn = $('btn-scan-dab');
    const mbtn = $('btn-mob-scan-dab');
    if (btn) btn.disabled = true;
    if (mbtn) mbtn.disabled = true;
    const txt = 'Skanowanie DAB+ Band III (5A–13F)...';
    $('dab-scan-status').textContent = txt;
    if ($('mob-dab-status')) $('mob-dab-status').textContent = txt;
    try {
      const res = await apiFetch('/api/scan/dab', { method: 'POST' }).then((r) => r.json());
      $('dab-scan-status').textContent = res.message;
      if ($('mob-dab-status')) $('mob-dab-status').textContent = res.message;
      renderDabScanList(res.ensembles || []);
    } catch (e) {
      $('dab-scan-status').textContent = 'Błąd skanowania DAB+: ' + e;
    } finally {
      if (btn) btn.disabled = false;
      if (mbtn) mbtn.disabled = false;
    }
  }

  function renderDabScanList(ensembles) {
    state.dabScanList = ensembles || [];
    const el = $('dab-scan-list');
    if (!state.dabScanList.length) {
      el.innerHTML = '<div class="mode-desc">Nie wykryto multipleksów DAB+.</div>';
    } else {
      el.innerHTML = state.dabScanList.map((e) => `
        <div class="scan-row">
          <div class="scan-info">
            <span class="scan-freq">${escapeHtml(e.channel)} (${(e.freq_hz / 1e6).toFixed(3)} MHz) — ${escapeHtml(e.ensemble_name)}</span>
            <span class="scan-sub">SNR: +${e.snr_db.toFixed(1)} dB • Stacje: ${(e.services || []).length}</span>
          </div>
          <button class="btn btn-sm btn-primary dab-go" data-ch="${escapeHtml(e.channel)}" data-f="${e.freq_hz}">${ico('i-play')} Otwórz</button>
        </div>
      `).join('');
      el.querySelectorAll('.dab-go').forEach((b) => {
        b.onclick = () => {
          selectMode('dab');
          setTuneFreq(Number(b.dataset.f), true);
          probeDabChannel(b.dataset.ch, Number(b.dataset.f));
        };
      });
    }
    if (state.activeView === 'stations') renderMobileDabPanel();
  }

  // ---- Dedicated Mobile "Stacje" View Renderers ----
  function renderMobileStationsView() {
    renderMobileFmPanel();
    renderMobileDabPanel();
    renderMobileFavPanel();
  }

  function renderMobileFmPanel() {
    const el = $('mob-fm-list');
    if (!el) return;
    if (!state.fmStations.length) {
      el.innerHTML = '<div class="mode-desc" style="padding:12px">Kliknij „Skanuj FM”, aby znaleźć lokalne stacje z nazwami RDS i logotypami.</div>';
      return;
    }
    el.innerHTML = state.fmStations.map((s) => {
      const name = s.rds_ps || `${s.freq_mhz.toFixed(1)} MHz`;
      const isCur = state.mode === 'wfm' && Math.abs(s.freq_hz - state.tuneFreqHz) <= 55_000;
      const logoUrl = `/api/station/logo?name=${encodeURIComponent(s.rds_ps || '')}&pi=${encodeURIComponent(s.rds_pi || '')}`;
      return `
        <div class="mob-st-card ${isCur ? 'active' : ''}" data-f="${s.freq_hz}">
          <img class="mob-st-logo" loading="lazy" src="${logoUrl}" alt="" />
          <div class="mob-st-info">
            <div class="mob-st-name">${escapeHtml(name)}</div>
            <div class="mob-st-meta">${s.freq_mhz.toFixed(1)} MHz • +${s.snr_db.toFixed(1)} dB${s.rds_pty ? ' • ' + escapeHtml(s.rds_pty) : ''}</div>
          </div>
          <svg class="ico ico-dim"><use href="#i-play"/></svg>
        </div>`;
    }).join('');
    el.querySelectorAll('.mob-st-card').forEach((card) => {
      card.onclick = () => {
        selectMode('wfm');
        tuneSmart(Number(card.dataset.f));
        if (!state.audioActive) toggleAudio();
        switchView('sdr');
      };
    });
  }

  function renderMobileDabPanel() {
    const muxEl = $('mob-dab-mux-list');
    const svcEl = $('mob-dab-svc-list');
    if (!muxEl || !svcEl) return;

    muxEl.innerHTML = state.dabScanList.map((e) => `
      <div class="mob-st-card" data-ch="${escapeHtml(e.channel)}" data-f="${e.freq_hz}">
        <div class="mob-st-info">
          <div class="mob-st-name">Kanał ${escapeHtml(e.channel)} — ${escapeHtml(e.ensemble_name)}</div>
          <div class="mob-st-meta">${(e.freq_hz / 1e6).toFixed(3)} MHz • +${e.snr_db.toFixed(1)} dB</div>
        </div>
        <span class="pill">Otwórz</span>
      </div>
    `).join('');
    muxEl.querySelectorAll('.mob-st-card').forEach((card) => {
      card.onclick = () => {
        selectMode('dab');
        setTuneFreq(Number(card.dataset.f), true);
        probeDabChannel(card.dataset.ch, Number(card.dataset.f));
      };
    });

    const ens = state.activeDabChannel ? state.dabEnsembles[state.activeDabChannel] : Object.values(state.dabEnsembles)[0];
    if (!ens || !ens.services || !ens.services.length) {
      svcEl.innerHTML = '<div class="mode-desc" style="padding:8px">Wybierz kanał DAB+ z listy powyżej lub kliknij „Skanuj DAB+”.</div>';
      return;
    }
    svcEl.innerHTML = ens.services.map((s) => `
      <div class="mob-st-card ${ens.active_sid === s.sid ? 'active' : ''}" data-sid="${escapeHtml(s.sid)}">
        <img class="mob-st-logo" src="${escapeHtml(s.icon_url)}" alt="" />
        <div class="mob-st-info">
          <div class="mob-st-name">${escapeHtml(s.name)}</div>
          <div class="mob-st-meta">${escapeHtml(s.codec)} • ${s.bitrate_kbps}k${s.dls ? ' • ' + escapeHtml(s.dls) : ''}</div>
        </div>
        <svg class="ico ico-dim"><use href="#i-play"/></svg>
      </div>
    `).join('');
    svcEl.querySelectorAll('.mob-st-card').forEach((card) => {
      card.onclick = () => {
        selectMode('dab');
        setTuneFreq(ens.freq_hz, true);
        selectDabService(ens, card.dataset.sid);
        if (!state.audioActive) toggleAudio();
        switchView('sdr');
      };
    });
  }

  function renderMobileFavPanel() {
    const el = $('mob-fav-list');
    if (!el) return;
    const list = (state.user && state.user.bookmarks) || [];
    if ($('mob-fav-count')) $('mob-fav-count').textContent = `${list.length} kanałów`;
    if (!list.length) {
      el.innerHTML = '<div class="mode-desc" style="padding:12px">Brak zapisanych kanałów.</div>';
      return;
    }
    el.innerHTML = list.map((b) => `
      <div class="mob-st-card" data-id="${b.id}">
        <div class="mob-st-info">
          <div class="mob-st-name">${escapeHtml(b.name)}</div>
          <div class="mob-st-meta">${formatFreqDisplayExact(b.freq_hz)} • ${escapeHtml(b.mode).toUpperCase()}</div>
        </div>
        <svg class="ico ico-dim"><use href="#i-play"/></svg>
      </div>
    `).join('');
    el.querySelectorAll('.mob-st-card').forEach((card) => {
      card.onclick = () => {
        const b = list.find((x) => x.id === card.dataset.id);
        if (!b) return;
        selectMode(b.mode, { autoTune: false });
        tuneSmart(b.freq_hz);
        if (!state.audioActive) toggleAudio();
        switchView('sdr');
      };
    });
  }

  // ---- Interactive APRS.fi-Style RF Distance Map (OpenStreetMap Dark / Light / Topo via Leaflet) ----
  function applyMapTileLayer(map, style) {
    if (!map || !window.L) return;
    if (state.mapTileLayer) {
      try { map.removeLayer(state.mapTileLayer); } catch (_) { }
      state.mapTileLayer = null;
    }
    const s = style || state.mapTileStyle || 'dark';
    let url = 'https://tile.openstreetmap.org/{z}/{x}/{y}.png';
    let attr = '&copy; <a href="https://www.openstreetmap.org/copyright" target="_blank" rel="noopener">OpenStreetMap</a>';
    let maxZoom = 19;
    let subdomains = 'abc';
    if (s === 'topo') {
      url = 'https://{s}.tile.opentopomap.org/{z}/{x}/{y}.png';
      attr = '&copy; OpenStreetMap &copy; OpenTopoMap';
      maxZoom = 17;
      subdomains = 'abc';
    }
    const isDarkOsm = s === 'dark';
    state.mapTileLayer = L.tileLayer(url, { maxZoom, subdomains, attribution: attr }).addTo(map);
    const container = map.getContainer();
    if (container) container.classList.toggle('osm-dark-tiles', isDarkOsm);
    const box = $('rf-map-container');
    if (box) box.classList.toggle('is-light-map', !isDarkOsm);
  }

  function ensureMapInit() {
    const container = $('rf-map-container');
    if (!container) return;
    if (!window.L && !state.leafletMap) {
      ensureLeafletLoaded().then((ok) => {
        if (ok) {
          ensureMapInit();
          renderMap();
          if (state.mapHighlightCall) {
            focusStationOnMap(state.mapHighlightCall, false);
          }
        } else if ($('rf-map-fallback')) {
          $('rf-map-fallback').classList.remove('hidden');
        }
      });
      return;
    }
    if (window.L && !state.leafletMap) {
      const lat = state.mapQth.lat ?? 52.23;
      const lon = state.mapQth.lon ?? 19.0;
      const zoom = state.mapQth.lat != null ? 8 : 6;
      const map = L.map(container, { zoomControl: true, attributionControl: true }).setView([lat, lon], zoom);
      applyMapTileLayer(map, state.mapTileStyle);
      state.leafletLayer = L.layerGroup().addTo(map);
      state.leafletMap = map;

      map.on('click', (e) => {
        if (!state.mapPickMode) return;
        state.mapPickMode = false;
        $('map-pick-banner').classList.add('hidden');
        $('qth-lat-input').value = e.latlng.lat.toFixed(5);
        $('qth-lon-input').value = e.latlng.lng.toFixed(5);
        $('qth-msg').textContent = 'Wybrano punkt na mapie — kliknij „Zapisz QTH”.';
      });
    } else if (state.leafletMap) {
      state.leafletMap.invalidateSize();
    } else {
      $('rf-map-fallback').classList.remove('hidden');
    }
  }

  function compassDir(deg) {
    if (deg == null) return '';
    const dirs = ['N', 'NE', 'E', 'SE', 'S', 'SW', 'W', 'NW'];
    return dirs[Math.round(deg / 45) % 8];
  }

  function updateSstvViewerBar() {
    const bar = $('sstv-viewer-bar');
    if (!bar) return;
    const active = ['sstv', 'noaa_apt', 'meteor'].includes(state.mode);
    bar.classList.toggle('hidden', !active);
    if (active) {
      if ($('sstv-mode-badge')) {
        if (state.mode === 'noaa_apt') $('sstv-mode-badge').textContent = 'NOAA APT 137 MHz';
        else if (state.mode === 'meteor') $('sstv-mode-badge').textContent = 'METEOR-M2 LRPT';
        else if ($('sstv-mode-badge').textContent.includes('NOAA') || $('sstv-mode-badge').textContent.includes('METEOR')) {
          $('sstv-mode-badge').textContent = 'SSTV';
        }
      }
      if (!state.sstvLoaded) {
        loadSstvImages();
      }
      renderSstvGallery();
    }
  }

  async function loadSstvImages() {
    state.sstvLoaded = true;
    try {
      const r = await apiFetch('/api/sstv/images');
      if (r.ok) {
        const j = await r.json();
        if (Array.isArray(j.images)) {
          state.sstvImages = j.images;
          if (!state.sstvActiveId && state.sstvImages.length) {
            state.sstvActiveId = state.sstvImages[0].id;
          }
          renderSstvGallery();
        }
      }
    } catch (_) { }
  }

  function handleSstvStatus(st) {
    if (!st) return;
    const badge = $('sstv-mode-badge');
    const txt = $('sstv-status-text');
    const wrap = $('sstv-progress-wrap');
    const fill = $('sstv-progress-fill');
    if (badge && st.mode_name) badge.textContent = st.mode_name;
    if (txt && st.detail) txt.textContent = st.detail;
    if (wrap && fill) {
      const showProg = st.state === 'receiving' && st.progress_pct > 0;
      wrap.classList.toggle('hidden', !showProg);
      fill.style.width = `${Math.min(100, Math.max(0, st.progress_pct || 0))}%`;
    }
  }

  function renderSstvGallery() {
    const cnt = $('sstv-count-pill');
    const empty = $('sstv-empty-hint');
    const mainImg = $('sstv-main-img');
    const mainMeta = $('sstv-main-meta');
    const dlBtn = $('btn-sstv-download');
    const strip = $('sstv-gallery-strip');
    if (!cnt || !strip) return;

    const n = state.sstvImages.length;
    cnt.textContent = n === 1 ? '1 obraz' : `${n} obrazów`;
    const active = state.sstvImages.find((x) => x.id === state.sstvActiveId) || state.sstvImages[0] || null;

    if (!active) {
      if (empty) empty.classList.remove('hidden');
      if (mainImg) {
        mainImg.classList.add('hidden');
        mainImg.removeAttribute('src');
      }
      if (mainMeta) mainMeta.classList.add('hidden');
      if (dlBtn) dlBtn.classList.add('hidden');
      strip.innerHTML = '';
      if (typeof syncAdvancedSstvFrame === 'function') syncAdvancedSstvFrame();
      return;
    }

    state.sstvActiveId = active.id;
    if (empty) empty.classList.add('hidden');
    if (mainImg) {
      mainImg.src = active.png_data_url;
      mainImg.classList.remove('hidden');
    }
    const ts = new Date(active.timestamp_ms || Date.now()).toLocaleTimeString('pl-PL', { hour12: false });
    const fMhz = ((active.freq_hz || 0) / 1e6).toFixed(3);
    if (mainMeta) {
      mainMeta.textContent = `${active.mode_name} • ${active.width}×${active.height} • Sync ${active.quality_pct}% • ${fMhz} MHz • ${ts}`;
      mainMeta.classList.remove('hidden');
    }
    if ($('btn-sstv-download')) {
      $('btn-sstv-download').href = active.png_data_url;
      $('btn-sstv-download').download = `mandarinsdr-${active.short_name || 'sstv'}-${fMhz}MHz.png`;
      $('btn-sstv-download').classList.remove('hidden');
    }
    if (typeof syncAdvancedSstvFrame === 'function') syncAdvancedSstvFrame();

    strip.innerHTML = state.sstvImages.map((img) => {
      const sel = img.id === active.id ? ' active' : '';
      return `<button class="sstv-thumb${sel}" data-sstv-id="${escapeHtml(img.id)}" title="${escapeHtml(img.mode_name)} (${img.width}×${img.height})">
        <img src="${img.png_data_url}" alt="${escapeHtml(img.mode_name)}" />
        <span>${escapeHtml(img.mode_name)}</span>
      </button>`;
    }).join('');
    strip.querySelectorAll('.sstv-thumb').forEach((btn) => {
      btn.onclick = () => {
        state.sstvActiveId = btn.dataset.sstvId;
        renderSstvGallery();
      };
    });
  }

  function protoColor(proto) {
    const p = (proto || '').toUpperCase();
    if (p === 'APRS') return '#0a84ff';
    if (p === 'FT8' || p === 'FT4' || p === 'WSPR') return '#30d158';
    if (p === 'RTTY') return '#ff9f0a';
    if (p === 'ADS-B') return '#ffd60a';
    return '#bf5af2';
  }

  function aprsSymbolBadge(sym, proto) {
    const code = sym && sym.length >= 2 ? sym[1] : '';
    if (code === '#') return { glyph: '★', bg: '#2e7d32' }; // Digipeater (green star like aprs.fi)
    if (code === '&') return { glyph: 'IG', bg: '#0277bd' }; // IGate / LoRa gateway
    if (code === '_') return { glyph: 'WX', bg: '#00838f' }; // Weather station
    if (code === '-') return { glyph: 'H', bg: '#5e35b1' }; // House / Base
    if (code === '>' || code === 'k' || code === 'u') return { glyph: 'M', bg: '#d84315' }; // Mobile / Car
    if (code === 'O') return { glyph: 'B', bg: '#c2185b' }; // Balloon
    if (code === "'" || code === '^') return { glyph: '✈', bg: '#f57c00' }; // Aircraft
    if (code === '[') return { glyph: 'P', bg: '#6a1b9a' }; // Pedestrian
    if (code === 's' || code === 'Y') return { glyph: '⛵', bg: '#00695c' }; // Boat
    if (code === 'r') return { glyph: 'R', bg: '#1565c0' }; // Repeater
    const p = (proto || '').toUpperCase();
    if (p === 'FT8' || p === 'FT4' || p === 'WSPR') return { glyph: 'FT', bg: '#2e7d32' };
    if (p === 'RTTY') return { glyph: 'RT', bg: '#ef6c00' };
    return { glyph: 'A', bg: protoColor(proto) };
  }

  function formatDateTimePl(tsMs) {
    if (!tsMs) return '—';
    const d = new Date(Number(tsMs));
    const pad = (n) => String(n).padStart(2, '0');
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
  }

  function linkifySafeText(raw) {
    const esc = escapeHtml(raw || '');
    return esc
      .replace(/(https?:\/\/[^\s<]+)/g, '<a href="$1" target="_blank" rel="noopener noreferrer">$1</a>')
      .replace(/([a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]+\.[a-zA-Z]{2,})/g, '<a href="mailto:$1">$1</a>');
  }

  function formatAprsTelemetryLine(tel) {
    if (!tel || !Array.isArray(tel.channels) || !tel.channels.length) return '';
    return tel.channels
      .map((c) => `${c.label}: ${Number(c.value)}${c.unit ? ' ' + c.unit : ''}`)
      .join(', ');
  }

  function getStationVerifyInfo(s) {
    const st = String((s && s.verify_status) || 'unverified').toLowerCase();
    const src = (s && s.verify_source) ? String(s.verify_source) : '';
    const detail = (s && s.verify_detail) ? String(s.verify_detail) : '';
    if (st === 'verified') {
      return {
        status: 'verified',
        cls: 'is-verified',
        label: src ? `✓ Zweryfikowano (${src})` : '✓ Zweryfikowano',
        shortLabel: '✓ Zweryfikowano',
        detail,
      };
    }
    if (st === 'rf_ok') {
      return {
        status: 'rf_ok',
        cls: 'is-rf-ok',
        label: src ? `RF OK (${src})` : 'RF OK',
        shortLabel: 'RF OK',
        detail,
      };
    }
    return {
      status: 'unverified',
      cls: 'is-unverified',
      label: 'Niepotwierdzone',
      shortLabel: 'Niepotwierdzone',
      detail,
    };
  }

  function buildAprsPopupHtml(s) {
    const firstStr = formatDateTimePl(s.first_seen_ms || s.last_seen_ms);
    const lastStr = formatDateTimePl(s.last_seen_ms);
    const telStr = formatAprsTelemetryLine(s.telemetry);
    const vi = getStationVerifyInfo(s);
    const wxParts = [];
    if (s.weather) {
      if (s.weather.temp_c != null) wxParts.push(`${s.weather.temp_c.toFixed(1)} °C`);
      if (s.weather.humidity_pct != null) wxParts.push(`${s.weather.humidity_pct}% RH`);
      if (s.weather.pressure_hpa != null) wxParts.push(`${s.weather.pressure_hpa.toFixed(1)} hPa`);
      if (s.weather.wind_ms != null) wxParts.push(`Wiatr ${s.weather.wind_ms.toFixed(1)} m/s`);
    }
    return `<div class="aprs-popup">
      <div class="aprs-popup-head">
        <strong>${escapeHtml(s.callsign)}</strong>
        <span style="font-size:11px;opacity:0.75">${escapeHtml(s.symbol_name || s.protocol)} • ×${s.hits || 1}</span>
      </div>
      <div class="aprs-popup-verify ${vi.cls}">
        <b>${escapeHtml(vi.label)}</b>${vi.detail ? `<br/>${escapeHtml(vi.detail)}` : ''}
      </div>
      <div style="font-size:11px;opacity:0.75">${escapeHtml(firstStr)} — ${escapeHtml(lastStr)}</div>
      <div>QTH: <b>${escapeHtml(s.qth_grid || '—')}</b> (${Number(s.lat).toFixed(4)}, ${Number(s.lon).toFixed(4)})</div>
      ${s.distance_km != null ? `<div>Dystans RF: <b>${s.distance_km.toFixed(1)} km</b> • Azymut: <b>${Math.round(s.bearing_deg || 0)}° ${compassDir(s.bearing_deg)}</b></div>` : ''}
      ${s.altitude_m != null ? `<div>Wysokość: <b>${s.altitude_m} m n.p.m.</b></div>` : ''}
      ${s.via_path ? `<div>Ścieżka RF: <code>${escapeHtml(s.via_path)}</code></div>` : ''}
      ${s.voltage_v != null ? `<div>Zasilanie: <b>${Number(s.voltage_v).toFixed(2)} V</b></div>` : ''}
      ${wxParts.length ? `<div class="aprs-popup-telem">Pogoda: ${escapeHtml(wxParts.join(' • '))}</div>` : ''}
      ${telStr ? `<div class="aprs-popup-telem">Telemetria #${s.telemetry.seq}: ${escapeHtml(telStr)}</div>` : ''}
      ${s.comment ? `<div style="margin-top:4px">${linkifySafeText(s.comment)}</div>` : ''}
      ${s.status_text ? `<div style="margin-top:3px;font-size:11px;opacity:0.8">Status: ${linkifySafeText(s.status_text)}</div>` : ''}
    </div>`;
  }

  function extractHeardDigis(viaPath) {
    if (!viaPath) return [];
    const idx = viaPath.indexOf(' via ');
    if (idx < 0) return [];
    return viaPath.slice(idx + 5).split(',')
      .map((t) => t.trim())
      .filter((t) => t.endsWith('*'))
      .map((t) => t.replace(/\*+$/, '').toUpperCase())
      .filter((t) => t && !t.startsWith('WIDE') && !t.startsWith('RELAY') && !t.startsWith('TRACE'));
  }

  function focusStationOnMap(callsign, switchTab = true) {
    const key = String(callsign || '').toUpperCase();
    const st = (state.mapStations || []).find((x) => String(x.callsign || '').toUpperCase() === key && x.has_position !== false);
    if (!st) return;
    state.mapHighlightCall = key;
    if (switchTab && state.activeView !== 'map') {
      switchView('map');
    }
    ensureMapInit();
    renderMap();
    setTimeout(() => {
      if (state.leafletMap) {
        state.leafletMap.invalidateSize();
        state.leafletMap.flyTo([st.lat, st.lon], 11, { duration: 0.65 });
        const mk = state.mapMarkersByCall && state.mapMarkersByCall[key];
        if (mk && typeof mk.openPopup === 'function') {
          setTimeout(() => { try { mk.openPopup(); } catch (_) { } }, 450);
        }
      }
    }, 120);
  }

  function renderMap() {
    const qth = state.mapQth || {};
    const hasQth = qth.lat != null && qth.lon != null;
    $('map-qth-pill').innerHTML = `${ico('i-pin')} QTH: ${hasQth ? `${escapeHtml(qth.grid || '')} (${qth.lat.toFixed(2)}, ${qth.lon.toFixed(2)})` : 'Nieustawione'}`;

    if (hasQth && document.activeElement !== $('qth-lat-input') && document.activeElement !== $('qth-lon-input')) {
      $('qth-lat-input').value = qth.lat.toFixed(5);
      $('qth-lon-input').value = qth.lon.toFixed(5);
      if (qth.name) $('qth-name-input').value = qth.name;
    }

    const positionedAll = (state.mapStations || []).filter((s) => s.has_position !== false && Number.isFinite(Number(s.lat)) && Number.isFinite(Number(s.lon)));
    const byCall = new Map();
    for (const s of positionedAll) byCall.set(String(s.callsign || '').toUpperCase(), s);

    const filtered = positionedAll.filter((s) => {
      if (state.mapVerifiedOnly && String(s.verify_status || '') !== 'verified') return false;
      if (state.mapFilter === 'all') return true;
      if (state.mapFilter === 'FT8') return s.protocol === 'FT8' || s.protocol === 'FT4' || s.protocol === 'WSPR';
      if (state.mapFilter === 'RTTY') return s.protocol === 'RTTY';
      if (state.mapFilter === 'M17') return !['APRS', 'FT8', 'FT4', 'WSPR', 'RTTY'].includes(s.protocol);
      return s.protocol === state.mapFilter;
    });

    const verifiedCount = positionedAll.filter((s) => String(s.verify_status || '') === 'verified').length;
    $('map-count-pill').textContent = `Stacje: ${filtered.length} (✓ ${verifiedCount})`;
    const maxDx = filtered.reduce((acc, s) => (s.distance_km != null && (!acc || s.distance_km > acc.distance_km) ? s : acc), null);
    $('map-dx-pill').textContent = maxDx ? `Rekord DX: ${maxDx.distance_km.toFixed(1)} km (${maxDx.callsign})` : 'Rekord DX: —';

    const isAdmin = hasPerm('feat_map_admin');
    // Render sidebar station list
    const listEl = $('map-stations-list');
    if (!filtered.length) {
      listEl.innerHTML = '<div class="mode-desc">Brak stacji z lokalizacją dla wybranego filtra. Włącz np. 2m APRS (144.800 MHz), FT8, WSPR lub M17.</div>';
    } else {
      listEl.innerHTML = filtered.map((s) => {
        const distTxt = s.distance_km != null ? `${s.distance_km.toFixed(1)} km • ${Math.round(s.bearing_deg || 0)}° ${compassDir(s.bearing_deg)}` : s.qth_grid;
        const ago = formatTimeAgo(s.last_seen_ms);
        const hiCls = state.mapHighlightCall === String(s.callsign || '').toUpperCase() ? ' is-selected' : '';
        const vi = getStationVerifyInfo(s);
        const isVer = vi.status === 'verified';
        const adminBtns = isAdmin
          ? `<button type="button" class="map-st-act-btn" data-map-act="toggle-verify" data-call="${escapeHtml(s.callsign)}" data-next="${isVer ? '0' : '1'}" title="${isVer ? 'Cofnij weryfikację' : 'Oznacz ręcznie jako zweryfikowane'}">${isVer ? 'Cofnij ✓' : '✓ Zweryfikuj'}</button>`
          + `<button type="button" class="map-st-act-btn is-danger" data-map-act="delete" data-call="${escapeHtml(s.callsign)}" title="Usuń stację z mapy">✕</button>`
          : '';
        return `
          <div class="scan-row map-st-row${hiCls}" data-call="${escapeHtml(s.callsign)}" data-lat="${s.lat}" data-lon="${s.lon}" style="cursor:pointer">
            <div class="scan-info">
              <div>
                <span class="scan-freq">${escapeHtml(s.callsign)}</span>
                <span class="pill" style="color:${protoColor(s.protocol)}">${escapeHtml(s.symbol_name || s.protocol)}</span>
                <span class="verify-badge ${vi.cls}" title="${escapeHtml(vi.detail || vi.label)}">${escapeHtml(vi.label)}</span>
                <span class="mode-desc tnum">×${s.hits || 1}</span>
              </div>
              <div class="scan-sub">${escapeHtml(distTxt)} • ${escapeHtml(s.qth_grid)} • ${(s.freq_hz / 1e6).toFixed(3)} MHz</div>
              ${vi.detail ? `<div class="tool-hint">${escapeHtml(vi.detail)}</div>` : ''}
              ${s.via_path ? `<div class="tool-hint">Trasa: ${escapeHtml(s.via_path)} • ${ago}</div>` : `<div class="tool-hint">${escapeHtml(s.comment || '')} • ${ago}</div>`}
              <div class="map-st-actions">
                <button type="button" class="map-st-act-btn" data-map-act="recheck" data-call="${escapeHtml(s.callsign)}" title="Sprawdź znak ponownie w bazach RadioID / HamDB / adsbdb">↻ Sprawdź</button>
                ${adminBtns}
              </div>
            </div>
          </div>`;
      }).join('');
      listEl.querySelectorAll('.map-st-row').forEach((row) => {
        row.onclick = (e) => {
          const btn = e.target && e.target.closest ? e.target.closest('[data-map-act]') : null;
          if (btn) {
            e.stopPropagation();
            const act = btn.dataset.mapAct;
            const call = btn.dataset.call;
            if (act === 'recheck') {
              btn.textContent = 'Sprawdzam…';
              apiFetch('/api/map/stations/recheck', {
                method: 'POST',
                body: JSON.stringify({ callsign: call }),
              }).catch(() => { });
            } else if (act === 'toggle-verify') {
              const verified = btn.dataset.next === '1';
              apiFetch('/api/map/stations/verify', {
                method: 'POST',
                body: JSON.stringify({ callsign: call, verified }),
              }).catch(() => { });
            } else if (act === 'delete') {
              apiFetch('/api/map/stations/delete', {
                method: 'POST',
                body: JSON.stringify({ callsign: call }),
              }).catch(() => { });
            }
            return;
          }
          focusStationOnMap(row.dataset.call, false);
        };
      });
    }

    // Render APRS.fi-style Leaflet layers
    state.mapMarkersByCall = {};
    if (state.leafletMap && state.leafletLayer) {
      state.leafletLayer.clearLayers();
      if (hasQth) {
        for (const rKm of [25, 50, 100, 250]) {
          L.circle([qth.lat, qth.lon], {
            radius: rKm * 1000,
            color: 'rgba(10, 132, 255, 0.34)',
            weight: 1.15,
            dashArray: '5 6',
            fill: false,
            interactive: false,
          }).addTo(state.leafletLayer);
        }
        const qthIcon = L.divIcon({
          className: '',
          html: '<div class="map-qth-pin"><img src="/logo.svg" onerror="this.onerror=null;this.src=\'/logo.png\'" alt="QTH"/></div>',
          iconSize: [34, 34],
          iconAnchor: [17, 17],
        });
        L.marker([qth.lat, qth.lon], { icon: qthIcon, zIndexOffset: 900 })
          .bindPopup(`<strong>${escapeHtml(qth.name || 'MandarinSDR QTH')}</strong><br/>Odbiornik SDR • Lokator: ${escapeHtml(qth.grid || '')}<br/>${qth.lat.toFixed(4)}, ${qth.lon.toFixed(4)}`)
          .addTo(state.leafletLayer);
      }

      for (const s of filtered) {
        const callKey = String(s.callsign || '').toUpperCase();
        const isHi = state.mapHighlightCall === callKey;
        const col = isHi ? '#ff8c00' : protoColor(s.protocol);

        // 1. Moving station track breadcrumb trail (aprs.fi style)
        if (Array.isArray(s.track) && s.track.length >= 2) {
          L.polyline(s.track, {
            color: col,
            weight: isHi ? 3.5 : 2.2,
            opacity: 0.9,
          }).addTo(state.leafletLayer);
        }

        // 2. RF Propagation / Signal Path Lines (Station -> Digipeater -> QTH or Direct Station -> QTH)
        if (state.mapShowRfLines && hasQth) {
          const digiCalls = extractHeardDigis(s.via_path);
          const resolvedDigis = digiCalls.map((dc) => byCall.get(dc)).filter(Boolean);
          if (resolvedDigis.length) {
            // Multi-hop RF path: Station -> Digi(s) -> Receiver QTH
            const pts = [[s.lat, s.lon], ...resolvedDigis.map((d) => [d.lat, d.lon]), [qth.lat, qth.lon]];
            L.polyline(pts, {
              color: isHi ? '#ff8c00' : '#ff9f0a',
              weight: isHi ? 3.5 : 2.3,
              opacity: isHi ? 0.96 : 0.8,
              dashArray: '8 5',
            })
              .bindTooltip(`Tor RF: ${s.callsign} → ${resolvedDigis.map((d) => d.callsign).join(' → ')} → QTH`, { sticky: true })
              .addTo(state.leafletLayer);
          } else {
            // Direct RF line: Station -> Receiver QTH
            L.polyline([[qth.lat, qth.lon], [s.lat, s.lon]], {
              color: col,
              weight: isHi ? 3.6 : 2.2,
              opacity: isHi ? 0.98 : 0.78,
              dashArray: isHi ? null : '6 5',
            })
              .bindTooltip(
                `${s.callsign} → QTH${s.distance_km != null ? ` (${s.distance_km.toFixed(1)} km • ${Math.round(s.bearing_deg || 0)}° ${compassDir(s.bearing_deg)})` : ''}`,
                { sticky: true }
              )
              .addTo(state.leafletLayer);
          }

          if (s.distance_km != null && s.distance_km >= 0.5) {
            const midLat = (qth.lat + s.lat) / 2;
            const midLon = (qth.lon + s.lon) / 2;
            const dIcon = L.divIcon({
              className: '',
              html: `<span class="map-dist-badge">${s.distance_km.toFixed(1)} km</span>`,
              iconSize: [64, 18],
              iconAnchor: [32, 9],
            });
            L.marker([midLat, midLon], { icon: dIcon, interactive: false }).addTo(state.leafletLayer);
          }
        }

        // 3. APRS.fi-style Symbol Marker + Permanent Callsign Tag (with ✓ if verified)
        const sym = aprsSymbolBadge(s.symbol, s.protocol);
        const verMark = String(s.verify_status || '') === 'verified'
          ? '<span class="aprs-pin-verified" title="Zweryfikowano">✓</span>'
          : '';
        const labelHtml = state.mapShowLabels
          ? `<span class="aprs-pin-label${isHi ? ' is-highlighted' : ''}">${escapeHtml(s.callsign)}${verMark}</span>`
          : '';
        const pinIcon = L.divIcon({
          className: '',
          html: `<div class="aprs-map-pin"><span class="aprs-pin-dot" style="background:${isHi ? '#ff8c00' : sym.bg}">${escapeHtml(sym.glyph)}</span>${labelHtml}</div>`,
          iconSize: [22, 22],
          iconAnchor: [0, 0],
        });
        const marker = L.marker([s.lat, s.lon], {
          icon: pinIcon,
          zIndexOffset: isHi ? 850 : 200,
        })
          .bindPopup(buildAprsPopupHtml(s), { maxWidth: 330 })
          .addTo(state.leafletLayer);
        marker.on('click', () => { state.mapHighlightCall = callKey; });
        state.mapMarkersByCall[callKey] = marker;
      }
    } else {
      renderFallbackMap(filtered);
    }
  }

  function renderFallbackMap(filtered = state.mapStations) {
    const cvs = $('rf-map-fallback');
    if (!cvs || cvs.classList.contains('hidden')) return;
    const w = cvs.width = Math.max(300, cvs.clientWidth || 600);
    const h = cvs.height = Math.max(280, cvs.clientHeight || 400);
    const ctx = cvs.getContext('2d');
    ctx.fillStyle = '#0a0a0c';
    ctx.fillRect(0, 0, w, h);
    const cx = w / 2, cy = h / 2, maxR = Math.min(w, h) * 0.42;
    ctx.strokeStyle = 'rgba(255,255,255,0.12)';
    ctx.fillStyle = '#6e6e73';
    ctx.font = '11px monospace';
    for (const [f, km] of [[0.25, 50], [0.5, 100], [0.75, 200], [1.0, 300]]) {
      ctx.beginPath(); ctx.arc(cx, cy, maxR * f, 0, Math.PI * 2); ctx.stroke();
      ctx.fillText(`${km} km`, cx + 4, cy - maxR * f + 12);
    }
    ctx.fillStyle = '#0a84ff';
    ctx.beginPath(); ctx.arc(cx, cy, 5, 0, Math.PI * 2); ctx.fill();
    for (const s of filtered) {
      if (s.distance_km == null || s.bearing_deg == null) continue;
      const r = Math.min(maxR, (s.distance_km / 300) * maxR);
      const rad = (s.bearing_deg - 90) * Math.PI / 180;
      const x = cx + r * Math.cos(rad), y = cy + r * Math.sin(rad);
      ctx.strokeStyle = protoColor(s.protocol);
      ctx.beginPath(); ctx.moveTo(cx, cy); ctx.lineTo(x, y); ctx.stroke();
      ctx.fillStyle = protoColor(s.protocol);
      ctx.beginPath(); ctx.arc(x, y, 4.5, 0, Math.PI * 2); ctx.fill();
      ctx.fillStyle = '#f5f5f7';
      ctx.fillText(`${s.callsign} (${s.distance_km.toFixed(0)}km)`, x + 6, y + 3);
    }
  }

  function formatTimeAgo(ms) {
    if (!ms) return '';
    const sec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
    if (sec < 60) return `${sec}s temu`;
    if (sec < 3600) return `${Math.floor(sec / 60)}m temu`;
    return `${Math.floor(sec / 3600)}h temu`;
  }

  // ---- Waterfall & Spectrum ----
  function handleWaterfallFrame(view) {
    if (!view || view.byteLength < 23) return;
    const cf = Number(view.getBigUint64(1, true));
    const sr = view.getUint32(9, true);
    const rawFftSize = view.getUint16(13, true);
    const minDb = view.getFloat32(15, true);
    const maxDb = view.getFloat32(19, true);
    const availBins = view.byteLength - 23;
    const fftSize = Math.min(rawFftSize, availBins);
    if (fftSize < 16) return;
    const bins = new Uint8Array(view.buffer, view.byteOffset + 23, fftSize);

    state.centerFreqHz = cf;
    state.sampleRate = sr;
    state.lastSpectrum = bins;
    state.lastFftMinDb = minDb;
    state.lastFftMaxDb = maxDb;
    state.wfFrameCount++;

    if (state.activeView === 'sdr' && !document.hidden) {
      const nowPerf = performance.now();
      if (!state.slowLinkMinFrameMs || (nowPerf - state.lastWfDrawTs) >= state.slowLinkMinFrameMs) {
        state.lastWfDrawTs = nowPerf;
        drawSpectrum(bins, fftSize, minDb, maxDb);
        drawWaterfallRow(bins, fftSize, minDb, maxDb);
        const rKey = `${state.centerFreqHz}|${state.sampleRate}|${state.zoom}|${state.panOffsetHz}|${specCanvas.width}`;
        if (rKey !== state.lastRulerKey) {
          state.lastRulerKey = rKey;
          drawRuler();
        }
      }
    }
  }

  function drawSpectrum(bins, fftSize, minDb, maxDb) {
    const w = specCanvas.width, h = specCanvas.height;
    specCtx.fillStyle = '#050507';
    specCtx.fillRect(0, 0, w, h);

    specCtx.strokeStyle = 'rgba(255, 255, 255, 0.06)';
    specCtx.lineWidth = 1;
    for (let i = 1; i < 4; i++) {
      const y = (h / 4) * i;
      specCtx.beginPath(); specCtx.moveTo(0, y); specCtx.lineTo(w, y); specCtx.stroke();
    }

    const xLo = freqToX(state.tuneFreqHz + state.lowCutHz, w);
    const xHi = freqToX(state.tuneFreqHz + state.highCutHz, w);
    const xTune = freqToX(state.tuneFreqHz, w);
    specCtx.fillStyle = 'rgba(10, 132, 255, 0.16)';
    specCtx.fillRect(Math.min(xLo, xHi), 0, Math.max(2, Math.abs(xHi - xLo)), h);

    const startHz = viewStartHz(), spanHz = visibleSpanHz();
    const rfStart = state.centerFreqHz - state.sampleRate * 0.5;
    const dbRange = Math.max(5, state.wfMaxDb - state.wfMinDb);
    const fftSpanDb = maxDb - minDb;

    specCtx.beginPath();
    for (let x = 0; x < w; x++) {
      const f = startHz + (x / w) * spanHz;
      const binIdx = Math.floor(((f - rfStart) / state.sampleRate) * fftSize);
      const valU8 = binIdx >= 0 && binIdx < fftSize ? bins[binIdx] : 0;
      const db = minDb + (valU8 / 255) * fftSpanDb;
      const norm = Math.max(0, Math.min(1, (db - state.wfMinDb) / dbRange));
      const y = h - norm * (h - 6) - 2;
      if (x === 0) specCtx.moveTo(x, y); else specCtx.lineTo(x, y);
    }
    specCtx.strokeStyle = '#64b5ff';
    specCtx.lineWidth = 1.4;
    specCtx.stroke();

    specCtx.lineTo(w, h); specCtx.lineTo(0, h); specCtx.closePath();
    const grad = specCtx.createLinearGradient(0, 0, 0, h);
    grad.addColorStop(0, 'rgba(10, 132, 255, 0.28)');
    grad.addColorStop(1, 'rgba(10, 132, 255, 0.01)');
    specCtx.fillStyle = grad;
    specCtx.fill();

    specCtx.strokeStyle = '#ff453a';
    specCtx.lineWidth = 1.5;
    specCtx.beginPath(); specCtx.moveTo(xTune, 0); specCtx.lineTo(xTune, h); specCtx.stroke();
  }

  function drawWaterfallRow(bins, fftSize, minDb, maxDb) {
    const w = wfCanvas.width, h = wfCanvas.height;
    if (!wfRowImg || wfRowImg.width !== w) wfRowImg = wfCtx.createImageData(w, 1);
    wfCtx.drawImage(wfCanvas, 0, 0, w, h - 1, 0, 1, w, h - 1);

    const data = wfRowImg.data, lut = state.colormap;
    const startHz = viewStartHz(), spanHz = visibleSpanHz();
    const rfStart = state.centerFreqHz - state.sampleRate * 0.5;
    const dbRange = Math.max(5, state.wfMaxDb - state.wfMinDb);
    const fftSpanDb = maxDb - minDb;

    for (let x = 0; x < w; x++) {
      const f = startHz + (x / w) * spanHz;
      const binIdx = Math.floor(((f - rfStart) / state.sampleRate) * fftSize);
      const valU8 = binIdx >= 0 && binIdx < fftSize ? bins[binIdx] : 0;
      const db = minDb + (valU8 / 255) * fftSpanDb;
      const idx = Math.max(0, Math.min(255, Math.round(((db - state.wfMinDb) / dbRange) * 255)));
      const p = x * 4;
      data[p] = lut[idx * 3]; data[p + 1] = lut[idx * 3 + 1]; data[p + 2] = lut[idx * 3 + 2]; data[p + 3] = 255;
    }
    wfCtx.putImageData(wfRowImg, 0, 0);
  }

  function drawRuler() {
    const w = rulerCanvas.width, h = rulerCanvas.height;
    rulerCtx.fillStyle = '#111113';
    rulerCtx.fillRect(0, 0, w, h);

    const startHz = viewStartHz(), spanHz = visibleSpanHz();
    const xLo = freqToX(state.tuneFreqHz + state.lowCutHz, w);
    const xHi = freqToX(state.tuneFreqHz + state.highCutHz, w);
    const xTune = freqToX(state.tuneFreqHz, w);
    rulerCtx.fillStyle = 'rgba(10, 132, 255, 0.25)';
    rulerCtx.fillRect(Math.min(xLo, xHi), 0, Math.max(3, Math.abs(xHi - xLo)), h);

    const roughStep = spanHz / (w < 460 ? 5 : 10);
    const pow10 = Math.pow(10, Math.floor(Math.log10(Math.max(1, roughStep))));
    let tickStep = pow10;
    if (roughStep / pow10 > 5) tickStep = pow10 * 5;
    else if (roughStep / pow10 > 2) tickStep = pow10 * 2;

    const firstTick = Math.ceil(startHz / tickStep) * tickStep;
    rulerCtx.strokeStyle = 'rgba(255,255,255,0.18)';
    rulerCtx.fillStyle = '#a1a1a6';
    rulerCtx.font = '10px ui-monospace, Consolas, monospace';
    rulerCtx.textAlign = 'center';

    for (let f = firstTick; f < startHz + spanHz; f += tickStep) {
      if (f < 0) continue;
      const x = freqToX(f, w);
      rulerCtx.beginPath(); rulerCtx.moveTo(x, 0); rulerCtx.lineTo(x, 5); rulerCtx.stroke();
      let label;
      if (f >= 1e6) {
        label = (f / 1e6).toFixed(spanHz < 200_000 ? 4 : 3) + ' M';
      } else if (f >= 1e3) {
        label = (f / 1e3).toFixed(spanHz < 20_000 ? 2 : 1) + ' k';
      } else {
        label = Math.round(f) + ' Hz';
      }
      rulerCtx.fillText(label, x, 18);
    }

    rulerCtx.fillStyle = '#ff453a';
    rulerCtx.beginPath();
    rulerCtx.moveTo(xTune, h); rulerCtx.lineTo(xTune - 4, h - 7); rulerCtx.lineTo(xTune + 4, h - 7);
    rulerCtx.closePath(); rulerCtx.fill();

    updatePassbandOverlay();
    renderSpectrumBookmarks();
  }

  function updatePassbandOverlay() {
    const box = $('wf-passband-box');
    const center = $('wf-pb-center');
    if (!box || !center) return;
    const rect = wfCanvas.getBoundingClientRect();
    const w = rect.width || rulerCanvas.width;
    if (!w || w <= 0) return;
    const xLo = freqToX(state.tuneFreqHz + state.lowCutHz, w);
    const xHi = freqToX(state.tuneFreqHz + state.highCutHz, w);
    const xTune = freqToX(state.tuneFreqHz, w);
    const left = Math.min(xLo, xHi);
    const width = Math.max(3, Math.abs(xHi - xLo));
    box.style.left = `${left.toFixed(1)}px`;
    box.style.width = `${width.toFixed(1)}px`;
    center.style.left = `${xTune.toFixed(1)}px`;

    const tip = $('wf-pb-tooltip');
    if (tip && state.pbDragEdge) {
      const bwHz = Math.max(0, Math.round(state.highCutHz - state.lowCutHz));
      tip.textContent = `BW: ${formatFilterCutoff(bwHz, false)} (${formatFilterCutoff(state.lowCutHz, false)} .. ${formatFilterCutoff(state.highCutHz, true)})`;
      const cx = Math.max(90, Math.min(w - 90, left + width * 0.5));
      tip.style.left = `${cx.toFixed(1)}px`;
      tip.classList.remove('hidden');
    } else if (tip) {
      tip.classList.add('hidden');
    }
  }

  function isSymmetricPassbandMode() {
    const carrier = getEffectiveAnalogCarrier(state.mode, state.tuneFreqHz) || state.mode;
    return ['wfm', 'fm', 'am', 'sam'].includes(carrier)
      || ['tetra', 'drm', 'dab', 'hdr', 'adsb'].includes(state.mode);
  }

  function maxFilterCutoffForMode() {
    if (state.mode === 'wfm' || state.mode === 'hdr') return 110_000;
    return 23_000; // 48 kSPS DDC Nyquist limit (0.48 * 48 kHz = 23.04 kHz)
  }

  function hitTestPassbandEdge(clientX) {
    const rect = wfCanvas.getBoundingClientRect();
    if (!rect.width) return null;
    const x = clientX - rect.left;
    const xLo = freqToX(state.tuneFreqHz + state.lowCutHz, rect.width);
    const xHi = freqToX(state.tuneFreqHz + state.highCutHz, rect.width);
    const leftX = Math.min(xLo, xHi);
    const rightX = Math.max(xLo, xHi);
    const tol = 7;
    const dL = Math.abs(x - leftX);
    const dR = Math.abs(x - rightX);
    if (dL <= tol && dR <= tol) {
      return x <= (leftX + rightX) * 0.5 ? 'left' : 'right';
    }
    if (dL <= tol) return 'left';
    if (dR <= tol) return 'right';
    return null;
  }

  function setPassbandEdgeHover(edge) {
    const eL = $('wf-pb-edge-l');
    const eR = $('wf-pb-edge-r');
    const box = $('wf-passband-box');
    if (eL) {
      eL.classList.toggle('is-hover', edge === 'left');
      eL.classList.toggle('is-active', state.pbDragEdge === 'left');
    }
    if (eR) {
      eR.classList.toggle('is-hover', edge === 'right');
      eR.classList.toggle('is-active', state.pbDragEdge === 'right');
    }
    if (box) box.classList.toggle('is-resizing', !!state.pbDragEdge);
    canvasStack.classList.toggle('is-pb-resize', !!(edge || state.pbDragEdge));
  }

  function applyPassbandResizeFromClientX(clientX, shiftKey, forceSend = false) {
    const rect = wfCanvas.getBoundingClientRect();
    if (!rect.width) return;
    const x = Math.max(0, Math.min(rect.width, clientX - rect.left));
    const freqAtCursor = xToFreq(x, rect.width);
    const rawOffset = Math.round((freqAtCursor - state.tuneFreqHz) / 50) * 50;
    const maxCut = maxFilterCutoffForMode();
    const minBw = 100;

    let newLo = state.lowCutHz;
    let newHi = state.highCutHz;
    const symmetric = isSymmetricPassbandMode() && !shiftKey;

    if (symmetric) {
      const half = Math.max(minBw / 2, Math.min(maxCut, Math.abs(rawOffset)));
      newLo = -half;
      newHi = half;
    } else if (state.pbDragEdge === 'left') {
      newLo = Math.max(-maxCut, Math.min(state.highCutHz - minBw, rawOffset));
    } else if (state.pbDragEdge === 'right') {
      newHi = Math.min(maxCut, Math.max(state.lowCutHz + minBw, rawOffset));
    }

    state.lowCutHz = newLo;
    state.highCutHz = newHi;
    if ($('ctl-lowcut')) $('ctl-lowcut').value = Math.max(-110000, Math.min(15000, newLo));
    if ($('ctl-highcut')) $('ctl-highcut').value = Math.max(-15000, Math.min(110000, newHi));
    updateFilterLabels();
    drawRuler();

    const now = performance.now();
    if (forceSend || now - (state.lastFilterSendMs || 0) > 40) {
      state.lastFilterSendMs = now;
      sendJson({ type: 'filter', low_cut_hz: state.lowCutHz, high_cut_hz: state.highCutHz });
    }
  }

  // ---- OpenWebRX-Style Saved Channel Bookmarks on Spectrum Axis ----
  function renderSpectrumBookmarks() {
    const el = $('spectrum-bookmarks');
    if (!el) return;
    if (!state.showSpecBookmarks) {
      el.classList.add('hidden');
      el.innerHTML = '';
      return;
    }
    el.classList.remove('hidden');
    const startHz = viewStartHz(), spanHz = visibleSpanHz();
    const endHz = startHz + spanHz;
    if (!spanHz || spanHz <= 0) return;

    const allCh = [];
    for (const g of (state.userGroups || [])) {
      for (const c of (g.channels || [])) {
        if (c.freq_hz >= startHz && c.freq_hz <= endHz) {
          allCh.push(c);
        }
      }
    }
    if (!allCh.length) {
      el.innerHTML = '';
      return;
    }

    el.innerHTML = allCh.map((c) => {
      const leftPct = ((c.freq_hz - startHz) / spanHz) * 100;
      const isActive = Math.abs(c.freq_hz - state.tuneFreqHz) <= (c.mode === 'wfm' ? 25_000 : 3_000);
      const modeLbl = String(c.mode === 'fm' ? 'NFM' : c.mode).toUpperCase();
      return `<button type="button" class="spec-bm-tab ${isActive ? 'is-active' : ''}" data-bm-cid="${escapeHtml(c.id)}" style="left:${leftPct.toFixed(3)}%" title="${escapeHtml(c.name)} (${formatFreqDisplayExact(c.freq_hz)} • ${modeLbl})">${escapeHtml(c.name)}</button>`;
    }).join('');

    el.querySelectorAll('.spec-bm-tab').forEach((btn) => {
      const stopEv = (e) => { e.stopPropagation(); };
      btn.addEventListener('mousedown', stopEv);
      btn.addEventListener('touchstart', stopEv, { passive: true });
      btn.onclick = (e) => {
        e.preventDefault();
        e.stopPropagation();
        state.dragging = false;
        const ch = allCh.find((x) => x.id === btn.dataset.bmCid);
        if (ch) tuneUserChannel(ch);
      };
    });
  }

  // ---- Waterfall Mouse & Touch Gestures ----
  state.pbDragEdge = null;
  state.lastFilterSendMs = 0;

  canvasStack.addEventListener('mousedown', (e) => {
    if (e.button !== 0) return;
    if (e.target && e.target.closest && e.target.closest('.spectrum-bookmarks')) return;
    const edge = hitTestPassbandEdge(e.clientX);
    if (edge) {
      e.preventDefault();
      state.pbDragEdge = edge;
      state.dragging = false;
      setPassbandEdgeHover(edge);
      applyPassbandResizeFromClientX(e.clientX, e.shiftKey, false);
      return;
    }
    state.dragging = true; state.dragMoved = false;
    state.dragStartX = e.clientX; state.dragStartCenterFreq = state.centerFreqHz;
  });
  canvasStack.addEventListener('mouseleave', () => {
    if (!state.pbDragEdge) setPassbandEdgeHover(null);
  });
  window.addEventListener('mousemove', (e) => {
    if (state.pbDragEdge) {
      applyPassbandResizeFromClientX(e.clientX, e.shiftKey, false);
      return;
    }
    if (!state.dragging) {
      const rect = canvasStack.getBoundingClientRect();
      const inside = e.clientX >= rect.left && e.clientX <= rect.right && e.clientY >= rect.top && e.clientY <= rect.bottom;
      setPassbandEdgeHover(inside ? hitTestPassbandEdge(e.clientX) : null);
      return;
    }
    const dx = e.clientX - state.dragStartX;
    if (Math.abs(dx) > 4) state.dragMoved = true;
    if (!state.dragMoved) return;
    const dfHz = Math.round(-(dx / wfCanvas.width) * visibleSpanHz());
    const newCenter = Math.max(MIN_FREQ_HZ, Math.min(MAX_FREQ_HZ, state.dragStartCenterFreq + dfHz));
    const now = performance.now();
    if (now - state.lastTuneSendMs > 45) {
      state.lastTuneSendMs = now;
      state.centerFreqHz = newCenter;
      sendJson({ type: 'tune', center_freq_hz: newCenter });
      drawRuler();
    }
  });
  window.addEventListener('mouseup', (e) => {
    if (state.pbDragEdge) {
      applyPassbandResizeFromClientX(e.clientX, e.shiftKey, true);
      state.pbDragEdge = null;
      setPassbandEdgeHover(hitTestPassbandEdge(e.clientX));
      updatePassbandOverlay();
      return;
    }
    if (!state.dragging) return;
    state.dragging = false;
    if (!state.dragMoved) {
      const rect = wfCanvas.getBoundingClientRect();
      const x = e.clientX - rect.left;
      if (x >= 0 && x <= rect.width) {
        const snapped = Math.round(xToFreq(x, rect.width) / state.stepHz) * state.stepHz;
        setTuneFreq(snapped, false);
      }
    }
  });
  canvasStack.addEventListener('wheel', (e) => {
    e.preventDefault();
    if (e.shiftKey) {
      state.zoom = Math.max(1, Math.min(16, state.zoom * (e.deltaY < 0 ? 1.25 : 0.8)));
      $('wf-zoom').value = state.zoom.toFixed(1);
      $('wf-zoom-val').textContent = state.zoom.toFixed(1) + 'x';
      drawRuler();
    } else {
      setTuneFreq(state.tuneFreqHz + (e.deltaY < 0 ? 1 : -1) * state.stepHz, false);
    }
  }, { passive: false });

  canvasStack.addEventListener('touchstart', (e) => {
    if (e.target && e.target.closest && e.target.closest('.spectrum-bookmarks')) return;
    if (e.touches.length === 1) {
      state.dragging = true; state.dragMoved = false;
      state.dragStartX = e.touches[0].clientX; state.dragStartCenterFreq = state.centerFreqHz;
      state.pinchStartDist = 0;
    } else if (e.touches.length === 2) {
      state.dragging = false;
      state.pinchStartDist = Math.hypot(e.touches[0].clientX - e.touches[1].clientX, e.touches[0].clientY - e.touches[1].clientY);
      state.pinchStartZoom = state.zoom;
    }
  }, { passive: true });
  canvasStack.addEventListener('touchmove', (e) => {
    if (e.touches.length === 2 && state.pinchStartDist > 0) {
      e.preventDefault();
      const dist = Math.hypot(e.touches[0].clientX - e.touches[1].clientX, e.touches[0].clientY - e.touches[1].clientY);
      state.zoom = Math.max(1, Math.min(16, state.pinchStartZoom * (dist / state.pinchStartDist)));
      drawRuler();
    } else if (e.touches.length === 1 && state.dragging) {
      const dx = e.touches[0].clientX - state.dragStartX;
      if (Math.abs(dx) > 6) state.dragMoved = true;
      if (!state.dragMoved) return;
      e.preventDefault();
      const dfHz = Math.round(-(dx / wfCanvas.width) * visibleSpanHz());
      const newCenter = Math.max(MIN_FREQ_HZ, Math.min(MAX_FREQ_HZ, state.dragStartCenterFreq + dfHz));
      const now = performance.now();
      if (now - state.lastTuneSendMs > 50) {
        state.lastTuneSendMs = now;
        state.centerFreqHz = newCenter;
        sendJson({ type: 'tune', center_freq_hz: newCenter });
        drawRuler();
      }
    }
  }, { passive: false });
  canvasStack.addEventListener('touchend', (e) => {
    if (state.dragging && !state.dragMoved && e.changedTouches.length === 1) {
      const rect = wfCanvas.getBoundingClientRect();
      const x = e.changedTouches[0].clientX - rect.left;
      if (x >= 0 && x <= rect.width) {
        const snapped = Math.round(xToFreq(x, rect.width) / state.stepHz) * state.stepHz;
        setTuneFreq(snapped, false);
      }
    }
    state.dragging = false; state.pinchStartDist = 0;
  }, { passive: true });

  // ---- Dual-Engine WebAudio (AudioWorklet on HTTPS/localhost + ScriptProcessorNode fallback on HTTP LAN / phones!) ----
  function setAudioButtonsUi(active) {
    const btn = $('btn-audio-toggle');
    const lbl = $('audio-btn-label');
    const ic = $('audio-btn-ico');
    const mBtn = $('btn-mob-play');
    const mIc = $('mob-play-ico');
    if (lbl) lbl.textContent = active ? 'Zatrzymaj' : 'Słuchaj';
    if (ic) ic.innerHTML = active ? '<use href="#i-stop"/>' : '<use href="#i-play"/>';
    if (btn) btn.classList.toggle('active', active);
    if (mBtn) mBtn.classList.toggle('active', active);
    if (mIc) mIc.innerHTML = active ? '<use href="#i-stop"/>' : '<use href="#i-play"/>';
    if (typeof syncAdvancedMediaAudioBtn === 'function') syncAdvancedMediaAudioBtn();
  }

  function initScriptFallbackAudio(ctx) {
    const cap = 48000;
    state.scriptBuf = new Float32Array(cap);
    state.scriptRead = 0;
    state.scriptWrite = 0;
    state.scriptAvail = 0;
    state.scriptStarted = false;
    state.scriptPhase = 0;

    const proc = ctx.createScriptProcessor(2048, 0, 1);
    const step = 48000 / (ctx.sampleRate || 48000);
    proc.onaudioprocess = (ev) => {
      const out = ev.outputBuffer.getChannelData(0);
      if (!state.audioActive) {
        out.fill(0);
        return;
      }
      if (!state.scriptStarted) {
        if (state.scriptAvail < 2400) {
          out.fill(0);
          return;
        }
        state.scriptStarted = true;
      }
      const buf = state.scriptBuf;
      for (let i = 0; i < out.length; i++) {
        if (state.scriptAvail > 2) {
          const idx0 = state.scriptRead;
          const idx1 = (idx0 + 1) % cap;
          const frac = state.scriptPhase;
          out[i] = buf[idx0] * (1 - frac) + buf[idx1] * frac;
          state.scriptPhase += step;
          const adv = Math.floor(state.scriptPhase);
          if (adv > 0) {
            state.scriptPhase -= adv;
            const take = Math.min(adv, state.scriptAvail);
            state.scriptRead = (state.scriptRead + take) % cap;
            state.scriptAvail -= take;
          }
        } else {
          out[i] = 0;
          state.scriptStarted = false;
        }
      }
    };
    proc.connect(ctx.destination);
    state.audioNode = proc;
    state.audioMode = 'script';
  }

  function pushScriptSamples(f32) {
    const buf = state.scriptBuf;
    if (!buf) return;
    const cap = buf.length;
    for (let i = 0; i < f32.length; i++) {
      if (state.scriptAvail >= cap) {
        state.scriptRead = (state.scriptRead + 1) % cap;
        state.scriptAvail--;
      }
      buf[state.scriptWrite] = f32[i];
      state.scriptWrite = (state.scriptWrite + 1) % cap;
      state.scriptAvail++;
    }
    if (state.scriptAvail > 19200) {
      const skip = state.scriptAvail - 9600;
      state.scriptRead = (state.scriptRead + skip) % cap;
      state.scriptAvail -= skip;
    }
  }

  async function toggleAudio() {
    // Keep radio audio muted while user is in local IPTV mode until switching to another mode
    if (state.iptvLocalMode && !state.audioActive) {
      return;
    }
    if (state.audioActive) {
      state.audioActive = false;
      setAudioButtonsUi(false);
      sendJson({ type: 'audio', muted: true });
      try {
        if (state.audioCtx && state.audioCtx.state === 'running') {
          await state.audioCtx.suspend();
        }
      } catch (_) { }
      return;
    }

    try {
      const AudioCtx = window.AudioContext || window.webkitAudioContext;
      if (!AudioCtx) {
        appendDigitalLog({ protocol: 'AUDIO', kind: 'status', text: 'Twoja przeglądarka nie obsługuje Web Audio API.' });
        return;
      }

      if (!state.audioCtx) {
        try {
          state.audioCtx = new AudioCtx({ sampleRate: 48000 });
        } catch (_) {
          state.audioCtx = new AudioCtx();
        }
      }

      // Immediately resume inside the click gesture (critical for iOS Safari & Chrome autoplay policy!)
      const resumePromise = state.audioCtx.state === 'suspended' ? state.audioCtx.resume() : Promise.resolve();

      if (!state.audioNode) {
        let usedWorklet = false;
        if (state.audioCtx.audioWorklet && typeof AudioWorkletNode !== 'undefined') {
          try {
            await state.audioCtx.audioWorklet.addModule('/audio-worklet.js');
            state.audioNode = new AudioWorkletNode(state.audioCtx, 'sdr-audio-processor');
            state.audioNode.connect(state.audioCtx.destination);
            state.audioMode = 'worklet';
            usedWorklet = true;
          } catch (e) {
            appendDigitalLog({ protocol: 'AUDIO', kind: 'status', text: 'Tryb HTTP LAN: przełączono na kompatybilny silnik audio (ScriptProcessor).' });
          }
        }
        if (!usedWorklet) {
          initScriptFallbackAudio(state.audioCtx);
        }
      }

      await resumePromise;
      state.audioActive = true;
      setAudioButtonsUi(true);
      sendJson({ type: 'audio', muted: false, adpcm: true });
    } catch (e) {
      state.audioActive = false;
      setAudioButtonsUi(false);
      appendDigitalLog({ protocol: 'AUDIO', kind: 'status', text: 'Błąd uruchamiania audio: ' + e });
    }
  }

  const IMA_INDEX_TABLE = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
  const IMA_STEP_TABLE = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
  ];

  function decodeImaAdpcmFrame(view, upFactor) {
    if (view.byteLength < 11) return null;
    let pred = view.getInt16(6, true);
    let idx = Math.max(0, Math.min(88, view.getUint8(8)));
    const count = view.getUint16(9, true);
    const maxNibbles = (view.byteLength - 11) * 2;
    const total = Math.min(count, maxNibbles + 1);
    if (total <= 0) return null;

    const out = new Float32Array(total * upFactor);
    const inv = 1.0 / 32768.0;
    let prev = state._lastUpSample || (pred * inv);
    const emit = (valF, i) => {
      if (upFactor === 1) {
        out[i] = valF;
      } else {
        const base = i * upFactor;
        for (let k = 0; k < upFactor; k++) {
          out[base + k] = prev + (valF - prev) * ((k + 1) / upFactor);
        }
        prev = valF;
      }
    };

    emit(pred * inv, 0);
    for (let i = 1; i < total; i++) {
      const nibIdx = i - 1;
      const byte = view.getUint8(11 + (nibIdx >> 1));
      const code = (nibIdx & 1) === 0 ? (byte & 0x0f) : ((byte >> 4) & 0x0f);
      const step = IMA_STEP_TABLE[idx];
      let delta = step >> 3;
      if (code & 4) delta += step;
      if (code & 2) delta += step >> 1;
      if (code & 1) delta += step >> 2;
      pred = (code & 8) ? (pred - delta) : (pred + delta);
      if (pred > 32767) pred = 32767;
      else if (pred < -32768) pred = -32768;
      idx += IMA_INDEX_TABLE[code];
      if (idx < 0) idx = 0;
      else if (idx > 88) idx = 88;
      emit(pred * inv, i);
    }
    state._lastUpSample = prev;
    return out;
  }

  let lastSentVpWidth = 0;
  function sendViewportWidth() {
    if (!state.ws || state.ws.readyState !== WebSocket.OPEN) return;
    const cw = (wfCanvas && wfCanvas.clientWidth) ? wfCanvas.clientWidth : window.innerWidth;
    const effective = Math.max(320, Math.min(4096, Math.round(cw * Math.min(4, Math.max(1, state.zoom || 1)))));
    if (Math.abs(effective - lastSentVpWidth) < 96) return;
    lastSentVpWidth = effective;
    sendJson({ type: 'viewport', width: effective, adpcm: true });
  }
  window.addEventListener('resize', () => { sendViewportWidth(); });

  function handleAudioFrame(view) {
    const sMeterDb = view.getFloat32(1, true);
    const flags = view.getUint8(5);
    const pct = Math.max(0, Math.min(100, ((sMeterDb + 115) / 105) * 100));
    $('smeter-db').textContent = `${sMeterDb.toFixed(1)} dBFS`;
    $('smeter-bar').style.width = `${pct}%`;

    let sText = 'S0';
    if (sMeterDb > -35) sText = `S9+${Math.round(sMeterDb + 35)}`;
    else if (sMeterDb > -90) sText = `S${Math.max(1, Math.min(9, Math.round((sMeterDb + 95) / 6)))}`;
    $('smeter-sunit').textContent = sText;

    $('ind-sql').className = (flags & 1) ? 'ind on' : 'ind';
    $('ind-stereo').className = (flags & 2) ? 'ind stereo-on' : 'ind';
    $('ind-pll').className = (flags & 4) ? 'ind on' : 'ind';

    if ($('mob-smeter-bar')) {
      $('mob-smeter-bar').style.width = `${pct}%`;
      const stFlag = (flags & 2) ? ' • STEREO' : ((flags & 4) ? ' • LOCK' : '');
      $('mob-smeter-text').textContent = `${sText} • ${sMeterDb.toFixed(0)} dB${stFlag}`;
    }

    if (state.audioActive && state.audioNode && view.byteLength > 6) {
      const decTier = (flags >> 3) & 0x03;
      const upFactor = decTier === 1 ? 2 : decTier === 2 ? 3 : 1;
      const isAdpcm = (flags & 0x20) !== 0;
      let f32 = null;
      if (isAdpcm) {
        f32 = decodeImaAdpcmFrame(view, upFactor);
      } else {
        const numSamples = (view.byteLength - 6) >> 1;
        if (upFactor === 1) {
          f32 = new Float32Array(numSamples);
          for (let i = 0; i < numSamples; i++) f32[i] = view.getInt16(6 + i * 2, true) / 32768.0;
        } else {
          f32 = new Float32Array(numSamples * upFactor);
          let prev = state._lastUpSample || 0;
          for (let i = 0; i < numSamples; i++) {
            const cur = view.getInt16(6 + i * 2, true) / 32768.0;
            const base = i * upFactor;
            for (let k = 0; k < upFactor; k++) {
              f32[base + k] = prev + (cur - prev) * ((k + 1) / upFactor);
            }
            prev = cur;
          }
          state._lastUpSample = prev;
        }
      }
      if (!f32 || !f32.length) return;
      if (state.audioMode === 'worklet' && state.audioNode.port) {
        state.audioNode.port.postMessage(f32, [f32.buffer]);
      } else if (state.audioMode === 'script') {
        pushScriptSamples(f32);
      }
    }
  }

  function getEffectiveAnalogCarrier(modeId, freqHz = state.tuneFreqHz) {
    const spec = state.modes.find((m) => m.id === modeId);
    if (!spec || !spec.is_digital) return null;
    if (modeId === 'sstv') {
      return freqHz >= 30_000_000 ? 'fm' : 'usb';
    }
    return spec.carrier_mode || null;
  }

  function formatNtpUtcClock(ms) {
    const d = new Date(ms);
    const hh = String(d.getUTCHours()).padStart(2, '0');
    const mm = String(d.getUTCMinutes()).padStart(2, '0');
    const ss = String(d.getUTCSeconds()).padStart(2, '0');
    return `${hh}:${mm}:${ss} UTC`;
  }

  function renderNtpPill() {
    const pill = $('btn-ntp-pill');
    const txt = $('ntp-pill-text');
    if (!pill || !txt) return;
    const spec = state.modes.find((m) => m.id === state.mode);
    const isDigital = !!(spec && spec.is_digital);
    pill.classList.toggle('hidden', !isDigital);
    if (!isDigital) return;

    const ntp = state.ntp;
    pill.classList.remove('is-ok', 'is-syncing', 'is-err');
    if (ntp && ntp.syncing) {
      pill.classList.add('is-syncing');
      txt.textContent = 'NTP: synchronizacja pool.ntp.org...';
      return;
    }
    if (ntp && ntp.synced) {
      pill.classList.add('is-ok');
      const utc = formatNtpUtcClock(Date.now() + (state.ntpClientDeltaMs || 0));
      const sign = ntp.offset_ms >= 0 ? '+' : '';
      txt.textContent = `${utc} • NTP ${sign}${Number(ntp.offset_ms).toFixed(1)} ms`;
      pill.title = `${ntp.server} • offset ${sign}${Number(ntp.offset_ms).toFixed(2)} ms • min RTT ${Number(ntp.rtt_ms).toFixed(2)} ms • Stratum ${ntp.stratum} (${ntp.samples_ok} próbek) — kliknij, aby odświeżyć`;
      return;
    }
    if (ntp && ntp.error) {
      pill.classList.add('is-err');
      txt.textContent = 'NTP: brak połączenia';
      pill.title = `${ntp.error} — kliknij, aby spróbować ponownie`;
      return;
    }
    txt.textContent = 'NTP: pool.ntp.org';
  }

  function applyNtpStatusUi(ntp, reason = '') {
    if (!ntp) return;
    state.ntp = ntp;
    if (typeof ntp.server_unix_ms === 'number' && ntp.server_unix_ms > 0) {
      state.ntpClientDeltaMs = ntp.server_unix_ms - Date.now();
    }
    renderNtpPill();

    if (!ntp.syncing && reason && reason !== 'startup') {
      if (ntp.synced) {
        const sign = ntp.offset_ms >= 0 ? '+' : '';
        appendDigitalLog({
          protocol: 'NTP',
          kind: 'status',
          text: `${ntp.server}: offset ${sign}${Number(ntp.offset_ms).toFixed(2)} ms • min RTT ${Number(ntp.rtt_ms).toFixed(2)} ms • Stratum ${ntp.stratum}`,
        });
      } else if (ntp.error) {
        appendDigitalLog({
          protocol: 'NTP',
          kind: 'status',
          text: ntp.error,
        });
      }
    }
  }

  if ($('btn-ntp-pill')) {
    $('btn-ntp-pill').onclick = async () => {
      applyNtpStatusUi({ ...(state.ntp || {}), syncing: true });
      try {
        const res = await apiFetch('/api/ntp/sync', { method: 'POST' }).then((r) => r.json());
        if (res) applyNtpStatusUi(res, 'manual');
      } catch (_) {
        renderNtpPill();
      }
    };
  }
  setInterval(() => {
    if (state.ntp && state.ntp.synced && !$('btn-ntp-pill').classList.contains('hidden')) {
      renderNtpPill();
    }
  }, 500);

  function updateModeButtonsUi() {
    if (state.iptvLocalMode) {
      document.querySelectorAll('.mode-btn, .mob-pill').forEach((b) => {
        const isIptv = b.dataset.mode === 'iptv';
        b.classList.toggle('active', isIptv);
        b.classList.remove('carrier-active');
      });
      if ($('active-mode-badge')) $('active-mode-badge').textContent = 'IPTV';
      if ($('active-mode-desc')) {
        $('active-mode-desc').textContent = 'Telewizja internetowa IPTV (HLS / M3U) + Tryb Dekodera TV z EPG — tryb lokalny (bez wpływu na innych użytkowników)';
      }
      renderNtpPill();
      updateNxdnScramblerUi();
      updateP25TrunkingUi();
      return;
    }

    const spec = state.modes.find((m) => m.id === state.mode);
    const carrierId = getEffectiveAnalogCarrier(state.mode, state.tuneFreqHz);
    const carrierSpec = carrierId ? state.modes.find((m) => m.id === carrierId) : null;

    document.querySelectorAll('.mode-btn, .mob-pill').forEach((b) => {
      const m = b.dataset.mode;
      const isPrimary = m === state.mode;
      const isCarrier = !isPrimary && !!carrierId && m === carrierId;
      b.classList.toggle('active', isPrimary);
      b.classList.toggle('carrier-active', isCarrier);
    });

    if (spec) {
      if ($('active-mode-badge')) {
        $('active-mode-badge').textContent = carrierSpec
          ? `${spec.label} • ${carrierSpec.label}`
          : spec.label;
      }
      if ($('active-mode-desc')) {
        $('active-mode-desc').textContent = spec.description;
      }
    }
    renderNtpPill();
    updateNxdnScramblerUi();
    updateP25TrunkingUi();
  }

  function updateP25TrunkingUi() {
    const box = $('p25-trunking-box');
    if (box) box.classList.toggle('hidden', state.mode !== 'p25');
    if ($('ctl-p25-trunking')) $('ctl-p25-trunking').checked = !!state.p25Trunking;
    const tgInp = $('ctl-p25-tg');
    if (tgInp && document.activeElement !== tgInp) {
      tgInp.value = String(state.p25TgFilter || 0);
    }
    const pill = $('p25-trunk-pill');
    if (pill) {
      if (state.p25Trunking) {
        pill.textContent = state.p25TgFilter > 0 ? `ON • TG ${state.p25TgFilter}` : 'ON • Wszystkie TG';
        pill.className = 'ind on tnum';
      } else {
        pill.textContent = 'Wył.';
        pill.className = 'ind tnum';
      }
    }
  }

  function sendP25TrunkingConfig() {
    const tg = Math.max(0, Math.min(65535, Math.floor(Number($('ctl-p25-tg') ? $('ctl-p25-tg').value : 0) || 0)));
    state.p25TgFilter = tg;
    updateP25TrunkingUi();
    sendJson({ type: 'audio', p25_trunking: !!state.p25Trunking, p25_tg_filter: tg });
    if (state.mode === 'p25') {
      appendDigitalLog({
        protocol: 'P25',
        kind: 'status',
        text: state.p25Trunking
          ? `P25 Trunking WŁĄCZONY (${tg > 0 ? `filtr TG ${tg}` : 'wszystkie TG'}) — nastrój kanał kontrolny P25 (CC).`
          : 'P25 Trunking wyłączony (tryb konwencjonalny).',
      });
    }
  }

  if ($('ctl-p25-trunking')) {
    $('ctl-p25-trunking').onchange = (e) => {
      state.p25Trunking = !!e.target.checked;
      sendP25TrunkingConfig();
    };
  }
  if ($('btn-p25-tg-apply')) {
    $('btn-p25-tg-apply').onclick = sendP25TrunkingConfig;
  }
  if ($('ctl-p25-tg')) {
    $('ctl-p25-tg').addEventListener('keydown', (e) => {
      if (e.key === 'Enter') sendP25TrunkingConfig();
    });
  }

  function updateNxdnScramblerUi() {
    const box = $('nxdn-scrambler-box');
    if (box) box.classList.toggle('hidden', state.mode !== 'nxdn');
    const inp = $('ctl-nxdn-key');
    if (inp && document.activeElement !== inp) {
      inp.value = String(state.nxdnScramblerKey || 0);
    }
    const pill = $('nxdn-scr-pill');
    if (pill) {
      const k = state.nxdnScramblerKey || 0;
      pill.textContent = k > 0 ? `Klucz #${k}` : 'Wył.';
      pill.className = k > 0 ? 'ind on tnum' : 'ind tnum';
    }
  }

  function applyNxdnScramblerKey(rawVal) {
    const parsed = Math.max(0, Math.min(32767, Math.floor(Number(rawVal) || 0)));
    state.nxdnScramblerKey = parsed;
    updateNxdnScramblerUi();
    sendJson({ type: 'audio', nxdn_scrambler_key: parsed });
    if (state.mode === 'nxdn') {
      appendDigitalLog({
        protocol: 'NXDN',
        kind: 'status',
        text: parsed > 0
          ? `NXDN Scrambler 15-bit aktywny: klucz #${parsed}`
          : 'NXDN Scrambler wyłączony (tryb otwarty).',
      });
    }
  }

  if ($('btn-nxdn-key-apply')) {
    $('btn-nxdn-key-apply').onclick = () => applyNxdnScramblerKey($('ctl-nxdn-key') ? $('ctl-nxdn-key').value : 0);
  }
  if ($('btn-nxdn-key-off')) {
    $('btn-nxdn-key-off').onclick = () => applyNxdnScramblerKey(0);
  }
  if ($('ctl-nxdn-key')) {
    $('ctl-nxdn-key').addEventListener('keydown', (e) => {
      if (e.key === 'Enter') applyNxdnScramblerKey(e.target.value);
    });
  }

  // ---- Modes, Presets & Decoders ----
  function renderModes(modes) {
    state.modes = modes;
    const cats = [
      { key: 'analog', title: 'Analogowe' },
      { key: 'digital_voice', title: 'Cyfrowa mowa' },
      { key: 'broadcast', title: 'Radio cyfrowe' },
      { key: 'digital_data', title: 'Dane i krótkofalarstwo' },
    ];
    const container = $('mode-groups');
    container.innerHTML = '';
    for (const cat of cats) {
      const items = modes.filter((m) => m.category === cat.key).slice();
      if (cat.key === 'broadcast') {
        items.push({
          id: 'iptv',
          label: 'IPTV',
          category: 'broadcast',
          description: 'Telewizja internetowa IPTV (HLS / M3U) + Tryb Dekodera TV z EPG — lokalny tryb bez wpływu na częstotliwość i wodospad innych użytkowników',
          is_local: true,
        });
      }
      if (!items.length) continue;
      const wrap = document.createElement('div');
      wrap.innerHTML = `<div class="mode-cat-label">${cat.title}</div><div class="mode-btn-row"></div>`;
      const row = wrap.querySelector('.mode-btn-row');
      for (const m of items) {
        const btn = document.createElement('button');
        btn.className = 'mode-btn';
        btn.dataset.mode = m.id;
        btn.textContent = m.label;
        btn.title = m.description;
        btn.onclick = () => selectMode(m.id);
        row.appendChild(btn);
      }
      container.appendChild(wrap);
    }
    updateModeButtonsUi();
  }

  function mountIptvBox(target) {
    const box = $('adv-iptv-box');
    const normalStage = $('normal-iptv-stage');
    const advAnchor = $('adv-iptv-anchor');
    const exitBtn = $('btn-iptv-exit-normal');
    if (!box) return;
    if (target === 'normal' && normalStage) {
      if (box.parentElement !== normalStage) normalStage.appendChild(box);
      normalStage.classList.remove('hidden');
      box.classList.remove('hidden');
      if (exitBtn) exitBtn.classList.remove('hidden');
    } else if (advAnchor) {
      if (box.parentElement !== advAnchor) advAnchor.appendChild(box);
      if (normalStage) normalStage.classList.add('hidden');
      if (exitBtn) exitBtn.classList.add('hidden');
      const showInAdv = !!(state.advancedOpen && state.advActiveFeatureId === 'tv_iptv');
      box.classList.toggle('hidden', !showInAdv);
    }
  }

  function enterLocalIptvMode() {
    // Purely client-local mode: NEVER sends mode/tune WebSocket changes to the server!
    if (state.audioActive) {
      state.iptvSavedAudioActive = true;
      state.audioActive = false;
      setAudioButtonsUi(false);
      sendJson({ type: 'audio', muted: true });
      try {
        if (state.audioCtx && state.audioCtx.state === 'running') {
          state.audioCtx.suspend();
        }
      } catch (_) { }
    }

    state.iptvLocalMode = true;
    document.body.classList.add('iptv-local-active');
    mountIptvBox('normal');
    updateModeButtonsUi();
    if (typeof setMobileDeckOpen === 'function') setMobileDeckOpen(false);

    loadIptvAdminSources();
    if (!iptvState.loadedOnce) {
      loadIptvCatalog('pl');
    } else {
      renderIptvChannelGrid();
    }
  }

  function exitLocalIptvMode(opts = {}) {
    if (!state.iptvLocalMode) return;
    if (typeof closeIptvDecoderMode === 'function') closeIptvDecoderMode();
    if (!opts.keepPlayback) stopIptvPlayback(true);
    state.iptvLocalMode = false;
    document.body.classList.remove('iptv-local-active');
    mountIptvBox('advanced');
    updateModeButtonsUi();
    updateBroadcastBars();
    renderFreqDigits();
    if (typeof resizeCanvases === 'function') {
      requestAnimationFrame(() => {
        resizeCanvases();
        drawRuler();
      });
    } else {
      drawRuler();
    }
    if (opts.resumeAudio !== false && state.iptvSavedAudioActive) {
      state.iptvSavedAudioActive = false;
      if (!state.audioActive && typeof toggleAudio === 'function') {
        toggleAudio();
      }
    }
  }

  function selectMode(modeId, opts = {}) {
    if (modeId === 'iptv') {
      enterLocalIptvMode();
      return;
    }
    if (state.iptvLocalMode) {
      exitLocalIptvMode({ resumeAudio: true });
    }
    const spec = state.modes.find((m) => m.id === modeId);
    if (!spec) return;
    const prevMode = state.mode;
    state.mode = modeId;
    if (modeId === 'sstv' && state.tuneFreqHz >= 30_000_000) {
      state.lowCutHz = -6_250;
      state.highCutHz = 6_250;
    } else {
      state.lowCutHz = spec.default_low_cut;
      state.highCutHz = spec.default_high_cut;
    }

    if (prevMode === 'fm' && modeId !== 'fm') {
      applyToneDetectUi({ ctcss_hz: null, dcs_code: null, dcs_inverted: false, dcs_label: null });
    }

    updateModeButtonsUi();
    $('ctl-lowcut').value = Math.max(-110000, Math.min(15000, state.lowCutHz));
    $('ctl-highcut').value = Math.max(-15000, Math.min(110000, state.highCutHz));
    updateFilterLabels();
    if (modeId === 'dab' && state.sampleRate !== 2_048_000) {
      sendJson({ type: 'hw', sample_rate: 2_048_000 });
    }
    sendJson({ type: 'mode', mode: modeId, low_cut_hz: state.lowCutHz, high_cut_hz: state.highCutHz });

    // Automatically tune to 144.800 MHz (2m APRS EU) when switching to APRS mode
    if (modeId === 'aprs' && opts.autoTune !== false) {
      const inAprsBand = (state.tuneFreqHz >= 144_750_000 && state.tuneFreqHz <= 144_850_000)
        || (state.tuneFreqHz >= 144_350_000 && state.tuneFreqHz <= 144_450_000);
      if (!inAprsBand) {
        setTuneFreq(144_800_000, true);
        appendDigitalLog({ protocol: 'APRS', kind: 'status', text: 'Tryb APRS: automatycznie nastrojono na 144.800 MHz (2m APRS EU).' });
      }
    }

    // Automatically tune & center on 1090.000 MHz when switching to ADS-B mode
    if (modeId === 'adsb' && opts.autoTune !== false) {
      if (state.sampleRate < 2_000_000) {
        sendJson({ type: 'hw', sample_rate: 2_048_000 });
      }
      if (state.tuneFreqHz !== 1_090_000_000 || state.centerFreqHz !== 1_090_000_000) {
        setTuneFreq(1_090_000_000, true);
        appendDigitalLog({ protocol: 'ADSB', kind: 'status', text: 'Tryb ADS-B (AM): automatycznie nastrojono na 1090.000 MHz (Mode-S).' });
      }
    }

    // Automatically tune to 433.920 MHz when switching to ISM 433 sensor mode outside LPD433/ISM 433
    if (modeId === 'ism433' && opts.autoTune !== false) {
      const in433 = state.tuneFreqHz >= 433_050_000 && state.tuneFreqHz <= 434_790_000;
      if (!in433) {
        setTuneFreq(433_920_000, true);
        appendDigitalLog({ protocol: 'ISM433', kind: 'status', text: 'Tryb LPD/ISM 433 (NFM + OOK/ASK): automatycznie nastrojono na 433.920 MHz (czujniki pogodowe i telemetria).' });
      }
    }

    // Automatically tune to 131.550 MHz when switching to ACARS (AM-MSK) outside VHF ACARS band
    if (modeId === 'acars' && opts.autoTune !== false) {
      const inAcars = state.tuneFreqHz >= 131_000_000 && state.tuneFreqHz <= 137_000_000;
      if (!inAcars) {
        setTuneFreq(131_550_000, true);
        appendDigitalLog({ protocol: 'ACARS', kind: 'status', text: 'Tryb ACARS (AM-MSK 2400 bps): automatycznie nastrojono na 131.550 MHz (depesze lotnicze).' });
      }
    }

    // Automatically tune to 161.975 MHz when switching to AIS (GMSK/FM) outside Marine AIS channels
    if (modeId === 'ais' && opts.autoTune !== false) {
      const inAis = state.tuneFreqHz >= 161_900_000 && state.tuneFreqHz <= 162_100_000;
      if (!inAis) {
        setTuneFreq(161_975_000, true);
        appendDigitalLog({ protocol: 'AIS', kind: 'status', text: 'Tryb AIS (GMSK/FM 9600 bps): automatycznie nastrojono na 161.975 MHz (Ch 87B — statki + Mapa).' });
      }
    }

    // Automatically tune to 137.620 MHz (NOAA-15) for NOAA APT outside 137–138 MHz
    if (modeId === 'noaa_apt' && opts.autoTune !== false) {
      const inWxSat = state.tuneFreqHz >= 137_000_000 && state.tuneFreqHz <= 138_000_000;
      if (!inWxSat) {
        setTuneFreq(137_620_000, true);
        appendDigitalLog({ protocol: 'NOAA-APT', kind: 'status', text: 'Tryb NOAA APT (FM ±20 kHz): automatycznie nastrojono na 137.620 MHz (NOAA-15, obrazy Ziemi).' });
      }
    }

    // Automatically tune to 137.900 MHz (METEOR-M2-3 / M2-4) for METEOR-M2 outside 137–138 MHz
    if (modeId === 'meteor' && opts.autoTune !== false) {
      const inWxSat = state.tuneFreqHz >= 137_000_000 && state.tuneFreqHz <= 138_000_000;
      if (!inWxSat) {
        setTuneFreq(137_900_000, true);
        appendDigitalLog({ protocol: 'METEOR-M2', kind: 'status', text: 'Tryb METEOR-M2 (FM/LRPT ±65 kHz): automatycznie nastrojono na 137.900 MHz (obrazy Ziemi).' });
      }
    }

    drawRuler();
    updateBroadcastBars();
  }

  function populateToneSelectors(ctcssTones, dcsCodes) {
    state.ctcssTones = Array.isArray(ctcssTones) && ctcssTones.length ? ctcssTones : [67.0, 71.9, 77.0, 82.5, 88.5, 94.8, 100.0, 103.5, 110.9, 118.8, 123.0, 127.3, 131.8, 136.5, 141.3, 146.2, 151.4, 156.7, 162.2, 167.9, 173.8, 179.9, 186.2, 192.8, 203.5, 210.7, 218.1, 225.7, 233.6, 241.8, 250.3];
    state.dcsCodes = Array.isArray(dcsCodes) && dcsCodes.length ? dcsCodes : [23, 25, 26, 31, 32, 43, 47, 51, 54, 65, 71, 72, 73, 74, 114, 115, 116, 125, 131, 132, 134, 143, 152, 155, 156, 162, 165, 172, 174, 205, 223, 226, 243, 244, 245, 251, 261, 263, 265, 271, 306, 311, 315, 331, 343, 346, 351, 364, 365, 371, 411, 412, 413, 423, 431, 432, 445, 464, 465, 466, 503, 506, 516, 532, 546, 565, 606, 612, 624, 627, 631, 632, 654, 662, 664, 703, 712, 723, 731, 732, 734, 743, 754];

    const ctHtml = state.ctcssTones.map((hz) => `<option value="${Number(hz).toFixed(1)}">${Number(hz).toFixed(1)} Hz</option>`).join('');
    let dcsHtml = '';
    for (const code of state.dcsCodes) {
      const pad = String(code).padStart(3, '0');
      dcsHtml += `<option value="${code}:N">D${pad}N</option><option value="${code}:I">D${pad}I</option>`;
    }

    const ctSel = $('ctl-ctcss-sel');
    if (ctSel) {
      ctSel.innerHTML = ctHtml;
      ctSel.value = Number(state.ctcssHz).toFixed(1);
    }
    const dcsSel = $('ctl-dcs-sel');
    if (dcsSel) {
      dcsSel.innerHTML = dcsHtml;
      dcsSel.value = `${state.dcsCode}:${state.dcsInverted ? 'I' : 'N'}`;
    }
    for (const id of ['usr-cust-ctcss-sel', 'savech-ctcss-sel']) {
      const el = $(id);
      if (el) { el.innerHTML = ctHtml; el.value = '88.5'; }
    }
    for (const id of ['usr-cust-dcs-sel', 'savech-dcs-sel']) {
      const el = $(id);
      if (el) { el.innerHTML = dcsHtml; el.value = '23:N'; }
    }
    updateToneControlsVisibility();
  }

  function updateToneControlsVisibility() {
    const modeSel = $('ctl-tone-mode');
    const ctSel = $('ctl-ctcss-sel');
    const dcsSel = $('ctl-dcs-sel');
    if (modeSel) modeSel.value = state.toneMode;
    if (ctSel) {
      ctSel.classList.toggle('hidden', state.toneMode !== 'ctcss');
      ctSel.value = Number(state.ctcssHz).toFixed(1);
    }
    if (dcsSel) {
      dcsSel.classList.toggle('hidden', state.toneMode !== 'dcs');
      dcsSel.value = `${state.dcsCode}:${state.dcsInverted ? 'I' : 'N'}`;
    }
  }

  function applyToneDetectUi(tone) {
    state.detectedTone = tone || { ctcss_hz: null, dcs_code: null, dcs_inverted: false, dcs_label: null };
    const topInd = $('ind-tone');
    const pill = $('tone-detect-pill');
    let label = null;
    if (state.detectedTone.ctcss_hz != null) {
      label = `CTCSS ${Number(state.detectedTone.ctcss_hz).toFixed(1)} Hz`;
    } else if (state.detectedTone.dcs_label) {
      label = `DCS ${state.detectedTone.dcs_label}`;
    }

    if (topInd) {
      if (label && state.mode === 'fm') {
        topInd.textContent = label;
        topInd.className = 'ind stereo-on';
      } else {
        topInd.className = 'ind hidden';
      }
    }
    if (pill) {
      if (label) {
        pill.textContent = label;
        pill.className = 'ind on tone-clickable';
        pill.title = 'Kliknij, aby ustawić blokadę na wykryty ton/kod';
      } else {
        pill.textContent = 'Auto';
        pill.className = 'ind';
        pill.title = 'Automatyczna detekcja CTCSS / DCS w trybie FM (NFM)';
      }
    }
    updateMobileNowPlaying();
  }

  function sendToneConfig() {
    sendJson({
      type: 'audio',
      tone_mode: state.toneMode,
      ctcss_hz: state.ctcssHz,
      dcs_code: state.dcsCode,
      dcs_inverted: state.dcsInverted,
    });
    updateMobileNowPlaying();
  }

  function formatFilterCutoff(hz, withPlus = false) {
    const v = Math.round(Number(hz) || 0);
    const sign = v < 0 ? '-' : (withPlus && v > 0 ? '+' : '');
    const abs = Math.abs(v);
    if (abs >= 1_000_000) return `${sign}${(abs / 1_000_000).toFixed(2).replace(/\.?0+$/, '')} MHz`;
    if (abs >= 1_000) return `${sign}${(abs / 1_000).toFixed(2).replace(/\.?0+$/, '')} kHz`;
    return `${sign}${abs} Hz`;
  }

  function updateFilterLabels() {
    $('val-lowcut').textContent = formatFilterCutoff(state.lowCutHz, false);
    $('val-highcut').textContent = formatFilterCutoff(state.highCutHz, true);
  }

  function formatBandFreqShort(hz) {
    if (hz >= 1_000_000) return `${(hz / 1_000_000).toFixed(3)} MHz`;
    return `${(hz / 1_000).toFixed(1)} kHz`;
  }

  function findMatchingBandForFreq(freqHz, modeId) {
    const presets = state.presets || [];
    if (!presets.length || !Number.isFinite(freqHz)) return null;
    const candidates = presets.filter((p) => {
      const lo = Number(p.min_freq_hz);
      const hi = Number(p.max_freq_hz);
      return Number.isFinite(lo) && Number.isFinite(hi) && lo > 0 && freqHz >= lo && freqHz <= hi;
    });
    if (!candidates.length) return null;
    if (candidates.length === 1) return candidates[0];

    // Prefer narrowest physical band; prefer European DAB+ Band III over USA 1.25m ham (222-225 MHz)
    const isDabCh = Array.isArray(state.dabChannels)
      && state.dabChannels.some(([, cf]) => Math.abs(cf - freqHz) <= 768_000);
    const scored = candidates.map((p) => {
      const span = Math.max(1, Number(p.max_freq_hz) - Number(p.min_freq_hz));
      const modeMatches = modeId && p.mode === modeId;
      const isNarrowSpecialty = span <= 1_000_000 && (
        p.id === 'ham_2m_aprs' || p.id === 'ham_2m_sstv' || p.id === 'ham_20m_sstv'
        || p.id === 'ham_70cm_dv' || p.id === 'mar_ais' || p.id === 'air_acars'
      );
      let tier = 1;
      if (p.id === 'bc_dab3' && (isDabCh || modeId === 'dab')) tier = 0;
      else if (p.id === 'ham_125m' && (isDabCh || modeId === 'dab')) tier = 3;
      else if ((isNarrowSpecialty && modeMatches) || (p.id === 'cit_lpd433' && modeId === 'ism433')) tier = 0;
      else if (isNarrowSpecialty && !modeMatches) tier = 2;
      return { p, tier, span, modeRank: modeMatches ? 0 : 1 };
    });
    scored.sort((a, b) => (a.tier - b.tier) || (a.span - b.span) || (a.modeRank - b.modeRank));
    return scored[0].p;
  }

  function syncActiveBandForFreq(freqHz, modeId) {
    if (!state.presets || !state.presets.length) return;
    const match = findMatchingBandForFreq(freqHz, modeId);
    const nextId = match ? (match.id || match.name) : '';
    const nextLabel = match
      ? match.name
      : `Pasmo własne (${formatFreqDisplayExact(freqHz)})`;
    const changed = state.activeBandId !== nextId;
    state.activeBandId = nextId;
    if ($('band-picker-label')) $('band-picker-label').textContent = nextLabel;
    if (changed) {
      const root = $('band-picker');
      if (root && root.classList.contains('is-open')) {
        renderBandPickerList($('band-picker-search') ? $('band-picker-search').value : '');
      }
    }
  }

  function formatRelativeAgePl(tsMs) {
    if (!tsMs) return 'teraz';
    const sec = Math.max(0, Math.round((Date.now() - Number(tsMs)) / 1000));
    if (sec < 5) return 'przed chwilą';
    if (sec < 60) return `${sec} s temu`;
    const min = Math.floor(sec / 60);
    if (min < 60) return `${min} min temu`;
    return `${Math.floor(min / 60)} h temu`;
  }

  function updateAprsStationBar() {
    const bar = $('aprs-station-bar');
    if (!bar) return;
    const f = state.tuneFreqHz;
    const inAprs = (f >= 144_750_000 && f <= 144_850_000)
      || (f >= 432_450_000 && f <= 432_550_000)
      || (f >= 433_750_000 && f <= 433_800_000);
    const show = state.mode === 'aprs' || inAprs;
    bar.classList.toggle('hidden', !show);
    if (show) renderAprsStations();
  }

  function renderAprsStations() {
    const grid = $('aprs-station-grid');
    if (!grid) return;
    const list = (state.mapStations || [])
      .filter((s) => String(s.protocol || '').toUpperCase() === 'APRS')
      .sort((a, b) => (b.last_seen_ms || 0) - (a.last_seen_ms || 0));

    if ($('aprs-count-pill')) {
      const n = list.length;
      const word = n === 1 ? 'stacja' : (n >= 2 && n <= 4 ? 'stacje' : 'stacji');
      $('aprs-count-pill').textContent = `${n} ${word}`;
    }
    if (!list.length) {
      grid.innerHTML = '<div class="td-placeholder">Oczekiwanie na ramki APRS (144.800 MHz, 1200 baud AFSK) — każda stacja z lokalizacją, telemetrią i pogodą pojawi się tu jako karta z przyciskiem „Pokaż na mapie”…</div>';
      return;
    }

    const now = Date.now();
    grid.innerHTML = list.slice(0, 48).map((s) => {
      const fresh = s.last_seen_ms && (now - Number(s.last_seen_ms)) < 20_000;
      const sym = aprsSymbolBadge(s.symbol, s.protocol);
      const firstStr = formatDateTimePl(s.first_seen_ms || s.last_seen_ms);
      const lastStr = formatDateTimePl(s.last_seen_ms);
      const hasPos = s.has_position !== false && Number.isFinite(Number(s.lat)) && Number.isFinite(Number(s.lon));
      const distBadge = hasPos && s.distance_km != null
        ? `<span class="aprs-dist-chip tnum">${s.distance_km.toFixed(1)} km • ${Math.round(s.bearing_deg || 0)}° ${compassDir(s.bearing_deg)}</span>`
        : '';
      const locText = hasPos
        ? `<span class="tnum">${escapeHtml(s.qth_grid || '')} (${Number(s.lat).toFixed(4)}, ${Number(s.lon).toFixed(4)})${s.altitude_m != null ? ` • ${s.altitude_m} m` : ''}</span>`
        : '<span class="mode-desc">Oczekiwanie na ramkę pozycji GPS</span>';
      const viaBadge = s.via_path
        ? `<span class="aprs-via-chip" title="Ścieżka digipeaterów">${escapeHtml(s.via_path)}</span>`
        : '';

      const wxChips = [];
      if (s.weather) {
        if (s.weather.temp_c != null) wxChips.push(`<span class="aprs-wx-chip tnum">${s.weather.temp_c.toFixed(1)} °C</span>`);
        if (s.weather.humidity_pct != null) wxChips.push(`<span class="aprs-wx-chip tnum">${s.weather.humidity_pct}% RH</span>`);
        if (s.weather.pressure_hpa != null) wxChips.push(`<span class="aprs-wx-chip tnum">${s.weather.pressure_hpa.toFixed(1)} hPa</span>`);
        if (s.weather.wind_ms != null) wxChips.push(`<span class="aprs-wx-chip tnum">Wiatr ${s.weather.wind_ms.toFixed(1)} m/s</span>`);
        if (s.weather.rain_1h_mm != null && s.weather.rain_1h_mm > 0) wxChips.push(`<span class="aprs-wx-chip tnum">Deszcz ${s.weather.rain_1h_mm.toFixed(1)} mm</span>`);
      }
      if (s.voltage_v != null) {
        wxChips.push(`<span class="aprs-batt-chip tnum">Batt ${Number(s.voltage_v).toFixed(2)} V</span>`);
      }

      let telemHtml = '';
      if (s.telemetry && Array.isArray(s.telemetry.channels) && s.telemetry.channels.length) {
        const tChips = s.telemetry.channels.map((c) => (
          `<span class="aprs-telem-chip"><b>${escapeHtml(c.label)}:</b> ${escapeHtml(String(c.value))}${c.unit ? ' ' + escapeHtml(c.unit) : ''}</span>`
        )).join('');
        telemHtml = `<div class="aprs-telem-box">
          <div class="aprs-telem-head">
            <span>Telemetria #${escapeHtml(String(s.telemetry.seq ?? 0))} (${escapeHtml(formatDateTimePl(s.telemetry.timestamp_ms || s.last_seen_ms))})</span>
            ${s.telemetry.bits ? `<span class="tnum">BITS ${escapeHtml(s.telemetry.bits)}</span>` : ''}
          </div>
          <div class="aprs-chips-row">${tChips}</div>
        </div>`;
      }

      const mapBtn = hasPos
        ? `<button type="button" class="btn btn-sm btn-primary btn-aprs-show-map" data-call="${escapeHtml(s.callsign)}"><svg class="ico"><use href="#i-pin"/></svg> Pokaż na mapie</button>`
        : '';

      return `<div class="aprs-card ${fresh ? 'is-fresh' : ''}">
        <div class="aprs-card-head">
          <div class="aprs-call-wrap">
            <span class="aprs-sym-badge" style="background:${sym.bg}33;border-color:${sym.bg};color:#fff">${escapeHtml(sym.glyph)}</span>
            <span class="aprs-call">${escapeHtml(s.callsign)}</span>
            <span class="aprs-type-pill">${escapeHtml(s.symbol_name || 'APRS')}</span>
          </div>
          <span class="pill tnum">×${s.hits || 1}</span>
        </div>
        <div class="aprs-time-range tnum">
          <span>${escapeHtml(firstStr)} — ${escapeHtml(lastStr)}</span>
          <span>${escapeHtml(formatRelativeAgePl(s.last_seen_ms))}</span>
        </div>
        <div class="aprs-loc-row">${distBadge}${locText}${viaBadge}</div>
        ${wxChips.length ? `<div class="aprs-chips-row">${wxChips.join('')}</div>` : ''}
        ${telemHtml}
        ${s.comment ? `<div class="aprs-comment">${linkifySafeText(s.comment)}</div>` : ''}
        ${s.status_text ? `<div class="aprs-status-line">${linkifySafeText(s.status_text)}</div>` : ''}
        <div class="aprs-card-foot">
          <span class="mode-desc tnum">${((s.freq_hz || 144_800_000) / 1e6).toFixed(3)} MHz</span>
          <div class="aprs-foot-actions">
            ${mapBtn}
            <a class="btn btn-sm" href="https://aprs.fi/#!call=${encodeURIComponent(s.callsign)}" target="_blank" rel="noopener noreferrer" title="Otwórz stację na aprs.fi">aprs.fi</a>
          </div>
        </div>
      </div>`;
    }).join('');

    grid.querySelectorAll('.btn-aprs-show-map').forEach((btn) => {
      btn.onclick = () => focusStationOnMap(btn.dataset.call, true);
    });
  }

  function updateIsm433SensorBar() {
    const bar = $('ism433-sensor-bar');
    if (!bar) return;
    const f = state.tuneFreqHz;
    const in433 = (f >= 433_050_000 && f <= 434_790_000);
    const show = state.mode === 'ism433' || in433;
    bar.classList.toggle('hidden', !show);
    if (show) renderIsm433Sensors();
  }

  function upsertIsm433Sensor(sensor) {
    if (!sensor || !sensor.key) return;
    const sid = String(sensor.sensor_id || '').toUpperCase();
    const idx = state.ism433Sensors.findIndex((x) => (
      x.key === sensor.key
      || (x.channel != null && sensor.channel != null && x.channel === sensor.channel && String(x.sensor_id || '').toUpperCase() === sid)
    ));
    if (idx >= 0) {
      // Update existing card in place (preserving grid position or bubbling refreshed card cleanly)
      state.ism433Sensors[idx] = { ...state.ism433Sensors[idx], ...sensor };
    } else {
      state.ism433Sensors.unshift(sensor);
      if (state.ism433Sensors.length > 48) state.ism433Sensors.length = 48;
    }
    renderIsm433Sensors();
  }

  function renderIsm433Sensors() {
    const grid = $('ism433-sensor-grid');
    if (!grid) return;
    const list = state.ism433Sensors || [];
    if ($('ism433-count-pill')) {
      const n = list.length;
      const word = n === 1 ? 'czujnik' : (n >= 2 && n <= 4 ? 'czujniki' : 'czujników');
      $('ism433-count-pill').textContent = `${n} ${word}`;
    }
    if (!list.length) {
      grid.innerHTML = '<div class="td-placeholder">Oczekiwanie na transmisje czujników pogodowych 433 MHz (większość stacji nadaje co 30–60 sekund na 433.920 MHz)…</div>';
      return;
    }
    const now = Date.now();
    grid.innerHTML = list.map((s) => {
      const fresh = s.timestamp_ms && (now - Number(s.timestamp_ms)) < 15_000;
      const chBadge = s.channel != null ? `<span class="ism433-ch-pill">CH ${escapeHtml(s.channel)}</span>` : '';
      const batBadge = s.battery_ok === true
        ? '<span class="ism433-bat ok">BAT OK</span>'
        : (s.battery_ok === false ? '<span class="ism433-bat low">BAT LOW</span>' : '');
      const metrics = [];
      if (typeof s.temperature_c === 'number' && Number.isFinite(s.temperature_c)) {
        metrics.push(`<span class="ism433-temp tnum">${s.temperature_c.toFixed(1)} °C</span>`);
      }
      if (s.humidity_pct != null) {
        metrics.push(`<span class="ism433-hum tnum">${s.humidity_pct}% RH</span>`);
      }
      if (typeof s.wind_ms === 'number' && Number.isFinite(s.wind_ms)) {
        metrics.push(`<span class="ism433-submetric tnum">Wiatr ${s.wind_ms.toFixed(1)} m/s</span>`);
      }
      if (typeof s.rain_mm === 'number' && Number.isFinite(s.rain_mm)) {
        metrics.push(`<span class="ism433-submetric tnum">Deszcz ${s.rain_mm.toFixed(1)} mm</span>`);
      }
      if (typeof s.pressure_hpa === 'number' && Number.isFinite(s.pressure_hpa)) {
        metrics.push(`<span class="ism433-submetric tnum">${s.pressure_hpa.toFixed(1)} hPa</span>`);
      }
      if (s.extra) {
        metrics.push(`<span class="ism433-submetric">${escapeHtml(s.extra)}</span>`);
      }
      const freqTxt = formatFreqDisplayExact(s.freq_hz || 433_920_000);
      const snrTxt = typeof s.snr_db === 'number' ? `${s.snr_db.toFixed(0)} dB` : '';
      return `<div class="ism433-card ${fresh ? 'is-fresh' : ''}">
        <div class="ism433-card-head">
          <span class="ism433-proto" title="${escapeHtml(s.protocol)} #${escapeHtml(s.sensor_id)}">${escapeHtml(s.protocol)} <span style="opacity:0.65;font-weight:500">#${escapeHtml(s.sensor_id)}</span></span>
          <span class="ism433-badges">${chBadge}${batBadge}</span>
        </div>
        <div class="ism433-metrics">${metrics.join('') || '<span class="mode-desc">Odebrano ramkę OOK</span>'}</div>
        <div class="ism433-meta tnum">
          <span class="ism433-hex" title="Surowy pakiet HEX: ${escapeHtml(s.raw_hex || '')}">${escapeHtml(freqTxt)}${snrTxt ? ' • SNR ' + snrTxt : ''} • ×${s.count || 1}</span>
          <span>${escapeHtml(formatRelativeAgePl(s.timestamp_ms))}</span>
        </div>
      </div>`;
    }).join('');
  }

  function applyBandPreset(p) {
    if (!p) return;
    if (state.iptvLocalMode) exitLocalIptvMode({ resumeAudio: true });
    closeBandPicker();
    if (p.sample_rate && p.sample_rate !== state.sampleRate) {
      sendJson({ type: 'hw', sample_rate: p.sample_rate });
    }
    const prevCenter = state.centerFreqHz;
    state.centerFreqHz = p.center_freq_hz;
    state.viewCenterOffsetHz = 0;
    state.tuneFreqHz = p.tune_freq_hz;
    state.rds = null;
    state.voiceMeta = null;
    state.lastRdsLogoKey = '';
    applyToneDetectUi({ ctcss_hz: null, dcs_code: null, dcs_inverted: false, dcs_label: null });
    sendJson({ type: 'tune', tune_freq_hz: p.tune_freq_hz, center_freq_hz: p.center_freq_hz });
    selectMode(p.mode, { autoTune: false });
    state.activeBandId = p.id || p.name;
    if ($('band-picker-label')) $('band-picker-label').textContent = p.name;
    renderFreqDigits();
    drawRuler();
    updateBroadcastBars();
    if (p.center_freq_hz !== prevCenter) {
      checkRecordingPausedOnTune(p.center_freq_hz);
    }
  }

  function openBandPicker() {
    const root = $('band-picker');
    const menu = $('band-picker-menu');
    const trig = $('band-picker-trigger');
    if (!root || !menu) return;
    root.classList.add('is-open');
    menu.classList.remove('hidden');
    if (trig) trig.setAttribute('aria-expanded', 'true');
    renderBandPickerList($('band-picker-search') ? $('band-picker-search').value : '');
    if ($('band-picker-search') && window.innerWidth > 820) {
      setTimeout(() => { try { $('band-picker-search').focus(); } catch (_) { } }, 20);
    }
  }

  function closeBandPicker() {
    const root = $('band-picker');
    const menu = $('band-picker-menu');
    const trig = $('band-picker-trigger');
    if (!root || !menu) return;
    root.classList.remove('is-open');
    menu.classList.add('hidden');
    if (trig) trig.setAttribute('aria-expanded', 'false');
  }

  async function toggleFavoriteBand(bandId) {
    if (!bandId) return;
    const idx = state.favoriteBands.indexOf(bandId);
    if (idx >= 0) state.favoriteBands.splice(idx, 1);
    else state.favoriteBands.push(bandId);
    renderBandPickerList($('band-picker-search') ? $('band-picker-search').value : '');
    try {
      const res = await apiFetch('/api/user/favorite-bands', {
        method: 'POST',
        body: JSON.stringify({ band_id: bandId }),
      }).then((r) => r.json());
      if (res && res.ok && Array.isArray(res.favorite_bands)) {
        state.favoriteBands = res.favorite_bands;
        renderBandPickerList($('band-picker-search') ? $('band-picker-search').value : '');
      }
    } catch (_) { }
  }

  function renderBandPickerList(query = '') {
    const listEl = $('band-picker-list');
    if (!listEl) return;
    const q = String(query || '').trim().toLowerCase();
    const favSet = new Set(state.favoriteBands || []);

    const matches = (p) => {
      if (!q) return true;
      const modeLbl = String(p.mode === 'fm' ? 'nfm' : p.mode).toLowerCase();
      const freqStr = formatBandFreqShort(p.tune_freq_hz).toLowerCase();
      const hay = `${p.name} ${p.group} ${modeLbl} ${freqStr}`.toLowerCase();
      return q.split(/\s+/).every((tok) => hay.includes(tok));
    };

    const filtered = (state.presets || []).filter(matches);
    if (!filtered.length) {
      listEl.innerHTML = '<div class="band-picker-empty">Nie znaleziono pasma dla podanego zapytania.</div>';
      return;
    }

    const rowHtml = (p) => {
      const id = p.id || p.name;
      const isFav = favSet.has(id);
      const isSel = state.activeBandId === id;
      const modeDisp = String(p.mode === 'fm' ? 'NFM' : p.mode).toUpperCase();
      return `<div class="band-picker-item ${isSel ? 'is-selected' : ''}" role="option" aria-selected="${isSel ? 'true' : 'false'}" data-band-id="${escapeHtml(id)}">
        <div class="band-picker-item-main">
          <span class="band-picker-item-name">${escapeHtml(p.name)}</span>
          <span class="band-picker-item-meta tnum">${formatBandFreqShort(p.tune_freq_hz)} • ${escapeHtml(modeDisp)} • ${escapeHtml(p.group)}</span>
        </div>
        <button type="button" class="band-picker-star ${isFav ? 'is-fav' : ''}" data-fav-id="${escapeHtml(id)}" title="${isFav ? 'Usuń z ulubionych' : 'Dodaj do ulubionych'}">
          ${ico('i-star')}
        </button>
      </div>`;
    };

    const favItems = filtered.filter((p) => favSet.has(p.id || p.name));
    const otherItems = filtered.filter((p) => !favSet.has(p.id || p.name));

    let html = '';
    if (favItems.length) {
      html += `<div class="band-picker-group is-fav">${ico('i-star')} <span>Ulubione (${favItems.length})</span></div>`;
      html += favItems.map(rowHtml).join('');
    }

    // Group remaining bands cleanly by category
    const groups = new Map();
    for (const p of otherItems) {
      if (!groups.has(p.group)) groups.set(p.group, []);
      groups.get(p.group).push(p);
    }
    for (const [grp, items] of groups.entries()) {
      html += `<div class="band-picker-group">${escapeHtml(grp)}</div>`;
      html += items.map(rowHtml).join('');
    }

    listEl.innerHTML = html;

    listEl.querySelectorAll('.band-picker-star').forEach((btn) => {
      btn.onclick = (e) => {
        e.stopPropagation();
        toggleFavoriteBand(btn.dataset.favId);
      };
    });
    listEl.querySelectorAll('.band-picker-item').forEach((row) => {
      row.onclick = (e) => {
        e.stopPropagation();
        const p = (state.presets || []).find((x) => (x.id || x.name) === row.dataset.bandId);
        if (p) applyBandPreset(p);
      };
    });
  }

  function renderPresets(presets) {
    state.presets = presets || [];
    syncActiveBandForFreq(state.tuneFreqHz, state.mode);
    renderBandPickerList($('band-picker-search') ? $('band-picker-search').value : '');
  }

  let decoderInstallPollTimer = null;

  function scheduleDecoderPollIfInstalling(decoders) {
    const anyInstalling = (decoders || []).some((d) => d.installing);
    if (anyInstalling && !decoderInstallPollTimer) {
      decoderInstallPollTimer = setInterval(async () => {
        try {
          const list = await apiFetch('/api/decoders').then((r) => r.json());
          if (Array.isArray(list)) {
            renderDecoders(list);
            if (!list.some((d) => d.installing)) {
              clearInterval(decoderInstallPollTimer);
              decoderInstallPollTimer = null;
            }
          }
        } catch (_) { }
      }, 2500);
    } else if (!anyInstalling && decoderInstallPollTimer) {
      clearInterval(decoderInstallPollTimer);
      decoderInstallPollTimer = null;
    }
  }

  async function triggerExternalDecoderInstall(tool, btnEl) {
    if (btnEl) {
      btnEl.disabled = true;
      btnEl.textContent = 'Instalowanie…';
    }
    try {
      const res = await apiFetch('/api/admin/decoders/install', {
        method: 'POST',
        body: JSON.stringify({ tool }),
      }).then((r) => r.json());
      if (res && Array.isArray(res.decoders)) {
        renderDecoders(res.decoders);
      }
      // Refresh right away to pick up `installing: true`
      setTimeout(async () => {
        try {
          const list = await apiFetch('/api/decoders').then((r) => r.json());
          if (Array.isArray(list)) renderDecoders(list);
        } catch (_) { }
      }, 450);
    } catch (_) {
      if (btnEl) {
        btnEl.disabled = false;
        btnEl.textContent = 'Zainstaluj';
      }
    }
  }

  function renderDecoders(decoders) {
    state.decoders = decoders || [];
    const canInstall = hasPerm('tab_manage');
    const missingCount = state.decoders.filter((d) => !d.available).length;
    const anyInstalling = state.decoders.some((d) => d.installing);

    let html = '';
    if (canInstall && missingCount > 0) {
      html += `<div class="tool-row tool-row-head"><div><strong>Zewnętrzne dekodery SDR</strong><div class="tool-hint">Brakujących: ${missingCount} — instalują się automatycznie podczas pierwszej inicjalizacji lub jednym kliknięciem tutaj.</div></div><button type="button" class="btn btn-sm btn-primary" data-dec-install="all"${anyInstalling ? ' disabled' : ''}>${anyInstalling ? 'Instalowanie…' : 'Zainstaluj wszystkie'}</button></div>`;
    }
    html += `<div class="tool-row"><div><strong>Wbudowany silnik Rust DSP</strong><div class="tool-hint">WFM/RDS (240 kSPS + FEC), DAB/DAB+ (HE-AAC + MOT), DMR (BS/MS/DMO TS1/TS2 AMBE+2), P25 (IMBE + Trunking), NXDN48/96 (AMBE+2 + Scrambler), YSF (DN/VW), M17 (Codec2), D-STAR (AMBE), FT8 &amp; FT4 (Mapa), RTTY (Mapa), SSTV &amp; NOAA APT / METEOR-M2 (Obrazy Ziemi PNG), NFM (CTCSS/DCS), APRS 2m (Mapa), ACARS (AM-MSK 131.550 MHz), AIS (GMSK/FM Statki + Mapa), POCSAG, STQC (DSP-50 OSP/PSP), PSK31, CW, ADS-B, ISM 433 / LPD433 (Czujniki pogodowe OOK/ASK)</div></div><span class="tool-ok">WBUDOWANY</span></div>`;
    for (const d of state.decoders) {
      const hintTxt = d.available
        ? (d.resolved_path || 'Gotowy')
        : (d.last_message || d.install_hint || '');
      const rightHtml = d.available
        ? '<span class="tool-ok">GOTOWY</span>'
        : `<div class="tool-right-act"><span class="tool-miss">${d.installing ? 'INSTALOWANIE…' : 'OPCJONALNY'}</span>${canInstall ? `<button type="button" class="btn btn-sm tool-install-btn" data-dec-install="${escapeHtml(d.tool)}"${d.installing ? ' disabled' : ''}>${d.installing ? 'Instalowanie…' : 'Zainstaluj'}</button>` : ''}</div>`;
      html += `<div class="tool-row"><div><strong>${escapeHtml(d.tool)}</strong> — ${escapeHtml(d.modes)}<div class="tool-hint">${escapeHtml(hintTxt)}</div></div>${rightHtml}</div>`;
    }
    if ($('decoder-tools')) {
      $('decoder-tools').innerHTML = html;
      $('decoder-tools').querySelectorAll('[data-dec-install]').forEach((btn) => {
        btn.onclick = () => triggerExternalDecoderInstall(btn.dataset.decInstall, btn);
      });
    }
    scheduleDecoderPollIfInstalling(state.decoders);
  }

  function appendDigitalLog(msg) {
    feedTextDecoderMessage(msg);
    const log = $('decoder-log');
    if (!log) return;
    const ts = new Date(msg.timestamp_ms || Date.now()).toTimeString().slice(0, 8);
    const row = document.createElement('div');
    row.className = 'log-entry' + (msg.kind === 'status' ? ' log-status' : '');
    const src = msg.source ? `<span class="log-src">[${escapeHtml(msg.source)}${msg.target ? ' → ' + escapeHtml(msg.target) : ''}]</span>` : '';
    row.innerHTML = `<span class="log-ts">${ts}</span><span class="log-proto">${escapeHtml(msg.protocol)}</span>${src}<span>${escapeHtml(msg.text)}</span>`;
    log.appendChild(row);
    while (log.children.length > 120) log.removeChild(log.firstChild);
    log.scrollTop = log.scrollHeight;
    if ($('bottom-log-latest')) {
      $('bottom-log-latest').textContent = `[${ts} ${msg.protocol}] ${msg.text}`;
    }
  }

  function escapeHtml(s) {
    return String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  }

  function formatBandPath(path) {
    switch (path) {
      case 'disconnected': return 'OFFLINE';
      case 'v4_hf_upconverter': return 'V4 HF +28.8M';
      case 'v4_vhf_cable1': return 'V4 VHF';
      case 'v4_uhf_air': return 'V4 UHF';
      case 'v3_direct_sampling_q': return 'V3 Direct Q';
      case 'v3_direct_sampling_i': return 'V3 Direct I';
      default: return 'V3 R820T2';
    }
  }

  function applyHardwareUi(hw) {
    state.hardware = hw;
    state.centerFreqHz = hw.center_freq_hz;
    state.sampleRate = hw.sample_rate;
    if ($('hw-rate')) {
      const rateOpts = Array.from($('hw-rate').options).map((o) => Number(o.value));
      let bestRate = rateOpts[0] || hw.sample_rate;
      let bestDiff = Math.abs(bestRate - hw.sample_rate);
      for (const r of rateOpts) {
        const d = Math.abs(r - hw.sample_rate);
        if (d < bestDiff) { bestDiff = d; bestRate = r; }
      }
      if (bestDiff <= 50_000) $('hw-rate').value = String(bestRate);
    }
    if ($('hw-device-name')) $('hw-device-name').textContent = hw.device_name;
    if ($('hud-rate')) $('hud-rate').textContent = hw.connected ? `${(hw.sample_rate / 1e6).toFixed(3)} MSPS` : 'OFFLINE';

    const dot = $('hw-status-dot');
    if (dot) dot.classList.toggle('offline', !hw.connected);

    const errBanner = $('hw-error-banner');
    if (errBanner) {
      if (!hw.connected) {
        errBanner.classList.remove('hidden');
        if ($('hw-error-text')) $('hw-error-text').textContent = hw.error_message || 'Nie wykryto odbiornika RTL-SDR V3/V4.';
      } else {
        errBanner.classList.add('hidden');
      }
    }

    const badge = $('brand-hw-badge');
    if (badge) {
      if (!hw.connected) {
        badge.textContent = 'OFFLINE';
        badge.className = 'badge-hw badge-off';
      } else {
        badge.textContent = hw.is_blog_v4 ? 'V4' : 'V3';
        badge.className = 'badge-hw';
      }
    }

    $('hw-gain-auto').checked = hw.gain_auto;
    $('hw-gain').disabled = hw.gain_auto;
    $('hw-gain').value = hw.gain_tenths_db;
    $('val-hw-gain').textContent = hw.gain_auto ? 'AUTO' : `${(hw.gain_tenths_db / 10).toFixed(1)} dB`;
    $('hw-rtl-agc').checked = hw.rtl_agc;
    $('hw-v4-notch').checked = hw.v4_notch_filter;
    $('hw-biastee').checked = hw.bias_tee;
    $('hw-direct-sampling').value = hw.direct_sampling;
    if (document.activeElement !== $('hw-ppm')) $('hw-ppm').value = hw.ppm;
    if ($('ds-active-badge')) $('ds-active-badge').textContent = formatBandPath(hw.rf_band_path);
  }

  function updateActiveRecIndicator(chName) {
    state.activeRecordingCh = chName || null;
    const active = !!state.activeRecordingCh;
    if ($('ind-rec')) {
      $('ind-rec').classList.toggle('hidden', !active);
      $('ind-rec').classList.toggle('on', active);
      $('ind-rec').title = active ? `Nagrywanie w tle: ${state.activeRecordingCh}` : 'Bezczynny';
    }
    if ($('mob-ind-rec')) {
      $('mob-ind-rec').classList.toggle('hidden', !active);
      $('mob-ind-rec').classList.toggle('on', active);
    }
  }

  function updateNetHudLabel() {
    const el = $('hud-net');
    if (!el) return;
    const lbl = state.netTier === 'high' ? 'HD' : state.netTier === 'medium' ? 'ECO' : 'LOW';
    const rttTxt = state.netRttMs > 0 ? ` ${Math.round(state.netRttMs)}ms` : '';
    const lockTxt = state.netMode !== 'auto' ? '*' : '';
    el.textContent = `${lbl}${lockTxt}${rttTxt}`;
    el.style.color = state.netTier === 'high' ? '#4ade80' : state.netTier === 'medium' ? '#ffb800' : '#ff6b63';
    el.title = `Jakość strumienia: ${lbl} (${state.netMode === 'auto' ? 'Auto' : 'Ręcznie'}) — kliknij, aby zmienić`;
  }

  function setNetQualityTier(tier) {
    const changed = tier !== state.netTier;
    state.netTier = tier;
    if (changed) {
      state.netLastChangeTs = Date.now();
      sendJson({ type: 'net_quality', tier });
    }
    updateNetHudLabel();
  }

  function evaluateNetworkQuality(rttMs) {
    state.netRttMs = rttMs;
    if (state.netMode !== 'auto') {
      updateNetHudLabel();
      return;
    }
    // Smooth EWMA RTT + asymmetric cooldown prevents HD <-> LOW flapping over Cloudflare Tunnel
    state.netEmaRttMs = state.netEmaRttMs > 0
      ? (state.netEmaRttMs * 0.65 + rttMs * 0.35)
      : rttMs;
    const ema = state.netEmaRttMs;
    const conn = navigator.connection || navigator.mozConnection || navigator.webkitConnection;
    const connSlow = conn && (conn.saveData || conn.effectiveType === '2g' || conn.effectiveType === 'slow-2g');
    const connMed = conn && conn.effectiveType === '3g';
    const sinceChange = Date.now() - (state.netLastChangeTs || 0);

    let desired = state.netTier;
    if (connSlow || ema >= 360) {
      state.netSlowStreak++;
      if (state.netSlowStreak >= 2 || rttMs >= 600) desired = 'low';
    } else if (connMed || ema >= 170) {
      state.netSlowStreak++;
      if (state.netTier === 'high' && state.netSlowStreak >= 2) desired = 'medium';
      else if (state.netTier === 'low' && ema < 220 && sinceChange > 12_000) desired = 'medium';
    } else {
      state.netSlowStreak = 0;
      if (state.netTier !== 'high' && rttMs < 60 && sinceChange > 4_000) {
        desired = 'high';
      } else if (state.netTier !== 'high' && ema < 115 && sinceChange > 8_000) {
        desired = state.netTier === 'low' ? 'medium' : 'high';
      }
    }
    setNetQualityTier(desired);
  }

  if ($('hud-net')) {
    $('hud-net').style.cursor = 'pointer';
    $('hud-net').onclick = () => {
      const order = ['auto', 'high', 'medium', 'low'];
      const next = order[(order.indexOf(state.netMode) + 1) % order.length];
      state.netMode = next;
      if (next !== 'auto') {
        state.netTier = '';
        setNetQualityTier(next);
      } else {
        updateNetHudLabel();
      }
    };
  }

  // ---- System Resources Monitor ----
  function formatUptime(sec) {
    const h = Math.floor(sec / 3600), m = Math.floor((sec % 3600) / 60), s = sec % 60;
    return h > 0 ? `${h}h ${m}m` : m > 0 ? `${m}m ${s}s` : `${s}s`;
  }

  function applySysmonUi(m) {
    if (!m) return;
    $('hud-cpu').textContent = `${m.cpu_usage_pct.toFixed(0)}%`;
    $('hud-ram').textContent = `${m.proc_ram_mb.toFixed(0)} MB`;
    state.cpuHist.push(m.cpu_usage_pct);
    state.ramHist.push(m.ram_usage_pct);
    if (state.cpuHist.length > 60) state.cpuHist.shift();
    if (state.ramHist.length > 60) state.ramHist.shift();
    if (state.activeView !== 'settings' || state.activeSettingsPane !== 'resources') return;

    $('mon-cpu-pct').textContent = `${m.cpu_usage_pct.toFixed(1)}%`;
    $('mon-cpu-brand').textContent = `${m.cpu_brand} (${m.cpu_cores})`;
    $('mon-cpu-bar').style.width = `${Math.min(100, m.cpu_usage_pct)}%`;
    $('mon-ram-pct').textContent = `${m.ram_usage_pct.toFixed(1)}%`;
    $('mon-ram-detail').textContent = `${(m.ram_used_mb / 1024).toFixed(2)} / ${(m.ram_total_mb / 1024).toFixed(2)} GB`;
    $('mon-ram-bar').style.width = `${Math.min(100, m.ram_usage_pct)}%`;
    $('mon-proc-ram').textContent = `${m.proc_ram_mb.toFixed(1)} MB`;
    $('mon-proc-cpu').textContent = `CPU: ${m.proc_cpu_pct.toFixed(1)}% • Klienci: ${m.active_clients}`;
    $('mon-proc-bar').style.width = `${Math.min(100, m.proc_cpu_pct * 2)}%`;

    if (m.cpu_temp_c != null) {
      $('mon-temp').textContent = `${m.cpu_temp_c.toFixed(1)} °C`;
      $('mon-temp-bar').style.width = `${Math.min(100, Math.max(0, (m.cpu_temp_c - 20) / 70 * 100))}%`;
    } else {
      $('mon-temp').textContent = 'N/A';
      $('mon-temp-bar').style.width = '0%';
    }
    $('mon-os-info').textContent = `${m.os_name} (${m.arch})`;
    $('mon-iq-mbps').textContent = `${m.iq_throughput_mb_s.toFixed(2)} MB/s`;
    $('mon-iq-detail').textContent = `${(m.sample_rate / 1e6).toFixed(3)} MSPS • Drop: ${m.dropped_blocks}`;
    $('mon-simd').textContent = m.simd_info;
    $('mon-uptime').textContent = `Uptime: ${formatUptime(m.uptime_secs)}`;
    $('mon-cores-badge').textContent = `${m.cpu_cores} rdzeni`;

    $('mon-cores-grid').innerHTML = m.per_core_pct.map((val, i) => `
      <div class="core-box">
        <div class="core-top"><span>CPU ${i}</span><span>${val.toFixed(0)}%</span></div>
        <div class="bar-bg"><div class="bar-fill bar-accent" style="width:${Math.min(100, val)}%"></div></div>
      </div>
    `).join('');

    const hw = state.hardware;
    if (hw) {
      $('mon-hw-path').textContent = formatBandPath(hw.rf_band_path);
      $('mon-meta-grid').innerHTML = [
        ['Host', m.host_name], ['Tuner', hw.tuner_chip],
        ['Model', hw.is_blog_v4 ? 'Blog V4' : 'Blog V3'], ['FFT', `${m.fft_size} pkt`],
      ].map(([k, v]) => `<div class="meta-kv"><span>${k}</span><span>${escapeHtml(v)}</span></div>`).join('');
    }
    drawMonitorHistory();
  }

  function drawMonitorHistory() {
    const w = Math.max(260, Math.floor(monCanvas.clientWidth || 460)), h = 170;
    if (monCanvas.width !== w) monCanvas.width = w;
    monCanvas.height = h;
    monCtx.fillStyle = '#0a0a0c';
    monCtx.fillRect(0, 0, w, h);
    monCtx.strokeStyle = 'rgba(255,255,255,0.06)';
    monCtx.fillStyle = '#6e6e73';
    monCtx.font = '10px ui-monospace, monospace';
    for (const pct of [25, 50, 75]) {
      const y = h - (pct / 100) * (h - 20) - 10;
      monCtx.beginPath(); monCtx.moveTo(0, y); monCtx.lineTo(w, y); monCtx.stroke();
      monCtx.fillText(`${pct}%`, 6, y - 3);
    }
    const plot = (arr, color) => {
      if (arr.length < 2) return;
      monCtx.beginPath();
      for (let i = 0; i < arr.length; i++) {
        const x = (i / 59) * (w - 12) + 6;
        const y = h - (Math.min(100, Math.max(0, arr[i])) / 100) * (h - 20) - 10;
        if (i === 0) monCtx.moveTo(x, y); else monCtx.lineTo(x, y);
      }
      monCtx.strokeStyle = color; monCtx.lineWidth = 2; monCtx.stroke();
    };
    plot(state.ramHist, '#30d158');
    plot(state.cpuHist, '#0a84ff');
  }

  // ---- Config & WinUSB ----
  function populateConfigForms(cfg) {
    state.config = cfg;
    const freqStr = formatFreqShort(cfg.center_freq_hz);
    if ($('set-backend')) $('set-backend').value = cfg.backend_mode;
    if ($('set-model')) $('set-model').value = cfg.hardware_model;
    if ($('set-rtltcp')) $('set-rtltcp').value = cfg.rtl_tcp_addr;
    if ($('set-freq')) $('set-freq').value = freqStr;
    if ($('set-rate')) $('set-rate').value = String(cfg.sample_rate);
    if ($('set-ppm')) $('set-ppm').value = cfg.ppm;
    if ($('set-v4-notch')) $('set-v4-notch').checked = cfg.v4_notch_filter;
    if ($('set-fft')) $('set-fft').value = String(cfg.fft_size);
    if ($('set-fps')) $('set-fps').value = String(cfg.waterfall_fps);
    if ($('set-fps-val')) $('set-fps-val').textContent = `${cfg.waterfall_fps} FPS`;
    if ($('set-smooth')) $('set-smooth').value = String(cfg.waterfall_smoothing);
    if ($('set-smooth-val')) $('set-smooth-val').textContent = Number(cfg.waterfall_smoothing).toFixed(2);
    if ($('set-default-mode')) $('set-default-mode').value = cfg.default_mode;
    if ($('adm-rec-enabled')) $('adm-rec-enabled').checked = cfg.recording_enabled !== false;
    if ($('set-rtltcp-srv-bind')) $('set-rtltcp-srv-bind').value = cfg.rtltcp_server_bind || '0.0.0.0';
    if ($('set-rtltcp-srv-port')) $('set-rtltcp-srv-port').value = String(cfg.rtltcp_server_port || 1234);
    if ($('set-rtltcp-profile')) $('set-rtltcp-profile').value = cfg.rtltcp_profile || 'wifi';
    if ($('set-rtltcp-buf')) {
      const b = cfg.rtltcp_buffer_mb || 8;
      $('set-rtltcp-buf').value = String(b);
      if ($('val-rtltcp-buf')) $('val-rtltcp-buf').textContent = `${b} MB`;
    }
    if ($('set-rtltcp-sndbuf')) $('set-rtltcp-sndbuf').value = String(cfg.rtltcp_sndbuf_kb || 2048);
    if ($('set-rtltcp-coalesce')) $('set-rtltcp-coalesce').value = String(cfg.rtltcp_coalesce_kb || 256);
    if ($('set-rtltcp-nodelay')) $('set-rtltcp-nodelay').checked = !!cfg.rtltcp_nodelay;
  }

  function applyRtlTcpServerUi(st) {
    if (!st) return;
    const prevRunning = !!(state.rtltcpServer && state.rtltcpServer.running);
    state.rtltcpServer = st;
    const isAdmin = state.user && state.user.role === 'admin';
    const running = !!st.running;
    const count = st.connected_clients || 0;
    const addr = st.connect_hint || `${st.lan_ip || '127.0.0.1'}:${st.port || 1234}`;

    // If entering exclusive rtl_tcp mode, cleanly pause active browser WebAudio
    if (running && !prevRunning && state.audioActive) {
      toggleAudio();
    }
    if ($('btn-audio-toggle')) $('btn-audio-toggle').disabled = running;

    // Radio screen exclusive banner & visual pause state for WebSDR controls
    const exclBanner = $('rtltcp-exclusive-banner');
    if (exclBanner) exclBanner.classList.toggle('hidden', !running);
    if ($('excl-rtltcp-addr')) $('excl-rtltcp-addr').textContent = addr;
    if ($('excl-rtltcp-clients')) $('excl-rtltcp-clients').textContent = String(count);

    for (const sel of ['.waterfall-section', '#mobile-player-card', '#sdr-control-deck', '#fm-broadcast-bar', '#dab-ensemble-bar', '#text-decoder-bar', '#sstv-viewer-bar']) {
      const el = document.querySelector(sel);
      if (el) el.classList.toggle('websdr-paused', running);
    }

    // Settings 2-way exclusive mode switch
    document.querySelectorAll('#op-mode-switch .op-mode-btn').forEach((btn) => {
      const isRtl = btn.dataset.op === 'rtltcp';
      btn.classList.toggle('active', isRtl ? running : !running);
      btn.disabled = !isAdmin;
    });

    const sPill = $('set-rtltcp-status-pill');
    if (sPill) {
      sPill.textContent = running ? `Serwer rtl_tcp • ${addr}` : (st.last_error ? 'Błąd' : 'Tryb WebSDR');
      sPill.className = running ? 'ind on' : 'ind';
    }
    if ($('set-rtltcp-connect-addr')) $('set-rtltcp-connect-addr').value = addr;
    if ($('set-rtltcp-client-cnt')) $('set-rtltcp-client-cnt').textContent = String(count);
    if ($('set-rtltcp-bw-val') && st.current_sample_rate) {
      const msps = (st.current_sample_rate / 1e6).toFixed(3);
      const mbps = Number(st.expected_mbps || (st.current_sample_rate * 16 / 1e6)).toFixed(1);
      $('set-rtltcp-bw-val').textContent = `${msps} MSPS • ${mbps} Mbps`;
    }
    const listEl = $('set-rtltcp-clients-list');
    if (listEl) {
      const stats = Array.isArray(st.client_stats) ? st.client_stats : [];
      if (stats.length) {
        listEl.innerHTML = stats.map((c) => {
          const dropCls = c.dropped_blocks > 0 ? 'tool-miss' : 'tool-ok';
          return `<div class="rtltcp-client-row">
            <span class="pill pill-accent">${escapeHtml(c.addr)}</span>
            <span>${Number(c.throughput_mbps || 0).toFixed(1)} Mbps • bufor ${c.buffer_fill_pct || 0}%</span>
            <span class="${dropCls}">dropy: ${c.dropped_blocks || 0}</span>
          </div>`;
        }).join('');
      } else if (Array.isArray(st.clients) && st.clients.length) {
        listEl.innerHTML = st.clients.map((c) => `<span class="pill pill-accent">${escapeHtml(c)}</span>`).join('');
      } else {
        listEl.innerHTML = `<span class="mode-desc">${running ? 'Oczekiwanie na połączenia (SDR#, SDR++, GQRX)...' : 'Tryb WebSDR — serwer rtl_tcp jest wyłączony.'}</span>`;
      }
    }
    const activeEl = document.activeElement;
    const editingRtlTcp = activeEl && [
      'set-rtltcp-srv-bind', 'set-rtltcp-srv-port', 'set-rtltcp-profile',
      'set-rtltcp-buf', 'set-rtltcp-sndbuf', 'set-rtltcp-coalesce', 'set-rtltcp-nodelay',
    ].includes(activeEl.id);
    if (!editingRtlTcp) {
      if ($('set-rtltcp-srv-bind') && st.bind_ip) $('set-rtltcp-srv-bind').value = st.bind_ip;
      if ($('set-rtltcp-srv-port') && st.port) $('set-rtltcp-srv-port').value = String(st.port);
      if (st.tuning) {
        if ($('set-rtltcp-profile')) $('set-rtltcp-profile').value = st.tuning.profile || 'wifi';
        if ($('set-rtltcp-buf')) {
          $('set-rtltcp-buf').value = String(st.tuning.buffer_mb || 8);
          if ($('val-rtltcp-buf')) $('val-rtltcp-buf').textContent = `${st.tuning.buffer_mb || 8} MB`;
        }
        if ($('set-rtltcp-sndbuf')) $('set-rtltcp-sndbuf').value = String(st.tuning.sndbuf_kb || 2048);
        if ($('set-rtltcp-coalesce')) $('set-rtltcp-coalesce').value = String(st.tuning.coalesce_kb || 256);
        if ($('set-rtltcp-nodelay')) $('set-rtltcp-nodelay').checked = !!st.tuning.nodelay;
      }
    }
    if ($('btn-rtltcp-apply')) $('btn-rtltcp-apply').disabled = !isAdmin;
  }

  async function submitRtlTcpServerConfig(payload) {
    const msgEl = $('set-rtltcp-msg');
    if (msgEl) msgEl.textContent = 'Zastosowywanie...';
    try {
      const res = await apiFetch('/api/rtltcp/config', {
        method: 'POST',
        body: JSON.stringify(payload),
      }).then((r) => r.json());
      if (res.status) applyRtlTcpServerUi(res.status);
      if (res.config) state.config = res.config;
      if (msgEl) msgEl.textContent = res.message || '';
      if (res.message) {
        appendDigitalLog({ protocol: 'SYS', kind: 'status', text: res.message });
      }
    } catch (e) {
      if (msgEl) msgEl.textContent = 'Błąd: ' + e;
    }
  }

  async function refreshUsbDevices() {
    try {
      const devs = await apiFetch('/api/devices').then((r) => r.json());
      const sel = $('set-usb-device');
      if (!sel) return;
      sel.innerHTML = '';
      if (!devs.length) {
        sel.innerHTML = '<option value="0">[0] Brak wykrytych RTL-SDR</option>';
      } else {
        for (const d of devs) {
          const opt = document.createElement('option');
          opt.value = String(d.index);
          const m = d.detected_model === 'v4' ? ' [V4]' : d.detected_model === 'v3' ? ' [V3]' : '';
          opt.textContent = `[${d.index}] ${d.manufacturer} ${d.name}${m} (SN:${d.serial})`;
          sel.appendChild(opt);
        }
      }
      if (state.config) sel.value = String(state.config.usb_device_index);
    } catch (_) { }
  }

  async function refreshDriverStatus() {
    try {
      const st = await apiFetch('/api/driver/status').then((r) => r.json());
      if ($('drv-status-banner')) $('drv-status-banner').textContent = st.summary;
      if ($('btn-drv-install')) $('btn-drv-install').disabled = !st.supported;
      const listEl = $('drv-devices-list');
      if (!listEl) return;
      if (!st.devices.length) {
        listEl.innerHTML = `<div class="drv-item"><span>Brak urządzeń RTL2832U/RTL2838 (${st.platform}).</span></div>`;
      } else {
        listEl.innerHTML = st.devices.map((d) => `
          <div class="drv-item">
            <div><strong>${escapeHtml(d.friendly_name)}</strong><div class="tool-hint">${escapeHtml(d.instance_id)}</div></div>
            <span class="${d.is_winusb ? 'tool-ok' : 'tool-miss'}">${d.is_winusb ? 'WinUSB OK' : escapeHtml(d.service || 'Brak WinUSB')}</span>
          </div>
        `).join('');
      }
    } catch (_) { }
  }

  async function runWinUsbInstaller(logElId, btnElId) {
    const btn = $(btnElId), logEl = $(logElId);
    btn.disabled = true;
    const orig = btn.innerHTML;
    btn.textContent = 'Instalowanie (UAC)...';
    logEl.classList.remove('hidden');
    logEl.textContent = 'Uruchamiam instalator WinUSB (libwdi)...\n';
    try {
      const res = await apiFetch('/api/driver/install', { method: 'POST' }).then((r) => r.json());
      logEl.textContent = (res.logs || []).join('\n') + '\n\n>>> ' + res.message;
      await refreshDriverStatus(); await refreshUsbDevices();
    } catch (e) { logEl.textContent += '\nBłąd: ' + e; }
    finally { btn.disabled = false; btn.innerHTML = orig; }
  }

  async function submitConfig(payload, statusElId) {
    const statusEl = $(statusElId);
    if (statusEl) statusEl.textContent = 'Zastosowywanie...';
    try {
      const res = await apiFetch('/api/config', { method: 'POST', body: JSON.stringify(payload) }).then((r) => r.json());
      if (res.config) populateConfigForms(res.config);
      if (res.hardware) {
        applyHardwareUi(res.hardware);
        state.tuneFreqHz = res.hardware.center_freq_hz;
        renderFreqDigits();
      }
      if (statusEl) statusEl.textContent = res.message || '';
    } catch (e) { if (statusEl) statusEl.textContent = 'Błąd: ' + e; }
  }

  // Applies shared server-side receiver state without echoing WS commands back
  function applyServerReceiverState(rx) {
    if (!rx) return;
    const freqChanged = state.tuneFreqHz !== rx.tune_freq_hz;
    state.tuneFreqHz = rx.tune_freq_hz;
    if (rx.center_freq_hz) state.centerFreqHz = rx.center_freq_hz;
    if (rx.mode) state.mode = rx.mode;
    if (typeof rx.low_cut_hz === 'number') state.lowCutHz = rx.low_cut_hz;
    if (typeof rx.high_cut_hz === 'number') state.highCutHz = rx.high_cut_hz;
    if (freqChanged) {
      state.rds = null;
      state.lastRdsLogoKey = '';
    }

    updateModeButtonsUi();

    $('ctl-lowcut').value = Math.max(-110000, Math.min(15000, state.lowCutHz));
    $('ctl-highcut').value = Math.max(-15000, Math.min(110000, state.highCutHz));
    updateFilterLabels();

    if (typeof rx.volume === 'number') {
      $('ctl-volume').value = rx.volume;
      $('val-volume').textContent = `${Math.round(rx.volume * 100)}%`;
    }
    if (typeof rx.audio_gain_db === 'number' && $('ctl-audio-gain')) {
      const g = Math.round(rx.audio_gain_db);
      $('ctl-audio-gain').value = g;
      $('val-audio-gain').textContent = g > 0 ? `+${g} dB` : '0 dB';
    }
    if (typeof rx.voice_enhance === 'boolean' && $('ctl-voice-enhance')) $('ctl-voice-enhance').checked = rx.voice_enhance;
    if (typeof rx.audio_comp === 'boolean' && $('ctl-audio-comp')) $('ctl-audio-comp').checked = rx.audio_comp;
    if (typeof rx.squelch_db === 'number') {
      $('ctl-squelch').value = rx.squelch_db;
      $('val-squelch').textContent = rx.squelch_db <= -118 ? 'OFF' : `${Math.round(rx.squelch_db)} dB`;
      syncMobileSquelchStepper('ctl-squelch');
    }
    if (typeof rx.agc_enabled === 'boolean') $('ctl-agc').checked = rx.agc_enabled;
    if (typeof rx.nr_enabled === 'boolean') $('ctl-nr').checked = rx.nr_enabled;
    if (typeof rx.deemphasis_us === 'number') $('ctl-deemph').value = String(Math.round(rx.deemphasis_us));
    if (typeof rx.fm_enhance === 'boolean') $('ctl-fm-enhance').checked = rx.fm_enhance;
    if (typeof rx.fm_dehiss === 'boolean') $('ctl-fm-dehiss').checked = rx.fm_dehiss;
    if (typeof rx.fm_bass_db === 'number') {
      $('ctl-fm-bass').value = rx.fm_bass_db;
      $('val-fm-bass').textContent = `${rx.fm_bass_db >= 0 ? '+' : ''}${rx.fm_bass_db.toFixed(1)} dB`;
    }
    if (typeof rx.fm_clarity_db === 'number') {
      $('ctl-fm-clarity').value = rx.fm_clarity_db;
      $('val-fm-clarity').textContent = `${rx.fm_clarity_db >= 0 ? '+' : ''}${rx.fm_clarity_db.toFixed(1)} dB`;
    }
    if (typeof rx.tone_mode === 'string') state.toneMode = rx.tone_mode;
    if (typeof rx.ctcss_hz === 'number') state.ctcssHz = rx.ctcss_hz;
    if (typeof rx.dcs_code === 'number') state.dcsCode = rx.dcs_code;
    if (typeof rx.dcs_inverted === 'boolean') state.dcsInverted = rx.dcs_inverted;
    if (typeof rx.nxdn_scrambler_key === 'number') state.nxdnScramblerKey = rx.nxdn_scrambler_key & 0x7FFF;
    if (typeof rx.p25_trunking === 'boolean') state.p25Trunking = rx.p25_trunking;
    if (typeof rx.p25_tg_filter === 'number') state.p25TgFilter = rx.p25_tg_filter & 0xFFFF;
    updateToneControlsVisibility();
    updateNxdnScramblerUi();
    updateP25TrunkingUi();
    if (rx.dab_sid != null && state.activeDabChannel && state.dabEnsembles[state.activeDabChannel]) {
      const ens = state.dabEnsembles[state.activeDabChannel];
      const sidStr = '0x' + Number(rx.dab_sid).toString(16).toUpperCase().padStart(4, '0');
      if (ens.active_sid !== sidStr) {
        ens.active_sid = sidStr;
        renderDabEnsemble(ens);
      }
    }

    renderFreqDigits();
    drawRuler();
    updateBroadcastBars();
  }

  // ---- WebSocket (Authenticated via Cookie + Token Query) ----
  function connectWs() {
    if (!state.user) return;
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const q = state.authToken ? `?token=${encodeURIComponent(state.authToken)}` : '';
    const ws = new WebSocket(`${proto}//${location.host}/ws${q}`);
    ws.binaryType = 'arraybuffer';
    state.ws = ws;

    ws.onopen = () => {
      appendDigitalLog({ protocol: 'SYS', kind: 'status', text: 'Połączono z RadioServer.' });
      if (state.advancedOpen && isDesktopViewport()) loadAdvancedCatalogAndCodecs();
    };

    ws.onmessage = (ev) => {
      if (typeof ev.data === 'string') {
        const msg = JSON.parse(ev.data);
        if (msg.type === 'init') {
          state.clientId = msg.client_id || 0;
          state.tuneFreqHz = (msg.receiver && msg.receiver.tune_freq_hz) || msg.hardware.center_freq_hz;
          applyHardwareUi(msg.hardware);
          if (msg.config) {
            populateConfigForms(msg.config);
          }
          if (msg.sysmon) applySysmonUi(msg.sysmon);
          renderModes(msg.modes);
          renderPresets(msg.presets);
          renderDecoders(msg.decoders);
          populateToneSelectors(msg.ctcss_tones, msg.dcs_codes);
          if (msg.dab_channels) {
            state.dabChannels = msg.dab_channels;
            const opts = msg.dab_channels.map(([c, f]) => `<option value="${c}">${c} (${(f / 1e6).toFixed(3)} MHz)</option>`).join('');
            if ($('dab-quick-ch')) $('dab-quick-ch').innerHTML = opts;
            if ($('mob-dab-ch-sel')) $('mob-dab-ch-sel').innerHTML = opts;
            if ($('pre-dab-ch')) $('pre-dab-ch').innerHTML = opts;
          }
          if (msg.fm_stations && msg.fm_stations.length) {
            state.fmStations = msg.fm_stations;
          }
          if (msg.map_qth) state.mapQth = msg.map_qth;
          if (msg.map_stations) state.mapStations = msg.map_stations;
          if (msg.rtltcp_server) applyRtlTcpServerUi(msg.rtltcp_server);
          if (msg.ntp) applyNtpStatusUi(msg.ntp);
          if (Array.isArray(msg.ism433_sensors)) {
            state.ism433Sensors = msg.ism433_sensors;
            renderIsm433Sensors();
          }
          updateActiveRecIndicator(msg.active_recording);
          const conn0 = navigator.connection || navigator.mozConnection || navigator.webkitConnection;
          if (conn0 && (conn0.saveData || conn0.effectiveType === '2g' || conn0.effectiveType === 'slow-2g')) {
            setNetQualityTier('low');
          } else if (conn0 && conn0.effectiveType === '3g') {
            setNetQualityTier('medium');
          } else {
            sendJson({ type: 'net_quality', tier: 'high' });
          }
          lastSentVpWidth = 0;
          sendViewportWidth();
          if (state.activeView === 'map') renderMap();
          if (msg.receiver) {
            applyServerReceiverState(msg.receiver);
          } else {
            renderFreqDigits();
            drawRuler();
            updateBroadcastBars();
          }
        } else if (msg.type === 'receiver_sync' && msg.receiver) {
          if (msg.source_id !== state.clientId) {
            applyServerReceiverState(msg.receiver);
          }
        } else if (msg.type === 'hw_state') {
          applyHardwareUi(msg.hardware);
          if (msg.sysmon) applySysmonUi(msg.sysmon);
          if (msg.rtltcp_server) applyRtlTcpServerUi(msg.rtltcp_server);
          if (msg.ntp) applyNtpStatusUi(msg.ntp);
          if (Array.isArray(msg.ism433_sensors)) {
            state.ism433Sensors = msg.ism433_sensors;
            renderIsm433Sensors();
          }
          updateActiveRecIndicator(msg.active_recording);
        } else if (msg.type === 'pong') {
          const rtt = Math.max(1, Date.now() - Number(msg.t || Date.now()));
          evaluateNetworkQuality(rtt);
        } else if (msg.type === 'rtltcp_state' && msg.rtltcp_server) {
          applyRtlTcpServerUi(msg.rtltcp_server);
        } else if (msg.type === 'ntp_status' && msg.ntp) {
          applyNtpStatusUi(msg.ntp, msg.reason || '');
        } else if (msg.type === 'rds') {
          applyRdsUi(msg.rds);
        } else if (msg.type === 'voice_meta' && msg.meta) {
          applyVoiceMetaUi(msg.meta);
        } else if (msg.type === 'tone_detect') {
          applyToneDetectUi(msg);
        } else if (msg.type === 'bank_scan_state' && msg.scan) {
          applyBankScanStateUi(msg.scan);
        } else if (msg.type === 'system_update' && msg.update) {
          handleGlobalSystemUpdateEvent(msg.update);
        } else if (msg.type === 'iptv_scan_status' && msg.scan) {
          applyAdminIptvScanUi(msg.scan);
        } else if (msg.type === 'fm_stations_update' && Array.isArray(msg.stations)) {
          state.fmStations = msg.stations;
          if ($('fm-scan-list')) renderFmScanList(msg.stations);
          if (msg.status) {
            if ($('fm-scan-status')) $('fm-scan-status').textContent = msg.status;
            if ($('mob-fm-status')) $('mob-fm-status').textContent = msg.status;
          }
        } else if (msg.type === 'dab_ensemble' && msg.ensemble) {
          renderDabEnsemble(msg.ensemble);
        } else if (msg.type === 'dab_dls' && msg.channel && msg.sid) {
          const ens = state.dabEnsembles[msg.channel];
          if (ens && ens.services) {
            const svc = ens.services.find((s) => s.sid === msg.sid);
            if (svc) { svc.dls = msg.dls || ''; renderDabEnsemble(ens); }
          }
        } else if (msg.type === 'dab_slide' && msg.channel && msg.sid && msg.icon_url) {
          const ens = state.dabEnsembles[msg.channel];
          if (ens && ens.services) {
            const svc = ens.services.find((s) => s.sid === msg.sid);
            if (svc) { svc.has_mot_icon = true; svc.icon_url = msg.icon_url; renderDabEnsemble(ens); }
          }
        } else if (msg.type === 'map_fix' && msg.fix) {
          const idx = state.mapStations.findIndex((x) => String(x.callsign || '').toUpperCase() === String(msg.fix.callsign || '').toUpperCase());
          if (idx >= 0) state.mapStations[idx] = msg.fix;
          else state.mapStations.unshift(msg.fix);
          if (state.activeView === 'map') renderMap();
          if ($('aprs-station-bar') && !$('aprs-station-bar').classList.contains('hidden')) {
            renderAprsStations();
          }
        } else if (msg.type === 'map_state') {
          if (msg.qth) state.mapQth = msg.qth;
          if (msg.stations) state.mapStations = msg.stations;
          if (state.activeView === 'map') renderMap();
          if ($('aprs-station-bar') && !$('aprs-station-bar').classList.contains('hidden')) {
            renderAprsStations();
          }
        } else if (msg.type === 'sstv_status' && msg.status) {
          handleSstvStatus(msg.status);
        } else if (msg.type === 'sstv_image' && msg.image) {
          const existIdx = state.sstvImages.findIndex((x) => x.id === msg.image.id);
          if (existIdx >= 0) state.sstvImages.splice(existIdx, 1);
          state.sstvImages.unshift(msg.image);
          if (state.sstvImages.length > 16) state.sstvImages.length = 16;
          state.sstvActiveId = msg.image.id;
          renderSstvGallery();
        } else if (msg.type === 'sstv_cleared') {
          resetSstvUiCleared();
        } else if (msg.type === 'ism433_sensor' && msg.sensor) {
          upsertIsm433Sensor(msg.sensor);
        } else if (msg.type === 'ism433_cleared') {
          state.ism433Sensors = [];
          renderIsm433Sensors();
        } else if (msg.type === 'advanced_telemetry' && msg.telemetry) {
          handleAdvancedTelemetry(msg.telemetry);
        } else if (msg.type === 'recording_paused') {
          showRecordingPausedModal({
            channel_name: msg.channel_name || 'Zaplanowany kanał',
            freq_hz: msg.freq_hz || 0,
            mode: msg.continuous_fm ? 'wfm' : 'fm',
          });
          loadRecordingsData();
        } else if (msg.type === 'digital') {
          appendDigitalLog(msg.message);
        }
      } else if (ev.data instanceof ArrayBuffer) {
        const view = new DataView(ev.data);
        if (view.byteLength < 1) return;
        const tag = view.getUint8(0);
        if (tag === 0x01) handleWaterfallFrame(view);
        else if (tag === 0x02) handleAudioFrame(view);
      }
    };

    ws.onclose = () => {
      if (!state.user) return;
      appendDigitalLog({ protocol: 'SYS', kind: 'status', text: 'Rozłączono — ponawianie...' });
      state.wsReconnectTimer = setTimeout(connectWs, 2500);
    };
  }

  // ---- Wire Auth Gate ----
  async function performGateLogin(ev) {
    if (ev && typeof ev.preventDefault === 'function') ev.preventDefault();
    const username = $('gate-user').value.trim();
    const password = $('gate-pass').value;
    if (!username || !password) {
      $('gate-msg').textContent = 'Podaj login i hasło.';
      triggerLoginShake();
      return;
    }
    const btn = $('btn-gate-login');
    btn.disabled = true;
    btn.classList.add('is-loading');
    $('gate-msg').textContent = '';
    try {
      const res = await fetch('/api/auth/login', {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ username, password }),
      }).then((r) => r.json());
      if (res.ok) {
        state.authToken = res.token;
        localStorage.setItem('mandarinsdr_token', res.token);
        $('gate-pass').value = '';
        unlockAppShell(res.user);
      } else {
        $('gate-msg').textContent = res.message || 'Nieprawidłowy login lub hasło.';
        triggerLoginShake();
      }
    } catch (_) {
      $('gate-msg').textContent = 'Błąd połączenia z serwerem.';
      triggerLoginShake();
    } finally {
      btn.disabled = false;
      btn.classList.remove('is-loading');
    }
  }
  const authForm = $('auth-login-form');
  if (authForm) {
    authForm.addEventListener('submit', performGateLogin);
  } else {
    $('btn-gate-login').onclick = performGateLogin;
  }
  $('gate-user').addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      $('gate-pass').focus();
    }
  });

  // ---- Wire First-Boot Setup Wizard (OOBE) & Supported Devices Modal ----
  function openSupportedDevicesModal() {
    if ($('supported-devices-modal')) $('supported-devices-modal').classList.remove('hidden');
  }
  function closeSupportedDevicesModal() {
    if ($('supported-devices-modal')) $('supported-devices-modal').classList.add('hidden');
  }
  if ($('btn-oobe-supported')) $('btn-oobe-supported').onclick = openSupportedDevicesModal;
  if ($('btn-oobe-supported-2')) $('btn-oobe-supported-2').onclick = openSupportedDevicesModal;
  if ($('btn-sup-dev-close')) $('btn-sup-dev-close').onclick = closeSupportedDevicesModal;
  if ($('btn-sup-dev-ok')) $('btn-sup-dev-ok').onclick = closeSupportedDevicesModal;
  if ($('supported-devices-modal')) {
    $('supported-devices-modal').addEventListener('click', (e) => {
      if (e.target === $('supported-devices-modal')) closeSupportedDevicesModal();
    });
  }

  if ($('btn-oobe-step1-next')) $('btn-oobe-step1-next').onclick = () => goToOobeStep(2);
  if ($('btn-oobe-step2-back')) $('btn-oobe-step2-back').onclick = () => goToOobeStep(1);
  if ($('btn-oobe-step3-back')) $('btn-oobe-step3-back').onclick = () => goToOobeStep(2);
  if ($('btn-oobe-step4-back')) $('btn-oobe-step4-back').onclick = () => goToOobeStep(3);
  if ($('btn-oobe-step3-skip')) {
    $('btn-oobe-step3-skip').onclick = () => {
      if ($('oobe-first-user')) $('oobe-first-user').value = '';
      if ($('oobe-first-pass')) $('oobe-first-pass').value = '';
      if ($('oobe-user-msg')) $('oobe-user-msg').textContent = '';
      goToOobeStep(4);
    };
  }

  if ($('oobe-admin-form')) {
    $('oobe-admin-form').addEventListener('submit', (ev) => {
      ev.preventDefault();
      const u = ($('oobe-admin-user').value || '').trim();
      const p = $('oobe-admin-pass').value || '';
      if (u.length < 2 || u.length > 32 || !/^[a-zA-Z0-9_-]+$/.test(u)) {
        $('oobe-admin-msg').textContent = 'Login musi mieć 2–32 znaki (litery, cyfry, _ lub -).';
        return;
      }
      if (p.length < 4) {
        $('oobe-admin-msg').textContent = 'Hasło musi mieć co najmniej 4 znaki.';
        return;
      }
      $('oobe-admin-msg').textContent = '';
      goToOobeStep(3);
    });
  }

  if ($('oobe-user-form')) {
    $('oobe-user-form').addEventListener('submit', (ev) => {
      ev.preventDefault();
      const u = ($('oobe-first-user').value || '').trim();
      const p = $('oobe-first-pass').value || '';
      if (u.length > 0) {
        if (u.length < 2 || u.length > 32 || !/^[a-zA-Z0-9_-]+$/.test(u)) {
          $('oobe-user-msg').textContent = 'Login użytkownika musi mieć 2–32 znaki (litery, cyfry, _ lub -).';
          return;
        }
        if (u.toLowerCase() === ($('oobe-admin-user').value || '').trim().toLowerCase()) {
          $('oobe-user-msg').textContent = 'Login użytkownika musi być inny niż login administratora.';
          return;
        }
        if (p.length < 4) {
          $('oobe-user-msg').textContent = 'Hasło użytkownika musi mieć co najmniej 4 znaki.';
          return;
        }
      }
      $('oobe-user-msg').textContent = '';
      goToOobeStep(4);
    });
  }

  if ($('btn-oobe-gps')) {
    $('btn-oobe-gps').onclick = () => {
      if (!navigator.geolocation) {
        $('oobe-map-msg').textContent = 'Przeglądarka nie obsługuje geolokalizacji — kliknij punkt na mapie.';
        return;
      }
      navigator.geolocation.getCurrentPosition(
        (pos) => placeOobeMarker(pos.coords.latitude, pos.coords.longitude, true),
        () => { $('oobe-map-msg').textContent = 'Nie udało się pobrać lokalizacji GPS — kliknij punkt na mapie.'; },
        { enableHighAccuracy: true, timeout: 8000 },
      );
    };
  }

  if ($('btn-oobe-finish')) {
    $('btn-oobe-finish').onclick = async () => {
      if (oobe.lat == null || oobe.lon == null) {
        $('oobe-map-msg').textContent = 'Kliknij na mapie, aby ustawić lokalizację radioodbiornika.';
        return;
      }
      const btn = $('btn-oobe-finish');
      btn.disabled = true;
      btn.classList.add('is-loading');
      $('oobe-map-msg').textContent = '';
      try {
        const res = await fetch('/api/oobe/start', {
          method: 'POST',
          credentials: 'same-origin',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            admin_username: ($('oobe-admin-user').value || '').trim(),
            admin_password: $('oobe-admin-pass').value || '',
            first_user_username: ($('oobe-first-user') && $('oobe-first-user').value || '').trim(),
            first_user_password: ($('oobe-first-pass') && $('oobe-first-pass').value) || '',
            first_user_role: ($('oobe-first-role') && $('oobe-first-role').value) || 'user',
            qth_lat: oobe.lat,
            qth_lon: oobe.lon,
            qth_name: ($('oobe-qth-name').value || '').trim(),
            usb_device_index: oobe.usbIndex || 0,
          }),
        }).then((r) => r.json());
        if (res && res.ok) {
          state.authToken = res.token || '';
          if (state.authToken) localStorage.setItem('mandarinsdr_token', state.authToken);
          $('oobe-admin-pass').value = '';
          if ($('oobe-first-pass')) $('oobe-first-pass').value = '';
          showProvisionScreen(res.user || null);
        } else {
          $('oobe-map-msg').textContent = (res && res.message) || 'Nie udało się rozpocząć konfiguracji.';
        }
      } catch (_) {
        $('oobe-map-msg').textContent = 'Błąd połączenia z serwerem.';
      } finally {
        btn.disabled = false;
        btn.classList.remove('is-loading');
      }
    };
  }

  // ---- Wire User Feedback Modal (Report Bug / Propose Change) ----
  let activeFeedbackKind = 'bug';
  let fbCloseTimer = null;

  function setFeedbackKind(kind) {
    activeFeedbackKind = kind === 'suggestion' ? 'suggestion' : 'bug';
    document.querySelectorAll('.fb-kind-btn').forEach((b) => {
      const active = b.dataset.kind === activeFeedbackKind;
      b.classList.toggle('active', active);
      b.setAttribute('aria-pressed', active ? 'true' : 'false');
    });
    if ($('fb-title')) {
      $('fb-title').placeholder = activeFeedbackKind === 'bug'
        ? 'np. Problem z dźwiękiem po przełączeniu stacji'
        : 'np. Dodanie szybkiego przełącznika głośności';
    }
    if ($('fb-message')) {
      $('fb-message').placeholder = activeFeedbackKind === 'bug'
        ? 'Opisz dokładnie, co nie działa i jak to odtworzyć...'
        : 'Opisz swój pomysł lub proponowaną zmianę w systemie...';
    }
  }

  function updateFeedbackCharCount() {
    const ta = $('fb-message');
    const cnt = $('fb-char-count');
    if (ta && cnt) cnt.textContent = `${ta.value.length} / 2000`;
  }

  function closeFeedbackModal() {
    if (fbCloseTimer) { clearTimeout(fbCloseTimer); fbCloseTimer = null; }
    if ($('feedback-modal')) $('feedback-modal').classList.add('hidden');
  }

  function openFeedbackModal(defaultKind = 'bug') {
    if (fbCloseTimer) { clearTimeout(fbCloseTimer); fbCloseTimer = null; }
    setFeedbackKind(defaultKind);
    if ($('fb-title')) $('fb-title').value = '';
    if ($('fb-message')) $('fb-message').value = '';
    updateFeedbackCharCount();
    if ($('fb-sender-name')) $('fb-sender-name').textContent = (state.user && state.user.username) || '—';
    if ($('fb-msg')) {
      $('fb-msg').textContent = '';
      $('fb-msg').classList.remove('fb-msg-ok');
    }
    if ($('btn-fb-submit')) $('btn-fb-submit').disabled = false;
    if ($('feedback-modal')) $('feedback-modal').classList.remove('hidden');
    requestAnimationFrame(() => { if ($('fb-message')) $('fb-message').focus(); });
  }

  if ($('btn-feedback-open')) {
    $('btn-feedback-open').onclick = () => openFeedbackModal('bug');
  }
  if ($('btn-fb-close')) $('btn-fb-close').onclick = closeFeedbackModal;
  if ($('btn-fb-cancel')) $('btn-fb-cancel').onclick = closeFeedbackModal;
  if ($('feedback-modal')) {
    $('feedback-modal').addEventListener('click', (e) => {
      if (e.target === $('feedback-modal')) closeFeedbackModal();
    });
  }
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && $('feedback-modal') && !$('feedback-modal').classList.contains('hidden')) {
      closeFeedbackModal();
    }
  });
  document.querySelectorAll('.fb-kind-btn').forEach((btn) => {
    btn.onclick = () => setFeedbackKind(btn.dataset.kind);
  });
  if ($('fb-message')) {
    $('fb-message').addEventListener('input', updateFeedbackCharCount);
  }
  if ($('feedback-form')) {
    $('feedback-form').addEventListener('submit', async (e) => {
      e.preventDefault();
      const msgEl = $('fb-msg');
      const submitBtn = $('btn-fb-submit');
      const title = ($('fb-title') ? $('fb-title').value : '').trim();
      const message = ($('fb-message') ? $('fb-message').value : '').trim();
      if (msgEl) {
        msgEl.textContent = '';
        msgEl.classList.remove('fb-msg-ok');
      }
      if (message.length < 3) {
        if (msgEl) msgEl.textContent = 'Wpisz opis zgłoszenia (minimum 3 znaki).';
        return;
      }
      if (submitBtn) submitBtn.disabled = true;
      const isMobile = window.matchMedia && window.matchMedia('(max-width: 820px)').matches;
      const device = isMobile ? 'Telefon' : 'Komputer';
      try {
        const res = await apiFetch('/api/feedback', {
          method: 'POST',
          body: JSON.stringify({
            kind: activeFeedbackKind,
            title,
            message,
            device,
          }),
        }).then((r) => r.json());
        if (res && res.ok) {
          if (msgEl) {
            msgEl.textContent = res.message || 'Dziękujemy! Zgłoszenie zostało zapisane.';
            msgEl.classList.add('fb-msg-ok');
          }
          if (state.user && state.user.role === 'admin') {
            loadAdminFeedback();
          }
          fbCloseTimer = setTimeout(() => {
            closeFeedbackModal();
          }, 950);
        } else {
          if (msgEl) msgEl.textContent = (res && res.message) || 'Nie udało się wysłać zgłoszenia.';
          if (submitBtn) submitBtn.disabled = false;
        }
      } catch (_) {
        if (msgEl) msgEl.textContent = 'Błąd połączenia z serwerem.';
        if (submitBtn) submitBtn.disabled = false;
      }
    });
  }
  if ($('btn-adm-fb-refresh')) {
    $('btn-adm-fb-refresh').onclick = () => {
      if ($('adm-fb-msg')) $('adm-fb-msg').textContent = '';
      loadAdminFeedback();
    };
  }
  if ($('adm-fb-filter')) {
    $('adm-fb-filter').onchange = renderAdminFeedback;
  }

  // ---- Wire Admin Danger Zone: Reconfigure Server ----
  function closeReconfigureModal() {
    if ($('reconfigure-modal')) $('reconfigure-modal').classList.add('hidden');
    if ($('reconf-msg')) $('reconf-msg').textContent = '';
  }
  if ($('btn-admin-reconfigure')) {
    $('btn-admin-reconfigure').onclick = () => {
      if ($('reconf-msg')) $('reconf-msg').textContent = '';
      if ($('reconfigure-modal')) $('reconfigure-modal').classList.remove('hidden');
    };
  }
  if ($('btn-reconf-close')) $('btn-reconf-close').onclick = closeReconfigureModal;
  if ($('btn-reconf-cancel')) $('btn-reconf-cancel').onclick = closeReconfigureModal;
  if ($('reconfigure-modal')) {
    $('reconfigure-modal').addEventListener('click', (e) => {
      if (e.target === $('reconfigure-modal')) closeReconfigureModal();
    });
  }
  if ($('btn-reconf-confirm')) {
    $('btn-reconf-confirm').onclick = async () => {
      const btn = $('btn-reconf-confirm');
      btn.disabled = true;
      if ($('reconf-msg')) $('reconf-msg').textContent = '';
      try {
        const res = await apiFetch('/api/admin/reconfigure', { method: 'POST' }).then((r) => r.json());
        if (res && res.ok) {
          closeReconfigureModal();
          if (state.ws) { try { state.ws.close(); } catch (_) { } state.ws = null; }
          if (state.wsReconnectTimer) { clearTimeout(state.wsReconnectTimer); state.wsReconnectTimer = null; }
          state.user = null;
          state.authToken = '';
          state.fmStations = [];
          state.dabScanList = [];
          state.dabEnsembles = {};
          state.mapStations = [];
          localStorage.removeItem('mandarinsdr_token');
          localStorage.removeItem('rustsdr_token');
          if ($('oobe-admin-user')) $('oobe-admin-user').value = '';
          if ($('oobe-admin-pass')) $('oobe-admin-pass').value = '';
          if ($('oobe-qth-name')) $('oobe-qth-name').value = '';
          oobe.lat = null;
          oobe.lon = null;
          if (oobe.marker && oobe.map) {
            try { oobe.map.removeLayer(oobe.marker); } catch (_) { }
            oobe.marker = null;
          }
          if ($('oobe-coords-pill')) {
            $('oobe-coords-pill').innerHTML = '<svg class="ico"><use href="#i-pin"/></svg> Kliknij na mapie, aby wskazać lokalizację';
          }
          showOobeWizard(false);
        } else {
          if ($('reconf-msg')) $('reconf-msg').textContent = (res && res.message) || 'Nie udało się wykonać rekonfiguracji.';
        }
      } catch (_) {
        if ($('reconf-msg')) $('reconf-msg').textContent = 'Błąd połączenia z serwerem.';
      } finally {
        btn.disabled = false;
      }
    };
  }

  // ---- Wire Mobile App Controls ----
  $('btn-mob-play').onclick = toggleAudio;
  $('btn-mob-fav').onclick = () => handleTunerStarClick();
  if ($('btn-mob-center-tune')) {
    $('btn-mob-center-tune').onclick = () => setTuneFreq(state.tuneFreqHz, true);
  }
  if ($('mob-freq-inline')) {
    let mobFreqEditStart = '';
    let mobFreqCommitted = false;
    $('mob-freq-inline').addEventListener('focus', (e) => {
      mobFreqCommitted = false;
      mobFreqEditStart = formatFreqEditExact(state.tuneFreqHz);
      e.target.value = mobFreqEditStart;
      setTimeout(() => { try { e.target.select(); } catch (_) { } }, 10);
    });
    const commitMobFreq = () => {
      if (mobFreqCommitted) return;
      mobFreqCommitted = true;
      const raw = $('mob-freq-inline').value.trim();
      if (raw === mobFreqEditStart) {
        updateMobileNowPlaying();
        return;
      }
      const f = parseFreqInput(raw);
      if (f) setTuneFreq(f, true, { manualInput: true });
      else updateMobileNowPlaying();
    };
    $('mob-freq-inline').addEventListener('keydown', (e) => {
      if (e.key === 'Enter') { commitMobFreq(); e.target.blur(); }
      else if (e.key === 'Escape') { mobFreqCommitted = true; updateMobileNowPlaying(); e.target.blur(); }
    });
    $('mob-freq-inline').addEventListener('blur', commitMobFreq);
  }
  if ($('btn-mob-freq-close')) $('btn-mob-freq-close').onclick = () => $('mob-freq-modal').classList.add('hidden');
  if ($('btn-mob-freq-go')) {
    $('btn-mob-freq-go').onclick = () => {
      const f = parseFreqInput($('mob-freq-input').value);
      if (f) { setTuneFreq(f, true, { manualInput: true }); $('mob-freq-modal').classList.add('hidden'); }
    };
  }
  if ($('mob-freq-input')) $('mob-freq-input').addEventListener('keydown', (e) => { if (e.key === 'Enter') $('btn-mob-freq-go').click(); });
  document.querySelectorAll('.mob-qf').forEach((b) => {
    b.onclick = () => {
      selectMode(b.dataset.m, { autoTune: false });
      setTuneFreq(Number(b.dataset.f), true);
      $('mob-freq-modal').classList.add('hidden');
    };
  });

  // Smart Prev / Next buttons on mobile (step through FM stations / DAB+ services or frequency step!)
  function mobileStepStation(dir) {
    if (state.mode === 'dab' && state.activeDabChannel && state.dabEnsembles[state.activeDabChannel]) {
      const ens = state.dabEnsembles[state.activeDabChannel];
      const svcs = ens.services || [];
      if (svcs.length > 1) {
        const cur = svcs.findIndex((s) => s.sid === ens.active_sid);
        const next = svcs[(cur + dir + svcs.length) % svcs.length];
        selectDabService(ens, next.sid);
        return;
      }
    }
    if (state.mode === 'wfm' && state.fmStations.length > 1) {
      const idx = state.fmStations.findIndex((s) => Math.abs(s.freq_hz - state.tuneFreqHz) <= 60_000);
      const next = idx >= 0
        ? state.fmStations[(idx + dir + state.fmStations.length) % state.fmStations.length]
        : state.fmStations[0];
      tuneSmart(next.freq_hz);
      return;
    }
    setTuneFreq(state.tuneFreqHz + dir * (state.mode === 'wfm' ? 100_000 : state.stepHz), false);
  }
  $('btn-mob-prev').onclick = () => mobileStepStation(-1);
  $('btn-mob-next').onclick = () => mobileStepStation(1);

  if ($('btn-mob-ch-collapse')) {
    $('btn-mob-ch-collapse').onclick = () => {
      const panel = $('mob-ch-panel');
      if (!panel) return;
      const collapsed = panel.classList.toggle('is-collapsed');
      $('btn-mob-ch-collapse').setAttribute('aria-expanded', collapsed ? 'false' : 'true');
    };
  }
  if ($('btn-mob-open-stations')) $('btn-mob-open-stations').onclick = () => switchView('stations');
  function setMobileDeckOpen(open) {
    const deck = $('sdr-control-deck');
    if (!deck) return;
    deck.classList.toggle('mob-deck-open', !!open);
    document.body.classList.toggle('mob-deck-locked', !!open && window.innerWidth <= 820);
    if ($('mob-deck-chev')) $('mob-deck-chev').style.transform = open ? 'rotate(180deg)' : '';
    if (open) deck.scrollTop = 0;
  }
  $('btn-mob-toggle-deck').onclick = () => {
    const deck = $('sdr-control-deck');
    setMobileDeckOpen(!(deck && deck.classList.contains('mob-deck-open')));
  };
  if ($('btn-mob-close-deck')) {
    $('btn-mob-close-deck').onclick = () => setMobileDeckOpen(false);
  }
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && $('sdr-control-deck') && $('sdr-control-deck').classList.contains('mob-deck-open')) {
      setMobileDeckOpen(false);
    }
  });
  window.addEventListener('resize', () => {
    if (window.innerWidth > 820 && document.body.classList.contains('mob-deck-locked')) {
      document.body.classList.remove('mob-deck-locked');
    }
  });

  // Mobile Stations screen segmented tabs (FM | DAB+ | Saved)
  document.querySelectorAll('#mob-stations-seg .ios-seg-btn').forEach((b) => {
    b.onclick = () => {
      const sub = b.dataset.sub;
      document.querySelectorAll('#mob-stations-seg .ios-seg-btn').forEach((x) => x.classList.toggle('active', x === b));
      $('mob-sub-fm').classList.toggle('hidden', sub !== 'fm');
      $('mob-sub-dab').classList.toggle('hidden', sub !== 'dab');
      $('mob-sub-fav').classList.toggle('hidden', sub !== 'fav');
    };
  });
  $('btn-mob-scan-fm').onclick = runFmScan;
  $('btn-mob-scan-dab').onclick = runDabScan;
  $('mob-dab-ch-sel').onchange = (e) => {
    const match = state.dabChannels.find(([c]) => c === e.target.value);
    if (match) {
      selectMode('dab');
      setTuneFreq(match[1], true);
      probeDabChannel(match[0], match[1]);
    }
  };
  $('btn-mob-add-cur-fav').onclick = () => quickSaveChannel(null, state.tuneFreqHz, state.mode, null);

  // ---- Wire Map & SSTV Quick Controls ----
  $('btn-map-tune-aprs').onclick = () => {
    selectMode('aprs', { autoTune: false });
    setTuneFreq(144_800_000, true);
    appendDigitalLog({ protocol: 'APRS', kind: 'status', text: 'Nastrojono 144.800 MHz (2m APRS EU) — pakiety z lokalizacją pojawią się na Mapie.' });
  };
  if ($('btn-map-tune-ft8')) $('btn-map-tune-ft8').onclick = () => {
    selectMode('ft8');
    setTuneFreq(14_074_000, true);
    appendDigitalLog({ protocol: 'FT8', kind: 'status', text: 'Nastrojono 14.074 MHz (20m FT8 USB) — stacje pojawią się na Mapie po cyklu 15 s.' });
  };
  if ($('btn-map-tune-ft4')) $('btn-map-tune-ft4').onclick = () => {
    selectMode('ft4');
    setTuneFreq(14_080_000, true);
    appendDigitalLog({ protocol: 'FT4', kind: 'status', text: 'Nastrojono 14.080 MHz (20m FT4 USB) — stacje pojawią się na Mapie po cyklu 7.5 s.' });
  };
  if ($('btn-map-tune-rtty')) $('btn-map-tune-rtty').onclick = () => {
    selectMode('rtty');
    setTuneFreq(14_085_000, true);
    appendDigitalLog({ protocol: 'RTTY', kind: 'status', text: 'Nastrojono 14.085 MHz (20m RTTY USB) — stacje z lokatorem lub znakiem pojawią się na Mapie.' });
  };
  if ($('btn-sstv-tune-20m')) $('btn-sstv-tune-20m').onclick = () => {
    selectMode('sstv');
    setTuneFreq(14_230_000, true);
  };
  if ($('btn-sstv-tune-iss')) $('btn-sstv-tune-iss').onclick = () => {
    setTuneFreq(145_800_000, true);
    selectMode('sstv');
  };
  function resetSstvUiCleared() {
    state.sstvImages = [];
    state.sstvActiveId = null;
    if ($('sstv-progress-wrap')) $('sstv-progress-wrap').classList.add('hidden');
    if ($('sstv-progress-fill')) $('sstv-progress-fill').style.width = '0%';
    if ($('sstv-status-text')) {
      if (state.mode === 'noaa_apt') {
        $('sstv-status-text').textContent = 'Wyczyszczono — nasłuchiwanie NOAA APT 137 MHz...';
      } else if (state.mode === 'meteor') {
        $('sstv-status-text').textContent = 'Wyczyszczono — nasłuchiwanie METEOR-M2 LRPT...';
      } else {
        $('sstv-status-text').textContent = 'Wyczyszczono — nasłuchiwanie nagłówka VIS (Martin / Scottie / Robot / PD120)...';
      }
    }
    renderSstvGallery();
  }

  async function clearSstvGalleryAndDecoder() {
    resetSstvUiCleared();
    try {
      const r = await apiFetch('/api/sstv/clear', { method: 'POST' });
      if (!r.ok) {
        await apiFetch('/api/sstv/images', { method: 'DELETE' });
      }
    } catch (_) {
      try { await apiFetch('/api/sstv/images', { method: 'DELETE' }); } catch (__) { }
    }
  }

  if ($('btn-sstv-clear')) $('btn-sstv-clear').onclick = () => {
    clearSstvGalleryAndDecoder();
  };
  if ($('ftx-freq-select')) {
    $('ftx-freq-select').onchange = (e) => {
      const f = Number(e.target.value);
      const list = FTX_FREQ_PRESETS[state.mode] || [];
      const item = list.find((x) => x.freq === f);
      if (item) tuneFtxPreset(state.mode, item);
    };
  }
  if ($('btn-ism433-tune-920')) $('btn-ism433-tune-920').onclick = () => {
    setTuneFreq(433_920_000, true);
    selectMode('ism433', { autoTune: false });
  };
  if ($('btn-ism433-tune-lpd')) $('btn-ism433-tune-lpd').onclick = () => {
    setTuneFreq(433_075_000, true);
    selectMode('ism433', { autoTune: false });
  };
  if ($('btn-ism433-clear')) $('btn-ism433-clear').onclick = async () => {
    try { await apiFetch('/api/ism433/sensors', { method: 'DELETE' }); } catch (_) { }
    state.ism433Sensors = [];
    renderIsm433Sensors();
  };
  if ($('btn-aprs-tune-eu')) $('btn-aprs-tune-eu').onclick = () => {
    setTuneFreq(144_800_000, true);
    selectMode('aprs', { autoTune: false });
  };
  if ($('btn-aprs-open-map')) $('btn-aprs-open-map').onclick = () => {
    state.mapFilter = 'APRS';
    if ($('map-proto-filter')) $('map-proto-filter').value = 'APRS';
    switchView('map');
    ensureMapInit();
    renderMap();
  };
  if ($('ctl-map-rf-lines')) $('ctl-map-rf-lines').onchange = (e) => {
    state.mapShowRfLines = !!e.target.checked;
    renderMap();
  };
  if ($('ctl-map-labels')) $('ctl-map-labels').onchange = (e) => {
    state.mapShowLabels = !!e.target.checked;
    renderMap();
  };
  if ($('ctl-map-verified-only')) $('ctl-map-verified-only').onchange = (e) => {
    state.mapVerifiedOnly = !!e.target.checked;
    renderMap();
  };
  if ($('map-tile-style')) {
    $('map-tile-style').value = state.mapTileStyle;
    $('map-tile-style').onchange = (e) => {
      state.mapTileStyle = e.target.value || 'dark';
      try { localStorage.setItem('rs_map_tile_style', state.mapTileStyle); } catch (_) { }
      if (state.leafletMap) applyMapTileLayer(state.leafletMap, state.mapTileStyle);
    };
  }
  setInterval(() => {
    const bar = $('ism433-sensor-bar');
    if (bar && !bar.classList.contains('hidden') && state.ism433Sensors && state.ism433Sensors.length) {
      renderIsm433Sensors();
    }
    const aprsBar = $('aprs-station-bar');
    if (aprsBar && !aprsBar.classList.contains('hidden') && state.mapStations && state.mapStations.length) {
      renderAprsStations();
    }
  }, 10_000);
  $('btn-map-center').onclick = () => {
    if (state.leafletMap && state.mapQth.lat != null && state.mapQth.lon != null) {
      state.leafletMap.flyTo([state.mapQth.lat, state.mapQth.lon], 8, { duration: 0.6 });
    }
  };
  $('map-proto-filter').onchange = (e) => { state.mapFilter = e.target.value; renderMap(); };
  $('btn-qth-gps').onclick = () => {
    if (!navigator.geolocation) { $('qth-msg').textContent = 'Przeglądarka nie obsługuje GPS.'; return; }
    $('qth-msg').textContent = 'Pobieranie lokalizacji GPS...';
    navigator.geolocation.getCurrentPosition(
      (pos) => {
        $('qth-lat-input').value = pos.coords.latitude.toFixed(5);
        $('qth-lon-input').value = pos.coords.longitude.toFixed(5);
        $('qth-msg').textContent = 'Pobrano współrzędne GPS — kliknij „Zapisz QTH”.';
      },
      (err) => { $('qth-msg').textContent = 'Brak zgody GPS: ' + err.message; }
    );
  };
  $('btn-qth-pick').onclick = () => {
    state.mapPickMode = true;
    $('map-pick-banner').classList.remove('hidden');
  };
  window.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && state.mapPickMode) {
      state.mapPickMode = false;
      $('map-pick-banner').classList.add('hidden');
    }
  });
  $('btn-qth-save').onclick = async () => {
    const lat = Number($('qth-lat-input').value);
    const lon = Number($('qth-lon-input').value);
    const name = $('qth-name-input').value.trim() || 'MandarinSDR QTH';
    if (!Number.isFinite(lat) || !Number.isFinite(lon)) {
      $('qth-msg').textContent = 'Podaj poprawne współrzędne Lat i Lon.';
      return;
    }
    const res = await apiFetch('/api/map/qth', { method: 'POST', body: JSON.stringify({ lat, lon, name }) }).then((r) => r.json());
    $('qth-msg').textContent = res.message || '';
    if (res.ok && res.qth) {
      state.mapQth = res.qth;
      if (res.stations) state.mapStations = res.stations;
      renderMap();
      if (state.leafletMap) state.leafletMap.flyTo([lat, lon], 8, { duration: 0.6 });
    }
  };
  $('btn-map-clear').onclick = async () => {
    if (!confirm('Wyczyścić wszystkie zapisane stacje z mapy?')) return;
    await apiFetch('/api/map/stations', { method: 'DELETE' });
    state.mapStations = [];
    renderMap();
  };

  // ---- Wire Desktop Controls ----
  $('btn-audio-toggle').onclick = toggleAudio;
  $('btn-freq-go').onclick = () => {
    const f = parseFreqInput($('freq-direct-input').value);
    if (f) { setTuneFreq(f, true, { manualInput: true }); $('freq-direct-input').value = ''; }
  };
  $('freq-direct-input').addEventListener('input', (e) => {
    const raw = e.target.value.trim();
    if (!raw) { renderFreqDigits(); return; }
    const f = parseFreqInput(raw);
    if (f) renderFreqDigits(f);
  });
  $('freq-direct-input').addEventListener('blur', () => {
    if (!$('freq-direct-input').value.trim()) renderFreqDigits();
  });
  $('freq-direct-input').addEventListener('keydown', (e) => {
    if (e.key === 'Enter') $('btn-freq-go').click();
    else if (e.key === 'Escape') { $('freq-direct-input').value = ''; renderFreqDigits(); e.target.blur(); }
  });
  const syncWfControls = () => {
    if ($('set-wf-colormap')) $('set-wf-colormap').value = state.colormapName;
    if ($('set-wf-step')) $('set-wf-step').value = String(state.stepHz);
    if ($('set-wf-zoom')) { $('set-wf-zoom').value = String(state.zoom); $('set-wf-zoom-val').textContent = state.zoom.toFixed(1) + 'x'; }
    if ($('set-wf-min-db')) { $('set-wf-min-db').value = String(state.wfMinDb); $('set-wf-min-val').textContent = `${state.wfMinDb} dB`; }
    if ($('set-wf-max-db')) { $('set-wf-max-db').value = String(state.wfMaxDb); $('set-wf-max-val').textContent = `${state.wfMaxDb} dB`; }
  };
  $('step-select').onchange = (e) => { state.stepHz = Number(e.target.value); syncWfControls(); };
  $('wf-zoom').oninput = (e) => { state.zoom = Number(e.target.value); $('wf-zoom-val').textContent = state.zoom.toFixed(1) + 'x'; drawRuler(); syncWfControls(); sendViewportWidth(); };
  $('btn-center-tune').onclick = () => setTuneFreq(state.tuneFreqHz, true);
  $('wf-colormap').onchange = (e) => { state.colormapName = e.target.value; buildColormap(e.target.value); syncWfControls(); };
  $('wf-min-db').oninput = (e) => { state.wfMinDb = Number(e.target.value); $('wf-min-val').textContent = state.wfMinDb; syncWfControls(); };
  $('wf-max-db').oninput = (e) => { state.wfMaxDb = Number(e.target.value); $('wf-max-val').textContent = state.wfMaxDb; syncWfControls(); };
  $('btn-auto-level').onclick = () => {
    if (!state.lastSpectrum) return;
    let sum = 0, maxV = 0;
    for (let i = 0; i < state.lastSpectrum.length; i++) { sum += state.lastSpectrum[i]; if (state.lastSpectrum[i] > maxV) maxV = state.lastSpectrum[i]; }
    const avg = sum / state.lastSpectrum.length, span = state.lastFftMaxDb - state.lastFftMinDb;
    state.wfMinDb = Math.round(state.lastFftMinDb + ((avg - 12) / 255) * span);
    state.wfMaxDb = Math.round(state.lastFftMinDb + ((maxV + 10) / 255) * span);
    if (state.wfMaxDb - state.wfMinDb < 20) state.wfMaxDb = state.wfMinDb + 25;
    $('wf-min-db').value = state.wfMinDb; $('wf-max-db').value = state.wfMaxDb;
    $('wf-min-val').textContent = state.wfMinDb; $('wf-max-val').textContent = state.wfMaxDb;
    syncWfControls();
  };
  // Settings -> Display & Mobile Waterfall Controls
  if ($('set-show-spec-bookmarks')) {
    $('set-show-spec-bookmarks').checked = state.showSpecBookmarks;
    $('set-show-spec-bookmarks').onchange = (e) => {
      state.showSpecBookmarks = e.target.checked;
      localStorage.setItem('rs_spec_bookmarks', state.showSpecBookmarks ? '1' : '0');
      renderSpectrumBookmarks();
    };
  }
  if ($('set-wf-colormap')) $('set-wf-colormap').onchange = (e) => { $('wf-colormap').value = e.target.value; $('wf-colormap').dispatchEvent(new Event('change')); };
  if ($('set-wf-step')) $('set-wf-step').onchange = (e) => { $('step-select').value = e.target.value; $('step-select').dispatchEvent(new Event('change')); };
  if ($('set-wf-zoom')) $('set-wf-zoom').oninput = (e) => { $('wf-zoom').value = e.target.value; $('wf-zoom').dispatchEvent(new Event('input')); };
  if ($('set-wf-min-db')) $('set-wf-min-db').oninput = (e) => { $('wf-min-db').value = e.target.value; $('wf-min-db').dispatchEvent(new Event('input')); };
  if ($('set-wf-max-db')) $('set-wf-max-db').oninput = (e) => { $('wf-max-db').value = e.target.value; $('wf-max-db').dispatchEvent(new Event('input')); };
  if ($('btn-set-wf-auto')) $('btn-set-wf-auto').onclick = () => $('btn-auto-level').click();

  $('ctl-volume').oninput = (e) => { const v = Number(e.target.value); $('val-volume').textContent = `${Math.round(v * 100)}%`; sendJson({ type: 'audio', volume: v }); };
  if ($('ctl-audio-gain')) $('ctl-audio-gain').oninput = (e) => {
    const g = Number(e.target.value);
    $('val-audio-gain').textContent = g > 0 ? `+${g} dB` : '0 dB';
    sendJson({ type: 'audio', audio_gain_db: g });
  };
  if ($('ctl-voice-enhance')) $('ctl-voice-enhance').onchange = (e) => sendJson({ type: 'audio', voice_enhance: e.target.checked });
  if ($('ctl-audio-comp')) $('ctl-audio-comp').onchange = (e) => sendJson({ type: 'audio', audio_comp: e.target.checked });
  $('ctl-squelch').oninput = (e) => { const v = Number(e.target.value); $('val-squelch').textContent = v <= -118 ? 'OFF' : `${v} dB`; sendJson({ type: 'audio', squelch_db: v }); };
  $('ctl-lowcut').oninput = (e) => { state.lowCutHz = Number(e.target.value); updateFilterLabels(); sendJson({ type: 'filter', low_cut_hz: state.lowCutHz, high_cut_hz: state.highCutHz }); drawRuler(); };
  $('ctl-highcut').oninput = (e) => { state.highCutHz = Number(e.target.value); updateFilterLabels(); sendJson({ type: 'filter', low_cut_hz: state.lowCutHz, high_cut_hz: state.highCutHz }); drawRuler(); };
  $('ctl-agc').onchange = (e) => sendJson({ type: 'audio', agc: e.target.checked });
  $('ctl-nr').onchange = (e) => sendJson({ type: 'audio', nr: e.target.checked });
  $('ctl-deemph').onchange = (e) => sendJson({ type: 'audio', deemphasis_us: Number(e.target.value) });
  $('ctl-tone-mode').onchange = (e) => {
    state.toneMode = e.target.value;
    updateToneControlsVisibility();
    sendToneConfig();
  };
  $('ctl-ctcss-sel').onchange = (e) => {
    state.ctcssHz = Number(e.target.value) || 88.5;
    sendToneConfig();
  };
  $('ctl-dcs-sel').onchange = (e) => {
    const [codeStr, pol] = String(e.target.value).split(':');
    state.dcsCode = Number(codeStr) || 23;
    state.dcsInverted = pol === 'I';
    sendToneConfig();
  };
  $('tone-detect-pill').onclick = () => {
    const det = state.detectedTone;
    if (!det) return;
    if (det.ctcss_hz != null) {
      state.toneMode = 'ctcss';
      state.ctcssHz = Number(det.ctcss_hz);
      updateToneControlsVisibility();
      sendToneConfig();
    } else if (det.dcs_code != null) {
      state.toneMode = 'dcs';
      state.dcsCode = Number(det.dcs_code);
      state.dcsInverted = !!det.dcs_inverted;
      updateToneControlsVisibility();
      sendToneConfig();
    }
  };

  if ($('band-picker-trigger')) {
    $('band-picker-trigger').onclick = (e) => {
      e.stopPropagation();
      const root = $('band-picker');
      if (root && root.classList.contains('is-open')) closeBandPicker();
      else openBandPicker();
    };
  }
  if ($('band-picker-search')) {
    $('band-picker-search').oninput = (e) => renderBandPickerList(e.target.value);
    $('band-picker-search').onkeydown = (e) => {
      if (e.key === 'Escape') closeBandPicker();
      else if (e.key === 'Enter') {
        const first = $('band-picker-list') && $('band-picker-list').querySelector('.band-picker-item');
        if (first) first.click();
      }
    };
  }
  document.addEventListener('click', (e) => {
    const root = $('band-picker');
    if (root && root.classList.contains('is-open') && !root.contains(e.target)) {
      closeBandPicker();
    }
  });
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') closeBandPicker();
  });

  $('hw-rate').onchange = (e) => sendJson({ type: 'hw', sample_rate: Number(e.target.value) });
  $('hw-gain-auto').onchange = (e) => { $('hw-gain').disabled = e.target.checked; sendJson({ type: 'hw', gain_auto: e.target.checked }); };
  $('hw-gain').oninput = (e) => { const g = Number(e.target.value); $('val-hw-gain').textContent = `${(g / 10).toFixed(1)} dB`; sendJson({ type: 'hw', gain_auto: false, gain_tenths_db: g }); };
  $('hw-rtl-agc').onchange = (e) => sendJson({ type: 'hw', rtl_agc: e.target.checked });
  $('hw-v4-notch').onchange = (e) => sendJson({ type: 'hw', v4_notch_filter: e.target.checked });
  $('hw-ppm').onchange = (e) => sendJson({ type: 'hw', ppm: Number(e.target.value) });
  $('hw-direct-sampling').onchange = (e) => sendJson({ type: 'hw', direct_sampling: e.target.value });
  $('hw-biastee').onchange = (e) => {
    if (e.target.checked && !confirm('Włączasz 4.5V Bias-Tee na gnieździe SMA! Upewnij się, że antena nie ma zwarcia DC. Kontynuować?')) { e.target.checked = false; return; }
    sendJson({ type: 'hw', bias_tee: e.target.checked });
  };
  const copyRtlTcpAddr = async (btnEl) => {
    const addr = (state.rtltcpServer && state.rtltcpServer.connect_hint) || ($('set-rtltcp-connect-addr') && $('set-rtltcp-connect-addr').value);
    if (!addr || addr === '—') return;
    try {
      await navigator.clipboard.writeText(addr);
      if (btnEl) {
        const orig = btnEl.innerHTML;
        btnEl.textContent = 'Skopiowano';
        setTimeout(() => { btnEl.innerHTML = orig; }, 1100);
      }
    } catch (_) { }
  };
  $('btn-excl-rtltcp-copy').onclick = () => copyRtlTcpAddr($('btn-excl-rtltcp-copy'));
  $('btn-excl-goto-settings').onclick = () => switchView('settings');
  $('btn-rtltcp-copy').onclick = () => copyRtlTcpAddr($('btn-rtltcp-copy'));
  const readRtlTcpTuningForm = () => ({
    bind_ip: $('set-rtltcp-srv-bind').value.trim() || '0.0.0.0',
    port: Number($('set-rtltcp-srv-port').value) || 1234,
    allow_control: true,
    profile: $('set-rtltcp-profile').value || 'wifi',
    buffer_mb: Number($('set-rtltcp-buf').value) || 8,
    sndbuf_kb: Number($('set-rtltcp-sndbuf').value) || 2048,
    coalesce_kb: Number($('set-rtltcp-coalesce').value) || 256,
    nodelay: $('set-rtltcp-nodelay').checked,
  });
  $('set-rtltcp-profile').onchange = (e) => {
    const p = e.target.value;
    const presets = {
      lan: { buf: 2, snd: 1024, coal: 64, nd: true },
      wifi: { buf: 8, snd: 2048, coal: 256, nd: false },
      wifi_weak: { buf: 16, snd: 4096, coal: 512, nd: false },
    };
    if (presets[p]) {
      $('set-rtltcp-buf').value = String(presets[p].buf);
      $('val-rtltcp-buf').textContent = `${presets[p].buf} MB`;
      $('set-rtltcp-sndbuf').value = String(presets[p].snd);
      $('set-rtltcp-coalesce').value = String(presets[p].coal);
      $('set-rtltcp-nodelay').checked = presets[p].nd;
    }
  };
  $('set-rtltcp-buf').oninput = (e) => {
    $('val-rtltcp-buf').textContent = `${e.target.value} MB`;
    $('set-rtltcp-profile').value = 'custom';
  };
  $('set-rtltcp-sndbuf').onchange = () => { $('set-rtltcp-profile').value = 'custom'; };
  $('set-rtltcp-coalesce').onchange = () => { $('set-rtltcp-profile').value = 'custom'; };
  $('set-rtltcp-nodelay').onchange = () => { $('set-rtltcp-profile').value = 'custom'; };

  document.querySelectorAll('#op-mode-switch .op-mode-btn').forEach((btn) => {
    btn.onclick = () => {
      const wantRtlTcp = btn.dataset.op === 'rtltcp';
      submitRtlTcpServerConfig({ enabled: wantRtlTcp, ...readRtlTcpTuningForm() });
    };
  });
  $('btn-rtltcp-apply').onclick = () => {
    const activeBtn = document.querySelector('#op-mode-switch .op-mode-btn.active');
    const wantRtlTcp = activeBtn ? activeBtn.dataset.op === 'rtltcp' : false;
    submitRtlTcpServerConfig({ enabled: wantRtlTcp, ...readRtlTcpTuningForm() });
  };

  // ---- Collapsible Bottom Log Drawer ----
  if ($('btn-toggle-bottom-log')) {
    $('btn-toggle-bottom-log').onclick = (e) => {
      if (e.target.closest('#btn-clear-log')) return;
      const body = $('decoder-log');
      if (!body) return;
      const hidden = body.classList.toggle('hidden');
      if ($('bottom-log-chev')) $('bottom-log-chev').style.transform = hidden ? '' : 'rotate(180deg)';
    };
  }
  if ($('btn-clear-log')) $('btn-clear-log').onclick = () => {
    if ($('decoder-log')) $('decoder-log').innerHTML = '';
    if ($('bottom-log-latest')) $('bottom-log-latest').textContent = '';
  };

  $('ctl-td-autoscroll').onchange = (e) => {
    state.tdAutoScroll = e.target.checked;
    if (state.tdAutoScroll && $('td-output')) $('td-output').scrollTop = $('td-output').scrollHeight;
  };
  $('btn-td-clear').onclick = clearTextDecoderWindow;
  $('btn-td-copy').onclick = async () => {
    const cfg = TEXT_DECODER_MODES[state.mode];
    const text = cfg && cfg.stream
      ? state.tdStreamText
      : state.tdItems.map((it) => `[${it.ts}] ${it.meta ? it.meta + ': ' : ''}${it.text}`).join('\n');
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      const btn = $('btn-td-copy');
      const orig = btn.innerHTML;
      btn.textContent = 'Skopiowano';
      setTimeout(() => { btn.innerHTML = orig; }, 1200);
    } catch (_) { }
  };

  $('ctl-fm-enhance').onchange = (e) => sendJson({ type: 'audio', fm_enhance: e.target.checked });
  $('ctl-fm-dehiss').onchange = (e) => sendJson({ type: 'audio', fm_dehiss: e.target.checked });
  $('ctl-fm-bass').oninput = (e) => { const v = Number(e.target.value); $('val-fm-bass').textContent = `${v >= 0 ? '+' : ''}${v.toFixed(1)} dB`; sendJson({ type: 'audio', fm_bass_db: v }); };
  $('ctl-fm-clarity').oninput = (e) => { const v = Number(e.target.value); $('val-fm-clarity').textContent = `${v >= 0 ? '+' : ''}${v.toFixed(1)} dB`; sendJson({ type: 'audio', fm_clarity_db: v }); };

  if ($('btn-scan-fm')) $('btn-scan-fm').onclick = runFmScan;
  if ($('btn-save-all-fm')) $('btn-save-all-fm').onclick = saveAllFmToBookmarks;
  if ($('btn-scan-dab')) $('btn-scan-dab').onclick = runDabScan;
  $('dab-quick-ch').onchange = (e) => {
    const match = state.dabChannels.find(([c]) => c === e.target.value);
    if (match) { selectMode('dab'); setTuneFreq(match[1], true); probeDabChannel(match[0], match[1]); }
  };
  $('btn-dab-probe').onclick = () => {
    const ch = $('dab-quick-ch').value;
    const match = state.dabChannels.find(([c]) => c === ch);
    if (match) probeDabChannel(match[0], match[1]); else probeDabChannel('DAB', state.tuneFreqHz);
  };

  $('btn-user-pill').onclick = () => switchView('settings', 'account');
  // ---- Star Button: Save Channel to Group Modal OR Delete Confirmation Modal ----
  let pendingDeleteMatch = null;

  function collectOutputs(vId, dId, iId) {
    const out = [];
    if ($(vId) && $(vId).checked) out.push('voice');
    if ($(dId) && $(dId).checked) out.push('data');
    if ($(iId) && $(iId).checked) out.push('image');
    return out;
  }
  function applyOutputsCheckboxes(vId, dId, iId, outputs) {
    const set = new Set(outputs || ['voice']);
    if ($(vId)) $(vId).checked = set.has('voice');
    if ($(dId)) $(dId).checked = set.has('data');
    if ($(iId)) $(iId).checked = set.has('image');
  }

  function populateSaveChGroupDropdown(selectId = null) {
    const sel = $('savech-group');
    if (!sel) return;
    const groups = state.userGroups || [];
    sel.innerHTML = groups.map((g) => `<option value="${escapeHtml(g.id)}">${escapeHtml(g.name)}</option>`).join('');
    if (selectId && groups.some((g) => g.id === selectId)) sel.value = selectId;
  }

  function parseDcsSelectValue(val) {
    const parts = String(val || '23:N').split(':');
    return { code: Number(parts[0]) || 23, inverted: parts[1] === 'I' };
  }

  function updateSaveChAdvVisibility() {
    const tm = $('savech-tone-mode') ? $('savech-tone-mode').value : 'off';
    if ($('savech-ctcss-sel')) $('savech-ctcss-sel').style.display = tm === 'ctcss' ? '' : 'none';
    if ($('savech-dcs-sel')) $('savech-dcs-sel').style.display = tm === 'dcs' ? '' : 'none';
  }

  function syncSaveChSliderLabels() {
    if ($('savech-vol') && $('savech-vol-val')) $('savech-vol-val').textContent = `${$('savech-vol').value}%`;
    if ($('savech-gain') && $('savech-gain-val')) {
      const g = Number($('savech-gain').value) || 0;
      $('savech-gain-val').textContent = g > 0 ? `+${g} dB` : '0 dB';
    }
    if ($('savech-sql') && $('savech-sql-val')) {
      const s = Number($('savech-sql').value);
      $('savech-sql-val').textContent = s <= -118 ? 'OFF' : `${s} dB`;
      syncMobileSquelchStepper('savech-sql');
    }
  }

  if ($('savech-vol')) $('savech-vol').oninput = syncSaveChSliderLabels;
  if ($('savech-gain')) $('savech-gain').oninput = syncSaveChSliderLabels;
  if ($('savech-sql')) $('savech-sql').oninput = syncSaveChSliderLabels;
  if ($('savech-tone-mode')) $('savech-tone-mode').onchange = updateSaveChAdvVisibility;
  if ($('savech-mode')) {
    $('savech-mode').onchange = (e) => {
      const spec = state.modes.find((m) => m.id === e.target.value);
      if (spec) {
        if ($('savech-lowcut')) $('savech-lowcut').value = String(Math.round(spec.default_low_cut));
        if ($('savech-highcut')) $('savech-highcut').value = String(Math.round(spec.default_high_cut));
      }
      applyOutputsCheckboxes('savech-out-voice', 'savech-out-data', 'savech-out-image', defaultOutputsForMode(e.target.value));
    };
  }

  function openSaveChannelModal() {
    const modal = $('save-ch-modal');
    if (!modal) return;
    const groups = state.userGroups || [];
    const modeLbl = String(state.mode === 'fm' ? 'NFM' : state.mode).toUpperCase();
    const bwTxt = `${formatFilterCutoff(state.lowCutHz, false)} .. ${formatFilterCutoff(state.highCutHz, true)}`;
    const toneTxt = state.toneMode === 'ctcss' ? ` • CTCSS ${state.ctcssHz} Hz` : state.toneMode === 'dcs' ? ` • DCS ${String(state.dcsCode).padStart(3, '0')}${state.dcsInverted ? 'I' : 'N'}` : '';
    if ($('savech-freq-summary')) $('savech-freq-summary').textContent = `${formatFreqDisplayExact(state.tuneFreqHz)} • ${modeLbl}`;
    if ($('savech-params-summary')) $('savech-params-summary').textContent = `Filtr: ${bwTxt}${toneTxt}`;

    // Populate modal mode selector & pre-fill ALL current live radio settings
    if ($('savech-mode') && $('usr-cust-mode')) {
      if (!$('savech-mode').options.length) {
        $('savech-mode').innerHTML = $('usr-cust-mode').innerHTML;
      }
      $('savech-mode').value = state.mode;
    }
    if ($('savech-vol')) $('savech-vol').value = String(Math.round((Number($('ctl-volume') ? $('ctl-volume').value : 0.9)) * 100));
    if ($('savech-gain')) $('savech-gain').value = String(Math.round(Number($('ctl-audio-gain') ? $('ctl-audio-gain').value : 0)));
    if ($('savech-sql')) $('savech-sql').value = String(Math.round(Number($('ctl-squelch') ? $('ctl-squelch').value : -120)));
    if ($('savech-lowcut')) $('savech-lowcut').value = String(Math.round(state.lowCutHz));
    if ($('savech-highcut')) $('savech-highcut').value = String(Math.round(state.highCutHz));
    if ($('savech-voice-enh')) $('savech-voice-enh').checked = !!($('ctl-voice-enhance') && $('ctl-voice-enhance').checked);
    if ($('savech-audio-comp')) $('savech-audio-comp').checked = !!($('ctl-audio-comp') && $('ctl-audio-comp').checked);
    if ($('savech-agc')) $('savech-agc').checked = !!($('ctl-agc') && $('ctl-agc').checked);
    if ($('savech-nr')) $('savech-nr').checked = !!($('ctl-nr') && $('ctl-nr').checked);
    if ($('savech-tone-mode')) $('savech-tone-mode').value = state.toneMode || 'off';
    if ($('savech-ctcss-sel')) $('savech-ctcss-sel').value = Number(state.ctcssHz || 88.5).toFixed(1);
    if ($('savech-dcs-sel')) $('savech-dcs-sel').value = `${state.dcsCode || 23}:${state.dcsInverted ? 'I' : 'N'}`;
    if ($('savech-adv-details')) $('savech-adv-details').open = false;
    syncSaveChSliderLabels();
    updateSaveChAdvVisibility();

    // Suggest channel name from live RDS or DAB+ service if available
    let suggested = '';
    if (state.mode === 'wfm' && state.lastRds && state.lastRds.ps && state.lastRds.ps.trim().length >= 2) {
      suggested = state.lastRds.ps.trim();
    } else if (state.mode === 'dab' && state.activeDabChannel && state.dabEnsembles[state.activeDabChannel]) {
      const ens = state.dabEnsembles[state.activeDabChannel];
      const svc = (ens.services || []).find((s) => s.sid === ens.active_sid);
      if (svc) suggested = svc.name;
    }
    if ($('savech-name')) $('savech-name').value = suggested;
    if ($('savech-msg')) $('savech-msg').textContent = '';
    if ($('savech-first-group-msg')) $('savech-first-group-msg').textContent = '';
    if ($('savech-inline-newgrp')) $('savech-inline-newgrp').classList.add('hidden');
    applyOutputsCheckboxes('savech-out-voice', 'savech-out-data', 'savech-out-image', defaultOutputsForMode(state.mode));

    const hasGroups = groups.length > 0;
    $('savech-first-group-step').classList.toggle('hidden', hasGroups);
    $('savech-first-group-step').style.display = hasGroups ? 'none' : 'flex';
    $('savech-main-step').classList.toggle('hidden', !hasGroups);
    $('savech-main-step').style.display = hasGroups ? 'flex' : 'none';
    if ($('savech-foot')) $('savech-foot').classList.toggle('hidden', !hasGroups);
    if (hasGroups) {
      populateSaveChGroupDropdown();
      setTimeout(() => { try { $('savech-name').focus(); } catch (_) { } }, 40);
    } else {
      if ($('savech-first-group-name')) $('savech-first-group-name').value = '';
      setTimeout(() => { try { $('savech-first-group-name').focus(); } catch (_) { } }, 40);
    }
    modal.classList.remove('hidden');
  }

  function closeSaveChannelModal() {
    if ($('save-ch-modal')) $('save-ch-modal').classList.add('hidden');
  }

  function openDeleteChannelModal(match) {
    pendingDeleteMatch = match;
    const modal = $('del-ch-modal');
    if (!modal || !match) return;
    if ($('delch-text')) {
      $('delch-text').textContent = `Czy na pewno chcesz usunąć kanał „${match.channel.name}” z listy ulubionych?`;
    }
    modal.classList.remove('hidden');
  }

  function closeDeleteChannelModal() {
    pendingDeleteMatch = null;
    if ($('del-ch-modal')) $('del-ch-modal').classList.add('hidden');
  }

  function handleTunerStarClick() {
    const match = findSavedChannelForFreq(state.tuneFreqHz);
    if (match) openDeleteChannelModal(match);
    else openSaveChannelModal();
  }

  if ($('btn-quick-bookmark')) $('btn-quick-bookmark').onclick = handleTunerStarClick;
  if ($('btn-savech-close')) $('btn-savech-close').onclick = closeSaveChannelModal;
  if ($('btn-savech-cancel')) $('btn-savech-cancel').onclick = closeSaveChannelModal;
  if ($('save-ch-modal')) $('save-ch-modal').addEventListener('click', (e) => { if (e.target === $('save-ch-modal')) closeSaveChannelModal(); });
  if ($('btn-delch-close')) $('btn-delch-close').onclick = closeDeleteChannelModal;
  if ($('btn-delch-no')) $('btn-delch-no').onclick = closeDeleteChannelModal;
  if ($('del-ch-modal')) $('del-ch-modal').addEventListener('click', (e) => { if (e.target === $('del-ch-modal')) closeDeleteChannelModal(); });

  if ($('btn-savech-create-first-group')) {
    $('btn-savech-create-first-group').onclick = async () => {
      const name = ($('savech-first-group-name').value || '').trim();
      if (!name) { $('savech-first-group-msg').textContent = 'Podaj nazwę pierwszej grupy.'; return; }
      const res = await apiFetch('/api/user/groups', { method: 'POST', body: JSON.stringify({ name }) }).then((r) => r.json());
      if (res && res.ok) {
        await loadUserGroups();
        populateSaveChGroupDropdown(res.group && res.group.id);
        $('savech-first-group-step').classList.add('hidden');
        $('savech-first-group-step').style.display = 'none';
        $('savech-main-step').classList.remove('hidden');
        $('savech-main-step').style.display = 'flex';
        if ($('savech-foot')) $('savech-foot').classList.remove('hidden');
        setTimeout(() => { try { $('savech-name').focus(); } catch (_) { } }, 40);
      } else {
        $('savech-first-group-msg').textContent = (res && res.message) || 'Nie udało się utworzyć grupy.';
      }
    };
  }
  if ($('btn-savech-newgrp-toggle')) {
    $('btn-savech-newgrp-toggle').onclick = () => {
      $('savech-inline-newgrp').classList.toggle('hidden');
      if (!$('savech-inline-newgrp').classList.contains('hidden')) {
        $('savech-inline-newgrp-name').value = '';
        $('savech-inline-newgrp-name').focus();
      }
    };
  }
  if ($('btn-savech-inline-newgrp-add')) {
    $('btn-savech-inline-newgrp-add').onclick = async () => {
      const name = ($('savech-inline-newgrp-name').value || '').trim();
      if (!name) return;
      const res = await apiFetch('/api/user/groups', { method: 'POST', body: JSON.stringify({ name }) }).then((r) => r.json());
      if (res && res.ok) {
        await loadUserGroups();
        populateSaveChGroupDropdown(res.group && res.group.id);
        $('savech-inline-newgrp').classList.add('hidden');
      }
    };
  }
  if ($('btn-savech-confirm')) {
    $('btn-savech-confirm').onclick = async () => {
      const gid = $('savech-group') ? $('savech-group').value : '';
      const name = ($('savech-name').value || '').trim();
      if (!gid) { $('savech-msg').textContent = 'Wybierz grupę docelową.'; return; }
      if (!name) { $('savech-msg').textContent = 'Podaj nazwę kanału.'; return; }
      const outputs = collectOutputs('savech-out-voice', 'savech-out-data', 'savech-out-image');
      const saveMode = $('savech-mode') && $('savech-mode').value ? $('savech-mode').value : state.mode;
      const saveToneMode = $('savech-tone-mode') ? $('savech-tone-mode').value : (state.toneMode || 'off');
      const saveCtcss = $('savech-ctcss-sel') ? Number($('savech-ctcss-sel').value) || 88.5 : (state.ctcssHz || 88.5);
      const saveDcs = parseDcsSelectValue($('savech-dcs-sel') ? $('savech-dcs-sel').value : `${state.dcsCode || 23}:${state.dcsInverted ? 'I' : 'N'}`);
      const saveLow = $('savech-lowcut') ? Number($('savech-lowcut').value) : state.lowCutHz;
      const saveHigh = $('savech-highcut') ? Number($('savech-highcut').value) : state.highCutHz;
      const res = await apiFetch(`/api/user/groups/${encodeURIComponent(gid)}/channels`, {
        method: 'POST',
        body: JSON.stringify({
          id: '',
          name,
          freq_hz: Math.round(state.tuneFreqHz),
          mode: saveMode,
          logo_url: '',
          favorite: $('savech-as-fav') ? $('savech-as-fav').checked : true,
          dmr_traffic: outputs.includes('data') && !outputs.includes('voice') ? 'data' : outputs.includes('voice') && !outputs.includes('data') ? 'voice' : 'auto',
          tone_mode: saveToneMode,
          ctcss_hz: saveCtcss,
          dcs_code: saveDcs.code,
          dcs_inverted: saveDcs.inverted,
          dab_channel: saveMode === 'dab' ? (state.activeDabChannel || null) : null,
          dab_sid: null,
          preset_id: null,
          low_cut_hz: Number.isFinite(saveLow) ? saveLow : state.lowCutHz,
          high_cut_hz: Number.isFinite(saveHigh) ? saveHigh : state.highCutHz,
          volume: $('savech-vol') ? Number($('savech-vol').value) / 100 : null,
          audio_gain_db: $('savech-gain') ? Number($('savech-gain').value) : null,
          squelch_db: $('savech-sql') ? Number($('savech-sql').value) : null,
          voice_enhance: $('savech-voice-enh') ? !!$('savech-voice-enh').checked : null,
          audio_comp: $('savech-audio-comp') ? !!$('savech-audio-comp').checked : null,
          agc_enabled: $('savech-agc') ? !!$('savech-agc').checked : null,
          nr_enabled: $('savech-nr') ? !!$('savech-nr').checked : null,
          nxdn_scrambler_key: saveMode === 'nxdn' ? (state.nxdnScramblerKey || 0) : null,
          p25_trunking: saveMode === 'p25' ? !!state.p25Trunking : null,
          p25_tg_filter: saveMode === 'p25' ? (state.p25TgFilter || 0) : null,
          outputs,
          notes: '',
          created_at: 0,
        }),
      }).then((r) => r.json());
      if (res && res.ok) {
        await loadUserGroups();
        closeSaveChannelModal();
      } else {
        $('savech-msg').textContent = (res && res.message) || 'Błąd zapisu kanału.';
      }
    };
  }
  if ($('btn-delch-yes')) {
    $('btn-delch-yes').onclick = async () => {
      if (!pendingDeleteMatch) return;
      const { group, channel } = pendingDeleteMatch;
      await apiFetch(`/api/user/groups/${encodeURIComponent(group.id)}/channels/${encodeURIComponent(channel.id)}`, { method: 'DELETE' });
      closeDeleteChannelModal();
      await loadUserGroups();
    };
  }

  if ($('btn-manage-my-channels')) $('btn-manage-my-channels').onclick = () => switchView('settings', 'my-channels');

  // ---- UniFi Right-Sidebar Settings Navigation ----
  document.querySelectorAll('.unifi-nav-item').forEach((btn) => {
    btn.onclick = () => openSettingsPane(btn.dataset.pane);
  });
  if ($('btn-unifi-mob-dd')) {
    $('btn-unifi-mob-dd').onclick = (e) => {
      e.stopPropagation();
      const dd = $('unifi-set-mob-dd');
      setMobileSettingsDropdownOpen(!(dd && dd.classList.contains('is-open')));
    };
  }
  document.addEventListener('click', (e) => {
    const dd = $('unifi-set-mob-dd');
    if (dd && dd.classList.contains('is-open') && !dd.contains(e.target)) {
      setMobileSettingsDropdownOpen(false);
    }
  });
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') setMobileSettingsDropdownOpen(false);
  });

  // ---- Account: Change Username, Change Password & Logout ----
  async function performLogout() {
    await apiFetch('/api/auth/logout', { method: 'POST' });
    state.authToken = '';
    localStorage.removeItem('mandarinsdr_token');
    localStorage.removeItem('rustsdr_token');
    showAuthGate('Wylogowano.');
  }
  $('btn-do-logout').onclick = performLogout;
  if ($('btn-set-sidebar-logout')) $('btn-set-sidebar-logout').onclick = performLogout;
  if ($('btn-set-back-radio')) $('btn-set-back-radio').onclick = () => switchView('radio');

  if ($('btn-change-username')) {
    $('btn-change-username').onclick = async () => {
      const nu = ($('acc-new-username').value || '').trim();
      const res = await apiFetch('/api/auth/username', {
        method: 'POST',
        body: JSON.stringify({ new_username: nu }),
      }).then((r) => r.json());
      $('acc-user-msg').textContent = res.message || '';
      if (res.ok) {
        $('acc-new-username').value = '';
        await refreshUserMe();
      }
    };
  }

  $('btn-change-pass').onclick = async () => {
    const np = $('acc-new-pass').value;
    const res = await apiFetch('/api/auth/password', { method: 'POST', body: JSON.stringify({ new_password: np }) }).then((r) => r.json());
    $('acc-pass-msg').textContent = res.message || '';
    if (res.ok) $('acc-new-pass').value = '';
  };

  $('btn-admin-refresh').onclick = loadAdminUsers;
  $('btn-adm-create').onclick = async () => {
    const res = await apiFetch('/api/admin/users', {
      method: 'POST',
      body: JSON.stringify({ username: $('adm-new-user').value.trim(), password: $('adm-new-pass').value, role: $('adm-new-role').value }),
    }).then((r) => r.json());
    $('adm-msg').textContent = res.message || '';
    if (res.ok) { $('adm-new-user').value = ''; $('adm-new-pass').value = ''; loadAdminUsers(); }
  };

  $('btn-hw-reconnect').onclick = () => { if (state.config) submitConfig({ ...state.config }, 'hw-error-text'); };
  $('btn-hw-goto-settings').onclick = () => switchView('settings', 'receiver');
  $('btn-set-scan').onclick = refreshUsbDevices;
  $('btn-drv-refresh').onclick = refreshDriverStatus;
  $('btn-drv-install').onclick = () => runWinUsbInstaller('drv-install-log', 'btn-drv-install');

  $('set-fps').oninput = (e) => { $('set-fps-val').textContent = `${e.target.value} FPS`; };
  $('set-smooth').oninput = (e) => { $('set-smooth-val').textContent = Number(e.target.value).toFixed(2); };

  const collectAndSaveSettings = (msgId) => {
    const base = state.config || {};
    const parsedFreq = parseFreqInput($('set-freq').value) || base.center_freq_hz || 100_000_000;
    submitConfig({
      ...base, setup_completed: true, show_startup_wizard: false,
      backend_mode: $('set-backend').value, hardware_model: $('set-model').value,
      usb_device_index: Number($('set-usb-device').value) || 0,
      rtl_tcp_addr: $('set-rtltcp').value.trim() || '127.0.0.1:1234',
      center_freq_hz: parsedFreq, sample_rate: Number($('set-rate').value) || 2_048_000,
      ppm: Number($('set-ppm').value) || 0, v4_notch_filter: $('set-v4-notch').checked,
      fft_size: Number($('set-fft').value) || 4096, waterfall_fps: Number($('set-fps').value) || 30,
      waterfall_smoothing: Number($('set-smooth').value) || 0.45,
      default_mode: $('set-default-mode').value,
      rtltcp_server_enabled: !!(state.rtltcpServer && state.rtltcpServer.running),
      rtltcp_server_bind: $('set-rtltcp-srv-bind').value.trim() || '0.0.0.0',
      rtltcp_server_port: Number($('set-rtltcp-srv-port').value) || 1234,
      rtltcp_server_allow_control: true,
      rtltcp_profile: $('set-rtltcp-profile').value || 'wifi',
      rtltcp_buffer_mb: Number($('set-rtltcp-buf').value) || 8,
      rtltcp_sndbuf_kb: Number($('set-rtltcp-sndbuf').value) || 2048,
      rtltcp_coalesce_kb: Number($('set-rtltcp-coalesce').value) || 256,
      rtltcp_nodelay: $('set-rtltcp-nodelay').checked,
    }, msgId);
  };
  $('btn-set-save').onclick = () => collectAndSaveSettings('set-save-msg');
  if ($('btn-set-save-fft')) $('btn-set-save-fft').onclick = () => collectAndSaveSettings('set-fft-msg');

  // =========================================================================
  // ADMIN PREDEFINED CHANNEL CATALOG, USER CHANNEL GROUPS, DMR VIRTUAL HOTSPOT,
  // RECORDING SCHEDULER, REPLAY TIMELINE & SOFTWARE UPDATE MANAGER
  // =========================================================================
  const CAT_LABELS = {
    broadcast_fm: 'Broadcast FM',
    broadcast_dab: 'Broadcast DAB / DAB+',
    amateur: 'Amatorskie',
    repeater: 'Przemiennik',
    services: 'Służby',
    aviation: 'Lotnictwo',
    other: 'Inne',
  };

  function updatePresetFormFields() {
    const cat = $('pre-cat') ? $('pre-cat').value : 'broadcast_fm';
    const isFm = cat === 'broadcast_fm';
    const isDab = cat === 'broadcast_dab';
    const isTxLoc = isFm || isDab || cat === 'repeater';
    if ($('pre-dab-ch-wrap')) $('pre-dab-ch-wrap').style.display = isDab ? '' : 'none';
    if ($('pre-dab-subs-box')) $('pre-dab-subs-box').classList.toggle('hidden', !isDab);
    if ($('pre-tx-loc-box')) $('pre-tx-loc-box').classList.toggle('hidden', !isTxLoc);
    const modeSel = $('pre-mode');
    if (modeSel) {
      if (isFm && modeSel.value !== 'wfm' && modeSel.value !== 'fm') modeSel.value = 'wfm';
      if (isDab) modeSel.value = 'dab';
      const m = modeSel.value;
      if ($('pre-dmr-wrap')) $('pre-dmr-wrap').style.display = (m === 'dmr' || m === 'dstar' || m === 'ysf' || m === 'nxdn' || m === 'm17' || m === 'p25') ? '' : 'none';
      if ($('pre-tone-wrap')) $('pre-tone-wrap').style.display = (m === 'fm' || m === 'am') ? '' : 'none';
    }
    if ($('pre-tone-mode')) {
      const tm = $('pre-tone-mode').value;
      if ($('pre-ctcss-hz')) $('pre-ctcss-hz').style.display = tm === 'ctcss' ? '' : 'none';
      if ($('pre-dcs-code')) $('pre-dcs-code').style.display = tm === 'dcs' ? '' : 'none';
    }
  }
  if ($('pre-cat')) $('pre-cat').onchange = updatePresetFormFields;
  if ($('pre-mode')) $('pre-mode').onchange = updatePresetFormFields;
  if ($('pre-tone-mode')) $('pre-tone-mode').onchange = updatePresetFormFields;
  if ($('pre-dab-ch')) {
    $('pre-dab-ch').onchange = () => {
      const match = state.dabChannels.find(([c]) => c === $('pre-dab-ch').value);
      if (match && $('pre-freq')) $('pre-freq').value = formatFreqMhzExact(match[1], 3);
    };
  }
  async function uploadOptimizedStationLogo(file, targetInputId, statusElId) {
    if (!file) return;
    const statusEl = statusElId ? $(statusElId) : null;
    if (statusEl) statusEl.textContent = 'Optymalizowanie logo (SVG / JXL / AVIF / WebP / PNG)…';
    try {
      const headers = authHeaders(false);
      if (file.type) headers['Content-Type'] = file.type;
      const resp = await fetch('/api/logos/upload', {
        method: 'POST',
        credentials: 'same-origin',
        headers,
        body: file,
      });
      const res = await resp.json();
      if (res && res.ok && res.url) {
        if ($(targetInputId)) $(targetInputId).value = res.url;
        if (statusEl) {
          const origKb = (Number(res.original_bytes || file.size) / 1024).toFixed(1);
          const minKb = (Number(res.smallest_bytes || 0) / 1024).toFixed(1);
          const fmts = Object.keys(res.variants || {}).map((k) => k.toUpperCase()).join('/');
          statusEl.textContent = res.is_svg
            ? `Zoptymalizowano SVG: ${origKb} KB → ${minKb} KB`
            : `Zoptymalizowano logo (${fmts}): ${origKb} KB → od ${minKb} KB`;
        }
      } else if (statusEl) {
        statusEl.textContent = (res && res.message) || 'Nie udało się zoptymalizować logo.';
      }
    } catch (_) {
      if (statusEl) statusEl.textContent = 'Błąd przesyłania pliku logo.';
    }
  }
  if ($('pre-logo-file')) {
    $('pre-logo-file').onchange = (e) => {
      const f = e.target.files && e.target.files[0];
      if (!f) return;
      uploadOptimizedStationLogo(f, 'pre-logo-url', 'pre-save-msg');
      e.target.value = '';
    };
  }
  if ($('pre-dab-sub-logo-file')) {
    $('pre-dab-sub-logo-file').onchange = (e) => {
      const f = e.target.files && e.target.files[0];
      if (!f) return;
      uploadOptimizedStationLogo(f, 'pre-dab-sub-logo', 'pre-save-msg');
      e.target.value = '';
    };
  }
  if ($('adm-iptv-f-logo-file')) {
    $('adm-iptv-f-logo-file').onchange = (e) => {
      const f = e.target.files && e.target.files[0];
      if (!f) return;
      uploadOptimizedStationLogo(f, 'adm-iptv-f-logo', 'adm-iptv-edit-msg');
      e.target.value = '';
    };
  }
  if ($('iptv-adm-logo-file')) {
    $('iptv-adm-logo-file').onchange = (e) => {
      const f = e.target.files && e.target.files[0];
      if (!f) return;
      uploadOptimizedStationLogo(f, 'iptv-adm-logo', 'iptv-adm-msg');
      e.target.value = '';
    };
  }

  function optIptvLogoUrl(url) {
    const raw = String(url || '').trim();
    if (!raw) return '';
    if (raw.startsWith('/api/logos/') || raw.startsWith('/api/iptv/logo') || raw.startsWith('/logo.')) return raw;
    if (/^https?:\/\//i.test(raw)) return `/api/iptv/logo?url=${encodeURIComponent(raw)}`;
    return raw;
  }

  function renderAdminDabSubs() {
    const el = $('pre-dab-subs-list');
    if (!el) return;
    if (!state.adminDabSubs.length) {
      el.innerHTML = '<div class="mode-desc">Brak dodanych stacji w tym multipleksie DAB+.</div>';
      return;
    }
    el.innerHTML = state.adminDabSubs.map((s, idx) => `
      <div class="drv-item">
        <div style="display:flex;align-items:center;gap:8px">
          ${s.logo_url ? `<img src="${escapeHtml(s.logo_url)}" class="ch-logo" alt="" />` : ''}
          <div><strong>${escapeHtml(s.name)}</strong><div class="tool-hint">${escapeHtml(s.sid || 'Auto SID')}</div></div>
        </div>
        <button type="button" class="btn btn-icon btn-sm pre-dab-sub-del" data-i="${idx}">${ico('i-trash')}</button>
      </div>
    `).join('');
    el.querySelectorAll('.pre-dab-sub-del').forEach((b) => {
      b.onclick = () => { state.adminDabSubs.splice(Number(b.dataset.i), 1); renderAdminDabSubs(); };
    });
  }
  if ($('btn-pre-add-dab-sub')) {
    $('btn-pre-add-dab-sub').onclick = () => {
      const name = ($('pre-dab-sub-name').value || '').trim();
      if (!name) return;
      state.adminDabSubs.push({
        name,
        sid: ($('pre-dab-sub-sid').value || '').trim(),
        logo_url: ($('pre-dab-sub-logo').value || '').trim(),
      });
      $('pre-dab-sub-name').value = '';
      $('pre-dab-sub-sid').value = '';
      $('pre-dab-sub-logo').value = '';
      renderAdminDabSubs();
    };
  }

  async function loadPresetsCatalog() {
    try {
      const res = await apiFetch('/api/presets/catalog').then((r) => r.json());
      if (res && Array.isArray(res.presets)) {
        state.presetsCatalog = res.presets;
        renderAdminPresetsList();
        renderUserPresetPicker();
      }
    } catch (_) { }
  }

  function renderAdminPresetsList() {
    const el = $('admin-presets-list');
    if (!el) return;
    const catF = $('pre-filter-cat') ? $('pre-filter-cat').value : 'all';
    const list = state.presetsCatalog.filter((p) => catF === 'all' || p.category === catF);
    if ($('pre-count')) $('pre-count').textContent = String(list.length);
    if (!list.length) {
      el.innerHTML = '<div class="mode-desc">Brak zdefiniowanych kanałów w tej kategorii.</div>';
      return;
    }
    el.innerHTML = list.map((p) => {
      const dist = p.distance_km != null ? ` • ${p.distance_km.toFixed(1)} km` : '';
      const dabInfo = p.dab_stations && p.dab_stations.length ? ` • ${p.dab_stations.length} stacji DAB+` : '';
      return `<div class="drv-item">
        <div style="display:flex;align-items:center;gap:10px;min-width:0">
          ${p.logo_url ? `<img src="${escapeHtml(p.logo_url)}" class="ch-logo" alt="" />` : ''}
          <div style="min-width:0">
            <strong>${escapeHtml(p.name)}</strong> <span class="pill">${CAT_LABELS[p.category] || p.category}</span>
            <div class="tool-hint tnum">${formatFreqDisplayExact(p.freq_hz)} • ${escapeHtml(p.mode).toUpperCase()}${p.tx_location_name ? ' • ' + escapeHtml(p.tx_location_name) : ''}${dist}${dabInfo}</div>
          </div>
        </div>
        <button type="button" class="btn btn-sm btn-danger adm-pre-del" data-id="${escapeHtml(p.id)}">${ico('i-trash')}</button>
      </div>`;
    }).join('');
    el.querySelectorAll('.adm-pre-del').forEach((b) => {
      b.onclick = async () => {
        await apiFetch(`/api/admin/presets/${encodeURIComponent(b.dataset.id)}`, { method: 'DELETE' });
        loadPresetsCatalog();
      };
    });
  }
  if ($('pre-filter-cat')) $('pre-filter-cat').onchange = renderAdminPresetsList;

  if ($('btn-pre-save')) {
    $('btn-pre-save').onclick = async () => {
      const freq = parseFreqInput($('pre-freq').value);
      if (!freq) { $('pre-save-msg').textContent = 'Podaj prawidłową częstotliwość (np. 96.4M lub 145.650M).'; return; }
      const latRaw = $('pre-tx-lat').value.trim();
      const lonRaw = $('pre-tx-lon').value.trim();
      const payload = {
        id: '',
        category: $('pre-cat').value,
        name: ($('pre-name').value || '').trim(),
        freq_hz: freq,
        mode: $('pre-mode').value,
        logo_url: ($('pre-logo-url').value || '').trim(),
        tx_lat: latRaw !== '' ? Number(latRaw) : null,
        tx_lon: lonRaw !== '' ? Number(lonRaw) : null,
        tx_location_name: ($('pre-tx-locname').value || '').trim(),
        dab_channel: $('pre-cat').value === 'broadcast_dab' && $('pre-dab-ch') ? $('pre-dab-ch').value : null,
        dab_stations: $('pre-cat').value === 'broadcast_dab' ? state.adminDabSubs : [],
        dmr_traffic: $('pre-dmr-traffic') ? $('pre-dmr-traffic').value : 'auto',
        tone_mode: $('pre-tone-mode') ? $('pre-tone-mode').value : 'off',
        ctcss_hz: Number($('pre-ctcss-hz') && $('pre-ctcss-hz').value) || 88.5,
        dcs_code: Number($('pre-dcs-code') && $('pre-dcs-code').value) || 23,
        dcs_inverted: false,
        outputs: collectOutputs('pre-out-voice', 'pre-out-data', 'pre-out-image'),
        notes: '',
        created_at: 0,
      };
      const res = await apiFetch('/api/admin/presets', { method: 'POST', body: JSON.stringify(payload) }).then((r) => r.json());
      $('pre-save-msg').textContent = res.message || '';
      if (res.ok) {
        $('pre-name').value = '';
        $('pre-freq').value = '';
        $('pre-logo-url').value = '';
        state.adminDabSubs = [];
        renderAdminDabSubs();
        loadPresetsCatalog();
      }
    };
  }
  updatePresetFormFields();

  // ---- User Channel Groups, Preset Picker & Main Deck "Moje Kanały" Card ----
  async function loadUserGroups() {
    try {
      const res = await apiFetch('/api/user/groups').then((r) => r.json());
      if (res && Array.isArray(res.groups)) {
        state.userGroups = res.groups;
        renderUserChannelsCard();
        refreshScanListSelector();
        renderUserGroupsManage();
        populateRecChannelPicker();
      }
    } catch (_) { }
  }

  function tuneUserChannel(ch) {
    selectMode(ch.mode, { autoTune: false });
    if (ch.low_cut_hz != null && ch.high_cut_hz != null) {
      state.lowCutHz = Number(ch.low_cut_hz);
      state.highCutHz = Number(ch.high_cut_hz);
      if ($('ctl-lowcut')) $('ctl-lowcut').value = Math.max(-110000, Math.min(15000, state.lowCutHz));
      if ($('ctl-highcut')) $('ctl-highcut').value = Math.max(-15000, Math.min(110000, state.highCutHz));
      updateFilterLabels();
      sendJson({ type: 'filter', low_cut_hz: state.lowCutHz, high_cut_hz: state.highCutHz });
    }

    // Apply all saved per-channel audio, squelch, DSP, CTCSS/DCS & codec settings
    const audioPayload = { type: 'audio' };
    let hasAudioOverrides = false;
    if (typeof ch.volume === 'number' && Number.isFinite(ch.volume)) {
      const v = Math.max(0, Math.min(2, ch.volume));
      if ($('ctl-volume')) $('ctl-volume').value = v;
      if ($('val-volume')) $('val-volume').textContent = `${Math.round(v * 100)}%`;
      audioPayload.volume = v;
      hasAudioOverrides = true;
    }
    if (typeof ch.audio_gain_db === 'number' && Number.isFinite(ch.audio_gain_db)) {
      const g = Math.max(0, Math.min(24, Math.round(ch.audio_gain_db)));
      if ($('ctl-audio-gain')) $('ctl-audio-gain').value = g;
      if ($('val-audio-gain')) $('val-audio-gain').textContent = g > 0 ? `+${g} dB` : '0 dB';
      audioPayload.audio_gain_db = g;
      hasAudioOverrides = true;
    }
    if (typeof ch.squelch_db === 'number' && Number.isFinite(ch.squelch_db)) {
      const sq = Math.max(-120, Math.min(-20, Math.round(ch.squelch_db)));
      if ($('ctl-squelch')) $('ctl-squelch').value = sq;
      if ($('val-squelch')) $('val-squelch').textContent = sq <= -118 ? 'OFF' : `${sq} dB`;
      syncMobileSquelchStepper('ctl-squelch');
      audioPayload.squelch_db = sq;
      hasAudioOverrides = true;
    }
    if (typeof ch.voice_enhance === 'boolean') {
      if ($('ctl-voice-enhance')) $('ctl-voice-enhance').checked = ch.voice_enhance;
      audioPayload.voice_enhance = ch.voice_enhance;
      hasAudioOverrides = true;
    }
    if (typeof ch.audio_comp === 'boolean') {
      if ($('ctl-audio-comp')) $('ctl-audio-comp').checked = ch.audio_comp;
      audioPayload.audio_comp = ch.audio_comp;
      hasAudioOverrides = true;
    }
    if (typeof ch.agc_enabled === 'boolean') {
      if ($('ctl-agc')) $('ctl-agc').checked = ch.agc_enabled;
      audioPayload.agc = ch.agc_enabled;
      hasAudioOverrides = true;
    }
    if (typeof ch.nr_enabled === 'boolean') {
      if ($('ctl-nr')) $('ctl-nr').checked = ch.nr_enabled;
      audioPayload.nr = ch.nr_enabled;
      hasAudioOverrides = true;
    }
    if (typeof ch.nxdn_scrambler_key === 'number') {
      state.nxdnScramblerKey = ch.nxdn_scrambler_key & 0x7FFF;
      updateNxdnScramblerUi();
      audioPayload.nxdn_scrambler_key = state.nxdnScramblerKey;
      hasAudioOverrides = true;
    }
    if (typeof ch.p25_trunking === 'boolean') {
      state.p25Trunking = ch.p25_trunking;
      if (typeof ch.p25_tg_filter === 'number') state.p25TgFilter = ch.p25_tg_filter & 0xFFFF;
      updateP25TrunkingUi();
      audioPayload.p25_trunking = state.p25Trunking;
      audioPayload.p25_tg_filter = state.p25TgFilter;
      hasAudioOverrides = true;
    }
    if (hasAudioOverrides) {
      sendJson(audioPayload);
    }

    if (typeof ch.tone_mode === 'string') {
      state.toneMode = ch.tone_mode || 'off';
      state.ctcssHz = ch.ctcss_hz || 88.5;
      state.dcsCode = ch.dcs_code || 23;
      state.dcsInverted = !!ch.dcs_inverted;
      updateToneControlsVisibility();
      sendToneConfig();
    }
    tuneSmart(ch.freq_hz, { skipBroadcastAutoMode: true });
    if (ch.mode === 'dab' && ch.dab_channel) {
      probeDabChannel(ch.dab_channel, ch.freq_hz);
    }
    // Honor saved per-channel expected outputs (voice / data / image)
    const outs = (Array.isArray(ch.outputs) && ch.outputs.length) ? ch.outputs : defaultOutputsForMode(ch.mode);
    if (outs.includes('data') && $('text-decoder-bar')) $('text-decoder-bar').classList.remove('hidden');
    if (outs.includes('image') && $('sstv-viewer-bar')) $('sstv-viewer-bar').classList.remove('hidden');
    if (outs.includes('voice') && !state.audioActive) toggleAudio();
  }

  function findScheduleForChannel(ch) {
    const scheds = (state.recordingsData && state.recordingsData.schedules) || [];
    const nowSec = Math.floor(Date.now() / 1000);
    return scheds.find((s) => s.end_ts > nowSec && Math.abs(s.freq_hz - ch.freq_hz) <= 15_000) || null;
  }

  function bindChannelDragDrop(container, groupId, selector) {
    if (!container || !groupId || groupId === '__fav__') return;
    let draggedId = null;
    const rows = Array.from(container.querySelectorAll(selector));
    const clearIndicators = () => rows.forEach((r) => r.classList.remove('drag-over-top', 'drag-over-bottom'));

    rows.forEach((row) => {
      row.addEventListener('dragstart', (e) => {
        draggedId = row.dataset.cid;
        row.classList.add('is-dragging');
        if (e.dataTransfer) {
          e.dataTransfer.effectAllowed = 'move';
          e.dataTransfer.setData('text/plain', draggedId);
        }
      });
      row.addEventListener('dragover', (e) => {
        e.preventDefault();
        if (!draggedId || row.dataset.cid === draggedId) return;
        clearIndicators();
        const rect = row.getBoundingClientRect();
        const after = (e.clientY - rect.top) > rect.height / 2;
        row.classList.add(after ? 'drag-over-bottom' : 'drag-over-top');
      });
      row.addEventListener('dragleave', () => {
        row.classList.remove('drag-over-top', 'drag-over-bottom');
      });
      row.addEventListener('drop', async (e) => {
        e.preventDefault();
        clearIndicators();
        const targetId = row.dataset.cid;
        if (!draggedId || !targetId || draggedId === targetId) return;
        const grp = (state.userGroups || []).find((g) => g.id === groupId);
        if (!grp || !Array.isArray(grp.channels)) return;
        const ids = grp.channels.map((c) => c.id);
        const fromIdx = ids.indexOf(draggedId);
        if (fromIdx < 0) return;
        ids.splice(fromIdx, 1);
        const rect = row.getBoundingClientRect();
        const after = (e.clientY - rect.top) > rect.height / 2;
        const toIdx = ids.indexOf(targetId);
        if (toIdx < 0) return;
        ids.splice(after ? toIdx + 1 : toIdx, 0, draggedId);

        // Optimistic UI reorder + persist to server
        const byId = new Map(grp.channels.map((c) => [c.id, c]));
        grp.channels = ids.map((id) => byId.get(id)).filter(Boolean);
        renderUserChannelsCard();
        renderUserGroupsManage();
        try {
          await apiFetch(`/api/user/groups/${encodeURIComponent(groupId)}/reorder`, {
            method: 'POST',
            body: JSON.stringify({ channel_ids: ids }),
          });
        } catch (_) {
          await loadUserGroups();
        }
      });
      row.addEventListener('dragend', () => {
        row.classList.remove('is-dragging');
        clearIndicators();
        draggedId = null;
      });
    });
  }

  function renderUserChannelsCard() {
    const tabsEl = $('user-group-tabs');
    const mobSel = $('user-group-select-mob');
    const listEl = $('user-channels-list');
    if (!tabsEl || !listEl) return;

    const groups = state.userGroups || [];
    if (state.activeGroupId !== '__fav__' && !groups.some((g) => g.id === state.activeGroupId)) {
      state.activeGroupId = '__fav__';
    }

    const tabsHtml = [
      `<button class="ch-group-tab ${state.activeGroupId === '__fav__' ? 'active' : ''}" data-gid="__fav__">${ico('i-star')} Ulubione</button>`,
      ...groups.map((g) => `<button class="ch-group-tab ${state.activeGroupId === g.id ? 'active' : ''}" data-gid="${escapeHtml(g.id)}">${escapeHtml(g.name)} (${(g.channels || []).length})</button>`),
    ].join('');
    tabsEl.innerHTML = tabsHtml;
    tabsEl.querySelectorAll('.ch-group-tab').forEach((b) => {
      b.onclick = () => { state.activeGroupId = b.dataset.gid; renderUserChannelsCard(); };
    });

    if (mobSel) {
      mobSel.innerHTML = [
        `<option value="__fav__">★ Ulubione</option>`,
        ...groups.map((g) => `<option value="${escapeHtml(g.id)}">${escapeHtml(g.name)} (${(g.channels || []).length})</option>`),
      ].join('');
      mobSel.value = state.activeGroupId;
      mobSel.onchange = (e) => { state.activeGroupId = e.target.value; renderUserChannelsCard(); };
    }

    let items = [];
    if (state.activeGroupId === '__fav__') {
      for (const g of groups) {
        for (const c of (g.channels || [])) {
          if (c.favorite) items.push({ ...c, _groupName: g.name });
        }
      }
    } else {
      const grp = groups.find((g) => g.id === state.activeGroupId);
      items = (grp && grp.channels) ? grp.channels : [];
    }

    if (!items.length) {
      listEl.innerHTML = state.activeGroupId === '__fav__'
        ? '<div class="mode-desc" style="padding:12px">Brak ulubionych kanałów. Kliknij gwiazdkę przy wybranym kanale w grupie.</div>'
        : '<div class="mode-desc" style="padding:12px">Brak kanałów w tej grupie — dodaj je w Ustawieniach → Moje grupy i kanały.</div>';
      return;
    }

    const canDrag = state.activeGroupId !== '__fav__';
    const recEnabled = !(state.recordingsData && state.recordingsData.enabled === false);

    listEl.innerHTML = items.map((c) => {
      const tone = c.tone_mode === 'ctcss' ? ` • CTCSS ${Number(c.ctcss_hz || 88.5).toFixed(1)}` : c.tone_mode === 'dcs' ? ` • DCS ${c.dcs_code}` : '';
      const dmr = c.mode === 'dmr' && c.dmr_traffic && c.dmr_traffic !== 'auto' ? ` • ${c.dmr_traffic.toUpperCase()}` : '';
      const activeSched = findScheduleForChannel(c);
      const recBtnHtml = recEnabled
        ? `<button type="button" class="btn btn-icon btn-sm ch-rec-btn ${activeSched ? 'is-rec' : ''}" data-cid="${escapeHtml(c.id)}" title="${activeSched ? 'Zaplanowane nagrywanie — kliknij, aby zarządzać' : 'Zaplanuj nagrywanie tego kanału'}">${ico('i-disc')}</button>`
        : '';
      const gripHtml = canDrag
        ? `<span class="ch-drag-handle" title="Przeciągnij, aby zmienić kolejność">${ico('i-grip')}</span>`
        : '';
      return `<div class="ch-row" ${canDrag ? 'draggable="true"' : ''} data-cid="${escapeHtml(c.id)}">
        <div class="ch-row-left">
          ${gripHtml}
          ${c.logo_url ? `<img src="${escapeHtml(c.logo_url)}" class="ch-logo" alt="" />` : ''}
          <div class="ch-meta">
            <span class="ch-name">${escapeHtml(c.name)}</span>
            <span class="ch-sub">${formatFreqDisplayExact(c.freq_hz)} • ${escapeHtml(c.mode).toUpperCase()}${dmr}${tone}</span>
          </div>
        </div>
        <div class="tab-btns">
          <button type="button" class="btn btn-icon btn-sm btn-primary ch-play-btn" data-cid="${escapeHtml(c.id)}" title="Słuchaj">${ico('i-play')}</button>
          ${recBtnHtml}
          <button type="button" class="btn btn-icon btn-sm ch-fav-btn ${c.favorite ? 'is-fav' : ''}" data-cid="${escapeHtml(c.id)}" title="Ulubione">${ico('i-star')}</button>
        </div>
      </div>`;
    }).join('');

    listEl.querySelectorAll('.ch-play-btn').forEach((b) => {
      b.onclick = () => {
        const ch = items.find((x) => x.id === b.dataset.cid);
        if (ch) tuneUserChannel(ch);
      };
    });
    listEl.querySelectorAll('.ch-rec-btn').forEach((b) => {
      b.onclick = () => {
        const ch = items.find((x) => x.id === b.dataset.cid);
        if (ch) openQuickRecModal(ch);
      };
    });
    listEl.querySelectorAll('.ch-fav-btn').forEach((b) => {
      b.onclick = async () => {
        await apiFetch(`/api/user/channels/${encodeURIComponent(b.dataset.cid)}/favorite`, { method: 'POST' });
        await loadUserGroups();
      };
    });

    if (canDrag) {
      bindChannelDragDrop(listEl, state.activeGroupId, '.ch-row');
    }

    // Also render Mobile User Channel Group Pills (Ulubione with bookmark icon + orange outline!) & Collapsible Channel List
    const mobPillsEl = $('mob-ch-group-pills');
    const mobListEl = $('mob-ch-list');
    if (mobPillsEl) {
      mobPillsEl.innerHTML = [
        `<button type="button" class="mob-grp-pill is-fav-pill ${state.activeGroupId === '__fav__' ? 'active' : ''}" data-gid="__fav__">${ico('i-bookmark')}<span>Ulubione</span></button>`,
        ...groups.map((g) => `<button type="button" class="mob-grp-pill ${state.activeGroupId === g.id ? 'active' : ''}" data-gid="${escapeHtml(g.id)}"><span>${escapeHtml(g.name)} (${(g.channels || []).length})</span></button>`),
      ].join('');
      mobPillsEl.querySelectorAll('.mob-grp-pill').forEach((b) => {
        b.onclick = () => {
          state.activeGroupId = b.dataset.gid;
          if ($('mob-ch-panel')) $('mob-ch-panel').classList.remove('is-collapsed');
          renderUserChannelsCard();
        };
      });
    }
    if ($('mob-ch-panel-title')) {
      const grpObj = groups.find((g) => g.id === state.activeGroupId);
      $('mob-ch-panel-title').textContent = state.activeGroupId === '__fav__'
        ? `Kanały — Ulubione (${items.length})`
        : `Kanały — ${grpObj ? grpObj.name : ''} (${items.length})`;
    }
    if (mobListEl) {
      if (!items.length) {
        mobListEl.innerHTML = state.activeGroupId === '__fav__'
          ? '<div class="mode-desc" style="padding:10px">Brak ulubionych kanałów — dodaj stację gwiazdką u góry lub w grupie.</div>'
          : '<div class="mode-desc" style="padding:10px">Brak kanałów w tej grupie.</div>';
      } else {
        mobListEl.innerHTML = items.map((c) => {
          const activeSched = findScheduleForChannel(c);
          const recBtnHtml = recEnabled
            ? `<button type="button" class="btn btn-icon btn-sm ch-rec-btn ${activeSched ? 'is-rec' : ''}" data-cid="${escapeHtml(c.id)}" title="Nagrywanie">${ico('i-disc')}</button>`
            : '';
          return `<div class="ch-row" data-cid="${escapeHtml(c.id)}">
            <div class="ch-row-left">
              ${c.logo_url ? `<img src="${escapeHtml(c.logo_url)}" class="ch-logo" alt="" loading="lazy" decoding="async" />` : ''}
              <div class="ch-meta">
                <span class="ch-name">${escapeHtml(c.name)}</span>
                <span class="ch-sub">${formatFreqDisplayExact(c.freq_hz)} • ${escapeHtml(c.mode === 'fm' ? 'nfm' : c.mode).toUpperCase()}</span>
              </div>
            </div>
            <div class="tab-btns">
              <button type="button" class="btn btn-icon btn-sm btn-primary ch-play-btn" data-cid="${escapeHtml(c.id)}" title="Słuchaj">${ico('i-play')}</button>
              ${recBtnHtml}
              <button type="button" class="btn btn-icon btn-sm ch-fav-btn ${c.favorite ? 'is-fav' : ''}" data-cid="${escapeHtml(c.id)}" title="Ulubione">${ico('i-star')}</button>
            </div>
          </div>`;
        }).join('');
        mobListEl.querySelectorAll('.ch-play-btn').forEach((b) => {
          b.onclick = () => { const ch = items.find((x) => x.id === b.dataset.cid); if (ch) tuneUserChannel(ch); };
        });
        mobListEl.querySelectorAll('.ch-rec-btn').forEach((b) => {
          b.onclick = () => { const ch = items.find((x) => x.id === b.dataset.cid); if (ch) openQuickRecModal(ch); };
        });
        mobListEl.querySelectorAll('.ch-fav-btn').forEach((b) => {
          b.onclick = async () => {
            await apiFetch(`/api/user/channels/${encodeURIComponent(b.dataset.cid)}/favorite`, { method: 'POST' });
            await loadUserGroups();
          };
        });
      }
    }

    updateTunerFavStar();
    updateMobileNowPlaying();
    renderSpectrumBookmarks();
  }

  function renderUserGroupsManage() {
    const groups = state.userGroups || [];
    const listEl = $('usr-groups-manage-list');
    const selHtml = groups.length
      ? groups.map((g) => `<option value="${escapeHtml(g.id)}">${escapeHtml(g.name)}</option>`).join('')
      : '<option value="">Najpierw utwórz grupę powyżej</option>';
    if ($('usr-preset-target-group')) $('usr-preset-target-group').innerHTML = selHtml;
    if ($('usr-cust-group')) $('usr-cust-group').innerHTML = selHtml;
    if (!listEl) return;
    if (!groups.length) {
      listEl.innerHTML = '<div class="mode-desc">Nie masz jeszcze żadnej grupy kanałów — utwórz pierwszą powyżej.</div>';
      return;
    }
    listEl.innerHTML = groups.map((g) => `
      <div class="drv-item" style="flex-direction:column;align-items:stretch;gap:6px" data-gid-wrap="${escapeHtml(g.id)}">
        <div style="display:flex;justify-content:space-between;align-items:center">
          <strong>${escapeHtml(g.name)} <span class="pill">${(g.channels || []).length} kanałów</span></strong>
          <button type="button" class="btn btn-sm btn-danger usr-del-grp" data-gid="${escapeHtml(g.id)}">${ico('i-trash')} Usuń grupę</button>
        </div>
        <div class="mgr-ch-list" data-gid="${escapeHtml(g.id)}" style="display:flex;flex-direction:column;gap:4px">
          ${(g.channels || []).map((c) => `
            <div class="mgr-ch-row" draggable="true" data-cid="${escapeHtml(c.id)}">
              <div style="display:flex;align-items:center;gap:8px;min-width:0">
                <span class="ch-drag-handle" title="Przeciągnij, aby zmienić kolejność">${ico('i-grip')}</span>
                <span class="tnum" style="font-size:12px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap">${escapeHtml(c.name)} — ${formatFreqDisplayExact(c.freq_hz)} (${escapeHtml(c.mode).toUpperCase()})</span>
              </div>
              <button type="button" class="btn btn-icon btn-sm usr-del-ch" data-gid="${escapeHtml(g.id)}" data-cid="${escapeHtml(c.id)}">${ico('i-x')}</button>
            </div>
          `).join('')}
        </div>
      </div>
    `).join('');
    listEl.querySelectorAll('.usr-del-grp').forEach((b) => {
      b.onclick = async () => {
        await apiFetch(`/api/user/groups/${encodeURIComponent(b.dataset.gid)}`, { method: 'DELETE' });
        await loadUserGroups();
      };
    });
    listEl.querySelectorAll('.usr-del-ch').forEach((b) => {
      b.onclick = async () => {
        await apiFetch(`/api/user/groups/${encodeURIComponent(b.dataset.gid)}/channels/${encodeURIComponent(b.dataset.cid)}`, { method: 'DELETE' });
        await loadUserGroups();
      };
    });
    listEl.querySelectorAll('.mgr-ch-list').forEach((box) => {
      bindChannelDragDrop(box, box.dataset.gid, '.mgr-ch-row');
    });
  }

  function renderUserPresetPicker() {
    const el = $('usr-presets-pick-list');
    if (!el) return;
    const cat = $('usr-preset-cat-filter') ? $('usr-preset-cat-filter').value : 'all';
    const list = state.presetsCatalog.filter((p) => cat === 'all' || p.category === cat);
    if (!list.length) {
      el.innerHTML = '<div class="mode-desc">Administrator nie dodał jeszcze predefiniowanych kanałów w tej kategorii.</div>';
      return;
    }
    el.innerHTML = list.map((p) => {
      const nearBadge = p.recommended_nearest
        ? `<span class="preset-nearest-badge">★ Najbliżej odbiornika (${p.distance_km.toFixed(1)} km)</span>`
        : (p.distance_km != null ? `<span class="pill tnum">${p.distance_km.toFixed(1)} km</span>` : '');
      return `<div class="drv-item">
        <div style="display:flex;align-items:center;gap:10px;min-width:0">
          ${p.logo_url ? `<img src="${escapeHtml(p.logo_url)}" class="ch-logo" alt="" />` : ''}
          <div style="min-width:0">
            <div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap">
              <strong>${escapeHtml(p.name)}</strong> ${nearBadge}
            </div>
            <div class="tool-hint tnum">${formatFreqDisplayExact(p.freq_hz)} • ${escapeHtml(p.mode).toUpperCase()} • ${CAT_LABELS[p.category] || p.category}${p.tx_location_name ? ' • ' + escapeHtml(p.tx_location_name) : ''}</div>
          </div>
        </div>
        <button type="button" class="btn btn-sm btn-primary usr-add-preset" data-id="${escapeHtml(p.id)}">${ico('i-plus')} Dodaj</button>
      </div>`;
    }).join('');
    el.querySelectorAll('.usr-add-preset').forEach((b) => {
      b.onclick = async () => {
        const gid = $('usr-preset-target-group') ? $('usr-preset-target-group').value : '';
        if (!gid) { $('usr-grp-msg').textContent = 'Najpierw utwórz grupę kanałów powyżej.'; return; }
        const p = state.presetsCatalog.find((x) => x.id === b.dataset.id);
        if (!p) return;
        // If Broadcast DAB+ with sub-stations, add each sub-station or the multiplex!
        if (p.category === 'broadcast_dab' && p.dab_stations && p.dab_stations.length) {
          for (const sub of p.dab_stations) {
            await apiFetch(`/api/user/groups/${encodeURIComponent(gid)}/channels`, {
              method: 'POST',
              body: JSON.stringify({
                id: '', name: sub.name, freq_hz: p.freq_hz, mode: 'dab',
                logo_url: sub.logo_url || p.logo_url || '', favorite: false,
                dmr_traffic: 'auto', tone_mode: 'off', ctcss_hz: 88.5, dcs_code: 23, dcs_inverted: false,
                dab_channel: p.dab_channel, dab_sid: sub.sid || null, preset_id: p.id, notes: '', created_at: 0,
              }),
            });
          }
        } else {
          await apiFetch(`/api/user/groups/${encodeURIComponent(gid)}/channels`, {
            method: 'POST',
            body: JSON.stringify({
              id: '', name: p.name, freq_hz: p.freq_hz, mode: p.mode,
              logo_url: p.logo_url || '', favorite: false,
              dmr_traffic: p.dmr_traffic || 'auto', tone_mode: p.tone_mode || 'off',
              ctcss_hz: p.ctcss_hz || 88.5, dcs_code: p.dcs_code || 23, dcs_inverted: !!p.dcs_inverted,
              dab_channel: p.dab_channel || null, dab_sid: null, preset_id: p.id, notes: '', created_at: 0,
            }),
          });
        }
        await loadUserGroups();
        $('usr-grp-msg').textContent = `Dodano '${p.name}' do grupy.`;
      };
    });
  }
  if ($('usr-preset-cat-filter')) $('usr-preset-cat-filter').onchange = renderUserPresetPicker;

  if ($('btn-usr-create-group')) {
    $('btn-usr-create-group').onclick = async () => {
      const name = ($('usr-new-group-name').value || '').trim();
      const res = await apiFetch('/api/user/groups', { method: 'POST', body: JSON.stringify({ name }) }).then((r) => r.json());
      if (res.ok) {
        $('usr-new-group-name').value = '';
        $('usr-grp-msg').textContent = `Utworzono grupę '${res.group.name}'.`;
        await loadUserGroups();
      } else {
        $('usr-grp-msg').textContent = res.message || 'Błąd tworzenia grupy.';
      }
    };
  }

  function syncUsrCustSliderLabels() {
    if ($('usr-cust-vol') && $('usr-cust-vol-val')) $('usr-cust-vol-val').textContent = `${$('usr-cust-vol').value}%`;
    if ($('usr-cust-gain') && $('usr-cust-gain-val')) {
      const g = Number($('usr-cust-gain').value) || 0;
      $('usr-cust-gain-val').textContent = g > 0 ? `+${g} dB` : '0 dB';
    }
    if ($('usr-cust-sql') && $('usr-cust-sql-val')) {
      const s = Number($('usr-cust-sql').value);
      $('usr-cust-sql-val').textContent = s <= -118 ? 'OFF' : `${s} dB`;
      syncMobileSquelchStepper('usr-cust-sql');
    }
  }

  function updateCustomChannelFields(resetFilterToMode = false) {
    const m = $('usr-cust-mode') ? $('usr-cust-mode').value : 'fm';
    const isDigi = ['dmr', 'dstar', 'ysf', 'nxdn', 'm17', 'p25', 'tetra'].includes(m);
    const hasTone = ['fm', 'am'].includes(m);
    if ($('usr-cust-dmr-wrap')) $('usr-cust-dmr-wrap').style.display = isDigi ? '' : 'none';
    if ($('usr-cust-nxdn-wrap')) $('usr-cust-nxdn-wrap').style.display = m === 'nxdn' ? '' : 'none';
    if ($('usr-cust-p25-wrap')) $('usr-cust-p25-wrap').style.display = m === 'p25' ? '' : 'none';
    if ($('usr-cust-tone-wrap')) $('usr-cust-tone-wrap').style.display = hasTone ? '' : 'none';
    const tm = $('usr-cust-tone-mode') ? $('usr-cust-tone-mode').value : 'off';
    if ($('usr-cust-ctcss-sel')) $('usr-cust-ctcss-sel').style.display = tm === 'ctcss' ? '' : 'none';
    if ($('usr-cust-dcs-sel')) $('usr-cust-dcs-sel').style.display = tm === 'dcs' ? '' : 'none';
    if (resetFilterToMode) {
      const spec = state.modes.find((x) => x.id === m);
      if (spec) {
        if ($('usr-cust-lowcut')) $('usr-cust-lowcut').value = String(Math.round(spec.default_low_cut));
        if ($('usr-cust-highcut')) $('usr-cust-highcut').value = String(Math.round(spec.default_high_cut));
      }
    }
    syncUsrCustSliderLabels();
  }
  if ($('usr-cust-mode')) $('usr-cust-mode').onchange = () => updateCustomChannelFields(true);
  if ($('usr-cust-tone-mode')) $('usr-cust-tone-mode').onchange = () => updateCustomChannelFields(false);
  if ($('usr-cust-vol')) $('usr-cust-vol').oninput = syncUsrCustSliderLabels;
  if ($('usr-cust-gain')) $('usr-cust-gain').oninput = syncUsrCustSliderLabels;
  if ($('usr-cust-sql')) $('usr-cust-sql').oninput = syncUsrCustSliderLabels;
  if ($('btn-usr-cust-from-live')) {
    $('btn-usr-cust-from-live').onclick = () => {
      if ($('usr-cust-freq')) $('usr-cust-freq').value = formatFreqEditExact(state.tuneFreqHz);
      if ($('usr-cust-mode')) $('usr-cust-mode').value = state.mode;
      if ($('usr-cust-vol')) $('usr-cust-vol').value = String(Math.round(Number($('ctl-volume') ? $('ctl-volume').value : 0.9) * 100));
      if ($('usr-cust-gain')) $('usr-cust-gain').value = String(Math.round(Number($('ctl-audio-gain') ? $('ctl-audio-gain').value : 0)));
      if ($('usr-cust-sql')) $('usr-cust-sql').value = String(Math.round(Number($('ctl-squelch') ? $('ctl-squelch').value : -120)));
      if ($('usr-cust-lowcut')) $('usr-cust-lowcut').value = String(Math.round(state.lowCutHz));
      if ($('usr-cust-highcut')) $('usr-cust-highcut').value = String(Math.round(state.highCutHz));
      if ($('usr-cust-voice-enh')) $('usr-cust-voice-enh').checked = !!($('ctl-voice-enhance') && $('ctl-voice-enhance').checked);
      if ($('usr-cust-audio-comp')) $('usr-cust-audio-comp').checked = !!($('ctl-audio-comp') && $('ctl-audio-comp').checked);
      if ($('usr-cust-agc')) $('usr-cust-agc').checked = !!($('ctl-agc') && $('ctl-agc').checked);
      if ($('usr-cust-nr')) $('usr-cust-nr').checked = !!($('ctl-nr') && $('ctl-nr').checked);
      if ($('usr-cust-tone-mode')) $('usr-cust-tone-mode').value = state.toneMode || 'off';
      if ($('usr-cust-ctcss-sel')) $('usr-cust-ctcss-sel').value = Number(state.ctcssHz || 88.5).toFixed(1);
      if ($('usr-cust-dcs-sel')) $('usr-cust-dcs-sel').value = `${state.dcsCode || 23}:${state.dcsInverted ? 'I' : 'N'}`;
      if ($('usr-cust-nxdn-key')) $('usr-cust-nxdn-key').value = String(state.nxdnScramblerKey || 0);
      if ($('usr-cust-p25-trunk')) $('usr-cust-p25-trunk').checked = !!state.p25Trunking;
      if ($('usr-cust-p25-tg')) $('usr-cust-p25-tg').value = String(state.p25TgFilter || 0);
      applyOutputsCheckboxes('usr-cust-out-voice', 'usr-cust-out-data', 'usr-cust-out-image', defaultOutputsForMode(state.mode));
      updateCustomChannelFields(false);
      if ($('usr-cust-msg')) $('usr-cust-msg').textContent = 'Pobrano bieżące ustawienia z radia.';
    };
  }
  updateCustomChannelFields(false);

  if ($('btn-usr-cust-add')) {
    $('btn-usr-cust-add').onclick = async () => {
      const gid = $('usr-cust-group') ? $('usr-cust-group').value : '';
      if (!gid) { $('usr-cust-msg').textContent = 'Najpierw utwórz grupę kanałów powyżej.'; return; }
      const freq = parseFreqInput($('usr-cust-freq').value);
      if (!freq) { $('usr-cust-msg').textContent = 'Podaj prawidłową częstotliwość RX (np. 145.650M).'; return; }
      const modeVal = $('usr-cust-mode').value;
      const dcsParsed = parseDcsSelectValue($('usr-cust-dcs-sel') ? $('usr-cust-dcs-sel').value : '23:N');
      const lowCutVal = $('usr-cust-lowcut') ? Number($('usr-cust-lowcut').value) : NaN;
      const highCutVal = $('usr-cust-highcut') ? Number($('usr-cust-highcut').value) : NaN;
      const res = await apiFetch(`/api/user/groups/${encodeURIComponent(gid)}/channels`, {
        method: 'POST',
        body: JSON.stringify({
          id: '', name: ($('usr-cust-name').value || '').trim(), freq_hz: freq,
          mode: modeVal, logo_url: '', favorite: false,
          dmr_traffic: $('usr-cust-dmr-traffic') ? $('usr-cust-dmr-traffic').value : 'auto',
          tone_mode: $('usr-cust-tone-mode') ? $('usr-cust-tone-mode').value : 'off',
          ctcss_hz: Number($('usr-cust-ctcss-sel') && $('usr-cust-ctcss-sel').value) || 88.5,
          dcs_code: dcsParsed.code,
          dcs_inverted: dcsParsed.inverted,
          dab_channel: null, dab_sid: null, preset_id: null,
          low_cut_hz: Number.isFinite(lowCutVal) ? lowCutVal : null,
          high_cut_hz: Number.isFinite(highCutVal) ? highCutVal : null,
          volume: $('usr-cust-vol') ? Number($('usr-cust-vol').value) / 100 : null,
          audio_gain_db: $('usr-cust-gain') ? Number($('usr-cust-gain').value) : null,
          squelch_db: $('usr-cust-sql') ? Number($('usr-cust-sql').value) : null,
          voice_enhance: $('usr-cust-voice-enh') ? !!$('usr-cust-voice-enh').checked : null,
          audio_comp: $('usr-cust-audio-comp') ? !!$('usr-cust-audio-comp').checked : null,
          agc_enabled: $('usr-cust-agc') ? !!$('usr-cust-agc').checked : null,
          nr_enabled: $('usr-cust-nr') ? !!$('usr-cust-nr').checked : null,
          nxdn_scrambler_key: modeVal === 'nxdn' && $('usr-cust-nxdn-key') ? (Math.max(0, Math.min(32767, Math.floor(Number($('usr-cust-nxdn-key').value) || 0)))) : null,
          p25_trunking: modeVal === 'p25' && $('usr-cust-p25-trunk') ? !!$('usr-cust-p25-trunk').checked : null,
          p25_tg_filter: modeVal === 'p25' && $('usr-cust-p25-tg') ? (Math.max(0, Math.min(65535, Math.floor(Number($('usr-cust-p25-tg').value) || 0)))) : null,
          outputs: collectOutputs('usr-cust-out-voice', 'usr-cust-out-data', 'usr-cust-out-image'),
          notes: '', created_at: 0,
        }),
      }).then((r) => r.json());
      if (res.ok) {
        $('usr-cust-name').value = '';
        $('usr-cust-freq').value = '';
        $('usr-cust-msg').textContent = `Dodano kanał '${res.channel.name}'.`;
        await loadUserGroups();
      } else {
        $('usr-cust-msg').textContent = res.message || 'Błąd dodawania kanału.';
      }
    };
  }

  // ---- DMR Virtual Hotspot (Admin Config + User Live Last-Heard) ----
  async function loadDmrHotspotStatus() {
    try {
      const st = await apiFetch('/api/dmr-hotspot/status').then((r) => r.json());
      state.dmrHotspot = st;
      if ($('dmr-hs-enabled')) $('dmr-hs-enabled').checked = !!st.enabled;
      if ($('dmr-hs-network')) $('dmr-hs-network').value = st.network || 'brandmeister';
      if ($('dmr-hs-host')) $('dmr-hs-host').value = st.host || 'master.brandmeister.network';
      if ($('dmr-hs-port')) $('dmr-hs-port').value = String(st.port || 62031);
      if ($('dmr-hs-dmrid')) $('dmr-hs-dmrid').value = st.dmr_id || '';
      if ($('dmr-hs-callsign')) $('dmr-hs-callsign').value = st.callsign || '';
      if ($('dmr-hs-tgs')) $('dmr-hs-tgs').value = st.talkgroups_raw || '260, 2600, 2602, 26099';
      if ($('dmr-hs-pill')) {
        $('dmr-hs-pill').textContent = st.enabled ? `Aktywny (${st.network})` : 'Wyłączony';
        $('dmr-hs-pill').className = st.enabled ? 'ind on' : 'ind';
      }
      if ($('btn-dmr-hs-quick')) $('btn-dmr-hs-quick').classList.toggle('hidden', !st.enabled);
    } catch (_) { }
  }
  if ($('btn-dmr-hs-save')) {
    $('btn-dmr-hs-save').onclick = async () => {
      const res = await apiFetch('/api/admin/dmr-hotspot', {
        method: 'POST',
        body: JSON.stringify({
          enabled: $('dmr-hs-enabled').checked,
          network: $('dmr-hs-network').value,
          host: $('dmr-hs-host').value.trim(),
          port: Number($('dmr-hs-port').value) || 62031,
          dmr_id: $('dmr-hs-dmrid').value.trim(),
          callsign: $('dmr-hs-callsign').value.trim(),
          password: $('dmr-hs-pass').value || null,
          talkgroups: $('dmr-hs-tgs').value.trim(),
        }),
      }).then((r) => r.json());
      $('dmr-hs-msg').textContent = res.message || '';
      if ($('dmr-hs-pass')) $('dmr-hs-pass').value = '';
      await loadDmrHotspotStatus();
    };
  }
  async function refreshDmrLastHeard() {
    const el = $('dmr-hs-lh-list');
    if (!el) return;
    el.innerHTML = '<div class="mode-desc">Pobieranie aktywności BrandMeister...</div>';
    try {
      const res = await apiFetch('/api/dmr-hotspot/lastheard').then((r) => r.json());
      if (!res.items || !res.items.length) {
        el.innerHTML = `<div class="mode-desc">${escapeHtml(res.message || 'Brak bieżącej aktywności (lub brak dostępu do internetu).')}</div>`;
        return;
      }
      el.innerHTML = res.items.map((it) => `
        <div style="display:flex;justify-content:space-between;padding:4px 6px;background:#121419;border-radius:6px">
          <span><strong>${escapeHtml(it.SourceCall || it.SourceID || '?')}</strong> → TG <strong>${escapeHtml(it.DestinationID || '?')}</strong></span>
          <span class="tnum" style="color:#9ba1ae">${escapeHtml(it.DestinationName || '')}</span>
        </div>
      `).join('');
    } catch (_) { el.innerHTML = '<div class="mode-desc">Błąd połączenia z BrandMeister API.</div>'; }
  }
  if ($('btn-dmr-hs-quick')) {
    $('btn-dmr-hs-quick').onclick = () => {
      const box = $('dmr-hs-inline-box');
      if (!box) return;
      const hidden = box.classList.toggle('hidden');
      if (!hidden) refreshDmrLastHeard();
    };
  }
  if ($('btn-dmr-hs-refresh')) $('btn-dmr-hs-refresh').onclick = refreshDmrLastHeard;

  // ---- Admin Management: Minimalist Circular Progress & Server Restart Update Screen ----
  const SYS_UPD_CIRC = 2 * Math.PI * 76; // 477.522
  const sysUpdState = {
    active: false,
    pollTimer: null,
    animTimer: null,
    displayPct: 0,
    targetPct: 0,
    ceilingPct: 16,
    restarting: false,
    sawDisconnect: false,
    restartStartedAt: 0,
    initialBootId: null,
    initialVersion: '',
    targetVersion: '',
    done: false,
    error: false,
  };

  function stageCeilingFor(stage, pct) {
    switch (stage) {
      case 'init': return Math.max(pct, 17);
      case 'dpkg_check': return Math.max(pct, 31);
      case 'apt_update': return Math.max(pct, 47);
      case 'apt_download': return Math.max(pct, 59);
      case 'apt_install': return Math.max(pct, 87);
      case 'restarting': return Math.max(pct, 98);
      case 'done': return 100;
      default: return Math.max(pct, 95);
    }
  }

  function paintSysUpdateRing(pctFloat) {
    const clamped = Math.max(0, Math.min(100, pctFloat));
    const rounded = Math.round(clamped);
    const arc = $('sys-upd-ring-arc');
    if (arc) {
      arc.style.strokeDashoffset = (SYS_UPD_CIRC * (1 - clamped / 100)).toFixed(2);
      arc.classList.toggle('is-done', !!sysUpdState.done);
      arc.classList.toggle('is-error', !!sysUpdState.error);
    }
    const pctEl = $('sys-upd-pct');
    if (pctEl) {
      pctEl.textContent = `${rounded}%`;
      pctEl.classList.toggle('is-done', !!sysUpdState.done);
      pctEl.classList.toggle('is-error', !!sysUpdState.error);
    }
    if ($('sys-upd-bar-track')) $('sys-upd-bar-track').setAttribute('aria-valuenow', String(rounded));
  }

  function startSysUpdateAnimator() {
    if (sysUpdState.animTimer) clearInterval(sysUpdState.animTimer);
    sysUpdState.animTimer = setInterval(() => {
      if (sysUpdState.error) return;
      if (sysUpdState.done) {
        if (sysUpdState.displayPct < 100) {
          sysUpdState.displayPct = Math.min(100, sysUpdState.displayPct + Math.max(1.8, (100 - sysUpdState.displayPct) * 0.25));
          paintSysUpdateRing(sysUpdState.displayPct);
        } else {
          clearInterval(sysUpdState.animTimer);
          sysUpdState.animTimer = null;
        }
        return;
      }
      if (!sysUpdState.active) return;

      if (sysUpdState.displayPct < sysUpdState.targetPct) {
        // Glide quickly & smoothly toward the real reported milestone
        const step = Math.max(0.65, (sysUpdState.targetPct - sysUpdState.displayPct) * 0.16);
        sysUpdState.displayPct = Math.min(sysUpdState.targetPct, sysUpdState.displayPct + step);
      } else if (sysUpdState.displayPct < sysUpdState.ceilingPct) {
        // Gentle asymptotic creep toward next milestone ceiling so progress stays alive & fluid
        const rem = sysUpdState.ceilingPct - sysUpdState.displayPct;
        sysUpdState.displayPct = Math.min(sysUpdState.ceilingPct, sysUpdState.displayPct + Math.max(0.08, rem * 0.018));
      }
      paintSysUpdateRing(sysUpdState.displayPct);
    }, 100);
  }

  function renderSysUpdateModal({ percent, stage, title, subtitle, done, error, targetVer }) {
    if (targetVer) sysUpdState.targetVersion = targetVer;
    if (typeof done === 'boolean') sysUpdState.done = done;
    if (typeof error === 'boolean') sysUpdState.error = error;

    if (typeof percent === 'number') {
      sysUpdState.targetPct = Math.max(sysUpdState.targetPct, Math.min(100, percent));
      sysUpdState.ceilingPct = Math.max(sysUpdState.ceilingPct, stageCeilingFor(stage, sysUpdState.targetPct));
    }
    if (done) {
      sysUpdState.targetPct = 100;
      sysUpdState.ceilingPct = 100;
    }

    if ($('sys-upd-stage-title') && title) $('sys-upd-stage-title').textContent = title;
    if ($('sys-upd-stage-sub') && subtitle !== undefined) $('sys-upd-stage-sub').textContent = subtitle;

    if ($('sys-upd-footer-ver')) {
      const verShow = sysUpdState.done && sysUpdState.targetVersion
        ? `V${sysUpdState.targetVersion}`
        : (sysUpdState.initialVersion ? `V${sysUpdState.initialVersion}` : 'V0.3.0');
      $('sys-upd-footer-ver').innerHTML = `RadioServer ${escapeHtml(verShow)} - by Mandarin<sup>&copy;</sup> <span class="rs-copy-year">${currentCopyrightYear()}</span>`;
    }

    const showActions = !!(sysUpdState.error || (sysUpdState.done && !sysUpdState.restarting));
    if ($('sys-upd-actions')) $('sys-upd-actions').classList.toggle('hidden', !showActions);
    if ($('btn-sys-upd-close')) $('btn-sys-upd-close').classList.toggle('hidden', !showActions);
    if ($('btn-sys-upd-reload')) $('btn-sys-upd-reload').classList.toggle('hidden', !sysUpdState.done && !sysUpdState.error);

    paintSysUpdateRing(sysUpdState.displayPct);
  }

  function stopSysUpdatePolling() {
    if (sysUpdState.pollTimer) {
      clearTimeout(sysUpdState.pollTimer);
      sysUpdState.pollTimer = null;
    }
    sysUpdState.active = false;
  }

  function finishSysUpdateSuccess(newVer, customMsg) {
    stopSysUpdatePolling();
    const verLabel = newVer ? `v${newVer}` : (sysUpdState.targetVersion ? `v${sysUpdState.targetVersion}` : '');
    renderSysUpdateModal({
      percent: 100,
      stage: 'done',
      title: 'Aktualizacja zakończona',
      subtitle: customMsg || (verLabel ? `Uruchomiono wersję ${verLabel}. Odświeżanie…` : 'Odświeżanie…'),
      done: true,
      error: false,
      targetVer: newVer || sysUpdState.targetVersion,
    });
    if ($('btn-upd-apply')) $('btn-upd-apply').disabled = false;
    if (!customMsg) {
      setTimeout(() => {
        window.location.reload();
      }, 1700);
    }
  }

  async function fetchWithTimeout(url, opts = {}, timeoutMs = 3500) {
    const ctrl = new AbortController();
    const t = setTimeout(() => ctrl.abort(), timeoutMs);
    try {
      return await fetch(url, { ...opts, signal: ctrl.signal, cache: 'no-store' });
    } finally {
      clearTimeout(t);
    }
  }

  async function pollSysUpdateReconnect() {
    if (!sysUpdState.active) return;
    const elapsedS = Math.max(1, Math.round((Date.now() - sysUpdState.restartStartedAt) / 1000));
    renderSysUpdateModal({
      percent: Math.min(96, 88 + Math.floor(elapsedS * 0.5)),
      stage: 'restarting',
      title: 'Restartowanie serwera…',
      subtitle: 'Proszę nie wyłączać serwera.',
    });

    try {
      const resp = await fetchWithTimeout('/api/version', { headers: { Accept: 'application/json' } }, 2500);
      if (resp.ok) {
        const v = await resp.json();
        const bootChanged = v.boot_id && sysUpdState.initialBootId && Number(v.boot_id) !== Number(sysUpdState.initialBootId);
        const verChanged = v.version && sysUpdState.initialVersion && v.version !== sysUpdState.initialVersion;
        const freshUptime = typeof v.uptime_s === 'number' && v.uptime_s < 45 && elapsedS >= 3;
        if (bootChanged || verChanged || (sysUpdState.sawDisconnect && v.ok) || freshUptime) {
          finishSysUpdateSuccess(v.version);
          return;
        }
      } else if (resp.status >= 500) {
        sysUpdState.sawDisconnect = true;
      }
    } catch (_) {
      sysUpdState.sawDisconnect = true;
    }

    if (elapsedS > 120) {
      stopSysUpdatePolling();
      renderSysUpdateModal({
        percent: 95,
        stage: 'restarting',
        title: 'Serwer nadal się uruchamia',
        subtitle: 'Przekroczono czas oczekiwania — kliknij „Odśwież teraz” za chwilę.',
        done: false,
        error: true,
      });
      if ($('btn-upd-apply')) $('btn-upd-apply').disabled = false;
      return;
    }

    sysUpdState.pollTimer = setTimeout(pollSysUpdateReconnect, 1100);
  }

  function enterSysUpdateRestartPhase() {
    if (!sysUpdState.restarting) {
      sysUpdState.restarting = true;
      sysUpdState.restartStartedAt = Date.now();
    }
    renderSysUpdateModal({
      percent: 88,
      stage: 'restarting',
      title: 'Restartowanie serwera…',
      subtitle: 'Proszę nie wyłączać serwera.',
    });
    sysUpdState.pollTimer = setTimeout(pollSysUpdateReconnect, 1100);
  }

  async function pollSysUpdateStatus() {
    if (!sysUpdState.active) return;
    try {
      const headers = {};
      if (state.authToken) headers['Authorization'] = `Bearer ${state.authToken}`;
      const resp = await fetchWithTimeout('/api/update/status', { headers }, 3500);
      if (resp.status === 502 || resp.status === 503 || resp.status === 504) {
        sysUpdState.sawDisconnect = true;
        enterSysUpdateRestartPhase();
        return;
      }
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const st = await resp.json();

      const bootChanged = st.boot_id && sysUpdState.initialBootId && Number(st.boot_id) !== Number(sysUpdState.initialBootId);
      const verChanged = st.current_version && sysUpdState.initialVersion && st.current_version !== sysUpdState.initialVersion;
      if (bootChanged || verChanged) {
        finishSysUpdateSuccess(st.current_version);
        return;
      }

      if (st.state === 'error') {
        stopSysUpdatePolling();
        const isAdmin = !!(state.user && state.user.role === 'admin');
        if (!isAdmin) {
          if (sysUpdState.animTimer) { clearInterval(sysUpdState.animTimer); sysUpdState.animTimer = null; }
          if ($('sys-update-modal')) $('sys-update-modal').classList.add('hidden');
          return;
        }
        renderSysUpdateModal({
          percent: Number(st.percent || 5),
          stage: 'error',
          title: 'Błąd aktualizacji',
          subtitle: st.message || 'Nie udało się ukończyć aktualizacji. Spróbuj ponownie.',
          done: false,
          error: true,
          targetVer: st.target_version,
        });
        if ($('btn-upd-apply')) $('btn-upd-apply').disabled = false;
        return;
      }

      if (st.state === 'restarting' || st.stage === 'restarting') {
        enterSysUpdateRestartPhase();
        return;
      }

      if (st.state === 'done') {
        finishSysUpdateSuccess(st.target_version || st.current_version, st.message || 'System jest już w najnowszej wersji.');
        return;
      }

      renderSysUpdateModal({
        percent: Number(st.percent || 5),
        stage: st.stage || 'init',
        title: 'Aktualizowanie systemu',
        subtitle: 'Proszę nie wyłączać serwera.',
        targetVer: st.target_version,
      });
    } catch (_) {
      sysUpdState.sawDisconnect = true;
      enterSysUpdateRestartPhase();
      return;
    }

    sysUpdState.pollTimer = setTimeout(pollSysUpdateStatus, 850);
  }

  function handleGlobalSystemUpdateEvent(upd) {
    if (!upd || !upd.state) return;
    if (upd.state === 'idle') return;

    if (upd.state === 'error') {
      if (!sysUpdState.active) return;
      stopSysUpdatePolling();
      const isAdmin = !!(state.user && state.user.role === 'admin');
      if (!isAdmin) {
        if (sysUpdState.animTimer) { clearInterval(sysUpdState.animTimer); sysUpdState.animTimer = null; }
        if ($('sys-update-modal')) $('sys-update-modal').classList.add('hidden');
        return;
      }
      renderSysUpdateModal({
        percent: Number(upd.percent || 5),
        stage: 'error',
        title: 'Błąd aktualizacji',
        subtitle: upd.message || 'Nie udało się ukończyć aktualizacji.',
        done: false,
        error: true,
        targetVer: upd.target_version,
      });
      if ($('btn-upd-apply')) $('btn-upd-apply').disabled = false;
      return;
    }

    // Open full-screen update overlay for ANY logged-in user (PC & phone!) when update starts
    if (!sysUpdState.active && (upd.state === 'running' || upd.state === 'restarting')) {
      stopSysUpdatePolling();
      if (sysUpdState.animTimer) { clearInterval(sysUpdState.animTimer); sysUpdState.animTimer = null; }
      sysUpdState.active = true;
      const startPct = Math.max(2, Number(upd.percent || 5));
      sysUpdState.displayPct = Math.max(1, startPct - 2);
      sysUpdState.targetPct = startPct;
      sysUpdState.ceilingPct = stageCeilingFor(upd.stage || 'init', startPct);
      sysUpdState.restarting = upd.state === 'restarting';
      sysUpdState.sawDisconnect = false;
      sysUpdState.restartStartedAt = upd.state === 'restarting' ? Date.now() : 0;
      sysUpdState.initialBootId = upd.boot_id || null;
      sysUpdState.initialVersion = upd.current_version || ($('upd-cur-ver')?.textContent || '').replace(/^v/i, '');
      sysUpdState.targetVersion = upd.target_version || '';
      sysUpdState.done = false;
      sysUpdState.error = false;

      if ($('sys-update-modal')) $('sys-update-modal').classList.remove('hidden');
      renderSysUpdateModal({
        percent: startPct,
        stage: upd.stage || 'init',
        title: upd.state === 'restarting' ? 'Restartowanie serwera…' : 'Aktualizowanie systemu',
        subtitle: 'Proszę nie wyłączać serwera.',
        done: false,
        error: false,
        targetVer: upd.target_version,
      });
      startSysUpdateAnimator();
      if (upd.state === 'restarting') {
        enterSysUpdateRestartPhase();
      } else {
        sysUpdState.pollTimer = setTimeout(pollSysUpdateStatus, 900);
      }
      return;
    }

    if (sysUpdState.active) {
      if (upd.state === 'restarting' || upd.stage === 'restarting') {
        enterSysUpdateRestartPhase();
      } else if (upd.state === 'done') {
        finishSysUpdateSuccess(upd.target_version || upd.current_version, upd.message);
      } else if (upd.state === 'running') {
        renderSysUpdateModal({
          percent: Number(upd.percent || sysUpdState.targetPct),
          stage: upd.stage || 'init',
          title: 'Aktualizowanie systemu',
          subtitle: 'Proszę nie wyłączać serwera.',
          targetVer: upd.target_version,
        });
      }
    }
  }

  async function startSystemUpdateFlow(targetVerHint) {
    stopSysUpdatePolling();
    if (sysUpdState.animTimer) { clearInterval(sysUpdState.animTimer); sysUpdState.animTimer = null; }
    sysUpdState.active = true;
    sysUpdState.displayPct = 1;
    sysUpdState.targetPct = 4;
    sysUpdState.ceilingPct = 16;
    sysUpdState.restarting = false;
    sysUpdState.sawDisconnect = false;
    sysUpdState.restartStartedAt = 0;
    sysUpdState.initialBootId = null;
    sysUpdState.initialVersion = ($('upd-cur-ver')?.textContent || '').replace(/^v/i, '');
    sysUpdState.targetVersion = targetVerHint || '';
    sysUpdState.done = false;
    sysUpdState.error = false;

    if ($('sys-update-modal')) $('sys-update-modal').classList.remove('hidden');
    renderSysUpdateModal({
      percent: 4,
      stage: 'init',
      title: 'Aktualizowanie systemu',
      subtitle: 'Proszę nie wyłączać serwera.',
      done: false,
      error: false,
      targetVer: targetVerHint,
    });
    startSysUpdateAnimator();

    try {
      const vResp = await fetchWithTimeout('/api/version', { headers: { Accept: 'application/json' } }, 3000);
      if (vResp.ok) {
        const v = await vResp.json();
        sysUpdState.initialBootId = v.boot_id || null;
        if (v.version) sysUpdState.initialVersion = v.version;
      }
    } catch (_) { }

    try {
      const res = await apiFetch('/api/admin/update/apply', { method: 'POST' }).then((r) => r.json());
      if (res.boot_id && !sysUpdState.initialBootId) sysUpdState.initialBootId = res.boot_id;
      if (res.current_version) sysUpdState.initialVersion = res.current_version;

      if (!res.ok) {
        stopSysUpdatePolling();
        renderSysUpdateModal({
          percent: 6,
          stage: 'error',
          title: 'Błąd aktualizacji',
          subtitle: res.message || 'Nie udało się uruchomić aktualizacji.',
          done: false,
          error: true,
        });
        if ($('btn-upd-apply')) $('btn-upd-apply').disabled = false;
        return;
      }

      renderSysUpdateModal({
        percent: 10,
        stage: 'init',
        title: 'Aktualizowanie systemu',
        subtitle: 'Proszę nie wyłączać serwera.',
      });
      sysUpdState.pollTimer = setTimeout(pollSysUpdateStatus, 850);
    } catch (_) {
      sysUpdState.sawDisconnect = true;
      enterSysUpdateRestartPhase();
    }
  }

  if ($('btn-sys-upd-close')) {
    $('btn-sys-upd-close').onclick = () => {
      stopSysUpdatePolling();
      if (sysUpdState.animTimer) { clearInterval(sysUpdState.animTimer); sysUpdState.animTimer = null; }
      if ($('sys-update-modal')) $('sys-update-modal').classList.add('hidden');
      if ($('btn-upd-apply')) $('btn-upd-apply').disabled = false;
    };
  }
  if ($('btn-sys-upd-reload')) {
    $('btn-sys-upd-reload').onclick = () => window.location.reload();
  }

  if ($('btn-upd-check')) {
    $('btn-upd-check').onclick = async () => {
      $('upd-status-title').textContent = 'Sprawdzanie GitHub Releases...';
      try {
        const res = await apiFetch('/api/admin/update/check').then((r) => r.json());
        if ($('upd-cur-ver') && res.current_version) $('upd-cur-ver').textContent = `v${res.current_version}`;
        if (res.ok && res.update_available) {
          $('upd-status-title').textContent = `Dostępna nowa wersja: v${res.latest_version}!`;
          $('upd-status-desc').textContent = `Zainstalowana: v${res.current_version} • Najnowsza: v${res.latest_version}`;
          if ($('btn-upd-apply')) {
            $('btn-upd-apply').classList.remove('hidden');
            $('btn-upd-apply').textContent = res.can_auto_update ? 'Zainstaluj aktualizację (APT)' : 'Otwórz GitHub Releases';
            $('btn-upd-apply').dataset.url = res.release_url || '';
            $('btn-upd-apply').dataset.apt = res.can_auto_update ? '1' : '0';
            $('btn-upd-apply').dataset.latest = res.latest_version || '';
          }
        } else if (res.ok) {
          $('upd-status-title').textContent = `Masz najnowszą wersję (v${res.current_version})`;
          $('upd-status-desc').textContent = 'RadioServer jest aktualny.';
          if ($('btn-upd-apply')) $('btn-upd-apply').classList.add('hidden');
        } else {
          $('upd-status-title').textContent = 'Nie udało się sprawdzić aktualizacji';
          $('upd-status-desc').textContent = res.message || '';
        }
      } catch (e) { $('upd-status-title').textContent = 'Błąd sprawdzania aktualizacji: ' + e; }
    };
  }
  if ($('btn-upd-apply')) {
    $('btn-upd-apply').onclick = async () => {
      if ($('btn-upd-apply').dataset.apt !== '1') {
        window.open($('btn-upd-apply').dataset.url || 'https://github.com/bartikele/MandarinRADIO/releases', '_blank');
        return;
      }
      $('btn-upd-apply').disabled = true;
      await startSystemUpdateFlow($('btn-upd-apply').dataset.latest || '');
    };
  }
  if ($('adm-rec-enabled')) {
    $('adm-rec-enabled').onchange = async (e) => {
      const res = await apiFetch('/api/admin/recording/toggle', {
        method: 'POST',
        body: JSON.stringify({ enabled: e.target.checked }),
      }).then((r) => r.json());
      if ($('adm-rec-msg')) $('adm-rec-msg').textContent = res.message || '';
      if ($('adm-rec-pill')) {
        $('adm-rec-pill').textContent = e.target.checked ? 'Włączone' : 'Wyłączone';
        $('adm-rec-pill').className = e.target.checked ? 'ind on' : 'ind';
      }
      if (state.config) state.config.recording_enabled = e.target.checked;
      loadRecordingsData();
    };
  }

  // ---- Background Scheduled Recording (max 3 ch, 24h window) & Replay Timeline ----
  function toLocalDatetimeValue(dateObj) {
    const pad = (n) => String(n).padStart(2, '0');
    return `${dateObj.getFullYear()}-${pad(dateObj.getMonth() + 1)}-${pad(dateObj.getDate())}T${pad(dateObj.getHours())}:${pad(dateObj.getMinutes())}`;
  }

  function toLocalDateStr(dateObj) {
    const pad = (n) => String(n).padStart(2, '0');
    return `${dateObj.getFullYear()}-${pad(dateObj.getMonth() + 1)}-${pad(dateObj.getDate())}`;
  }

  function toLocalTimeStr(dateObj) {
    const pad = (n) => String(n).padStart(2, '0');
    return `${pad(dateObj.getHours())}:${pad(dateObj.getMinutes())}`;
  }

  function formatRecDurationLabel(diffMs) {
    if (!Number.isFinite(diffMs) || diffMs <= 0) return 'Nieprawidłowy zakres';
    const totalMin = Math.round(diffMs / 60000);
    const h = Math.floor(totalMin / 60);
    const m = totalMin % 60;
    if (h > 24 || (h === 24 && m > 0)) return `Za długi (${h}h ${m}m — maks. 24h)`;
    if (h > 0 && m > 0) return `Czas: ${h} godz. ${m} min`;
    if (h > 0) return `Czas: ${h} godz.`;
    return `Czas: ${m} min`;
  }

  function setRecTimePickerDates(prefix, startDate, endDate) {
    const sd = $(`${prefix}-start-date`);
    const st = $(`${prefix}-start-time`);
    const ed = $(`${prefix}-end-date`);
    const et = $(`${prefix}-end-time`);
    if (sd) sd.value = toLocalDateStr(startDate);
    if (st) st.value = toLocalTimeStr(startDate);
    if (ed) ed.value = toLocalDateStr(endDate);
    if (et) et.value = toLocalTimeStr(endDate);
    syncRecTimePicker(prefix);
  }

  function syncRecTimePicker(prefix) {
    const sd = $(`${prefix}-start-date`);
    const st = $(`${prefix}-start-time`);
    const ed = $(`${prefix}-end-date`);
    const et = $(`${prefix}-end-time`);
    const hidS = $(`${prefix}-start`);
    const hidE = $(`${prefix}-end`);
    if (!sd || !st || !ed || !et || !hidS || !hidE) return;
    hidS.value = (sd.value && st.value) ? `${sd.value}T${st.value}` : '';
    hidE.value = (ed.value && et.value) ? `${ed.value}T${et.value}` : '';

    const sMs = Date.parse(hidS.value);
    const eMs = Date.parse(hidE.value);
    const diffMs = (sMs && eMs) ? (eMs - sMs) : 0;
    const durPill = $(`${prefix}-dur-pill`);
    if (durPill) {
      durPill.textContent = formatRecDurationLabel(diffMs);
      const invalid = !diffMs || diffMs <= 0 || diffMs > 24 * 3600 * 1000;
      durPill.style.color = invalid ? '#ff8a80' : '';
    }

    const todayStr = toLocalDateStr(new Date());
    const tom = new Date();
    tom.setDate(tom.getDate() + 1);
    const tomStr = toLocalDateStr(tom);
    document.querySelectorAll(`.rec-day-btn[data-tp="${prefix}"]`).forEach((b) => {
      const targetStr = b.dataset.day === '1' ? tomStr : todayStr;
      const curVal = b.dataset.side === 'start' ? sd.value : ed.value;
      b.classList.toggle('active', curVal === targetStr);
    });
    const diffMin = Math.round(diffMs / 60000);
    document.querySelectorAll(`.rec-dur-chip[data-tp="${prefix}"][data-mins]`).forEach((c) => {
      c.classList.toggle('active', Number(c.dataset.mins) === diffMin);
    });
  }

  function wireRecTimePicker(prefix) {
    for (const id of [`${prefix}-start-date`, `${prefix}-start-time`, `${prefix}-end-date`, `${prefix}-end-time`]) {
      if ($(id)) {
        $(id).onchange = () => syncRecTimePicker(prefix);
        $(id).oninput = () => syncRecTimePicker(prefix);
      }
    }
    if ($(`btn-${prefix}-start-now`)) {
      $(`btn-${prefix}-start-now`).onclick = () => {
        const curS = Date.parse($(`${prefix}-start`).value);
        const curE = Date.parse($(`${prefix}-end`).value);
        const keepMs = (curS && curE && curE > curS && curE - curS <= 24 * 3600 * 1000)
          ? (curE - curS)
          : 2 * 3600 * 1000;
        const now = new Date();
        setRecTimePickerDates(prefix, now, new Date(now.getTime() + keepMs));
      };
    }
    document.querySelectorAll(`.rec-day-btn[data-tp="${prefix}"]`).forEach((b) => {
      b.onclick = () => {
        const d = new Date();
        if (b.dataset.day === '1') d.setDate(d.getDate() + 1);
        const inp = $(`${prefix}-${b.dataset.side}-date`);
        if (inp) inp.value = toLocalDateStr(d);
        syncRecTimePicker(prefix);
      };
    });
    document.querySelectorAll(`.rec-dur-chip[data-tp="${prefix}"]`).forEach((chip) => {
      chip.onclick = () => {
        if (chip.dataset.preset === 'night') {
          const s = new Date();
          s.setHours(22, 0, 0, 0);
          if (s.getTime() < Date.now() - 60000) s.setDate(s.getDate() + 1);
          const e = new Date(s.getTime() + 8 * 3600 * 1000);
          setRecTimePickerDates(prefix, s, e);
          return;
        }
        const mins = Number(chip.dataset.mins || 60);
        const curS = Date.parse($(`${prefix}-start`).value);
        const startD = (curS && curS >= Date.now() - 120000) ? new Date(curS) : new Date();
        setRecTimePickerDates(prefix, startD, new Date(startD.getTime() + mins * 60 * 1000));
      };
    });
  }

  function readRecSquelchPayload(prefix) {
    const modeSel = $(`${prefix}-sq-mode`);
    const val = modeSel ? modeSel.value : 'auto:4.5';
    if (val === 'beta_autocut') {
      return { auto_squelch: true, snr_threshold_db: 4.5, squelch_db: -88.0, smart_autocut_beta: true };
    }
    if (val === 'manual') {
      const db = Number($(`${prefix}-sq-db`) ? $(`${prefix}-sq-db`).value : -88);
      return { auto_squelch: false, snr_threshold_db: 4.5, squelch_db: db, smart_autocut_beta: false };
    }
    const snrInp = $(`${prefix}-sq-snr`);
    const snrFromInp = snrInp ? Number(snrInp.value) : NaN;
    const snr = Number.isFinite(snrFromInp) ? snrFromInp : Number(val.split(':')[1] || 4.5);
    return { auto_squelch: true, snr_threshold_db: snr, squelch_db: -88.0, smart_autocut_beta: false };
  }

  function updateRecSquelchUi(prefix, isWfm) {
    const modeRow = $(`${prefix}-sq-mode-row`) || $(`${prefix}-sq-row`);
    const snrMobRow = $(`${prefix}-sq-snr-mob-row`);
    const manRow = $(`${prefix}-sq-manual-row`);
    const autocutNote = $(`${prefix}-autocut-note`);
    const modeSel = $(`${prefix}-sq-mode`);
    if (modeRow) modeRow.classList.toggle('hidden', !!isWfm);
    const val = modeSel ? modeSel.value : 'auto:4.5';
    const isManual = !isWfm && val === 'manual';
    const isBetaAutocut = !isWfm && val === 'beta_autocut';
    if (snrMobRow) snrMobRow.classList.toggle('hidden', !!isWfm || isManual || isBetaAutocut);
    if (manRow) manRow.classList.toggle('hidden', !isManual);
    if (autocutNote) autocutNote.classList.toggle('hidden', !isBetaAutocut);
    const rng = $(`${prefix}-sq-db`);
    const lbl = $(`${prefix}-sq-db-val`);
    if (rng && lbl) lbl.textContent = `${rng.value} dBFS`;
    const snrRng = $(`${prefix}-sq-snr`);
    const snrLbl = $(`${prefix}-sq-snr-val`);
    if (snrRng && snrLbl) snrLbl.textContent = `+${Number(snrRng.value).toFixed(1)} dB`;
    syncMobileSquelchStepper(`${prefix}-sq-db`);
    syncMobileSquelchStepper(`${prefix}-sq-snr`);
  }

  wireRecTimePicker('rec');
  wireRecTimePicker('qrec');
  if ($('rec-mode')) $('rec-mode').onchange = () => updateRecSquelchUi('rec', $('rec-mode').value === 'wfm');
  if ($('rec-sq-mode')) $('rec-sq-mode').onchange = () => {
    const v = $('rec-sq-mode').value || '';
    if (v.startsWith('auto:') && $('rec-sq-snr')) $('rec-sq-snr').value = v.split(':')[1] || '4.5';
    updateRecSquelchUi('rec', $('rec-mode') && $('rec-mode').value === 'wfm');
  };
  if ($('rec-sq-snr')) $('rec-sq-snr').oninput = () => updateRecSquelchUi('rec', $('rec-mode') && $('rec-mode').value === 'wfm');
  if ($('rec-sq-db')) $('rec-sq-db').oninput = () => updateRecSquelchUi('rec', $('rec-mode') && $('rec-mode').value === 'wfm');
  if ($('qrec-sq-mode')) $('qrec-sq-mode').onchange = () => {
    const v = $('qrec-sq-mode').value || '';
    if (v.startsWith('auto:') && $('qrec-sq-snr')) $('qrec-sq-snr').value = v.split(':')[1] || '4.5';
    updateRecSquelchUi('qrec', !!(quickRecChannel && quickRecChannel.mode === 'wfm'));
  };
  if ($('qrec-sq-snr')) $('qrec-sq-snr').oninput = () => updateRecSquelchUi('qrec', !!(quickRecChannel && quickRecChannel.mode === 'wfm'));
  if ($('qrec-sq-db')) $('qrec-sq-db').oninput = () => updateRecSquelchUi('qrec', !!(quickRecChannel && quickRecChannel.mode === 'wfm'));

  function initDefaultRecordingWindow() {
    if (!$('rec-start') || !$('rec-end')) return;
    if (!$('rec-start').value) {
      const now = new Date();
      const end = new Date(now.getTime() + 2 * 3600 * 1000);
      setRecTimePickerDates('rec', now, end);
    } else {
      syncRecTimePicker('rec');
    }
    updateRecSquelchUi('rec', $('rec-mode') && $('rec-mode').value === 'wfm');
    populateRecChannelPicker();
  }

  function populateRecChannelPicker() {
    const sel = $('rec-pick-my-ch');
    if (!sel) return;
    const all = [];
    for (const g of (state.userGroups || [])) {
      for (const c of (g.channels || [])) all.push({ ...c, _g: g.name });
    }
    sel.innerHTML = '<option value="">— Wpisz ręcznie poniżej —</option>' + all.map((c) =>
      `<option value="${escapeHtml(c.id)}">[${escapeHtml(c._g)}] ${escapeHtml(c.name)} (${formatFreqDisplayExact(c.freq_hz)})</option>`
    ).join('');
    sel.onchange = () => {
      const ch = all.find((x) => x.id === sel.value);
      if (!ch) return;
      $('rec-ch-name').value = ch.name;
      $('rec-freq').value = formatFreqEditExact(ch.freq_hz);
      if ($('rec-mode').querySelector(`option[value="${ch.mode}"]`)) $('rec-mode').value = ch.mode;
      updateRecSquelchUi('rec', $('rec-mode').value === 'wfm');
    };
  }

  async function loadRecordingsData() {
    try {
      const data = await apiFetch('/api/recordings').then((r) => r.json());
      state.recordingsData = data;
      const usedH = ((data.quota_used_secs || 0) / 3600).toFixed(2);
      const limH = ((data.quota_limit_secs || 108000) / 3600).toFixed(0);
      if ($('replay-quota-pill')) $('replay-quota-pill').textContent = `Limit: ${usedH} / ${limH} h • ${data.retention_days || 7} dni`;
      if ($('rec-sched-quota-pill')) $('rec-sched-quota-pill').textContent = `${usedH} / ${limH} h • maks. ${data.max_channels || 3} kanały`;
      if ($('replay-active-pill')) {
        $('replay-active-pill').textContent = data.active_recording_channel ? `Nagrywa: ${data.active_recording_channel}` : 'Bezczynny';
        $('replay-active-pill').className = data.active_recording_channel ? 'ind on' : 'ind';
      }
      if ($('replay-disabled-banner')) $('replay-disabled-banner').classList.toggle('hidden', !!data.enabled);
      if ($('rec-disabled-notice')) $('rec-disabled-notice').classList.toggle('hidden', !!data.enabled);
      if ($('unifi-nav-recording')) $('unifi-nav-recording').classList.toggle('hidden', !data.enabled && !(state.user && state.user.role === 'admin'));

      renderRecordingSchedules(data.schedules || []);
      renderReplayView(data.recordings || []);
      renderUserChannelsCard();
    } catch (_) { }
  }

  // ---- Quick Recording Modal (from Channel List) & Recording Paused Modal (on Frequency Change) ----
  let quickRecChannel = null;
  let quickRecExistingId = null;
  let lastPausedModalTs = 0;
  let pausedReturnSched = null;

  function openQuickRecModal(ch) {
    quickRecChannel = ch;
    const modal = $('quick-rec-modal');
    if (!modal) return;
    const scheds = (state.recordingsData && state.recordingsData.schedules) || [];
    const existing = findScheduleForChannel(ch);
    const hasContinuousOther = scheds.some((s) => s.continuous_fm && (!existing || s.id !== existing.id));
    const isFm = ch.mode === 'wfm';

    $('qrec-ch-name').textContent = ch.name;
    $('qrec-ch-meta').textContent = `${formatFreqDisplayExact(ch.freq_hz)} • ${String(ch.mode).toUpperCase()}`;
    $('qrec-type-note').textContent = isFm
      ? 'Broadcast FM (WFM): nagrywanie ciągłe z możliwością cofania w Replay. Wymaga wyłączności (nie można nagrywać innych kanałów równocześnie).'
      : 'Nagrywanie wyzwalane sygnałem (VOX/nośna): do 3 kanałów na raz, pierwszy nadający nagrywa się bez przerywania.';

    const exBox = $('qrec-existing-box');
    if (existing) {
      quickRecExistingId = existing.id;
      const t0 = new Date(existing.start_ts * 1000).toLocaleTimeString('pl-PL', { hour: '2-digit', minute: '2-digit' });
      const t1 = new Date(existing.end_ts * 1000).toLocaleTimeString('pl-PL', { hour: '2-digit', minute: '2-digit' });
      $('qrec-existing-text').textContent = `Aktywny harmonogram: ${t0} → ${t1}`;
      exBox.classList.remove('hidden');
      exBox.style.display = 'flex';
    } else {
      quickRecExistingId = null;
      exBox.classList.add('hidden');
      exBox.style.display = 'none';
    }

    const now = new Date();
    const end = new Date(now.getTime() + 2 * 3600 * 1000);
    setRecTimePickerDates('qrec', now, end);
    updateRecSquelchUi('qrec', isFm);

    if (hasContinuousOther) {
      $('qrec-msg').textContent = 'Masz już aktywne nagrywanie ciągłe (Broadcast FM) — usuń je, aby zaplanować kolejne nagrywanie.';
      $('btn-qrec-save').disabled = true;
    } else if (isFm && !existing && scheds.length > 0) {
      $('qrec-msg').textContent = 'Nagrywanie ciągłe FM wymaga wyłączności — usuń inne aktywne harmonogramy.';
      $('btn-qrec-save').disabled = true;
    } else {
      $('qrec-msg').textContent = '';
      $('btn-qrec-save').disabled = false;
    }
    modal.classList.remove('hidden');
  }

  function closeQuickRecModal() {
    if ($('quick-rec-modal')) $('quick-rec-modal').classList.add('hidden');
    quickRecChannel = null;
    quickRecExistingId = null;
  }

  if ($('btn-qrec-close')) $('btn-qrec-close').onclick = closeQuickRecModal;
  if ($('btn-qrec-dismiss')) $('btn-qrec-dismiss').onclick = closeQuickRecModal;
  if ($('quick-rec-modal')) {
    $('quick-rec-modal').addEventListener('click', (e) => {
      if (e.target === $('quick-rec-modal')) closeQuickRecModal();
    });
  }
  if ($('btn-qrec-cancel-sched')) {
    $('btn-qrec-cancel-sched').onclick = async () => {
      if (!quickRecExistingId) return;
      await apiFetch(`/api/recordings/schedules/${encodeURIComponent(quickRecExistingId)}`, { method: 'DELETE' });
      await loadRecordingsData();
      closeQuickRecModal();
    };
  }
  if ($('btn-qrec-save')) {
    $('btn-qrec-save').onclick = async () => {
      if (!quickRecChannel) return;
      syncRecTimePicker('qrec');
      const sMs = Date.parse($('qrec-start').value);
      const eMs = Date.parse($('qrec-end').value);
      if (!sMs || !eMs) { $('qrec-msg').textContent = 'Wybierz początek i koniec nagrywania.'; return; }
      const sq = readRecSquelchPayload('qrec');
      const res = await apiFetch('/api/recordings/schedules', {
        method: 'POST',
        body: JSON.stringify({
          channel_name: quickRecChannel.name,
          freq_hz: quickRecChannel.freq_hz,
          mode: quickRecChannel.mode,
          start_ts: Math.floor(sMs / 1000),
          end_ts: Math.floor(eMs / 1000),
          ...sq,
        }),
      }).then((r) => r.json());
      if (res && res.ok) {
        await loadRecordingsData();
        closeQuickRecModal();
      } else {
        $('qrec-msg').textContent = (res && res.message) || 'Nie udało się zaplanować nagrywania.';
      }
    };
  }

  function showRecordingPausedModal(sched) {
    const nowMs = Date.now();
    if (nowMs - lastPausedModalTs < 2500) return;
    lastPausedModalTs = nowMs;
    pausedReturnSched = sched;
    const modal = $('rec-paused-modal');
    if (!modal) return;
    const freqTxt = sched.freq_hz ? ` (${formatFreqDisplayExact(sched.freq_hz)})` : '';
    if ($('rec-paused-lead')) {
      $('rec-paused-lead').textContent = `Zmiana częstotliwości odbiornika wstrzymała nagrywanie zaplanowanego programu: ${sched.channel_name}${freqTxt}.`;
    }
    if ($('btn-rec-paused-return')) {
      $('btn-rec-paused-return').classList.toggle('hidden', !sched.freq_hz);
    }
    modal.classList.remove('hidden');
  }

  function checkRecordingPausedOnTune(newCenterHz) {
    if (!state.recordingsData || !state.recordingsData.enabled) return;
    const scheds = state.recordingsData.schedules || [];
    if (!scheds.length) return;
    const nowSec = Math.floor(Date.now() / 1000);
    const halfSpan = (state.sampleRate || 2_048_000) * 0.45;
    const interrupted = scheds.find((s) =>
      s.start_ts <= nowSec && s.end_ts > nowSec && Math.abs(s.freq_hz - newCenterHz) > halfSpan
    );
    if (interrupted) {
      showRecordingPausedModal(interrupted);
    }
  }

  function closeRecPausedModal() {
    if ($('rec-paused-modal')) $('rec-paused-modal').classList.add('hidden');
  }
  if ($('btn-rec-paused-close')) $('btn-rec-paused-close').onclick = closeRecPausedModal;
  if ($('btn-rec-paused-ok')) $('btn-rec-paused-ok').onclick = closeRecPausedModal;
  if ($('rec-paused-modal')) {
    $('rec-paused-modal').addEventListener('click', (e) => {
      if (e.target === $('rec-paused-modal')) closeRecPausedModal();
    });
  }
  if ($('btn-rec-paused-return')) {
    $('btn-rec-paused-return').onclick = () => {
      const target = pausedReturnSched;
      closeRecPausedModal();
      if (target && target.freq_hz) {
        if (target.mode) selectMode(target.mode, { autoTune: false });
        setTuneFreq(target.freq_hz, true);
      }
    };
  }

  function renderRecordingSchedules(scheds) {
    if ($('rec-sched-cnt')) $('rec-sched-cnt').textContent = String(scheds.length);
    const el = $('rec-schedules-list');
    if (!el) return;
    if (!scheds.length) {
      el.innerHTML = '<div class="mode-desc">Brak aktywnych harmonogramów nagrywania.</div>';
      return;
    }
    el.innerHTML = scheds.map((s) => {
      const t0 = new Date(s.start_ts * 1000).toLocaleString('pl-PL', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' });
      const t1 = new Date(s.end_ts * 1000).toLocaleString('pl-PL', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit' });
      const sqLabel = s.continuous_fm
        ? 'FM Ciągłe'
        : (s.smart_autocut_beta
          ? 'Smart Auto-Cut BETA'
          : (s.auto_squelch !== false
            ? `Auto SNR +${Number(s.snr_threshold_db || 4.5).toFixed(1)} dB`
            : `Squelch ${Math.round(s.squelch_db || -88)} dBFS`));
      return `<div class="drv-item">
        <div>
          <strong>${escapeHtml(s.channel_name)}</strong> <span class="pill">${escapeHtml(sqLabel)}</span>
          <div class="tool-hint tnum">${formatFreqDisplayExact(s.freq_hz)} • ${escapeHtml(s.mode).toUpperCase()} • ${t0} → ${t1}</div>
        </div>
        <button type="button" class="btn btn-sm btn-danger rec-del-sched" data-id="${escapeHtml(s.id)}">${ico('i-trash')}</button>
      </div>`;
    }).join('');
    el.querySelectorAll('.rec-del-sched').forEach((b) => {
      b.onclick = async () => {
        await apiFetch(`/api/recordings/schedules/${encodeURIComponent(b.dataset.id)}`, { method: 'DELETE' });
        loadRecordingsData();
      };
    });
  }

  if ($('btn-rec-add-sched')) {
    $('btn-rec-add-sched').onclick = async () => {
      syncRecTimePicker('rec');
      const freq = parseFreqInput($('rec-freq').value);
      if (!freq) { $('rec-sched-msg').textContent = 'Podaj częstotliwość RX (np. 145.650M).'; return; }
      const sMs = Date.parse($('rec-start').value);
      const eMs = Date.parse($('rec-end').value);
      if (!sMs || !eMs) { $('rec-sched-msg').textContent = 'Wybierz początek i koniec nagrywania.'; return; }
      const sq = readRecSquelchPayload('rec');
      const res = await apiFetch('/api/recordings/schedules', {
        method: 'POST',
        body: JSON.stringify({
          channel_name: ($('rec-ch-name').value || '').trim(),
          freq_hz: freq,
          mode: $('rec-mode').value,
          start_ts: Math.floor(sMs / 1000),
          end_ts: Math.floor(eMs / 1000),
          ...sq,
        }),
      }).then((r) => r.json());
      if (res.ok) {
        $('rec-sched-msg').textContent = `Zaplanowano nagrywanie '${res.schedule.channel_name}'.`;
        loadRecordingsData();
      } else {
        $('rec-sched-msg').textContent = res.message || 'Błąd planowania.';
      }
    };
  }

  function formatSecClock(sec) {
    const s = Math.max(0, Math.floor(sec || 0));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const r = s % 60;
    if (h > 0) return `${String(h).padStart(2, '0')}:${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}`;
    return `${String(m).padStart(2, '0')}:${String(r).padStart(2, '0')}`;
  }

  function formatSizeMb(bytes) {
    const mb = (bytes || 0) / (1024 * 1024);
    if (mb < 0.1) return `${Math.max(1, Math.round((bytes || 0) / 1024))} KB`;
    return `${mb.toFixed(1)} MB`;
  }

  function formatHm(tsSec) {
    const d = new Date(tsSec * 1000);
    return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
  }

  function formatHms(tsSec) {
    const d = new Date(tsSec * 1000);
    return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}:${String(d.getSeconds()).padStart(2, '0')}`;
  }

  function getEntryWindowBounds(entry) {
    const t0 = entry.window_start_ts || entry.started_at || 0;
    const rawEnd = entry.window_end_ts || entry.ended_at || (t0 + 60);
    const t1 = Math.max(t0 + 60, rawEnd);
    return { t0, t1, span: t1 - t0 };
  }

  function buildReplayTimelineBlocksHtml(entry) {
    const { t0, span } = getEntryWindowBounds(entry);
    const clips = (entry.clips && entry.clips.length) ? entry.clips : [{
      started_at: entry.started_at,
      ended_at: entry.ended_at,
      duration_secs: entry.duration_secs,
      stitched_offset_secs: 0,
    }];
    return clips.map((c, idx) => {
      const dur = Math.max(c.duration_secs || 0, (c.ended_at || 0) - (c.started_at || 0), 1);
      const leftPct = Math.max(0, Math.min(99.2, ((c.started_at - t0) / span) * 100));
      const widthPct = Math.max(0.85, Math.min(100 - leftPct, (dur / span) * 100));
      const tip = `${formatHms(c.started_at)} → ${formatHms(c.ended_at || (c.started_at + Math.round(dur)))} (${formatSecClock(c.duration_secs)})`;
      return `<span class="replay-tl-seg ${entry.continuous_fm ? 'is-fm' : ''}" data-clip-idx="${idx}" style="left:${leftPct.toFixed(3)}%;width:${widthPct.toFixed(3)}%" title="${escapeHtml(tip)}"></span>`;
    }).join('');
  }

  function buildReplayHourTicksHtml(entry) {
    const { t0, t1, span } = getEntryWindowBounds(entry);
    const hoursSpan = span / 3600;
    const stepHours = hoursSpan > 16 ? 4 : hoursSpan > 10 ? 3 : hoursSpan > 5 ? 2 : 1;
    const ticks = [];

    // Always place start & end edge markers
    ticks.push({ pct: 0, label: formatHm(t0), cls: 'is-edge-left' });

    // Whole-hour ticks strictly inside (t0, t1) with safe margin from edges
    const firstHour = Math.ceil(t0 / 3600) * 3600;
    for (let ts = firstHour; ts < t1; ts += stepHours * 3600) {
      const pct = ((ts - t0) / span) * 100;
      if (pct >= 8 && pct <= 92) {
        ticks.push({ pct, label: formatHm(ts), cls: '' });
      }
    }

    ticks.push({ pct: 100, label: formatHm(t1), cls: 'is-edge-right' });
    return ticks.map((t) =>
      `<span class="replay-hour-tick ${t.cls}" style="left:${t.pct.toFixed(2)}%">${escapeHtml(t.label)}</span>`
    ).join('');
  }

  function downloadReplayMp3(entryId, startS, endS) {
    const params = [];
    if (startS !== null && startS !== undefined && !Number.isNaN(startS)) params.push(`start_s=${startS}`);
    if (endS !== null && endS !== undefined && !Number.isNaN(endS)) params.push(`end_s=${endS}`);
    if (state.authToken) params.push(`token=${encodeURIComponent(state.authToken)}`);
    const qs = params.length ? `?${params.join('&')}` : '';
    window.location.href = `/api/replay/download/${encodeURIComponent(entryId)}${qs}`;
  }

  function renderReplayView(recordings) {
    const chSel = $('replay-ch-filter');
    const listEl = $('replay-hourly-list');
    if (!listEl) return;

    const channels = [...new Set(recordings.map((r) => r.channel_name))];
    const prevCh = chSel ? chSel.value : '__all__';
    if (chSel) {
      chSel.innerHTML = '<option value="__all__">Wszystkie kanały</option>' + channels.map((c) => `<option value="${escapeHtml(c)}">${escapeHtml(c)}</option>`).join('');
      if (channels.includes(prevCh)) chSel.value = prevCh;
    }

    const filt = recordings.filter((r) =>
      (!chSel || chSel.value === '__all__' || r.channel_name === chSel.value)
    );

    if (!filt.length) {
      listEl.innerHTML = '<div class="mode-desc" style="padding:14px">Brak zapisanych nagrań. Zaplanuj nagrywanie w Ustawieniach → Nagrywanie lub kliknij ikonę nagrywania na liście kanałów.</div>';
      return;
    }

    listEl.innerHTML = filt.map((entry) => {
      const { t0, t1 } = getEntryWindowBounds(entry);
      const dateStr = new Date(t0 * 1000).toLocaleDateString('pl-PL', { day: '2-digit', month: '2-digit', year: 'numeric' });
      const clipCount = (entry.clips && entry.clips.length) || 1;
      const badge = entry.continuous_fm
        ? `FM Ciągłe • MP3 ${entry.bitrate_kbps || 160} kbps`
        : `${clipCount} ${clipCount === 1 ? 'transmisja' : (clipCount >= 2 && clipCount <= 4 ? 'transmisje' : 'transmisji')} • scalone MP3`;
      const isPlaying = state.replayActiveSeg && state.replayActiveSeg.id === entry.id;
      return `<div class="replay-entry-card ${isPlaying ? 'is-playing' : ''}" data-id="${escapeHtml(entry.id)}">
        <div class="replay-entry-head">
          <div class="replay-entry-meta">
            <div class="replay-entry-title">
              <span>${escapeHtml(entry.channel_name)}</span>
              <span class="pill">${escapeHtml(badge)}</span>
            </div>
            <div class="replay-entry-sub tnum">
              ${escapeHtml(dateStr)} • ${formatHm(t0)} → ${formatHm(t1)} • audio: ${formatSecClock(entry.duration_secs)} • ${formatSizeMb(entry.size_bytes)} • ${formatFreqDisplayExact(entry.freq_hz)} (${escapeHtml(entry.mode).toUpperCase()})
            </div>
          </div>
          <div class="tab-btns">
            <button type="button" class="btn btn-sm btn-primary replay-play-seg" data-id="${escapeHtml(entry.id)}">${ico('i-play')} Odtwórz</button>
            <button type="button" class="btn btn-sm replay-dl-mp3" data-id="${escapeHtml(entry.id)}" title="Pobierz cały scalony plik MP3">${ico('i-download')} MP3</button>
            <button type="button" class="btn btn-icon btn-sm btn-danger replay-del-seg" data-id="${escapeHtml(entry.id)}" title="Usuń całe nagranie">${ico('i-trash')}</button>
          </div>
        </div>
        <div class="replay-timeline-wrap">
          <div class="replay-timeline-track replay-card-track" data-id="${escapeHtml(entry.id)}" style="height:22px" title="Kliknij, aby otworzyć odtwarzacz i odsłuchać">
            <div class="replay-timeline-blocks">${buildReplayTimelineBlocksHtml(entry)}</div>
          </div>
          <div class="replay-hour-ticks tnum">${buildReplayHourTicksHtml(entry)}</div>
        </div>
      </div>`;
    }).join('');

    listEl.querySelectorAll('.replay-play-seg, .replay-card-track').forEach((el) => {
      el.onclick = () => {
        const entry = filt.find((x) => x.id === el.dataset.id);
        if (entry) openReplaySegmentPlayer(entry);
      };
    });
    listEl.querySelectorAll('.replay-dl-mp3').forEach((b) => {
      b.onclick = () => downloadReplayMp3(b.dataset.id, null, null);
    });
    listEl.querySelectorAll('.replay-del-seg').forEach((b) => {
      b.onclick = async () => {
        await apiFetch(`/api/recordings/segments/${encodeURIComponent(b.dataset.id)}`, { method: 'DELETE' });
        if (state.replayActiveSeg && state.replayActiveSeg.id === b.dataset.id) {
          state.replayActiveSeg = null;
          if ($('replay-player-panel')) $('replay-player-panel').classList.add('hidden');
        }
        loadRecordingsData();
      };
    });
  }

  function openReplaySegmentPlayer(entry) {
    state.replayActiveSeg = entry;
    const panel = $('replay-player-panel');
    if (!panel) return;
    panel.classList.remove('hidden');
    const { t0, t1 } = getEntryWindowBounds(entry);
    const clipCount = (entry.clips && entry.clips.length) || 1;
    const dateStr = new Date(t0 * 1000).toLocaleDateString('pl-PL', { day: '2-digit', month: '2-digit', year: 'numeric' });
    $('replay-cur-title').textContent = `${entry.channel_name} (${(entry.freq_hz / 1e6).toFixed(3)} MHz • ${String(entry.mode).toUpperCase()})`;
    $('replay-cur-meta').textContent = `${dateStr} • Okno: ${formatHm(t0)} → ${formatHm(t1)} • Nagrane audio: ${formatSecClock(entry.duration_secs)} (${clipCount} ${clipCount === 1 ? 'fragment' : 'fragmenty'}) • MP3 ${entry.bitrate_kbps || 160} kbps 48 kHz`;
    $('replay-tl-start').textContent = formatHm(t0);
    $('replay-tl-end').textContent = formatHm(t1);
    $('replay-tl-type').textContent = entry.continuous_fm
      ? 'Ciągły zapis FM (kliknij oś, aby przewinąć)'
      : `Przerwy w nadawaniu widoczne na osi • ${clipCount} transmisji scalonych w 1 MP3`;
    $('replay-timeline-blocks').innerHTML = buildReplayTimelineBlocksHtml(entry);
    if ($('replay-timeline-ticks')) $('replay-timeline-ticks').innerHTML = buildReplayHourTicksHtml(entry);
    if ($('replay-timeline-playhead')) $('replay-timeline-playhead').style.left = '0%';
    $('replay-frag-start').value = '0';
    $('replay-frag-end').value = String(Math.ceil(entry.duration_secs || 0));

    // Highlight active card
    document.querySelectorAll('.replay-entry-card').forEach((card) => {
      card.classList.toggle('is-playing', card.dataset.id === entry.id);
    });

    const audio = $('replay-audio-player');
    const q = state.authToken ? `?token=${encodeURIComponent(state.authToken)}` : '';
    audio.src = `/api/replay/audio/${encodeURIComponent(entry.id)}${q}`;
    audio.play().catch(() => { });
    panel.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
  }

  if ($('replay-audio-player')) {
    $('replay-audio-player').addEventListener('timeupdate', () => {
      const audio = $('replay-audio-player');
      const entry = state.replayActiveSeg;
      if (!entry) return;
      const tAudio = audio.currentTime || 0;
      const { t0, span } = getEntryWindowBounds(entry);
      const clips = (entry.clips && entry.clips.length) ? entry.clips : [];

      let wallTs = t0 + tAudio;
      let clipIdx = 0;
      if (clips.length > 0) {
        let matched = clips[clips.length - 1];
        clipIdx = clips.length - 1;
        for (let i = 0; i < clips.length; i++) {
          const c = clips[i];
          const cStart = c.stitched_offset_secs || 0;
          const cEnd = cStart + (c.duration_secs || 0);
          if (tAudio <= cEnd + 0.05) {
            matched = c;
            clipIdx = i;
            break;
          }
        }
        const localOffset = Math.max(0, tAudio - (matched.stitched_offset_secs || 0));
        wallTs = matched.started_at + localOffset;
      }

      const pct = Math.max(0, Math.min(100, ((wallTs - t0) / span) * 100));
      if ($('replay-timeline-playhead')) $('replay-timeline-playhead').style.left = `${pct.toFixed(2)}%`;
      if ($('replay-tl-type')) {
        $('replay-tl-type').textContent = entry.continuous_fm
          ? `Odtwarzanie: ${formatHms(wallTs)} (Ciągły zapis FM)`
          : `Odtwarzanie: ${formatHms(wallTs)} • transmisja ${clipIdx + 1}/${Math.max(1, clips.length)}`;
      }
    });
  }
  if ($('replay-timeline-track')) {
    $('replay-timeline-track').onclick = (e) => {
      const audio = $('replay-audio-player');
      const entry = state.replayActiveSeg;
      if (!audio || !entry) return;
      const rect = $('replay-timeline-track').getBoundingClientRect();
      const frac = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
      const { t0, span } = getEntryWindowBounds(entry);
      const targetWallTs = t0 + frac * span;
      const clips = (entry.clips && entry.clips.length) ? entry.clips : [];

      if (!clips.length) {
        const dur = audio.duration || entry.duration_secs || 0;
        if (dur > 0) audio.currentTime = frac * dur;
        return;
      }

      // If click lands inside a recorded clip, jump to exact offset inside it;
      // if click lands inside a silent gap, snap cleanly to the nearest transmission clip!
      let bestAudioTime = 0;
      let bestDist = Infinity;
      for (const c of clips) {
        const cEndTs = Math.max(c.ended_at || 0, c.started_at + (c.duration_secs || 0));
        if (targetWallTs >= c.started_at && targetWallTs <= cEndTs) {
          bestAudioTime = (c.stitched_offset_secs || 0) + Math.min(c.duration_secs || 0, targetWallTs - c.started_at);
          bestDist = 0;
          break;
        }
        const distStart = Math.abs(targetWallTs - c.started_at);
        if (distStart < bestDist) {
          bestDist = distStart;
          bestAudioTime = c.stitched_offset_secs || 0;
        }
      }
      audio.currentTime = Math.max(0, bestAudioTime);
    };
  }
  if ($('btn-frag-set-start')) {
    $('btn-frag-set-start').onclick = () => {
      const audio = $('replay-audio-player');
      if (audio) $('replay-frag-start').value = audio.currentTime.toFixed(1);
    };
  }
  if ($('btn-frag-set-end')) {
    $('btn-frag-set-end').onclick = () => {
      const audio = $('replay-audio-player');
      if (audio) $('replay-frag-end').value = audio.currentTime.toFixed(1);
    };
  }
  if ($('btn-replay-download-all')) {
    $('btn-replay-download-all').onclick = () => {
      if (!state.replayActiveSeg) return;
      downloadReplayMp3(state.replayActiveSeg.id, null, null);
    };
  }
  if ($('btn-replay-download-frag')) {
    $('btn-replay-download-frag').onclick = () => {
      if (!state.replayActiveSeg) return;
      const s0 = Number($('replay-frag-start').value) || 0;
      const s1 = Number($('replay-frag-end').value) || state.replayActiveSeg.duration_secs;
      downloadReplayMp3(state.replayActiveSeg.id, s0, s1);
    };
  }
  if ($('btn-replay-del-cur')) {
    $('btn-replay-del-cur').onclick = async () => {
      if (!state.replayActiveSeg) return;
      await apiFetch(`/api/recordings/segments/${encodeURIComponent(state.replayActiveSeg.id)}`, { method: 'DELETE' });
      state.replayActiveSeg = null;
      $('replay-player-panel').classList.add('hidden');
      loadRecordingsData();
    };
  }
  if ($('btn-replay-refresh')) $('btn-replay-refresh').onclick = loadRecordingsData;
  if ($('btn-replay-goto-sched')) $('btn-replay-goto-sched').onclick = () => switchView('settings', 'recording');
  if ($('replay-ch-filter')) $('replay-ch-filter').onchange = () => renderReplayView((state.recordingsData && state.recordingsData.recordings) || []);

  setInterval(() => {
    state.wfFps = state.wfFrameCount;
    state.wfFrameCount = 0;
    if ($('hud-fps')) $('hud-fps').textContent = String(state.wfFps);
  }, 1000);

  // Adaptive Bandwidth RTT probe every 3s (lowers WS traffic automatically on weak internet, full power on good net!)
  setInterval(() => {
    if (state.ws && state.ws.readyState === WebSocket.OPEN && !document.hidden) {
      state.lastPingSentTs = Date.now();
      sendJson({ type: 'ping', t: state.lastPingSentTs });
    }
  }, 3000);

  // =========================================================================
  // PC-ONLY ADVANCED MODE ("TRYB ZAAWANSOWANY" — 36 CATEGORIES, ~400 TOOLS)
  // =========================================================================
  function isDesktopViewport() {
    return window.innerWidth > 820;
  }

  function setAdvancedModeOpen(open) {
    state.advancedOpen = !!open && isDesktopViewport();
    localStorage.setItem('mandarinsdr_adv_mode', state.advancedOpen ? '1' : '0');
    const wb = $('advanced-workbench');
    const btn = $('btn-advanced-mode');
    if (wb) wb.classList.toggle('hidden', !state.advancedOpen);
    if (btn) {
      btn.classList.toggle('is-active', state.advancedOpen);
      btn.setAttribute('aria-pressed', state.advancedOpen ? 'true' : 'false');
    }
    if (state.advancedOpen) {
      loadAdvancedCatalogAndCodecs();
    } else if (state.advActiveFeatureId) {
      deactivateAdvancedFeature();
    }
  }

  async function loadAdvancedCatalogAndCodecs() {
    try {
      const [cat, cdc] = await Promise.all([
        apiFetch('/api/advanced/catalog').then((r) => r.json()),
        apiFetch('/api/advanced/codecs').then((r) => r.json()),
      ]);
      if (cat && Array.isArray(cat.features)) {
        state.advCatalog = {
          categories: cat.categories || [],
          features: cat.features || [],
          custom_modes: cat.custom_modes || [],
        };
      }
      if (cdc && Array.isArray(cdc.codecs)) {
        state.advCodecs = cdc.codecs;
      }
      const total = state.advCatalog.features.length + state.advCatalog.custom_modes.length;
      if ($('adv-catalog-summary')) {
        $('adv-catalog-summary').textContent = `Laboratorium RF (${state.advCatalog.categories.length} kategorii • ${total} funkcji)`;
      }
      renderAdvancedCategories();
      renderAdvancedFeatureList();
      if (state.advActiveFeatureId) {
        updateActiveFeatureCodecBadge();
      }
    } catch (_) { }
  }

  function getAllAdvancedFeatures() {
    const customAsFeats = (state.advCatalog.custom_modes || []).map((cm) => ({
      id: cm.id,
      name: cm.name,
      category_id: 'custom_modes',
      category_name: 'Custom Modes',
      description: cm.description || `Własny tryb ${String(cm.demod_type || 'fsk').toUpperCase()} (${cm.baud_rate} Bd, sync 0x${cm.sync_hex})`,
      engine: 'custom_builder',
      profile: 'builder',
      default_freq_hz: cm.default_freq_hz,
      default_mode: cm.default_mode,
      low_cut_hz: cm.low_cut_hz,
      high_cut_hz: cm.high_cut_hz,
      sample_rate_hint: 2_048_000,
      codec_id: null,
      has_visual: true,
      visual_kind: 'frames',
      is_custom_user: true,
      params: [
        { key: 'demod_type', label: 'Typ demodulatora', kind: { select: { options: [['ook', 'OOK/ASK'], ['fsk', '2-FSK/GFSK'], ['4fsk', '4-FSK'], ['psk', 'BPSK/QPSK'], ['afsk', 'AFSK'], ['mfsk', 'MFSK'], ['lora', 'LoRa CSS'], ['pulse', 'Impulsy']] } }, default_val: cm.demod_type || 'fsk', help: 'Demodulator bitowy' },
        { key: 'baud_rate', label: 'Prędkość (Bd)', kind: { number: { min: 10, max: 250000, step: 10, unit: 'Bd' } }, default_val: cm.baud_rate || 1200, help: 'Prędkość symbolowa' },
        { key: 'shift_hz', label: 'Shift (Hz)', kind: { number: { min: 50, max: 250000, step: 50, unit: 'Hz' } }, default_val: cm.shift_hz || 2400, help: 'Odchylenie FSK' },
        { key: 'sync_hex', label: 'Sync Word (HEX)', kind: { text: { placeholder: '2DD4' } }, default_val: cm.sync_hex || '2DD4', help: 'Bajty synchronizacji' },
        { key: 'frame_bytes', label: 'Długość ramki', kind: { number: { min: 2, max: 256, step: 1, unit: 'B' } }, default_val: cm.frame_bytes || 16, help: 'Bajty na ramkę' },
      ],
    }));
    return [...(state.advCatalog.features || []), ...customAsFeats];
  }

  function renderAdvancedCategories() {
    const el = $('adv-cat-strip');
    if (!el) return;
    const all = getAllAdvancedFeatures();
    const cats = [{ id: '__all__', name: 'Wszystkie', count: all.length }, ...(state.advCatalog.categories || [])];
    el.innerHTML = cats.map((c) => {
      const cnt = c.id === 'custom_modes' ? c.count + (state.advCatalog.custom_modes || []).length : c.count;
      return `<button type="button" class="adv-cat-pill ${state.advSelectedCat === c.id ? 'active' : ''}" data-cat="${escapeHtml(c.id)}">${escapeHtml(c.name)} (${cnt})</button>`;
    }).join('');
    el.querySelectorAll('.adv-cat-pill').forEach((btn) => {
      btn.onclick = () => {
        state.advSelectedCat = btn.dataset.cat;
        renderAdvancedCategories();
        renderAdvancedFeatureList();
      };
    });
  }

  function formatAdvBw(hz) {
    const v = Math.abs(Number(hz) || 0);
    if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(v % 1_000_000 === 0 ? 0 : 1)} MHz`;
    if (v >= 1_000) return `${(v / 1_000).toFixed(v % 1_000 === 0 ? 0 : 1)} kHz`;
    return `${Math.round(v)} Hz`;
  }

  function isAdvMediaFeature(f) {
    if (!f || f.id === 'tv_iptv') return false;
    // Show the live Video/Image + Audio monitor for modes that actually produce images/video within RTL-SDR bandwidth
    // (SSTV, NOAA APT, WEFAX, Analog TV B&W + audio, FPV, Feld-Hell, Meteor/Low-rate Sat).
    // Wideband digital TV (DVB-T2 8 MHz, ATSC 6 MHz, DVB-S2 20 MHz) exceeds RTL-SDR's 2.56 MHz limit and shows
    // the hardware limit notice + OFDM spectrum/pilot analyzer instead of an empty video screen.
    if (f.category_id === 'tv' && f.visual_kind !== 'image') return false;
    return f.visual_kind === 'image'
      || f.category_id === 'sat_wx_low'
      || f.id === 'hi_sstv'
      || f.id === 'hi_hamdrm'
      || f.id === 'mar_wefax'
      || f.id === 'hft_feldhell';
  }

  // ---- Built-In Internet TV (IPTV / HLS / M3U) Player & Public Catalog Controller ----
  const iptvState = {
    category: 'pl',
    channels: [],
    adminSources: [],
    activeUrl: '',
    hls: null,
    hlsLoadPromise: null,
    loadedOnce: false,
  };

  function ensureHlsJsLoaded() {
    if (window.Hls) return Promise.resolve(window.Hls);
    if (iptvState.hlsLoadPromise) return iptvState.hlsLoadPromise;
    iptvState.hlsLoadPromise = new Promise((resolve) => {
      const s = document.createElement('script');
      s.src = 'https://cdn.jsdelivr.net/npm/hls.js@1/dist/hls.min.js';
      s.async = true;
      s.onload = () => resolve(window.Hls || null);
      s.onerror = () => resolve(null);
      document.head.appendChild(s);
    });
    return iptvState.hlsLoadPromise;
  }

  function stopIptvPlayback(silent = false) {
    if (iptvState.hls) {
      try { iptvState.hls.destroy(); } catch (_) { }
      iptvState.hls = null;
    }
    const vid = $('iptv-video');
    if (vid) {
      try {
        vid.pause();
        vid.removeAttribute('src');
        vid.load();
      } catch (_) { }
    }
    iptvState.activeUrl = '';
    if (!silent) {
      if ($('iptv-status-pill')) $('iptv-status-pill').textContent = 'Zatrzymano';
      if ($('iptv-overlay')) $('iptv-overlay').classList.remove('hidden');
      if ($('iptv-overlay-text')) $('iptv-overlay-text').textContent = 'Odtwarzanie zatrzymane — kliknij kanał z listy poniżej, aby wznowić.';
      renderIptvChannelGrid();
    }
  }

  function buildIptvProxyUrl(rawUrl) {
    const tok = state.authToken ? `&token=${encodeURIComponent(state.authToken)}` : '';
    return `/api/iptv/proxy?url=${encodeURIComponent(rawUrl)}${tok}`;
  }

  async function playIptvChannel(ch) {
    if (!ch || !ch.url) return;
    stopIptvPlayback(true);
    iptvState.activeUrl = ch.url;
    renderIptvChannelGrid();

    // Auto-mute WebSDR radio audio so TV sound plays cleanly without radio static
    if (state.audioActive && typeof toggleAudio === 'function') {
      toggleAudio();
    }

    const vid = $('iptv-video');
    if ($('iptv-now-playing')) $('iptv-now-playing').textContent = ch.name || ch.url;
    if ($('iptv-status-pill')) $('iptv-status-pill').textContent = 'Łączenie…';
    if ($('iptv-overlay')) $('iptv-overlay').classList.remove('hidden');
    if ($('iptv-overlay-text')) $('iptv-overlay-text').textContent = `Ładowanie strumienia: ${ch.name || ch.url}…`;

    const proxied = buildIptvProxyUrl(ch.url);
    const isDirectVideo = /\.(mp4|webm|ogg)(\?|$)/i.test(ch.url);

    if (!vid) return;
    if (isDirectVideo) {
      vid.src = proxied;
      vid.play().catch(() => { });
      if ($('iptv-overlay')) $('iptv-overlay').classList.add('hidden');
      if ($('iptv-status-pill')) $('iptv-status-pill').textContent = 'LIVE';
      return;
    }

    const HlsLib = await ensureHlsJsLoaded();
    if (HlsLib && HlsLib.isSupported()) {
      const hls = new HlsLib({
        enableWorker: true,
        lowLatencyMode: true,
        backBufferLength: 30,
      });
      iptvState.hls = hls;
      hls.loadSource(proxied);
      hls.attachMedia(vid);
      hls.on(HlsLib.Events.MANIFEST_PARSED, (_ev, data) => {
        if ($('iptv-overlay')) $('iptv-overlay').classList.add('hidden');
        const lvls = (data && data.levels) || [];
        const maxH = lvls.reduce((m, l) => Math.max(m, l.height || 0), 0);
        if ($('iptv-status-pill')) $('iptv-status-pill').textContent = maxH ? `LIVE • ${maxH}p` : 'LIVE • HLS';
        vid.play().catch(() => { });
      });
      hls.on(HlsLib.Events.ERROR, (_ev, data) => {
        if (data && data.fatal) {
          if ($('iptv-status-pill')) $('iptv-status-pill').textContent = 'Błąd strumienia';
          if ($('iptv-overlay')) $('iptv-overlay').classList.remove('hidden');
          if ($('iptv-overlay-text')) {
            $('iptv-overlay-text').textContent = `Strumień „${ch.name}” jest chwilowo niedostępny lub blokowany regionalnie (${data.details || 'networkError'}). Wybierz inny kanał z listy.`;
          }
        }
      });
    } else if (vid.canPlayType('application/vnd.apple.mpegurl')) {
      vid.src = proxied;
      vid.onloadedmetadata = () => {
        if ($('iptv-overlay')) $('iptv-overlay').classList.add('hidden');
        if ($('iptv-status-pill')) $('iptv-status-pill').textContent = 'LIVE • HLS';
        vid.play().catch(() => { });
      };
      vid.onerror = () => {
        if ($('iptv-status-pill')) $('iptv-status-pill').textContent = 'Błąd strumienia';
        if ($('iptv-overlay')) $('iptv-overlay').classList.remove('hidden');
        if ($('iptv-overlay-text')) $('iptv-overlay-text').textContent = `Nie udało się odtworzyć „${ch.name}”. Spróbuj innego kanału.`;
      };
    } else {
      if ($('iptv-status-pill')) $('iptv-status-pill').textContent = 'Brak wsparcia HLS';
      if ($('iptv-overlay-text')) $('iptv-overlay-text').textContent = 'Nie udało się załadować biblioteki HLS.js (sprawdź dostęp do internetu).';
    }
  }

  function renderIptvChannelGrid() {
    const grid = $('iptv-channels-grid');
    if (!grid) return;
    const q = ($('iptv-search-input')?.value || '').trim().toLowerCase();
    const list = iptvState.channels.filter((c) => {
      if (!q) return true;
      return `${c.name} ${c.group} ${c.country}`.toLowerCase().includes(q);
    });
    if ($('iptv-count-pill')) {
      $('iptv-count-pill').textContent = `${list.length} ${list.length === 1 ? 'kanał' : 'kanałów'}`;
    }
    if (!list.length) {
      grid.innerHTML = '<div class="mode-desc" style="padding:12px">Brak kanałów spełniających filtr wyszukiwania.</div>';
      return;
    }
    grid.innerHTML = list.map((ch, idx) => {
      const act = ch.url === iptvState.activeUrl;
      const initials = (ch.name || 'TV').replace(/[^A-Za-z0-9ĄĆĘŁŃÓŚŹŻ]/g, '').slice(0, 3).toUpperCase() || 'TV';
      const optLogo = optIptvLogoUrl(ch.logo);
      const logoHtml = optLogo
        ? `<img class="adv-iptv-logo" src="${escapeHtml(optLogo)}" loading="lazy" decoding="async" alt="" onerror="this.style.display='none'" />`
        : `<span class="adv-iptv-logo-fallback">${escapeHtml(initials)}</span>`;
      const sub = [ch.group, ch.country, ch.note].filter(Boolean).join(' • ');
      return `<button type="button" class="adv-iptv-card ${act ? 'active' : ''}" data-iptv-idx="${idx}" title="${escapeHtml(ch.name)}">
        ${logoHtml}
        <div class="adv-iptv-card-info">
          <span class="adv-iptv-card-name">${escapeHtml(ch.name)}</span>
          <span class="adv-iptv-card-sub">${escapeHtml(sub)}</span>
        </div>
      </button>`;
    }).join('');
    grid.querySelectorAll('.adv-iptv-card').forEach((btn) => {
      btn.onclick = () => {
        const ch = list[Number(btn.dataset.iptvIdx)];
        if (ch) playIptvChannel(ch);
      };
    });
  }

  async function loadIptvAdminSources() {
    const panel = $('iptv-admin-panel');
    const isAdmin = !!(state.user && state.user.role === 'admin');
    if (panel) panel.classList.toggle('hidden', !isAdmin);
    if (!isAdmin) return;
    try {
      const res = await apiFetch('/api/iptv/sources').then((r) => r.json());
      iptvState.adminSources = Array.isArray(res.sources) ? res.sources : [];
      renderIptvAdminSources();
    } catch (_) { }
  }

  function renderIptvAdminSources() {
    const listEl = $('iptv-admin-sources-list');
    const cntEl = $('iptv-admin-count');
    const src = iptvState.adminSources || [];
    if (cntEl) cntEl.textContent = `${src.length} ${src.length === 1 ? 'źródło' : 'źródeł'}`;
    if (!listEl) return;
    if (!src.length) {
      listEl.innerHTML = '<div class="mode-desc" style="padding:4px 0">Brak własnych źródeł administratora — dodaj powyżej dowolny link .m3u8 lub playlistę .m3u.</div>';
      return;
    }
    listEl.innerHTML = src.map((s) => {
      const kindLbl = s.kind === 'playlist' ? 'Playlista .m3u' : 'Kanał .m3u8';
      const playBtn = s.kind === 'stream'
        ? `<button type="button" class="btn btn-sm" data-adm-play="${escapeHtml(s.id)}">Odtwórz</button>`
        : '';
      return `<div class="adv-iptv-adm-row">
        <div class="adv-iptv-adm-info">
          <strong>${escapeHtml(s.name)} <span class="pill" style="font-size:10px;margin-left:4px">${escapeHtml(kindLbl)}</span> <span class="pill" style="font-size:10px">${escapeHtml(s.country || 'PL')} • ${escapeHtml(s.group || '')}</span></strong>
          <span>${escapeHtml(s.url)}</span>
        </div>
        <div class="adv-iptv-adm-btns">
          ${playBtn}
          <button type="button" class="btn btn-sm" style="color:#ff6961" data-adm-del="${escapeHtml(s.id)}">Usuń</button>
        </div>
      </div>`;
    }).join('');

    listEl.querySelectorAll('[data-adm-play]').forEach((b) => {
      b.onclick = () => {
        const s = src.find((x) => x.id === b.dataset.admPlay);
        if (s) playIptvChannel({ name: s.name, url: s.url, group: s.group, country: s.country, logo: s.logo });
      };
    });
    listEl.querySelectorAll('[data-adm-del]').forEach((b) => {
      b.onclick = async () => {
        const id = b.dataset.admDel;
        try {
          const res = await apiFetch(`/api/admin/iptv/sources/${encodeURIComponent(id)}`, { method: 'DELETE' }).then((r) => r.json());
          iptvState.adminSources = Array.isArray(res.sources) ? res.sources : [];
          renderIptvAdminSources();
          loadIptvCatalog(iptvState.category, { refresh: true });
        } catch (_) { }
      };
    });
  }

  async function loadIptvCatalog(cat, opts = {}) {
    iptvState.category = cat || iptvState.category || 'pl';
    iptvState.loadedOnce = true;
    document.querySelectorAll('#iptv-cat-tabs [data-iptv-cat]').forEach((b) => {
      b.classList.toggle('active', b.dataset.iptvCat === iptvState.category && !opts.customM3u);
    });
    if ($('iptv-source-info')) $('iptv-source-info').textContent = 'Wyszukiwanie publicznych kanałów IPTV…';
    if ($('iptv-channels-grid')) $('iptv-channels-grid').innerHTML = '<div class="mode-desc" style="padding:12px">Pobieranie listy publicznych strumieni…</div>';

    const qs = new URLSearchParams();
    qs.set('cat', iptvState.category);
    if (opts.refresh) qs.set('refresh', '1');
    if (opts.customM3u) qs.set('m3u', opts.customM3u);
    try {
      const res = await apiFetch(`/api/iptv/catalog?${qs.toString()}`).then((r) => r.json());
      iptvState.channels = Array.isArray(res.channels) ? res.channels : [];
      if ($('iptv-source-info')) {
        $('iptv-source-info').textContent = res.notice
          ? `${res.source_label} — ${res.notice}`
          : `Źródło: ${res.source_label}`;
      }
      renderIptvChannelGrid();
    } catch (e) {
      if ($('iptv-source-info')) $('iptv-source-info').textContent = `Błąd ładowania katalogu IPTV: ${e}`;
    }
  }

  function syncAdvancedMediaAudioBtn() {
    const lbl = $('adv-media-audio-lbl');
    const btn = $('btn-adv-media-audio');
    if (lbl) lbl.textContent = state.audioActive ? 'Wycisz / Zatrzymaj dźwięk' : 'Włącz dźwięk';
    if (btn) btn.classList.toggle('btn-primary', !state.audioActive);
  }

  function clearAdvancedMediaCanvas(hintText) {
    const cvs = $('adv-media-canvas');
    const img = $('adv-media-img');
    const ov = $('adv-media-overlay');
    const ovTxt = $('adv-media-overlay-text');
    if (img) img.classList.add('hidden');
    if (cvs) {
      cvs.classList.remove('hidden');
      const ctx = cvs.getContext('2d');
      ctx.fillStyle = '#06080c';
      ctx.fillRect(0, 0, cvs.width, cvs.height);
      // Subtle TV test-card grid lines
      ctx.strokeStyle = 'rgba(255,255,255,0.05)';
      ctx.lineWidth = 1;
      for (let x = 0; x <= cvs.width; x += 64) {
        ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, cvs.height); ctx.stroke();
      }
      for (let y = 0; y <= cvs.height; y += 45) {
        ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(cvs.width, y); ctx.stroke();
      }
    }
    if (ov) ov.classList.remove('hidden');
    if (ovTxt && hintText) ovTxt.textContent = hintText;
  }

  function syncAdvancedSstvFrame() {
    if (state.advActiveFeatureId !== 'hi_sstv') return;
    const active = state.sstvImages.find((x) => x.id === state.sstvActiveId) || state.sstvImages[0] || null;
    const cvs = $('adv-media-canvas');
    const img = $('adv-media-img');
    const ov = $('adv-media-overlay');
    const syncPill = $('adv-media-sync-pill');
    if (!active) {
      clearAdvancedMediaCanvas('Oczekiwanie na nagłówek SSTV VIS (14.230 MHz HF USB lub 145.800 MHz ISS NFM)…');
      if (syncPill) syncPill.textContent = 'Nasłuch VIS…';
      return;
    }
    if (cvs) cvs.classList.add('hidden');
    if (img) {
      img.src = active.png_data_url;
      img.classList.remove('hidden');
    }
    if (ov) ov.classList.add('hidden');
    if (syncPill) syncPill.textContent = `${active.mode_name} • ${active.width}×${active.height} px • Sync ${active.quality_pct}%`;
    if ($('adv-media-info')) {
      $('adv-media-info').textContent = `SSTV ${active.mode_name} • ${((active.freq_hz || 0) / 1e6).toFixed(3)} MHz`;
    }
  }

  function setupAdvancedMediaFrame(f) {
    const box = $('adv-media-box');
    const hwBanner = $('adv-hw-banner');
    if (hwBanner) {
      if (f && f.hw_limit_note) {
        const bwTxt = f.native_bw_hz ? ` • Pasmo standardu: ${formatAdvBw(f.native_bw_hz)}` : '';
        hwBanner.innerHTML = `<strong>Uwaga sprzętowa RTL-SDR${escapeHtml(bwTxt)}:</strong> <span>${escapeHtml(f.hw_limit_note)}</span>`;
        hwBanner.classList.remove('hidden');
      } else {
        hwBanner.classList.add('hidden');
      }
    }
    if (!box) return;
    const show = isAdvMediaFeature(f);
    box.classList.toggle('hidden', !show);
    if (!show) return;

    const stdPill = $('adv-media-std-pill');
    const titleEl = $('adv-media-title');
    const syncPill = $('adv-media-sync-pill');
    const quick = $('adv-media-quick-btns');
    const infoEl = $('adv-media-info');
    if (stdPill) stdPill.textContent = f.category_id === 'tv' ? 'TV / WIDEO' : (f.id === 'hi_sstv' ? 'SSTV' : 'OBRAZ RF');
    if (titleEl) titleEl.textContent = `Monitor obrazu i dźwięku — ${f.name}`;
    if (syncPill) syncPill.textContent = 'Oczekiwanie na sygnał…';
    if (infoEl) infoEl.textContent = `Kanał: ${formatAdvBw(f.native_bw_hz || Math.abs(f.high_cut_hz - f.low_cut_hz))} • Tryb: ${String(f.default_mode || '').toUpperCase()}`;
    syncAdvancedMediaAudioBtn();

    if (quick) {
      let html = '';
      if (f.id === 'hi_sstv') {
        html = '<button type="button" class="btn btn-sm" data-media-act="sstv_20m">14.230 MHz HF (USB)</button>'
          + '<button type="button" class="btn btn-sm" data-media-act="sstv_iss">145.800 MHz ISS (NFM)</button>';
      } else if (f.id === 'tv_analog' || f.id === 'tv_auto') {
        html = '<button type="button" class="btn btn-sm" data-media-act="tv_snd_dk" title="Przesuń na nośną fonii PAL-D/K (+6.5 MHz WFM)">Fonia PAL-D/K (+6.5M)</button>'
          + '<button type="button" class="btn btn-sm" data-media-act="tv_snd_bg" title="Przesuń na nośną fonii PAL-B/G (+5.5 MHz WFM)">Fonia PAL-B/G (+5.5M)</button>'
          + '<button type="button" class="btn btn-sm" data-media-act="tv_snd_ntsc" title="Przesuń na nośną fonii NTSC (+4.5 MHz WFM)">Fonia NTSC (+4.5M)</button>'
          + '<button type="button" class="btn btn-sm" data-media-act="tv_vid" title="Wróć na częstotliwość wizji">Wizja</button>';
      } else if (f.id === 'sl_noaa_apt') {
        html = '<button type="button" class="btn btn-sm" data-media-act="noaa15">NOAA-15 (137.620)</button>'
          + '<button type="button" class="btn btn-sm" data-media-act="noaa18">NOAA-18 (137.9125)</button>'
          + '<button type="button" class="btn btn-sm" data-media-act="noaa19">NOAA-19 (137.100)</button>';
      } else if (f.id === 'mar_wefax') {
        html = '<button type="button" class="btn btn-sm" data-media-act="wefax_3855">DDH47 3.855 MHz</button>'
          + '<button type="button" class="btn btn-sm" data-media-act="wefax_7880">DDH47 7.880 MHz</button>'
          + '<button type="button" class="btn btn-sm" data-media-act="wefax_13882">DDH47 13.8825 MHz</button>';
      }
      quick.innerHTML = html;
      quick.querySelectorAll('[data-media-act]').forEach((b) => {
        b.onclick = () => {
          const act = b.dataset.mediaAct;
          if (act === 'sstv_20m') { selectMode('sstv'); setTuneFreq(14_230_000, true); }
          else if (act === 'sstv_iss') { setTuneFreq(145_800_000, true); selectMode('sstv'); }
          else if (act === 'tv_snd_dk') { state.advTvBaseFreq = state.advTvBaseFreq || state.tuneFreqHz; setTuneFreq(state.advTvBaseFreq + 6_500_000, true); selectMode('wfm', { autoTune: false }); }
          else if (act === 'tv_snd_bg') { state.advTvBaseFreq = state.advTvBaseFreq || state.tuneFreqHz; setTuneFreq(state.advTvBaseFreq + 5_500_000, true); selectMode('wfm', { autoTune: false }); }
          else if (act === 'tv_snd_ntsc') { state.advTvBaseFreq = state.advTvBaseFreq || state.tuneFreqHz; setTuneFreq(state.advTvBaseFreq + 4_500_000, true); selectMode('wfm', { autoTune: false }); }
          else if (act === 'tv_vid') { if (state.advTvBaseFreq) setTuneFreq(state.advTvBaseFreq, true); selectMode('am', { autoTune: false }); }
          else if (act === 'noaa15') { setTuneFreq(137_620_000, true); selectMode('fm', { autoTune: false }); }
          else if (act === 'noaa18') { setTuneFreq(137_912_500, true); selectMode('fm', { autoTune: false }); }
          else if (act === 'noaa19') { setTuneFreq(137_100_000, true); selectMode('fm', { autoTune: false }); }
          else if (act === 'wefax_3855') { setTuneFreq(3_855_000, true); selectMode('usb', { autoTune: false }); }
          else if (act === 'wefax_7880') { setTuneFreq(7_880_000, true); selectMode('usb', { autoTune: false }); }
          else if (act === 'wefax_13882') { setTuneFreq(13_882_500, true); selectMode('usb', { autoTune: false }); }
        };
      });
    }

    state.advTvBaseFreq = f.default_freq_hz;
    if (f.id === 'hi_sstv') {
      syncAdvancedSstvFrame();
    } else if (f.category_id === 'tv' && f.visual_kind !== 'image') {
      clearAdvancedMediaCanvas(`${f.name} — podgląd widma/pilotów (${formatAdvBw(f.native_bw_hz)}). Włącz dźwięk lub sprawdź metryki OFDM poniżej.`);
    } else {
      clearAdvancedMediaCanvas(`Oczekiwanie na linie obrazu (${f.name})…`);
    }
  }

  function renderAdvancedFeatureList() {
    const el = $('adv-feat-list');
    if (!el) return;
    const q = ($('adv-search-input') ? $('adv-search-input').value : '').trim().toLowerCase();
    const all = getAllAdvancedFeatures();
    const filtered = all.filter((f) => {
      if (state.advSelectedCat !== '__all__' && f.category_id !== state.advSelectedCat) return false;
      if (!q) return true;
      const hay = `${f.name} ${f.category_name} ${f.description} ${f.id}`.toLowerCase();
      return q.split(/\s+/).every((tok) => hay.includes(tok));
    });
    if (!filtered.length) {
      el.innerHTML = '<div class="mode-desc" style="padding:12px">Brak funkcji pasujących do filtra.</div>';
      return;
    }
    el.innerHTML = filtered.map((f) => {
      const isAct = state.advActiveFeatureId === f.id;
      const codec = f.codec_id ? state.advCodecs.find((c) => c.id === f.codec_id) : null;
      const badge = codec
        ? (codec.installed ? `DSP + ${codec.binary} ✓` : `DSP + ${codec.binary}`)
        : 'Rust DSP';
      const badgeTip = codec
        ? (codec.installed
          ? `Wbudowany Rust DSP + zainstalowany koder ${codec.binary}`
          : `Wbudowany Rust DSP działa od razu; opcjonalny zewnętrzny koder ${codec.binary} można doinstalować w „Kodery Plug & Play”.`)
        : '100% wbudowany silnik Rust DSP (bez zewnętrznych programów)';
      const bwStr = f.id === 'tv_iptv' ? 'Internet HLS/M3U' : `BW ${formatAdvBw(f.native_bw_hz || Math.abs((f.high_cut_hz || 0) - (f.low_cut_hz || 0)))}`;
      const bwWarn = (f.hw_limit_note && f.id !== 'tv_iptv') ? ' ⚠' : '';
      const freqStr = f.id === 'tv_iptv' ? 'IPTV (WWW)' : formatFreqDisplayExact(f.default_freq_hz);
      const delBtn = f.is_custom_user ? `<span class="adv-del-custom" data-del-id="${escapeHtml(f.id)}" title="Usuń własny tryb" style="color:#ff6961;margin-left:6px">✕</span>` : '';
      return `<button type="button" class="adv-feat-item ${isAct ? 'active' : ''}" data-fid="${escapeHtml(f.id)}">
        <div class="adv-feat-top">
          <span class="adv-feat-name">${escapeHtml(f.name)}</span>
          <span title="${escapeHtml(badgeTip)}" style="font-size:10px;color:${codec && !codec.installed ? 'var(--polsat-gold)' : '#7ae596'}">${escapeHtml(f.id === 'tv_iptv' ? 'Player HLS' : badge)}${delBtn}</span>
        </div>
        <div class="adv-feat-meta tnum">
          <span>${escapeHtml(f.category_name)} • ${escapeHtml(bwStr)}${bwWarn}</span>
          <span>${escapeHtml(freqStr)}</span>
        </div>
      </button>`;
    }).join('');

    el.querySelectorAll('.adv-del-custom').forEach((sp) => {
      sp.onclick = async (e) => {
        e.stopPropagation();
        const id = sp.dataset.delId;
        await apiFetch(`/api/advanced/custom-modes/${encodeURIComponent(id)}`, { method: 'DELETE' });
        if (state.advActiveFeatureId === id) deactivateAdvancedFeature();
        loadAdvancedCatalogAndCodecs();
      };
    });
    el.querySelectorAll('.adv-feat-item').forEach((btn) => {
      btn.onclick = () => {
        const f = all.find((x) => x.id === btn.dataset.fid);
        if (f) activateAdvancedFeature(f);
      };
    });
  }

  function getFeatureParams(f) {
    if (!state.advParamsByFeature[f.id]) {
      const init = {};
      for (const p of (f.params || [])) init[p.key] = p.default_val;
      state.advParamsByFeature[f.id] = init;
    }
    return state.advParamsByFeature[f.id];
  }

  function sendAdvancedConfig(featureId, params) {
    sendJson({ type: 'advanced', feature_id: featureId, params: params || {} });
  }

  function activateAdvancedFeature(f) {
    if (f.id === 'ext_plugins') {
      openAdvCodecsModal();
    } else if (f.id === 'custom_builder') {
      openAdvBuilderModal();
    }
    state.advActiveFeatureId = f.id;
    state.advFrames = [];
    const params = getFeatureParams(f);

    if ($('adv-empty-stage')) $('adv-empty-stage').classList.add('hidden');
    if ($('adv-active-stage')) $('adv-active-stage').classList.remove('hidden');
    if ($('adv-act-cat')) $('adv-act-cat').textContent = f.category_name;
    if ($('adv-act-name')) $('adv-act-name').textContent = f.name;
    if ($('adv-act-desc')) $('adv-act-desc').textContent = f.description;
    if ($('adv-act-status')) $('adv-act-status').textContent = 'Uruchamianie silnika DSP…';
    if ($('adv-metrics-grid')) $('adv-metrics-grid').innerHTML = '';
    const isIptv = f.id === 'tv_iptv';
    if (!isIptv) {
      if (state.iptvLocalMode) exitLocalIptvMode({ resumeAudio: true });
      stopIptvPlayback(true);
      mountIptvBox('advanced');
    } else {
      if (state.iptvLocalMode) exitLocalIptvMode({ keepPlayback: true, resumeAudio: false });
      mountIptvBox('advanced');
    }
    if ($('adv-iptv-box')) $('adv-iptv-box').classList.toggle('hidden', !isIptv);
    if ($('adv-config-box')) $('adv-config-box').classList.toggle('hidden', isIptv);
    if ($('adv-frames-box')) $('adv-frames-box').classList.toggle('hidden', isIptv);
    if ($('adv-metrics-grid')) $('adv-metrics-grid').classList.toggle('hidden', isIptv);
    if ($('adv-visual-wrap')) $('adv-visual-wrap').classList.toggle('hidden', isIptv || !f.has_visual);
    setupAdvancedMediaFrame(f);
    renderAdvancedFrames();
    renderAdvancedParams(f, params);
    updateActiveFeatureCodecBadge();
    renderAdvancedFeatureList();

    if (isIptv) {
      sendAdvancedConfig(null, {});
      loadIptvAdminSources();
      if (!iptvState.loadedOnce) {
        loadIptvCatalog('pl');
      } else {
        renderIptvChannelGrid();
      }
      return;
    }

    // Auto-tune RF if enabled
    if ($('adv-auto-tune') && $('adv-auto-tune').checked) {
      applyFeatureRfDefaults(f);
    }

    sendAdvancedConfig(f.id, params);

    // Plug & Play automatic codec installation check when optional external codec is missing
    if (f.codec_id && $('adv-auto-codec') && $('adv-auto-codec').checked) {
      const codec = state.advCodecs.find((c) => c.id === f.codec_id);
      if (codec && !codec.installed && codec.apt_package && !codec.installing) {
        triggerCodecInstall(codec.id, true);
      }
    }
  }

  function applyFeatureRfDefaults(f) {
    if (!f) return;
    if (f.sample_rate_hint && f.sample_rate_hint !== state.sampleRate) {
      sendJson({ type: 'hw', sample_rate: f.sample_rate_hint });
    }
    if (f.default_freq_hz) {
      setTuneFreq(f.default_freq_hz, true, { skipBroadcastAutoMode: true });
    }
    if (f.default_mode) {
      selectMode(f.default_mode, { autoTune: false });
    }
    if (f.low_cut_hz != null && f.high_cut_hz != null) {
      state.lowCutHz = f.low_cut_hz;
      state.highCutHz = f.high_cut_hz;
      if ($('ctl-lowcut')) $('ctl-lowcut').value = Math.max(-110000, Math.min(15000, state.lowCutHz));
      if ($('ctl-highcut')) $('ctl-highcut').value = Math.max(-15000, Math.min(110000, state.highCutHz));
      updateFilterLabels();
      sendJson({ type: 'filter', low_cut_hz: state.lowCutHz, high_cut_hz: state.highCutHz });
    }
  }

  function deactivateAdvancedFeature() {
    if (!state.iptvLocalMode) stopIptvPlayback(true);
    state.advActiveFeatureId = null;
    sendAdvancedConfig(null, {});
    if (!state.iptvLocalMode && $('adv-iptv-box')) $('adv-iptv-box').classList.add('hidden');
    if ($('adv-empty-stage')) $('adv-empty-stage').classList.remove('hidden');
    if ($('adv-active-stage')) $('adv-active-stage').classList.add('hidden');
    renderAdvancedFeatureList();
  }

  function updateActiveFeatureCodecBadge() {
    const f = getAllAdvancedFeatures().find((x) => x.id === state.advActiveFeatureId);
    if (!f) return;
    const pill = $('adv-act-codec-pill');
    const instBtn = $('btn-adv-install-codec');
    const codec = f.codec_id ? state.advCodecs.find((c) => c.id === f.codec_id) : null;
    if (!codec) {
      if (pill) pill.textContent = 'Wbudowany Rust DSP (Plug & Play)';
      if (instBtn) instBtn.classList.add('hidden');
      return;
    }
    if (codec.installed) {
      if (pill) pill.textContent = `Rust DSP + ${codec.binary} GOTOWY`;
      if (instBtn) instBtn.classList.add('hidden');
    } else {
      if (pill) pill.textContent = `Rust DSP (opcj. koder: ${codec.binary})`;
      if (instBtn) {
        instBtn.classList.remove('hidden');
        instBtn.dataset.codecId = codec.id;
        instBtn.disabled = !!codec.installing;
        instBtn.textContent = codec.installing ? `Instalowanie ${codec.binary}…` : `Zainstaluj ${codec.binary}`;
      }
    }
  }

  function renderAdvancedParams(f, values) {
    const grid = $('adv-params-grid');
    if (!grid) return;
    const specs = f.params || [];
    grid.innerHTML = specs.map((p) => {
      const val = values[p.key] !== undefined ? values[p.key] : p.default_val;
      let ctrl = '';
      if (p.kind && p.kind.number) {
        const n = p.kind.number;
        ctrl = `<input type="number" data-pkey="${escapeHtml(p.key)}" data-ptype="number" min="${n.min}" max="${n.max}" step="${n.step}" value="${escapeHtml(val)}" />`;
      } else if (p.kind && p.kind.select) {
        const opts = (p.kind.select.options || []).map(([ov, ol]) => `<option value="${escapeHtml(ov)}" ${String(val) === String(ov) ? 'selected' : ''}>${escapeHtml(ol)}</option>`).join('');
        ctrl = `<select data-pkey="${escapeHtml(p.key)}" data-ptype="select">${opts}</select>`;
      } else if (p.kind === 'bool') {
        ctrl = `<label class="chk"><input type="checkbox" data-pkey="${escapeHtml(p.key)}" data-ptype="bool" ${val ? 'checked' : ''} /> Włączone</label>`;
      } else {
        const ph = (p.kind && p.kind.text && p.kind.text.placeholder) || '';
        ctrl = `<input type="text" data-pkey="${escapeHtml(p.key)}" data-ptype="text" value="${escapeHtml(val)}" placeholder="${escapeHtml(ph)}" />`;
      }
      const unitTxt = (p.kind && p.kind.number && p.kind.number.unit) ? `<span style="opacity:0.65">${escapeHtml(p.kind.number.unit)}</span>` : '';
      return `<div class="adv-param-field">
        <label><span>${escapeHtml(p.label)}</span>${unitTxt}</label>
        ${ctrl}
        <span class="adv-param-help">${escapeHtml(p.help || '')}</span>
      </div>`;
    }).join('');

    grid.querySelectorAll('[data-pkey]').forEach((inp) => {
      const onChange = () => {
        const k = inp.dataset.pkey;
        const t = inp.dataset.ptype;
        if (t === 'number') values[k] = Number(inp.value);
        else if (t === 'bool') values[k] = !!inp.checked;
        else values[k] = inp.value;
        sendAdvancedConfig(f.id, values);
      };
      inp.addEventListener('change', onChange);
      if (inp.type === 'number' || inp.type === 'text') inp.addEventListener('input', onChange);
    });
  }

  function handleAdvancedTelemetry(tel) {
    if (!state.advancedOpen || tel.feature_id !== state.advActiveFeatureId) return;
    if ($('adv-act-status')) $('adv-act-status').textContent = tel.status || 'Aktywny';

    const mGrid = $('adv-metrics-grid');
    if (mGrid && Array.isArray(tel.metrics)) {
      mGrid.innerHTML = tel.metrics.map((m) => `
        <div class="adv-metric-card st-${escapeHtml(m.status || 'info')}">
          <span class="adv-metric-lbl">${escapeHtml(m.label)}</span>
          <div class="adv-metric-val tnum">${escapeHtml(m.value)}<span class="adv-metric-unit">${escapeHtml(m.unit || '')}</span></div>
        </div>
      `).join('');
    }

    if (Array.isArray(tel.frames) && tel.frames.length) {
      for (const fr of tel.frames) {
        state.advFrames.unshift(fr);
      }
      if (state.advFrames.length > 150) state.advFrames.length = 150;
      renderAdvancedFrames();
    }

    if (tel.visual) {
      drawAdvancedVisual(tel.visual);
    }
  }

  function renderAdvancedFrames() {
    const list = $('adv-frames-list');
    if (!list) return;
    if ($('adv-frames-count')) $('adv-frames-count').textContent = String(state.advFrames.length);
    if (!state.advFrames.length) {
      list.innerHTML = '<div class="td-placeholder">Oczekiwanie na zdarzenia lub ramki z aktywnego silnika…</div>';
      return;
    }
    list.innerHTML = state.advFrames.slice(0, 80).map((fr) => {
      const ts = new Date(fr.timestamp_ms || Date.now()).toTimeString().slice(0, 8);
      const hex = fr.hex ? `<span class="adv-frame-hex">${escapeHtml(fr.hex)}</span>` : '';
      return `<div class="adv-frame-row"><span style="color:#788092">${ts}</span><span class="adv-frame-tag">[${escapeHtml(fr.tag)}]</span><span>${escapeHtml(fr.text)}</span>${hex}</div>`;
    }).join('');
  }

  function drawAdvancedVisual(vis) {
    const wrap = $('adv-visual-wrap');
    const canvas = $('adv-visual-canvas');
    if (!wrap || !canvas) return;
    wrap.classList.remove('hidden');
    const ctx = canvas.getContext('2d');
    const w = canvas.width, h = canvas.height;
    ctx.fillStyle = '#080a0f';
    ctx.fillRect(0, 0, w, h);

    if (vis.kind === 'waveform') {
      if ($('adv-visual-title')) $('adv-visual-title').textContent = vis.title || 'Przebieg';
      if ($('adv-visual-sub')) $('adv-visual-sub').textContent = `${vis.min_y.toFixed(1)} .. ${vis.max_y.toFixed(1)}`;
      const pts = vis.points || [];
      if (pts.length < 2) return;
      ctx.strokeStyle = 'rgba(255,255,255,0.08)';
      ctx.beginPath(); ctx.moveTo(0, h * 0.5); ctx.lineTo(w, h * 0.5); ctx.stroke();
      ctx.strokeStyle = '#ff9f0a';
      ctx.lineWidth = 2;
      ctx.beginPath();
      const span = Math.max(1e-6, vis.max_y - vis.min_y);
      for (let i = 0; i < pts.length; i++) {
        const x = (i / (pts.length - 1)) * w;
        const norm = (pts[i] - vis.min_y) / span;
        const y = h - 10 - Math.max(0, Math.min(1, norm)) * (h - 20);
        if (i === 0) ctx.moveTo(x, y); else ctx.lineTo(x, y);
      }
      ctx.stroke();
    } else if (vis.kind === 'spectrum') {
      if ($('adv-visual-title')) $('adv-visual-title').textContent = vis.title || 'Widmo';
      if ($('adv-visual-sub')) $('adv-visual-sub').textContent = `Span: ${(vis.span_hz / 1000).toFixed(1)} kHz`;
      const bins = vis.bins || [];
      if (bins.length < 2) return;
      let mn = Infinity, mx = -Infinity;
      for (const b of bins) { if (b < mn) mn = b; if (b > mx) mx = b; }
      const span = Math.max(10, mx - mn);
      const grad = ctx.createLinearGradient(0, 0, 0, h);
      grad.addColorStop(0, 'rgba(255,140,0,0.55)');
      grad.addColorStop(1, 'rgba(10,132,255,0.05)');
      ctx.beginPath();
      ctx.moveTo(0, h);
      for (let i = 0; i < bins.length; i++) {
        const x = (i / (bins.length - 1)) * w;
        const y = h - 8 - ((bins[i] - mn) / span) * (h - 20);
        ctx.lineTo(x, y);
      }
      ctx.lineTo(w, h);
      ctx.closePath();
      ctx.fillStyle = grad;
      ctx.fill();
      ctx.strokeStyle = '#ff9f0a';
      ctx.lineWidth = 1.6;
      ctx.stroke();
    } else if (vis.kind === 'constellation') {
      if ($('adv-visual-title')) $('adv-visual-title').textContent = vis.title || 'Konstelacja I/Q';
      if ($('adv-visual-sub')) $('adv-visual-sub').textContent = `${(vis.points || []).length} symboli`;
      const cx = w * 0.5, cy = h * 0.5, rad = Math.min(w, h) * 0.4;
      ctx.strokeStyle = 'rgba(255,255,255,0.12)';
      ctx.beginPath();
      ctx.moveTo(cx - rad, cy); ctx.lineTo(cx + rad, cy);
      ctx.moveTo(cx, cy - rad); ctx.lineTo(cx, cy + rad);
      ctx.stroke();
      ctx.beginPath(); ctx.arc(cx, cy, rad * 0.65, 0, Math.PI * 2); ctx.stroke();
      ctx.fillStyle = '#30d158';
      for (const pt of (vis.points || [])) {
        const px = cx + (pt[0] / 1.8) * rad;
        const py = cy - (pt[1] / 1.8) * rad;
        ctx.fillRect(px - 2, py - 2, 4, 4);
      }
    } else if (vis.kind === 'gauge') {
      if ($('adv-visual-title')) $('adv-visual-title').textContent = vis.label || 'Wskaźnik';
      if ($('adv-visual-sub')) $('adv-visual-sub').textContent = `${Number(vis.value).toFixed(2)} ${vis.unit || ''}`;
      const norm = Math.max(0, Math.min(1, (vis.value - vis.min) / Math.max(1e-6, vis.max - vis.min)));
      const barW = w - 60, barH = 26, x0 = 30, y0 = h * 0.5 - 13;
      ctx.fillStyle = '#191d28';
      ctx.fillRect(x0, y0, barW, barH);
      const grad = ctx.createLinearGradient(x0, 0, x0 + barW, 0);
      grad.addColorStop(0, '#0a84ff');
      grad.addColorStop(0.65, '#30d158');
      grad.addColorStop(1, '#ff9f0a');
      ctx.fillStyle = grad;
      ctx.fillRect(x0, y0, barW * norm, barH);
      ctx.fillStyle = '#ffffff';
      ctx.font = 'bold 20px ui-monospace, Consolas, monospace';
      ctx.textAlign = 'center';
      ctx.fillText(`${Number(vis.value).toFixed(2)} ${vis.unit || ''}`, w * 0.5, y0 - 16);
      ctx.fillStyle = '#8f96a6';
      ctx.font = '11px ui-monospace, Consolas, monospace';
      ctx.textAlign = 'left'; ctx.fillText(`${vis.min}`, x0, y0 + barH + 16);
      ctx.textAlign = 'right'; ctx.fillText(`${vis.max}`, x0 + barW, y0 + barH + 16);
    } else if (vis.kind === 'grayscale_image') {
      if ($('adv-visual-title')) $('adv-visual-title').textContent = vis.title || 'Obraz na żywo';
      if ($('adv-visual-sub')) $('adv-visual-sub').textContent = `${vis.width}×${vis.height} px`;
      const iw = vis.width || 1, ih = vis.height || 1;
      const off = document.createElement('canvas');
      off.width = iw; off.height = ih;
      const octx = off.getContext('2d');
      const imgData = octx.createImageData(iw, ih);
      const px = vis.pixels || [];
      for (let i = 0; i < iw * ih && i < px.length; i++) {
        const g = px[i];
        imgData.data[i * 4] = g;
        imgData.data[i * 4 + 1] = g;
        imgData.data[i * 4 + 2] = g;
        imgData.data[i * 4 + 3] = 255;
      }
      octx.putImageData(imgData, 0, 0);
      ctx.imageSmoothingEnabled = false;
      ctx.drawImage(off, 0, 0, w, h);

      // Mirror live scanline / raster image into the large TV/Image Monitor Frame!
      const mBox = $('adv-media-box');
      const mCvs = $('adv-media-canvas');
      const mImg = $('adv-media-img');
      if (mBox && !mBox.classList.contains('hidden') && mCvs) {
        if (mImg) mImg.classList.add('hidden');
        mCvs.classList.remove('hidden');
        const mctx = mCvs.getContext('2d');
        mctx.imageSmoothingEnabled = false;
        mctx.drawImage(off, 0, 0, mCvs.width, mCvs.height);
        if ($('adv-media-overlay')) $('adv-media-overlay').classList.add('hidden');
        if ($('adv-media-sync-pill')) $('adv-media-sync-pill').textContent = `LIVE • ${iw}×${ih} px`;
      }
    }

    // Also mirror live OFDM/TV spectrum into the Monitor Frame for Digital TV (DVB-T2/ATSC/ISDB-T)
    if (vis.kind === 'spectrum' || vis.kind === 'constellation') {
      const mBox = $('adv-media-box');
      const mCvs = $('adv-media-canvas');
      if (mBox && !mBox.classList.contains('hidden') && mCvs && state.advActiveFeatureId !== 'hi_sstv') {
        const mctx = mCvs.getContext('2d');
        mctx.drawImage(canvas, 0, 0, mCvs.width, mCvs.height);
        if ($('adv-media-sync-pill')) $('adv-media-sync-pill').textContent = vis.title || 'LIVE RF';
      }
    }
  }

  function openAdvCodecsModal() {
    if ($('adv-codecs-modal')) $('adv-codecs-modal').classList.remove('hidden');
    renderAdvCodecsModal();
    loadAdvancedCatalogAndCodecs().then(renderAdvCodecsModal);
  }

  function renderAdvCodecsModal() {
    const list = $('adv-codecs-list');
    if (!list) return;
    const codecs = state.advCodecs || [];
    const missingApt = codecs.filter((c) => c.apt_package && !c.installed);
    const allOkEl = $('adv-codecs-all-ok');
    const instAllBtn = $('btn-adv-install-all-codecs');
    const instAllLbl = $('btn-adv-install-all-lbl');
    if (allOkEl) allOkEl.classList.toggle('hidden', missingApt.length > 0 || !codecs.length);
    if (instAllBtn) instAllBtn.classList.toggle('hidden', missingApt.length === 0);
    if (instAllLbl && missingApt.length > 0) {
      instAllLbl.textContent = `Doinstaluj brakujące (${missingApt.length})`;
    }

    list.innerHTML = codecs.map((c) => {
      const statusHtml = c.installed
        ? `<span class="tool-ok">${c.native_builtin ? 'WBUDOWANY' : 'ZAINSTALOWANY'}</span>`
        : `<button type="button" class="btn btn-sm btn-primary btn-inst-codec-row" data-cid="${escapeHtml(c.id)}" ${c.installing ? 'disabled' : ''}>${c.installing ? 'Instalowanie…' : (c.apt_package ? 'Zainstaluj (APT)' : 'Instrukcja / Info')}</button>`;
      return `<div class="adv-codec-row">
        <div class="adv-codec-info">
          <strong>${escapeHtml(c.name)}</strong>
          <span>${escapeHtml(c.description)}</span>
          <span style="color:#6d7588">Kategorie: ${escapeHtml(c.categories)}${c.resolved_path ? ' • ' + escapeHtml(c.resolved_path) : ''}</span>
        </div>
        ${statusHtml}
      </div>`;
    }).join('');
    list.querySelectorAll('.btn-inst-codec-row').forEach((b) => {
      b.onclick = () => triggerCodecInstall(b.dataset.cid, false);
    });
  }

  async function triggerCodecInstall(codecId, silent) {
    if (!silent && $('adv-codecs-msg')) {
      $('adv-codecs-msg').textContent = `Instalowanie kodera (${codecId})…`;
      $('adv-codecs-msg').className = 'auth-msg';
    }
    try {
      const res = await apiFetch('/api/advanced/codecs/install', {
        method: 'POST',
        body: JSON.stringify({ codec_id: codecId }),
      }).then((r) => r.json());
      if (Array.isArray(res.codecs)) state.advCodecs = res.codecs;
      if (!silent && $('adv-codecs-msg')) {
        $('adv-codecs-msg').textContent = res.message || res.error || 'Zakończono.';
        $('adv-codecs-msg').className = res.ok ? 'auth-msg ok' : 'auth-msg err';
      }
      renderAdvCodecsModal();
      updateActiveFeatureCodecBadge();
      renderAdvancedFeatureList();
    } catch (e) {
      if (!silent && $('adv-codecs-msg')) {
        $('adv-codecs-msg').textContent = 'Błąd instalacji kodera: ' + e;
        $('adv-codecs-msg').className = 'auth-msg err';
      }
    }
  }

  function openAdvBuilderModal() {
    if ($('adv-builder-modal')) $('adv-builder-modal').classList.remove('hidden');
    if ($('cb-msg')) $('cb-msg').textContent = '';
  }

  // Event wiring for PC Advanced Mode
  if ($('btn-advanced-mode')) $('btn-advanced-mode').onclick = () => setAdvancedModeOpen(!state.advancedOpen);
  if ($('btn-adv-close')) $('btn-adv-close').onclick = () => setAdvancedModeOpen(false);
  if ($('adv-search-input')) $('adv-search-input').addEventListener('input', renderAdvancedFeatureList);
  if ($('btn-adv-codecs')) $('btn-adv-codecs').onclick = openAdvCodecsModal;
  if ($('btn-adv-codecs-close')) $('btn-adv-codecs-close').onclick = () => $('adv-codecs-modal').classList.add('hidden');
  if ($('btn-adv-install-all-codecs')) $('btn-adv-install-all-codecs').onclick = () => triggerCodecInstall('all', false);
  if ($('btn-adv-install-codec')) $('btn-adv-install-codec').onclick = () => {
    const cid = $('btn-adv-install-codec').dataset.codecId;
    if (cid) triggerCodecInstall(cid, false);
  };
  if ($('btn-adv-tune-default')) $('btn-adv-tune-default').onclick = () => {
    const f = getAllAdvancedFeatures().find((x) => x.id === state.advActiveFeatureId);
    if (f) applyFeatureRfDefaults(f);
  };
  if ($('btn-adv-reset')) $('btn-adv-reset').onclick = () => {
    const f = getAllAdvancedFeatures().find((x) => x.id === state.advActiveFeatureId);
    if (!f) return;
    state.advFrames = [];
    renderAdvancedFrames();
    sendAdvancedConfig(null, {});
    setTimeout(() => sendAdvancedConfig(f.id, getFeatureParams(f)), 60);
  };
  if ($('btn-adv-stop')) $('btn-adv-stop').onclick = deactivateAdvancedFeature;
  if ($('btn-adv-media-audio')) $('btn-adv-media-audio').onclick = () => {
    toggleAudio();
    setTimeout(syncAdvancedMediaAudioBtn, 150);
  };
  if ($('btn-adv-media-clear')) $('btn-adv-media-clear').onclick = () => {
    if (['hi_sstv', 'sat_noaa_apt', 'sat_meteor_lrpt'].includes(state.advActiveFeatureId)) {
      clearSstvGalleryAndDecoder();
    }
    clearAdvancedMediaCanvas('Wyczyszczono bufor obrazu — oczekiwanie na kolejne linie/klatki…');
  };
  if ($('btn-adv-media-save')) $('btn-adv-media-save').onclick = () => {
    const img = $('adv-media-img');
    const cvs = $('adv-media-canvas');
    let dataUrl = null;
    if (img && !img.classList.contains('hidden') && img.src) dataUrl = img.src;
    else if (cvs) dataUrl = cvs.toDataURL('image/png');
    if (!dataUrl) return;
    const a = document.createElement('a');
    a.href = dataUrl;
    a.download = `mandarinsdr-${state.advActiveFeatureId || 'video'}-${Date.now()}.png`;
    a.click();
  };
  if ($('btn-adv-media-fs')) $('btn-adv-media-fs').onclick = () => {
    const vp = $('adv-media-viewport');
    if (!vp) return;
    if (document.fullscreenElement) document.exitFullscreen().catch(() => { });
    else if (vp.requestFullscreen) vp.requestFullscreen().catch(() => { });
  };
  document.querySelectorAll('#iptv-cat-tabs [data-iptv-cat]').forEach((btn) => {
    btn.onclick = () => loadIptvCatalog(btn.dataset.iptvCat);
  });
  if ($('iptv-search-input')) {
    $('iptv-search-input').oninput = () => renderIptvChannelGrid();
  }
  if ($('btn-iptv-refresh')) {
    $('btn-iptv-refresh').onclick = () => loadIptvCatalog(iptvState.category, { refresh: true });
  }
  if ($('btn-iptv-play-url')) {
    $('btn-iptv-play-url').onclick = () => {
      const url = ($('iptv-custom-url')?.value || '').trim();
      if (!url) return;
      playIptvChannel({ name: url, url, group: 'Własny URL', country: '' });
    };
  }
  if ($('btn-iptv-load-m3u')) {
    $('btn-iptv-load-m3u').onclick = () => {
      const url = ($('iptv-custom-url')?.value || '').trim();
      if (!url) return;
      loadIptvCatalog('custom', { customM3u: url });
    };
  }
  if ($('btn-iptv-stop')) $('btn-iptv-stop').onclick = () => stopIptvPlayback(false);
  if ($('btn-iptv-fs')) $('btn-iptv-fs').onclick = () => {
    const vid = $('iptv-video');
    if (!vid) return;
    if (document.fullscreenElement) document.exitFullscreen().catch(() => { });
    else if (vid.requestFullscreen) vid.requestFullscreen().catch(() => { });
  };

  // ============================================================================
  // FULL-SCREEN IPTV SET-TOP-BOX DECODER MODE (Inspired by dekode app)
  // Instant neighboring-channel preloading (prev + next warm HLS slots) + Honest EPG!
  // ============================================================================
  const decTv = {
    open: false,
    epgOpen: false,
    channels: [],
    currentIndex: 0,
    previewIndex: 0,
    slots: new Map(), // url -> { url, ch, video, hls, ready, failed }
    activeSlot: null,
    userMuted: false,
    userVolume: 1.0,
    preloadTimer: null,
    osdTimer: null,
    clockTimer: null,
    epgTickTimer: null,
    numBuf: '',
    numTimer: null,
    volTimer: null,
    currentEpg: null,
    epgLoading: false,
    epgCache: {},
  };

  function decFormatHm(ts) {
    const d = new Date(ts * 1000);
    return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
  }

  function decFormatDur(sec) {
    const s = Math.max(0, Math.floor(sec));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const r = s % 60;
    const pad = (n) => String(n).padStart(2, '0');
    return h > 0 ? `${h}:${pad(m)}:${pad(r)}` : `${pad(m)}:${pad(r)}`;
  }

  function decUpdateClock() {
    const now = new Date();
    if ($('dec-osd-clock')) {
      $('dec-osd-clock').textContent = `${String(now.getHours()).padStart(2, '0')}:${String(now.getMinutes()).padStart(2, '0')}`;
    }
    if ($('dec-osd-date')) {
      const days = ['niedz.', 'pon.', 'wt.', 'śr.', 'czw.', 'pt.', 'sob.'];
      const months = ['sty.', 'lut.', 'mar.', 'kwi.', 'maj', 'cze.', 'lip.', 'sie.', 'wrz.', 'paź.', 'lis.', 'gru.'];
      $('dec-osd-date').textContent = `${days[now.getDay()]}, ${now.getDate()} ${months[now.getMonth()]}`;
    }
  }

  function decTriggerOsd(durationMs = 5200) {
    const scr = $('iptv-decoder-screen');
    if (!scr || !decTv.open) return;
    scr.classList.add('show-osd');
    clearTimeout(decTv.osdTimer);
    if (!decTv.epgOpen) {
      decTv.osdTimer = setTimeout(() => {
        if (!decTv.epgOpen) scr.classList.remove('show-osd');
      }, durationMs);
    }
  }

  async function decFetchEpg(ch) {
    if (!ch) return null;
    const key = `${ch.tvg_id || ''}|${ch.name}|${ch.group || ''}`;
    const cached = decTv.epgCache[key];
    if (cached && Date.now() - cached.at < 10 * 60 * 1000) return cached.data;
    try {
      const qs = new URLSearchParams();
      qs.set('name', ch.name || 'IPTV');
      if (ch.tvg_id) qs.set('tvg_id', ch.tvg_id);
      if (ch.group) qs.set('group', ch.group);
      const data = await apiFetch(`/api/iptv/epg?${qs.toString()}`).then((r) => r.json());
      decTv.epgCache[key] = { at: Date.now(), data };
      return data;
    } catch (_) {
      return null;
    }
  }

  function decRenderOsdEpgTick() {
    const tlRow = $('dec-osd-timeline-row');
    if (decTv.epgLoading) {
      if (tlRow) tlRow.classList.add('hidden');
      if ($('dec-osd-prog-title')) $('dec-osd-prog-title').textContent = 'Sprawdzanie EPG…';
      if ($('dec-osd-prog-type')) $('dec-osd-prog-type').textContent = '';
      if ($('dec-osd-next-row')) $('dec-osd-next-row').textContent = '';
      return;
    }

    const epg = decTv.currentEpg;
    const nowS = Math.floor(Date.now() / 1000);
    let cur = null;
    let next = null;
    if (epg && epg.has_epg !== false && Array.isArray(epg.programs) && epg.programs.length) {
      cur = epg.programs.find((p) => p.start_ts <= nowS && p.stop_ts > nowS) || epg.programs[0];
      const idx = epg.programs.indexOf(cur);
      if (idx >= 0 && idx + 1 < epg.programs.length) next = epg.programs[idx + 1];
    }

    if (cur) {
      if (tlRow) tlRow.classList.remove('hidden');
      const dur = Math.max(60, cur.stop_ts - cur.start_ts);
      const elapsed = Math.max(0, Math.min(dur, nowS - cur.start_ts));
      const pct = Math.max(0, Math.min(100, (elapsed / dur) * 100));
      if ($('dec-osd-prog-title')) $('dec-osd-prog-title').textContent = cur.title || 'Brak informacji EPG';
      if ($('dec-osd-prog-type')) $('dec-osd-prog-type').textContent = cur.category ? ` | ${cur.category}` : '';
      if ($('dec-osd-elapsed')) $('dec-osd-elapsed').textContent = decFormatDur(elapsed);
      if ($('dec-osd-duration')) $('dec-osd-duration').textContent = decFormatDur(dur);
      if ($('dec-osd-progress')) $('dec-osd-progress').style.width = `${pct.toFixed(1)}%`;
      if ($('dec-osd-next-row')) {
        $('dec-osd-next-row').textContent = next
          ? `Następnie (${decFormatHm(next.start_ts)}): ${next.title}`
          : '';
      }
    } else {
      // Never fabricate EPG — display clear "Brak informacji EPG" and hide timeline!
      if (tlRow) tlRow.classList.add('hidden');
      if ($('dec-osd-prog-title')) $('dec-osd-prog-title').textContent = 'Brak informacji EPG';
      if ($('dec-osd-prog-type')) $('dec-osd-prog-type').textContent = '';
      if ($('dec-osd-next-row')) $('dec-osd-next-row').textContent = '';
    }
  }

  function decDetectVideoTech(vidEl) {
    const vid = vidEl || (decTv.activeSlot && decTv.activeSlot.video);
    if (!vid || !vid.videoWidth) return;
    const w = vid.videoWidth;
    const h = vid.videoHeight;
    const badge = $('dec-osd-res-badge');
    if (badge) {
      if (w >= 3840 || h >= 2160) {
        badge.textContent = '4K UHD';
        badge.classList.remove('hidden');
      } else if (w >= 1280 || h >= 720) {
        badge.textContent = h >= 1080 ? 'FULL HD' : 'HD';
        badge.classList.remove('hidden');
      } else {
        badge.classList.add('hidden');
      }
    }
    const baseTxt = `Rozdzielczość: ${w}×${h}`;
    if ($('dec-osd-tech')) $('dec-osd-tech').textContent = `${baseTxt} • Sterowanie: ↑/↓ kanały, 0-9 numer, E przewodnik EPG, Esc wyjście`;
    if (vid.getVideoPlaybackQuality) {
      const q0 = vid.getVideoPlaybackQuality();
      const t0 = performance.now();
      setTimeout(() => {
        if (!decTv.open || !decTv.activeSlot || decTv.activeSlot.video !== vid || !vid.videoWidth) return;
        const q1 = vid.getVideoPlaybackQuality();
        const dt = (performance.now() - t0) / 1000;
        let fps = dt > 0.2 ? Math.round((q1.totalVideoFrames - q0.totalVideoFrames) / dt) : 0;
        if (fps > 55 && fps < 65) fps = 60;
        else if (fps > 45 && fps < 55) fps = 50;
        else if (fps > 27 && fps < 33) fps = 30;
        else if (fps > 22 && fps < 26) fps = 25;
        if ($('dec-osd-tech')) {
          $('dec-osd-tech').textContent = `${baseTxt}${fps > 0 ? ` • ${fps} FPS` : ''} • Sterowanie: ↑/↓ kanały, 0-9 numer, E przewodnik EPG, Esc wyjście`;
        }
      }, 750);
    }
  }

  function decDestroySlot(slot) {
    if (!slot) return;
    if (slot.hls) {
      try { slot.hls.destroy(); } catch (_) { }
      slot.hls = null;
    }
    if (slot.video) {
      try {
        slot.video.pause();
        slot.video.removeAttribute('src');
        slot.video.load();
        if (slot.video.parentElement) slot.video.parentElement.removeChild(slot.video);
      } catch (_) { }
      slot.video = null;
    }
  }

  function decDestroyAllSlots() {
    clearTimeout(decTv.preloadTimer);
    for (const slot of decTv.slots.values()) {
      decDestroySlot(slot);
    }
    decTv.slots.clear();
    decTv.activeSlot = null;
    const stage = $('dec-video-stage');
    if (stage) stage.innerHTML = '';
  }

  function decCreateSlot(ch, isActive) {
    const stage = $('dec-video-stage');
    if (!stage || !ch || !ch.url) return null;

    const vid = document.createElement('video');
    vid.className = 'dec-slot-video' + (isActive ? ' is-active' : '');
    vid.autoplay = true;
    vid.playsInline = true;
    vid.muted = !isActive || decTv.userMuted;
    vid.volume = decTv.userVolume;
    stage.appendChild(vid);

    const slot = {
      url: ch.url,
      ch,
      video: vid,
      hls: null,
      ready: false,
      failed: false,
      failMsg: '',
    };
    decTv.slots.set(ch.url, slot);

    vid.addEventListener('canplay', () => {
      slot.ready = true;
      if (decTv.open && decTv.activeSlot === slot) {
        if ($('dec-loader')) $('dec-loader').classList.add('hidden');
        decDetectVideoTech(vid);
      }
    });
    vid.addEventListener('playing', () => {
      slot.ready = true;
      slot.failed = false;
      if (decTv.open && decTv.activeSlot === slot) {
        if ($('dec-loader')) $('dec-loader').classList.add('hidden');
        decDetectVideoTech(vid);
      }
    });
    // No buffering spinner or text overlay on waiting — keep clean pure-black screen!
    vid.addEventListener('waiting', () => {
      if (decTv.open && decTv.activeSlot === slot && !slot.failed && $('dec-loader')) {
        $('dec-loader').classList.add('hidden');
      }
    });

    const proxied = buildIptvProxyUrl(ch.url);
    const isDirect = /\.(mp4|webm|ogg)(\?|$)/i.test(ch.url);
    if (isDirect) {
      vid.src = proxied;
      vid.play().catch(() => { });
      return slot;
    }

    ensureHlsJsLoaded().then((HlsLib) => {
      // Ensure slot wasn't evicted while HLS.js was loading
      if (!decTv.open || decTv.slots.get(ch.url) !== slot || !slot.video) return;
      if (HlsLib && HlsLib.isSupported()) {
        const hls = new HlsLib({
          enableWorker: true,
          lowLatencyMode: true,
          startFragPrefetch: true,
          liveSyncDurationCount: 1,
          maxBufferLength: 6,
          maxMaxBufferLength: 10,
          backBufferLength: 2,
          capLevelToPlayerSize: true,
        });
        slot.hls = hls;
        hls.loadSource(proxied);
        hls.attachMedia(vid);
        hls.on(HlsLib.Events.MANIFEST_PARSED, () => {
          vid.play().catch(() => { });
        });
        hls.on(HlsLib.Events.FRAG_BUFFERED, () => {
          // Ensure preloaded prev/next slots keep playing muted so cutover is truly 0 ms!
          if (decTv.open && slot.video && slot.video.paused) {
            slot.video.play().catch(() => { });
          }
        });
        hls.on(HlsLib.Events.ERROR, (_ev, data) => {
          if (data && data.fatal) {
            if (data.type === HlsLib.ErrorTypes.MEDIA_ERROR) {
              hls.recoverMediaError();
            } else {
              slot.failed = true;
              slot.failMsg = `Strumień niedostępny (${data.details || 'błąd sieci'}) — użyj ↑/↓ aby zmienić kanał`;
              if (decTv.open && decTv.activeSlot === slot) {
                if ($('dec-loader')) $('dec-loader').classList.remove('hidden');
                if ($('dec-loader-status')) $('dec-loader-status').textContent = slot.failMsg;
              }
            }
          }
        });
      } else if (vid.canPlayType('application/vnd.apple.mpegurl')) {
        vid.src = proxied;
        vid.play().catch(() => { });
      }
    });

    return slot;
  }

  function decSyncNeighborPreloads() {
    if (!decTv.open || !decTv.channels.length) return;
    const n = decTv.channels.length;
    const cur = decTv.currentIndex;
    const nextIdx = (cur + 1) % n;
    const prevIdx = (cur - 1 + n) % n;

    const keepUrls = new Set();
    const curCh = decTv.channels[cur];
    const nextCh = n > 1 ? decTv.channels[nextIdx] : null;
    const prevCh = n > 2 ? decTv.channels[prevIdx] : null;

    if (curCh) keepUrls.add(curCh.url);
    if (nextCh) keepUrls.add(nextCh.url);
    if (prevCh) keepUrls.add(prevCh.url);

    // Evict any slots outside {prev, current, next} so max 3 warm streams run at once
    for (const [url, slot] of Array.from(decTv.slots.entries())) {
      if (!keepUrls.has(url)) {
        decDestroySlot(slot);
        decTv.slots.delete(url);
      }
    }

    // Warm-preload NEXT and PREV channels silently (muted, decoded, ready for 0ms instant cutover!)
    for (const neighbor of [nextCh, prevCh]) {
      if (!neighbor || !neighbor.url) continue;
      if (!decTv.slots.has(neighbor.url)) {
        decCreateSlot(neighbor, false);
      }
      // Also prefetch EPG for neighbors so OSD program info is instant too!
      decFetchEpg(neighbor);
    }
  }

  async function decPlayIndex(idx) {
    if (!decTv.channels.length) return;
    const n = decTv.channels.length;
    decTv.currentIndex = ((idx % n) + n) % n;
    decTv.previewIndex = decTv.currentIndex;
    const ch = decTv.channels[decTv.currentIndex];
    const chNum = decTv.currentIndex + 1;

    // Update OSD station info immediately
    if ($('dec-osd-st-name')) $('dec-osd-st-name').textContent = `${chNum}. ${ch.name}`;
    const logoImg = $('dec-osd-st-logo-img');
    const logoFb = $('dec-osd-st-logo-fb');
    if (logoImg && logoFb) {
      const optLogo = optIptvLogoUrl(ch.logo);
      if (optLogo) {
        logoImg.src = optLogo;
        logoImg.classList.remove('hidden');
        logoFb.classList.add('hidden');
        logoImg.onerror = () => {
          logoImg.classList.add('hidden');
          logoFb.textContent = (ch.name || 'TV').replace(/[^A-Za-z0-9]/g, '').slice(0, 3).toUpperCase() || 'TV';
          logoFb.classList.remove('hidden');
        };
      } else {
        logoImg.classList.add('hidden');
        logoFb.textContent = (ch.name || 'TV').replace(/[^A-Za-z0-9]/g, '').slice(0, 3).toUpperCase() || 'TV';
        logoFb.classList.remove('hidden');
      }
    }
    if ($('dec-loader-channel')) $('dec-loader-channel').textContent = `${chNum}. ${ch.name}`;
    if ($('dec-osd-res-badge')) $('dec-osd-res-badge').classList.add('hidden');

    // Check if EPG is already cached (instant display!) or fetch asynchronously
    const epgCacheKey = `${ch.tvg_id || ''}|${ch.name}|${ch.group || ''}`;
    const cachedEpg = decTv.epgCache[epgCacheKey];
    if (cachedEpg && Date.now() - cachedEpg.at < 10 * 60 * 1000) {
      decTv.currentEpg = cachedEpg.data;
      decTv.epgLoading = false;
      decRenderOsdEpgTick();
    } else {
      decTv.currentEpg = null;
      decTv.epgLoading = true;
      decRenderOsdEpgTick();
      decFetchEpg(ch).then((epgData) => {
        if (decTv.open && decTv.channels[decTv.currentIndex]?.url === ch.url) {
          decTv.currentEpg = epgData;
          decTv.epgLoading = false;
          decRenderOsdEpgTick();
        }
      });
    }

    decTriggerOsd(5000);
    if (decTv.epgOpen) {
      decRenderEpgChannelList();
      decShowEpgScheduleFor(decTv.currentIndex);
    }

    // Mute and hide previous active slot (keeping it warm if it's now prev/next neighbor!)
    for (const s of decTv.slots.values()) {
      if (s.video) {
        s.video.muted = true;
        s.video.classList.remove('is-active');
      }
    }

    // Check warm preload cache for instant 0ms switch!
    let slot = decTv.slots.get(ch.url);
    if (slot && slot.failed) {
      decDestroySlot(slot);
      decTv.slots.delete(ch.url);
      slot = null;
    }

    // Pure black screen while loading — NEVER show buffering spinner or text overlay!
    if ($('dec-loader')) $('dec-loader').classList.add('hidden');

    let instantHit = false;
    if (slot && slot.video) {
      decTv.activeSlot = slot;
      slot.video.classList.add('is-active');
      slot.video.muted = decTv.userMuted;
      slot.video.volume = decTv.userVolume;
      slot.video.play().catch(() => { });
      if (slot.ready || slot.video.readyState >= 2) {
        instantHit = true;
        decDetectVideoTech(slot.video);
      }
    } else {
      slot = decCreateSlot(ch, true);
      decTv.activeSlot = slot;
    }

    // Immediately warm-preload neighboring prev (i-1) & next (i+1) channels for instant 0 ms zapping!
    clearTimeout(decTv.preloadTimer);
    decTv.preloadTimer = setTimeout(() => {
      decSyncNeighborPreloads();
    }, instantHit ? 50 : 120);
  }

  function decRenderEpgChannelList() {
    const box = $('dec-epg-channels');
    if (!box) return;
    const q = ($('dec-epg-search-input')?.value || '').trim().toLowerCase();
    const rows = decTv.channels
      .map((ch, idx) => ({ ch, idx }))
      .filter(({ ch, idx }) => {
        if (!q) return true;
        return `${idx + 1} ${ch.name} ${ch.group}`.toLowerCase().includes(q);
      });
    if ($('dec-epg-count')) $('dec-epg-count').textContent = `${rows.length} kanałów`;
    if (!rows.length) {
      box.innerHTML = '<div class="mode-desc" style="padding:12px">Brak kanałów pasujących do wyszukiwania.</div>';
      return;
    }
    box.innerHTML = rows.map(({ ch, idx }) => {
      const isPlay = idx === decTv.currentIndex;
      const isSel = idx === decTv.previewIndex;
      const optLogo = optIptvLogoUrl(ch.logo);
      const logo = optLogo
        ? `<img class="dec-epg-ch-logo" src="${escapeHtml(optLogo)}" loading="lazy" decoding="async" alt="" onerror="this.style.display='none'" />`
        : '';
      return `<button type="button" class="dec-epg-ch-row ${isPlay ? 'playing' : ''} ${isSel ? 'selected' : ''}" data-dec-idx="${idx}">`
        + `<span class="dec-epg-ch-num tnum">${idx + 1}</span>`
        + logo
        + `<div class="dec-epg-ch-info"><strong>${escapeHtml(ch.name)}</strong><span>${escapeHtml(ch.group || 'IPTV')}${isPlay ? ' • ODTWARZANY' : ''}</span></div>`
        + `</button>`;
    }).join('');
    box.querySelectorAll('.dec-epg-ch-row').forEach((b) => {
      const idx = Number(b.dataset.decIdx);
      b.onclick = () => {
        decTv.previewIndex = idx;
        decRenderEpgChannelList();
        decShowEpgScheduleFor(idx);
      };
      b.ondblclick = () => {
        decToggleEpgDrawer(false);
        decPlayIndex(idx);
      };
    });
  }

  async function decShowEpgScheduleFor(idx) {
    const ch = decTv.channels[idx];
    if (!ch) return;
    if ($('dec-epg-sch-title')) $('dec-epg-sch-title').textContent = `Program TV — ${idx + 1}. ${ch.name}`;
    const watchBtn = $('btn-dec-epg-watch');
    if (watchBtn) {
      watchBtn.classList.remove('hidden');
      watchBtn.onclick = () => {
        decToggleEpgDrawer(false);
        decPlayIndex(idx);
      };
    }
    const listEl = $('dec-epg-sch-list');
    if (listEl) listEl.innerHTML = '<div class="mode-desc">Sprawdzanie programu TV (EPG)…</div>';

    const data = await decFetchEpg(ch);
    if (decTv.previewIndex !== idx || !listEl) return;
    const progs = (data && data.has_epg !== false && Array.isArray(data.programs)) ? data.programs : [];
    if ($('dec-epg-source-pill')) {
      $('dec-epg-source-pill').textContent = progs.length ? (data.source || 'XMLTV') : 'Brak informacji EPG';
    }
    if (!progs.length) {
      listEl.innerHTML = '<div class="mode-desc">Brak informacji EPG</div>';
      return;
    }
    const nowS = Math.floor(Date.now() / 1000);
    listEl.innerHTML = progs.map((p) => {
      const isNow = p.start_ts <= nowS && p.stop_ts > nowS;
      const pct = isNow ? Math.max(0, Math.min(100, ((nowS - p.start_ts) / Math.max(60, p.stop_ts - p.start_ts)) * 100)) : 0;
      return `<div class="dec-epg-prog-card ${isNow ? 'is-now' : ''}">`
        + `<div class="dec-epg-prog-top">`
        + `<span class="dec-epg-prog-time tnum">${decFormatHm(p.start_ts)} – ${decFormatHm(p.stop_ts)}${isNow ? ' • TERAZ NA ŻYWO' : ''}</span>`
        + (p.category ? `<span class="pill" style="font-size:10px">${escapeHtml(p.category)}</span>` : '')
        + `</div>`
        + `<strong>${escapeHtml(p.title)}</strong>`
        + (isNow ? `<div class="dec-osd-timeline-bar" style="height:4px;margin:2px 0"><div class="dec-osd-timeline-fill" style="width:${pct.toFixed(0)}%"></div></div>` : '')
        + (p.desc ? `<div class="dec-epg-prog-desc">${escapeHtml(p.desc)}</div>` : '')
        + `</div>`;
    }).join('');
  }

  function decToggleEpgDrawer(forceState) {
    const dr = $('dec-epg-drawer');
    if (!dr) return;
    decTv.epgOpen = typeof forceState === 'boolean' ? forceState : !decTv.epgOpen;
    dr.classList.toggle('hidden', !decTv.epgOpen);
    if (decTv.epgOpen) {
      decTv.previewIndex = decTv.currentIndex;
      decRenderEpgChannelList();
      decShowEpgScheduleFor(decTv.previewIndex);
    } else {
      decTriggerOsd(3500);
    }
  }

  function decShowVolumeOsd(vol, muted) {
    const box = $('dec-vol-osd');
    if (!box) return;
    const pct = muted ? 0 : Math.round(vol * 100);
    if ($('dec-vol-lbl')) $('dec-vol-lbl').textContent = muted ? 'Wyciszono' : `Głośność ${pct}%`;
    if ($('dec-vol-fill')) $('dec-vol-fill').style.width = `${pct}%`;
    if ($('btn-dec-mute')) $('btn-dec-mute').textContent = muted ? 'Wyciszony' : 'Dźwięk';
    box.classList.remove('hidden');
    clearTimeout(decTv.volTimer);
    decTv.volTimer = setTimeout(() => box.classList.add('hidden'), 1800);
  }

  async function openIptvDecoderMode() {
    // Remember active channel before stopping inline player & mute WebSDR audio cleanly
    const prevUrl = iptvState.activeUrl;
    stopIptvPlayback(true);
    if (state.audioActive && typeof toggleAudio === 'function') toggleAudio();
    decDestroyAllSlots();

    if (!iptvState.channels.length) {
      await loadIptvCatalog(iptvState.category || 'pl');
    }
    decTv.channels = iptvState.channels.slice();
    decTv.open = true;
    decTv.epgOpen = false;
    if ($('dec-epg-drawer')) $('dec-epg-drawer').classList.add('hidden');
    if ($('iptv-decoder-screen')) $('iptv-decoder-screen').classList.remove('hidden');

    document.querySelectorAll('#dec-epg-cats [data-dec-cat]').forEach((b) => {
      b.classList.toggle('active', b.dataset.decCat === iptvState.category);
    });

    decUpdateClock();
    clearInterval(decTv.clockTimer);
    clearInterval(decTv.epgTickTimer);
    decTv.clockTimer = setInterval(decUpdateClock, 10000);
    decTv.epgTickTimer = setInterval(decRenderOsdEpgTick, 1000);

    const startIdx = prevUrl
      ? Math.max(0, decTv.channels.findIndex((c) => c.url === prevUrl))
      : 0;
    if (decTv.channels.length) {
      decPlayIndex(startIdx);
    } else {
      decToggleEpgDrawer(true);
    }
  }

  function closeIptvDecoderMode() {
    if (!decTv.open) return;
    decTv.open = false;
    decTv.epgOpen = false;
    clearTimeout(decTv.osdTimer);
    clearTimeout(decTv.numTimer);
    clearTimeout(decTv.volTimer);
    clearTimeout(decTv.preloadTimer);
    clearInterval(decTv.clockTimer);
    clearInterval(decTv.epgTickTimer);
    decDestroyAllSlots();
    if (document.fullscreenElement) document.exitFullscreen().catch(() => { });
    if ($('iptv-decoder-screen')) $('iptv-decoder-screen').classList.add('hidden');
  }

  if ($('btn-iptv-decoder-mode')) $('btn-iptv-decoder-mode').onclick = openIptvDecoderMode;
  if ($('btn-iptv-exit-normal')) $('btn-iptv-exit-normal').onclick = () => exitLocalIptvMode({ resumeAudio: true });
  if ($('btn-dec-exit')) $('btn-dec-exit').onclick = closeIptvDecoderMode;
  if ($('btn-dec-epg')) $('btn-dec-epg').onclick = () => decToggleEpgDrawer();
  if ($('btn-dec-epg-close')) $('btn-dec-epg-close').onclick = () => decToggleEpgDrawer(false);
  if ($('btn-dec-ch-prev')) $('btn-dec-ch-prev').onclick = () => decPlayIndex(decTv.currentIndex - 1);
  if ($('btn-dec-ch-next')) $('btn-dec-ch-next').onclick = () => decPlayIndex(decTv.currentIndex + 1);
  if ($('btn-dec-mute')) $('btn-dec-mute').onclick = () => {
    decTv.userMuted = !decTv.userMuted;
    const v = decTv.activeSlot && decTv.activeSlot.video;
    if (v) v.muted = decTv.userMuted;
    decShowVolumeOsd(decTv.userVolume, decTv.userMuted);
  };
  if ($('btn-dec-fs')) $('btn-dec-fs').onclick = () => {
    const scr = $('iptv-decoder-screen');
    if (!scr) return;
    if (document.fullscreenElement) document.exitFullscreen().catch(() => { });
    else if (scr.requestFullscreen) scr.requestFullscreen().catch(() => { });
  };
  if ($('dec-epg-search-input')) $('dec-epg-search-input').oninput = decRenderEpgChannelList;
  document.querySelectorAll('#dec-epg-cats [data-dec-cat]').forEach((btn) => {
    btn.onclick = async () => {
      const cat = btn.dataset.decCat;
      document.querySelectorAll('#dec-epg-cats [data-dec-cat]').forEach((b) => b.classList.toggle('active', b === btn));
      await loadIptvCatalog(cat);
      decTv.channels = iptvState.channels.slice();
      decTv.previewIndex = 0;
      decRenderEpgChannelList();
      if (decTv.channels.length) decShowEpgScheduleFor(0);
    };
  });
  if ($('iptv-decoder-screen')) {
    $('iptv-decoder-screen').addEventListener('mousemove', () => decTriggerOsd(4500));
    $('iptv-decoder-screen').addEventListener('click', (e) => {
      if (e.target && (e.target.classList.contains('dec-slot-video') || e.target.classList.contains('dec-video-wrap'))) {
        decTriggerOsd(5000);
      }
    });
  }
  document.addEventListener('keydown', (e) => {
    if (!decTv.open) return;
    if (document.activeElement && document.activeElement.id === 'dec-epg-search-input') {
      if (e.key === 'Escape') {
        document.activeElement.blur();
        decToggleEpgDrawer(false);
      }
      return;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      if (decTv.epgOpen) decToggleEpgDrawer(false);
      else closeIptvDecoderMode();
      return;
    }
    if (e.key === 'e' || e.key === 'E' || e.key === 'g' || e.key === 'G') {
      e.preventDefault();
      decToggleEpgDrawer();
      return;
    }
    if (e.key === 'f' || e.key === 'F') {
      e.preventDefault();
      $('btn-dec-fs')?.click();
      return;
    }
    if (e.key === 'i' || e.key === 'I') {
      e.preventDefault();
      decTriggerOsd(6000);
      return;
    }
    if (e.key === 'm' || e.key === 'M') {
      e.preventDefault();
      $('btn-dec-mute')?.click();
      return;
    }
    if (e.key === 'ArrowDown' || e.key === 'PageDown') {
      e.preventDefault();
      if (decTv.epgOpen) {
        decTv.previewIndex = (decTv.previewIndex + 1) % Math.max(1, decTv.channels.length);
        decRenderEpgChannelList();
        decShowEpgScheduleFor(decTv.previewIndex);
      } else {
        decPlayIndex(decTv.currentIndex + 1);
      }
      return;
    }
    if (e.key === 'ArrowUp' || e.key === 'PageUp') {
      e.preventDefault();
      if (decTv.epgOpen) {
        const n = Math.max(1, decTv.channels.length);
        decTv.previewIndex = (decTv.previewIndex - 1 + n) % n;
        decRenderEpgChannelList();
        decShowEpgScheduleFor(decTv.previewIndex);
      } else {
        decPlayIndex(decTv.currentIndex - 1);
      }
      return;
    }
    if (e.key === 'Enter' && decTv.epgOpen) {
      e.preventDefault();
      decToggleEpgDrawer(false);
      decPlayIndex(decTv.previewIndex);
      return;
    }
    if ((e.key === 'ArrowLeft' || e.key === 'ArrowRight') && !decTv.epgOpen) {
      e.preventDefault();
      decTv.userMuted = false;
      decTv.userVolume = Math.max(0, Math.min(1, decTv.userVolume + (e.key === 'ArrowRight' ? 0.1 : -0.1)));
      const v = decTv.activeSlot && decTv.activeSlot.video;
      if (v) {
        v.muted = false;
        v.volume = decTv.userVolume;
      }
      decShowVolumeOsd(decTv.userVolume, decTv.userMuted);
      return;
    }
    if (/^[0-9]$/.test(e.key) && !decTv.epgOpen) {
      e.preventDefault();
      decTv.numBuf = (decTv.numBuf + e.key).slice(-3);
      const osd = $('dec-num-osd');
      if (osd) {
        osd.textContent = `CH ${decTv.numBuf}`;
        osd.classList.remove('hidden');
      }
      clearTimeout(decTv.numTimer);
      decTv.numTimer = setTimeout(() => {
        const num = parseInt(decTv.numBuf, 10);
        decTv.numBuf = '';
        if (osd) osd.classList.add('hidden');
        if (num >= 1 && num <= decTv.channels.length) {
          decPlayIndex(num - 1);
        }
      }, 950);
    }
  });

  // ============================================================================
  // ADMIN SETTINGS: EDITABLE IPTV CHANNEL LIST & 30-SECOND SEQUENTIAL SCANNER
  // ============================================================================
  const admIptvState = {
    channels: [],
    blockedCount: 0,
    scan: null,
    lastRemovedCount: 0,
  };

  function invalidateIptvPlayerList() {
    iptvState.loadedOnce = false;
    if (state.iptvLocalMode || (state.advancedOpen && state.advActiveFeatureId === 'tv_iptv')) {
      loadIptvCatalog(iptvState.category || 'pl', { refresh: true });
    }
  }

  async function loadAdminIptvManager(autoInit = false) {
    if (!state.user || state.user.role !== 'admin') return;
    const listEl = $('adm-iptv-ch-list');
    if (listEl && !admIptvState.channels.length) {
      listEl.innerHTML = '<div class="mode-desc" style="padding:12px 0">Ładowanie i synchronizowanie listy kanałów IPTV…</div>';
    }
    try {
      const qs = autoInit ? '?init=1' : '';
      const res = await apiFetch(`/api/admin/iptv/channels${qs}`).then((r) => r.json());
      if (res && res.ok) {
        admIptvState.channels = Array.isArray(res.channels) ? res.channels : [];
        admIptvState.blockedCount = Number(res.blocked_count || 0);
        if ($('adm-iptv-blocked-cnt')) $('adm-iptv-blocked-cnt').textContent = String(admIptvState.blockedCount);
        renderAdminIptvList();
        if (res.scan) applyAdminIptvScanUi(res.scan, { skipReload: true });
      }
    } catch (e) {
      if ($('adm-iptv-msg')) $('adm-iptv-msg').textContent = 'Błąd ładowania listy IPTV: ' + e;
    }
  }

  function applyAdminIptvScanUi(scan, opts = {}) {
    if (!scan) return;
    const prevRunning = !!(admIptvState.scan && admIptvState.scan.running);
    const prevRemoved = admIptvState.lastRemovedCount || 0;
    admIptvState.scan = scan;
    admIptvState.lastRemovedCount = Number(scan.removed_count || 0);

    const pill = $('adm-iptv-scan-pill');
    const startBtn = $('btn-adm-iptv-scan-start');
    const stopBtn = $('btn-adm-iptv-scan-stop');
    const box = $('adm-iptv-scan-progress-box');
    const msgEl = $('adm-iptv-scan-msg');
    const cntEl = $('adm-iptv-scan-counters');
    const fillEl = $('adm-iptv-scan-fill');
    const logEl = $('adm-iptv-scan-log');

    if (pill) {
      pill.textContent = scan.running ? `SKANOWANIE ${scan.checked}/${scan.total}` : 'Bezczynny';
      pill.classList.toggle('pill-accent', !!scan.running);
    }
    if (startBtn) startBtn.disabled = !!scan.running;
    if (stopBtn) stopBtn.classList.toggle('hidden', !scan.running);
    if (box) box.classList.toggle('hidden', !scan.running && scan.checked === 0 && !(scan.recent_log && scan.recent_log.length));
    if (msgEl) msgEl.textContent = scan.message || '';
    if (cntEl) cntEl.textContent = `${scan.checked} / ${scan.total} • OK: ${scan.ok_count} • Usunięte: ${scan.removed_count}`;
    if (fillEl) {
      const pct = scan.total > 0 ? Math.min(100, (scan.checked / scan.total) * 100) : 0;
      fillEl.style.width = `${pct.toFixed(1)}%`;
    }
    if (logEl && Array.isArray(scan.recent_log)) {
      logEl.innerHTML = scan.recent_log.map((line) => {
        const cls = line.startsWith('✓') ? 'ok-line' : (line.startsWith('✕') ? 'del-line' : '');
        return `<div class="${cls}">${escapeHtml(line)}</div>`;
      }).join('');
    }

    // Refresh editable list whenever a channel was deleted or scan finished
    if (!opts.skipReload && (scan.removed_count > prevRemoved || (prevRunning && !scan.running))) {
      loadAdminIptvManager(false);
      invalidateIptvPlayerList();
    }
  }

  function openAdminIptvEditForm(ch = null) {
    const form = $('adm-iptv-edit-form');
    if (!form) return;
    form.classList.remove('hidden');
    if ($('adm-iptv-edit-msg')) $('adm-iptv-edit-msg').textContent = '';
    if (ch) {
      if ($('adm-iptv-edit-id')) $('adm-iptv-edit-id').value = ch.id;
      if ($('adm-iptv-edit-title')) $('adm-iptv-edit-title').textContent = `Edycja kanału: ${ch.name}`;
      if ($('adm-iptv-f-name')) $('adm-iptv-f-name').value = ch.name || '';
      if ($('adm-iptv-f-cat')) $('adm-iptv-f-cat').value = ch.category || 'pl';
      if ($('adm-iptv-f-group')) $('adm-iptv-f-group').value = ch.group || '';
      if ($('adm-iptv-f-country')) $('adm-iptv-f-country').value = ch.country || 'PL';
      if ($('adm-iptv-f-url')) $('adm-iptv-f-url').value = ch.url || '';
      if ($('adm-iptv-f-logo')) $('adm-iptv-f-logo').value = ch.logo || '';
      if ($('adm-iptv-f-tvgid')) $('adm-iptv-f-tvgid').value = ch.tvg_id || '';
    } else {
      if ($('adm-iptv-edit-id')) $('adm-iptv-edit-id').value = '';
      if ($('adm-iptv-edit-title')) $('adm-iptv-edit-title').textContent = 'Dodaj nowy kanał IPTV';
      if ($('adm-iptv-f-name')) $('adm-iptv-f-name').value = '';
      if ($('adm-iptv-f-cat')) $('adm-iptv-f-cat').value = ($('adm-iptv-filter-cat')?.value && $('adm-iptv-filter-cat').value !== 'all') ? $('adm-iptv-filter-cat').value : 'pl';
      if ($('adm-iptv-f-group')) $('adm-iptv-f-group').value = 'Polska';
      if ($('adm-iptv-f-country')) $('adm-iptv-f-country').value = 'PL';
      if ($('adm-iptv-f-url')) $('adm-iptv-f-url').value = '';
      if ($('adm-iptv-f-logo')) $('adm-iptv-f-logo').value = '';
      if ($('adm-iptv-f-tvgid')) $('adm-iptv-f-tvgid').value = '';
    }
    if ($('adm-iptv-f-name')) $('adm-iptv-f-name').focus();
  }

  function renderAdminIptvList() {
    const listEl = $('adm-iptv-ch-list');
    if (!listEl) return;
    const cat = $('adm-iptv-filter-cat') ? $('adm-iptv-filter-cat').value : 'all';
    const q = ($('adm-iptv-search')?.value || '').trim().toLowerCase();

    const filtered = admIptvState.channels.filter((c) => {
      if (cat && cat !== 'all') {
        if (cat === 'pl') {
          const isPl = c.category === 'pl' || String(c.country || '').toUpperCase() === 'PL' || String(c.country || '').toUpperCase() === 'ALL';
          if (!isPl) return false;
        } else if (c.category !== cat) {
          return false;
        }
      }
      if (!q) return true;
      return `${c.name} ${c.group} ${c.url} ${c.country} ${c.tvg_id || ''}`.toLowerCase().includes(q);
    });

    if ($('adm-iptv-ch-count')) {
      $('adm-iptv-ch-count').textContent = `${filtered.length} / ${admIptvState.channels.length} kanałów`;
    }
    if (!filtered.length) {
      listEl.innerHTML = '<div class="mode-desc" style="padding:12px 0">Brak kanałów w tym filtrze — kliknij „Synchronizuj FTA” lub „+ Dodaj kanał”.</div>';
      return;
    }

    listEl.innerHTML = filtered.map((ch, idx) => {
      const optLogo = optIptvLogoUrl(ch.logo);
      const logo = optLogo
        ? `<img class="adm-iptv-ch-logo" src="${escapeHtml(optLogo)}" loading="lazy" decoding="async" alt="" onerror="this.style.display='none'" />`
        : '';
      const okBadge = ch.last_check_ok === true
        ? `<span class="adm-iptv-badge-ok tnum">OK${ch.last_check_ms ? ` ${ch.last_check_ms} ms` : ''}</span>`
        : '';
      const tvgBadge = ch.tvg_id ? `<span class="pill" style="font-size:10px">EPG: ${escapeHtml(ch.tvg_id)}</span>` : '';
      return `<div class="adm-iptv-ch-row" data-adm-chid="${escapeHtml(ch.id)}">`
        + `<span class="adm-iptv-ch-num tnum">${idx + 1}.</span>`
        + logo
        + `<div class="adm-iptv-ch-info">`
        + `<div class="adm-iptv-ch-title"><strong>${escapeHtml(ch.name)}</strong><span class="pill" style="font-size:10px">${escapeHtml(ch.category.toUpperCase())} • ${escapeHtml(ch.group || '')}</span>${okBadge}${tvgBadge}</div>`
        + `<div class="adm-iptv-ch-url tnum" title="${escapeHtml(ch.url)}">${escapeHtml(ch.url)}</div>`
        + `</div>`
        + `<div class="adm-iptv-ch-acts">`
        + `<button type="button" class="btn btn-sm" data-adm-act="up" title="Przesuń wyżej">↑</button>`
        + `<button type="button" class="btn btn-sm" data-adm-act="down" title="Przesuń niżej">↓</button>`
        + `<button type="button" class="btn btn-sm" data-adm-act="edit">Edytuj</button>`
        + `<button type="button" class="btn btn-sm" style="color:#ff6961" data-adm-act="del">Usuń</button>`
        + `</div></div>`;
    }).join('');

    listEl.querySelectorAll('.adm-iptv-ch-row').forEach((row) => {
      const id = row.dataset.admChid;
      const ch = admIptvState.channels.find((c) => c.id === id);
      row.querySelectorAll('[data-adm-act]').forEach((btn) => {
        btn.onclick = async () => {
          const act = btn.dataset.admAct;
          if (act === 'edit' && ch) {
            openAdminIptvEditForm(ch);
          } else if (act === 'up' || act === 'down') {
            const res = await apiFetch(`/api/admin/iptv/channels/${encodeURIComponent(id)}/move`, {
              method: 'POST',
              body: JSON.stringify({ direction: act }),
            }).then((r) => r.json());
            if (res && Array.isArray(res.channels)) {
              admIptvState.channels = res.channels;
              renderAdminIptvList();
              invalidateIptvPlayerList();
            }
          } else if (act === 'del') {
            const res = await apiFetch(`/api/admin/iptv/channels/${encodeURIComponent(id)}`, { method: 'DELETE' }).then((r) => r.json());
            if (res && Array.isArray(res.channels)) {
              admIptvState.channels = res.channels;
              admIptvState.blockedCount = Number(res.blocked_count || 0);
              if ($('adm-iptv-blocked-cnt')) $('adm-iptv-blocked-cnt').textContent = String(admIptvState.blockedCount);
              renderAdminIptvList();
              invalidateIptvPlayerList();
            }
          }
        };
      });
    });
  }

  if ($('adm-iptv-search')) $('adm-iptv-search').oninput = renderAdminIptvList;
  if ($('adm-iptv-filter-cat')) $('adm-iptv-filter-cat').onchange = renderAdminIptvList;
  if ($('btn-adm-iptv-add-open')) $('btn-adm-iptv-add-open').onclick = () => openAdminIptvEditForm(null);
  if ($('btn-adm-iptv-edit-cancel')) $('btn-adm-iptv-edit-cancel').onclick = () => $('adm-iptv-edit-form')?.classList.add('hidden');
  if ($('adm-iptv-edit-form')) {
    $('adm-iptv-edit-form').onsubmit = async (e) => {
      e.preventDefault();
      const id = ($('adm-iptv-edit-id')?.value || '').trim();
      const payload = {
        name: ($('adm-iptv-f-name')?.value || '').trim(),
        url: ($('adm-iptv-f-url')?.value || '').trim(),
        category: $('adm-iptv-f-cat')?.value || 'pl',
        group: ($('adm-iptv-f-group')?.value || '').trim(),
        country: ($('adm-iptv-f-country')?.value || '').trim(),
        logo: ($('adm-iptv-f-logo')?.value || '').trim() || null,
        tvg_id: ($('adm-iptv-f-tvgid')?.value || '').trim() || null,
      };
      if ($('adm-iptv-edit-msg')) $('adm-iptv-edit-msg').textContent = 'Zapisywanie…';
      try {
        const url = id ? `/api/admin/iptv/channels/${encodeURIComponent(id)}` : '/api/admin/iptv/channels';
        const res = await apiFetch(url, {
          method: id ? 'PUT' : 'POST',
          body: JSON.stringify(payload),
        }).then((r) => r.json());
        if (res && res.ok) {
          admIptvState.channels = Array.isArray(res.channels) ? res.channels : admIptvState.channels;
          admIptvState.blockedCount = Number(res.blocked_count || 0);
          if ($('adm-iptv-blocked-cnt')) $('adm-iptv-blocked-cnt').textContent = String(admIptvState.blockedCount);
          $('adm-iptv-edit-form').classList.add('hidden');
          if ($('adm-iptv-msg')) $('adm-iptv-msg').textContent = res.message || 'Zapisano.';
          renderAdminIptvList();
          invalidateIptvPlayerList();
        } else if ($('adm-iptv-edit-msg')) {
          $('adm-iptv-edit-msg').textContent = (res && res.message) || 'Błąd zapisu.';
        }
      } catch (err) {
        if ($('adm-iptv-edit-msg')) $('adm-iptv-edit-msg').textContent = 'Błąd: ' + err;
      }
    };
  }
  if ($('btn-adm-iptv-sync')) {
    $('btn-adm-iptv-sync').onclick = async () => {
      if ($('adm-iptv-msg')) $('adm-iptv-msg').textContent = 'Synchronizowanie publicznych kanałów FTA…';
      try {
        const res = await apiFetch('/api/admin/iptv/channels/sync', {
          method: 'POST',
          body: JSON.stringify({}),
        }).then((r) => r.json());
        if (res && res.ok) {
          admIptvState.channels = Array.isArray(res.channels) ? res.channels : [];
          admIptvState.blockedCount = Number(res.blocked_count || 0);
          if ($('adm-iptv-blocked-cnt')) $('adm-iptv-blocked-cnt').textContent = String(admIptvState.blockedCount);
          if ($('adm-iptv-msg')) $('adm-iptv-msg').textContent = res.message || 'Zsynchronizowano.';
          renderAdminIptvList();
          invalidateIptvPlayerList();
        } else if ($('adm-iptv-msg')) {
          $('adm-iptv-msg').textContent = (res && res.message) || 'Błąd synchronizacji.';
        }
      } catch (e) {
        if ($('adm-iptv-msg')) $('adm-iptv-msg').textContent = 'Błąd: ' + e;
      }
    };
  }
  if ($('btn-adm-iptv-import-m3u')) {
    $('btn-adm-iptv-import-m3u').onclick = async () => {
      const m3uUrl = ($('adm-iptv-m3u-url')?.value || '').trim();
      if (!m3uUrl) return;
      const targetCat = $('adm-iptv-m3u-cat')?.value || 'pl';
      if ($('adm-iptv-msg')) $('adm-iptv-msg').textContent = 'Importowanie playlisty M3U…';
      try {
        const res = await apiFetch('/api/admin/iptv/channels/sync', {
          method: 'POST',
          body: JSON.stringify({ custom_m3u: m3uUrl, custom_category: targetCat }),
        }).then((r) => r.json());
        if (res && res.ok) {
          admIptvState.channels = Array.isArray(res.channels) ? res.channels : [];
          if ($('adm-iptv-m3u-url')) $('adm-iptv-m3u-url').value = '';
          if ($('adm-iptv-msg')) $('adm-iptv-msg').textContent = res.message || 'Zaimportowano.';
          renderAdminIptvList();
          invalidateIptvPlayerList();
        } else if ($('adm-iptv-msg')) {
          $('adm-iptv-msg').textContent = (res && res.message) || 'Błąd importu M3U.';
        }
      } catch (e) {
        if ($('adm-iptv-msg')) $('adm-iptv-msg').textContent = 'Błąd: ' + e;
      }
    };
  }
  if ($('btn-adm-iptv-clear-blocked')) {
    $('btn-adm-iptv-clear-blocked').onclick = async () => {
      if (!admIptvState.blockedCount) return;
      if (!confirm(`Odblokować ${admIptvState.blockedCount} wcześniej usuniętych adresów URL (pozwoli je ponownie zaimportować przez „Synchronizuj FTA”)?`)) return;
      const res = await apiFetch('/api/admin/iptv/channels/clear-blocked', { method: 'POST' }).then((r) => r.json());
      if (res && res.ok) {
        admIptvState.blockedCount = 0;
        if ($('adm-iptv-blocked-cnt')) $('adm-iptv-blocked-cnt').textContent = '0';
        if ($('adm-iptv-msg')) $('adm-iptv-msg').textContent = res.message || 'Odblokowano.';
      }
    };
  }
  if ($('btn-adm-iptv-scan-start')) {
    $('btn-adm-iptv-scan-start').onclick = async () => {
      const cat = $('adm-iptv-scan-cat')?.value || 'pl';
      const timeoutSec = Number($('adm-iptv-scan-timeout')?.value || 30);
      try {
        const res = await apiFetch('/api/admin/iptv/scan/start', {
          method: 'POST',
          body: JSON.stringify({ category: cat, timeout_sec: timeoutSec }),
        }).then((r) => r.json());
        if (res && res.ok && res.scan) {
          applyAdminIptvScanUi(res.scan, { skipReload: true });
        } else if ($('adm-iptv-msg')) {
          $('adm-iptv-msg').textContent = (res && res.message) || 'Nie można rozpocząć skanowania.';
        }
      } catch (e) {
        if ($('adm-iptv-msg')) $('adm-iptv-msg').textContent = 'Błąd uruchamiania skanowania: ' + e;
      }
    };
  }
  if ($('btn-adm-iptv-scan-stop')) {
    $('btn-adm-iptv-scan-stop').onclick = async () => {
      try {
        const res = await apiFetch('/api/admin/iptv/scan/stop', { method: 'POST' }).then((r) => r.json());
        if (res && res.scan) applyAdminIptvScanUi(res.scan, { skipReload: true });
      } catch (_) { }
    };
  }

  // ============================================================================
  // NORMAL-MODE SMART CHANNEL BANK SCANNER & SAVED SCAN LISTS MANAGER
  // ============================================================================
  const bankScanUi = {
    active: false,
    paused: false,
    extraChannels: [], // manually added "current radio" channels while editing a scan list
  };

  function userChannelToScanChannel(ch) {
    return {
      name: ch.name || `${((ch.freq_hz || 0) / 1e6).toFixed(4)} MHz`,
      freq_hz: Number(ch.freq_hz || 0),
      mode: ch.mode || 'fm',
      low_cut_hz: ch.low_cut_hz != null ? Number(ch.low_cut_hz) : null,
      high_cut_hz: ch.high_cut_hz != null ? Number(ch.high_cut_hz) : null,
      squelch_db: ch.squelch_db != null ? Number(ch.squelch_db) : null,
      tone_mode: ch.tone_mode || 'off',
      ctcss_hz: ch.ctcss_hz != null ? Number(ch.ctcss_hz) : null,
      dcs_code: ch.dcs_code != null ? Number(ch.dcs_code) : null,
      dcs_inverted: !!ch.dcs_inverted,
    };
  }

  function getAllFavoriteUserChannels() {
    const out = [];
    for (const g of (state.userGroups || [])) {
      for (const ch of (g.channels || [])) {
        if (ch.favorite) out.push(ch);
      }
    }
    return out;
  }

  function refreshScanListSelector() {
    const sel = $('scan-list-select');
    if (!sel) return;
    const prev = sel.value;
    const saved = state.scanLists || [];
    const favs = getAllFavoriteUserChannels();
    const groups = state.userGroups || [];

    let html = '';
    if (saved.length) {
      html += '<optgroup label="Zapisane listy skanowania">';
      for (const s of saved) {
        html += `<option value="list:${escapeHtml(s.id)}">📋 ${escapeHtml(s.name)} (${(s.channels || []).length} kan.)</option>`;
      }
      html += '</optgroup>';
    }
    html += '<optgroup label="Szybkie skanowanie z grup">';
    html += `<option value="__fav__">★ Wszystkie Ulubione (${favs.length} kan.)</option>`;
    for (const g of groups) {
      html += `<option value="grp:${escapeHtml(g.id)}">📁 Grupa: ${escapeHtml(g.name)} (${(g.channels || []).length} kan.)</option>`;
    }
    html += '</optgroup>';
    sel.innerHTML = html;

    if (prev && [...sel.options].some((o) => o.value === prev)) {
      sel.value = prev;
    } else if (saved.length) {
      sel.value = `list:${saved[0].id}`;
    } else {
      sel.value = '__fav__';
    }
  }

  function resolveSelectedScanSource(val) {
    if (!val) return null;
    if (val.startsWith('list:')) {
      const id = val.slice(5);
      const found = (state.scanLists || []).find((s) => s.id === id);
      if (found) {
        return {
          name: found.name,
          channels: found.channels || [],
          snr_threshold_db: Number(found.snr_threshold_db || 8),
          hold_sec: Number(found.hold_sec || 2.5),
          dwell_ms: Number(found.dwell_ms || 260),
        };
      }
    } else if (val === '__fav__') {
      const favs = getAllFavoriteUserChannels().map(userChannelToScanChannel);
      return { name: 'Wszystkie Ulubione', channels: favs, snr_threshold_db: 8, hold_sec: 2.5, dwell_ms: 260 };
    } else if (val.startsWith('grp:')) {
      const gid = val.slice(4);
      const g = (state.userGroups || []).find((x) => x.id === gid);
      if (g) {
        return {
          name: `Grupa: ${g.name}`,
          channels: (g.channels || []).map(userChannelToScanChannel),
          snr_threshold_db: 8,
          hold_sec: 2.5,
          dwell_ms: 260,
        };
      }
    }
    return null;
  }

  function startBankScanSource(src) {
    if (!src || !src.channels || !src.channels.length) {
      alert('Wybrana lista skanowania jest pusta — dodaj najpierw kanały (przycisk „Listy skanowania” lub oznacz kanały gwiazdką jako Ulubione).');
      return;
    }
    // Automatically enable audio playback so the moment a real transmission locks, user hears it immediately!
    // (Backend mutes PCM while scanning quiet/noisy channels so there is ZERO static!)
    if (!state.audioActive && typeof toggleAudio === 'function') {
      toggleAudio();
    }
    sendJson({
      type: 'bank_scan',
      action: 'start',
      list_name: src.name,
      channels: src.channels,
      snr_threshold_db: src.snr_threshold_db,
      hold_sec: src.hold_sec,
      dwell_ms: src.dwell_ms,
    });
  }

  function stopBankScan() {
    sendJson({ type: 'bank_scan', action: 'stop' });
  }

  function applyBankScanStateUi(scan) {
    bankScanUi.active = !!scan.active;
    bankScanUi.paused = scan.state === 'paused';

    const btn = $('btn-scan-toggle');
    const lbl = $('btn-scan-toggle-lbl');
    const live = $('bank-scanner-live');
    if (btn) btn.classList.toggle('is-running', bankScanUi.active);
    if (lbl) lbl.textContent = bankScanUi.active ? 'Stop' : 'Skanuj';
    if (live) live.classList.toggle('hidden', !bankScanUi.active);
    if (!bankScanUi.active) return;

    const badge = $('scan-live-badge');
    if (badge) {
      badge.classList.remove('is-scanning', 'is-locked', 'is-holding', 'is-paused');
      if (scan.state === 'locked') {
        badge.textContent = 'ODBIÓR AKTYWNY';
        badge.classList.add('is-locked');
      } else if (scan.state === 'holding') {
        badge.textContent = `PODTRZYMANIE ${Number(scan.hold_remaining_s || 0).toFixed(1)} s`;
        badge.classList.add('is-holding');
      } else if (scan.state === 'paused') {
        badge.textContent = 'WSTRZYMANO';
        badge.classList.add('is-paused');
      } else {
        badge.textContent = 'SKANOWANIE…';
        badge.classList.add('is-scanning');
      }
    }
    if ($('scan-live-ch')) {
      const fTxt = scan.freq_hz ? `${(scan.freq_hz / 1e6).toFixed(4)} MHz` : '';
      const mTxt = String(scan.mode || '').toUpperCase();
      $('scan-live-ch').textContent = `${scan.channel_name || fTxt} • ${fTxt} (${mTxt})`;
    }
    if ($('scan-live-snr')) {
      const snr = Number(scan.snr_db || 0);
      $('scan-live-snr').textContent = `SNR ${snr >= 0 ? '+' : ''}${snr.toFixed(1)} dB`;
    }
    if ($('scan-live-meta')) {
      const skipTxt = scan.skipped_count > 0 ? ` • Pominięto: ${scan.skipped_count}` : '';
      $('scan-live-meta').textContent = `${scan.list_name} • Kanał ${(scan.current_index || 0) + 1} / ${scan.total_channels || 0} • Wykryć: ${scan.hits || 0}${skipTxt}`;
    }
    if ($('btn-scan-hold')) {
      $('btn-scan-hold').textContent = bankScanUi.paused ? 'Wznów' : 'Wstrzymaj';
    }
    if ($('scan-live-snr-range') && document.activeElement !== $('scan-live-snr-range')) {
      $('scan-live-snr-range').value = String(Math.round(scan.snr_threshold_db || 8));
      if ($('scan-live-snr-val')) $('scan-live-snr-val').textContent = `${Math.round(scan.snr_threshold_db || 8)} dB`;
    }
    if ($('scan-live-hold-range') && document.activeElement !== $('scan-live-hold-range')) {
      $('scan-live-hold-range').value = String(Number(scan.hold_sec || 2.5));
      if ($('scan-live-hold-val')) $('scan-live-hold-val').textContent = `${Number(scan.hold_sec || 2.5).toFixed(1)} s`;
    }
  }

  function scanChannelKey(ch) {
    return `${Math.round(Number(ch.freq_hz || 0))}|${String(ch.mode || 'fm').toLowerCase()}`;
  }

  function renderScanSavedLists() {
    const el = $('scan-saved-lists');
    if (!el) return;
    const lists = state.scanLists || [];
    if (!lists.length) {
      el.innerHTML = '<div class="mode-desc" style="padding:4px 0">Nie masz jeszcze własnych list skanowania — utwórz pierwszą poniżej.</div>';
      return;
    }
    el.innerHTML = lists.map((s) => (
      `<div class="scan-saved-row">`
      + `<div class="scan-saved-row-info"><strong>${escapeHtml(s.name)}</strong>`
      + `<span>${(s.channels || []).length} kanałów • Próg +${Number(s.snr_threshold_db || 8).toFixed(0)} dB • Podtrzymanie ${Number(s.hold_sec || 2.5).toFixed(1)} s</span></div>`
      + `<div class="scan-saved-row-acts">`
      + `<button type="button" class="btn btn-sm btn-primary" data-sl-run="${escapeHtml(s.id)}">Skanuj</button>`
      + `<button type="button" class="btn btn-sm" data-sl-edit="${escapeHtml(s.id)}">Edytuj</button>`
      + `<button type="button" class="btn btn-sm" style="color:#ff6961" data-sl-del="${escapeHtml(s.id)}">Usuń</button>`
      + `</div></div>`
    )).join('');

    el.querySelectorAll('[data-sl-run]').forEach((b) => {
      b.onclick = () => {
        const s = lists.find((x) => x.id === b.dataset.slRun);
        if (!s) return;
        if ($('scan-list-select')) $('scan-list-select').value = `list:${s.id}`;
        if ($('scan-list-modal')) $('scan-list-modal').classList.add('hidden');
        startBankScanSource(s);
      };
    });
    el.querySelectorAll('[data-sl-edit]').forEach((b) => {
      b.onclick = () => {
        const s = lists.find((x) => x.id === b.dataset.slEdit);
        if (s) populateScanListEditor(s);
      };
    });
    el.querySelectorAll('[data-sl-del]').forEach((b) => {
      b.onclick = async () => {
        const id = b.dataset.slDel;
        try {
          const res = await apiFetch(`/api/user/scan-lists/${encodeURIComponent(id)}`, { method: 'DELETE' }).then((r) => r.json());
          if (res.ok) {
            state.scanLists = res.scan_lists || [];
            renderScanSavedLists();
            refreshScanListSelector();
          }
        } catch (_) { }
      };
    });
  }

  function updateScanSelectedCount() {
    const checked = document.querySelectorAll('#scan-channel-picker input[type="checkbox"]:checked').length;
    const total = checked + bankScanUi.extraChannels.length;
    if ($('scan-ed-sel-cnt')) $('scan-ed-sel-cnt').textContent = String(total);
  }

  function renderScanExtraChips() {
    const box = $('scan-ed-extra-chips');
    if (!box) return;
    box.innerHTML = bankScanUi.extraChannels.map((c, idx) => (
      `<span class="scan-extra-chip tnum">${escapeHtml(c.name)} (${(c.freq_hz / 1e6).toFixed(4)} MHz ${String(c.mode).toUpperCase()}) <button type="button" data-rm-extra="${idx}" title="Usuń">×</button></span>`
    )).join('');
    box.querySelectorAll('[data-rm-extra]').forEach((b) => {
      b.onclick = () => {
        bankScanUi.extraChannels.splice(Number(b.dataset.rmExtra), 1);
        renderScanExtraChips();
        updateScanSelectedCount();
      };
    });
    updateScanSelectedCount();
  }

  function renderScanChannelPicker(preselectedKeys = new Set()) {
    const wrap = $('scan-channel-picker');
    if (!wrap) return;
    const sections = [];
    const favs = getAllFavoriteUserChannels();
    if (favs.length) {
      sections.push({ id: 'fav', title: `★ Ulubione kanały (${favs.length})`, items: favs.map(userChannelToScanChannel) });
    }
    for (const g of (state.userGroups || [])) {
      if ((g.channels || []).length) {
        sections.push({ id: `g_${g.id}`, title: `Grupa: ${g.name} (${g.channels.length})`, items: g.channels.map(userChannelToScanChannel) });
      }
    }
    if ((state.presetsCatalog || []).length) {
      const presets = state.presetsCatalog.slice(0, 60).map((p) => ({
        name: p.name,
        freq_hz: Number(p.freq_hz || 0),
        mode: p.mode || 'fm',
        low_cut_hz: null,
        high_cut_hz: null,
        squelch_db: null,
        tone_mode: 'off',
        ctcss_hz: null,
        dcs_code: null,
        dcs_inverted: false,
      }));
      sections.push({ id: 'presets', title: `Kanały predefiniowane serwera (${presets.length})`, items: presets });
    }

    if (!sections.length) {
      wrap.innerHTML = '<div class="mode-desc" style="padding:8px">Brak zapisanych kanałów w grupach — możesz użyć przycisku „+ Dodaj bieżące radio” powyżej lub dodać kanały w Ustawieniach.</div>';
      updateScanSelectedCount();
      return;
    }

    const seenInPicker = new Set();
    wrap.innerHTML = sections.map((sec, sIdx) => {
      const itemsHtml = sec.items.map((ch, iIdx) => {
        const key = scanChannelKey(ch);
        const checked = preselectedKeys.has(key) && !seenInPicker.has(key);
        if (checked) seenInPicker.add(key);
        const payload = encodeURIComponent(JSON.stringify(ch));
        return `<label class="scan-pick-item" title="${escapeHtml(ch.name)} — ${(ch.freq_hz / 1e6).toFixed(4)} MHz">`
          + `<input type="checkbox" data-sec="${sIdx}" data-ch="${payload}" ${checked ? 'checked' : ''} />`
          + `<span><strong>${escapeHtml(ch.name)}</strong> <small class="tnum" style="color:var(--text-3)">${(ch.freq_hz / 1e6).toFixed(4)} ${String(ch.mode).toUpperCase()}</small></span>`
          + `</label>`;
      }).join('');
      return `<div class="scan-pick-group" data-sec-wrap="${sIdx}">`
        + `<div class="scan-pick-group-head"><span>${escapeHtml(sec.title)}</span>`
        + `<button type="button" class="btn btn-sm" data-sec-all="${sIdx}" style="padding:2px 7px;font-size:10.5px">Zaznacz wszystkie</button></div>`
        + `<div class="scan-pick-items">${itemsHtml}</div></div>`;
    }).join('');

    wrap.querySelectorAll('input[type="checkbox"]').forEach((chk) => {
      chk.onchange = updateScanSelectedCount;
    });
    wrap.querySelectorAll('[data-sec-all]').forEach((b) => {
      b.onclick = () => {
        const sIdx = b.dataset.secAll;
        const boxes = [...wrap.querySelectorAll(`input[data-sec="${sIdx}"]`)];
        const allChecked = boxes.length && boxes.every((c) => c.checked);
        boxes.forEach((c) => { c.checked = !allChecked; });
        updateScanSelectedCount();
      };
    });
    updateScanSelectedCount();
  }

  function populateScanListEditor(listObj) {
    const isEdit = !!listObj;
    if ($('scan-ed-id')) $('scan-ed-id').value = isEdit ? (listObj.id || '') : '';
    if ($('scan-ed-name')) $('scan-ed-name').value = isEdit ? (listObj.name || '') : '';
    const snr = isEdit ? Number(listObj.snr_threshold_db || 8) : 8;
    const hold = isEdit ? Number(listObj.hold_sec || 2.5) : 2.5;
    const dwell = isEdit ? Number(listObj.dwell_ms || 260) : 260;
    if ($('scan-ed-snr')) $('scan-ed-snr').value = String(snr);
    if ($('scan-ed-snr-lbl')) $('scan-ed-snr-lbl').textContent = `${snr} dB`;
    if ($('scan-ed-hold')) $('scan-ed-hold').value = String(hold);
    if ($('scan-ed-hold-lbl')) $('scan-ed-hold-lbl').textContent = `${hold.toFixed(1)} s`;
    if ($('scan-ed-dwell')) $('scan-ed-dwell').value = String(dwell);
    if ($('scan-ed-msg')) $('scan-ed-msg').textContent = '';

    const keySet = new Set();
    const pickerKnownKeys = new Set();
    for (const g of (state.userGroups || [])) {
      for (const c of (g.channels || [])) pickerKnownKeys.add(scanChannelKey(c));
    }
    for (const p of (state.presetsCatalog || []).slice(0, 60)) {
      pickerKnownKeys.add(scanChannelKey(p));
    }

    bankScanUi.extraChannels = [];
    if (isEdit) {
      for (const c of (listObj.channels || [])) {
        const k = scanChannelKey(c);
        keySet.add(k);
        if (!pickerKnownKeys.has(k)) bankScanUi.extraChannels.push(c);
      }
    }
    renderScanChannelPicker(keySet);
    renderScanExtraChips();
  }

  function collectScanEditorPayload() {
    const seen = new Set();
    const channels = [];
    document.querySelectorAll('#scan-channel-picker input[type="checkbox"]:checked').forEach((chk) => {
      try {
        const ch = JSON.parse(decodeURIComponent(chk.dataset.ch));
        const k = scanChannelKey(ch);
        if (!seen.has(k)) {
          seen.add(k);
          channels.push(ch);
        }
      } catch (_) { }
    });
    for (const ch of bankScanUi.extraChannels) {
      const k = scanChannelKey(ch);
      if (!seen.has(k)) {
        seen.add(k);
        channels.push(ch);
      }
    }
    return {
      id: ($('scan-ed-id')?.value || '').trim(),
      name: ($('scan-ed-name')?.value || '').trim(),
      channels,
      snr_threshold_db: Number($('scan-ed-snr')?.value || 8),
      hold_sec: Number($('scan-ed-hold')?.value || 2.5),
      dwell_ms: Number($('scan-ed-dwell')?.value || 260),
      created_at: 0,
    };
  }

  async function saveScanListFromEditor(autoStart = false) {
    const msgEl = $('scan-ed-msg');
    const payload = collectScanEditorPayload();
    if (!payload.name) {
      if (msgEl) msgEl.textContent = 'Podaj nazwę listy skanowania.';
      return;
    }
    if (!payload.channels.length) {
      if (msgEl) msgEl.textContent = 'Zaznacz przynajmniej 1 kanał do skanowania.';
      return;
    }
    if (msgEl) msgEl.textContent = 'Zapisywanie listy…';
    try {
      const res = await apiFetch('/api/user/scan-lists', {
        method: 'POST',
        body: JSON.stringify(payload),
      }).then((r) => r.json());
      if (msgEl) msgEl.textContent = res.message || (res.ok ? 'Zapisano!' : 'Błąd zapisu.');
      if (res.ok) {
        state.scanLists = res.scan_lists || [];
        renderScanSavedLists();
        refreshScanListSelector();
        if (res.scan_list && $('scan-list-select')) {
          $('scan-list-select').value = `list:${res.scan_list.id}`;
        }
        if (autoStart && res.scan_list) {
          if ($('scan-list-modal')) $('scan-list-modal').classList.add('hidden');
          startBankScanSource(res.scan_list);
        } else {
          populateScanListEditor(null);
        }
      }
    } catch (e) {
      if (msgEl) msgEl.textContent = `Błąd: ${e}`;
    }
  }

  if ($('btn-scan-toggle')) {
    $('btn-scan-toggle').onclick = () => {
      if (bankScanUi.active) {
        stopBankScan();
      } else {
        const src = resolveSelectedScanSource($('scan-list-select')?.value || '__fav__');
        startBankScanSource(src);
      }
    };
  }
  const openScanListManager = () => {
    renderScanSavedLists();
    populateScanListEditor(null);
    if ($('scan-list-modal')) $('scan-list-modal').classList.remove('hidden');
  };
  if ($('btn-scan-manage')) $('btn-scan-manage').onclick = openScanListManager;
  if ($('btn-scan-manage-inline')) $('btn-scan-manage-inline').onclick = openScanListManager;

  function relocateBankScannerBar() {
    const bar = $('bank-scanner-bar');
    const mobSlot = $('mob-bank-scanner-slot');
    const deskSlot = $('desk-bank-scanner-slot');
    if (!bar || !mobSlot || !deskSlot) return;
    const isMob = window.innerWidth <= 820;
    const target = isMob ? mobSlot : deskSlot;
    if (bar.parentElement !== target) {
      target.appendChild(bar);
    }
  }
  relocateBankScannerBar();
  window.addEventListener('resize', relocateBankScannerBar);
  if ($('btn-scan-modal-close')) $('btn-scan-modal-close').onclick = () => $('scan-list-modal')?.classList.add('hidden');
  if ($('btn-scan-cancel')) $('btn-scan-cancel').onclick = () => $('scan-list-modal')?.classList.add('hidden');
  if ($('btn-scan-new-list')) $('btn-scan-new-list').onclick = () => populateScanListEditor(null);
  if ($('scan-ed-snr')) $('scan-ed-snr').oninput = (e) => { if ($('scan-ed-snr-lbl')) $('scan-ed-snr-lbl').textContent = `${e.target.value} dB`; };
  if ($('scan-ed-hold')) $('scan-ed-hold').oninput = (e) => { if ($('scan-ed-hold-lbl')) $('scan-ed-hold-lbl').textContent = `${Number(e.target.value).toFixed(1)} s`; };
  if ($('btn-scan-add-live')) {
    $('btn-scan-add-live').onclick = () => {
      const ch = {
        name: `${(state.tuneFreqHz / 1e6).toFixed(4)} MHz`,
        freq_hz: state.tuneFreqHz,
        mode: state.mode,
        low_cut_hz: state.lowCutHz,
        high_cut_hz: state.highCutHz,
        squelch_db: state.squelchDb > -115 ? state.squelchDb : null,
        tone_mode: state.toneMode || 'off',
        ctcss_hz: state.ctcssHz || null,
        dcs_code: state.dcsCode || null,
        dcs_inverted: !!state.dcsInverted,
      };
      if (!bankScanUi.extraChannels.some((x) => scanChannelKey(x) === scanChannelKey(ch))) {
        bankScanUi.extraChannels.push(ch);
        renderScanExtraChips();
      }
    };
  }
  if ($('scan-list-form')) {
    $('scan-list-form').onsubmit = (e) => {
      e.preventDefault();
      saveScanListFromEditor(false);
    };
  }
  if ($('btn-scan-save-and-run')) {
    $('btn-scan-save-and-run').onclick = () => saveScanListFromEditor(true);
  }
  if ($('btn-scan-skip')) {
    $('btn-scan-skip').onclick = () => sendJson({ type: 'bank_scan', action: 'skip' });
  }
  if ($('btn-scan-hold')) {
    $('btn-scan-hold').onclick = () => {
      sendJson({ type: 'bank_scan', action: bankScanUi.paused ? 'resume' : 'hold' });
    };
  }
  if ($('scan-live-snr-range')) {
    $('scan-live-snr-range').oninput = (e) => {
      const v = Number(e.target.value);
      if ($('scan-live-snr-val')) $('scan-live-snr-val').textContent = `${v} dB`;
      sendJson({ type: 'bank_scan', action: 'update_params', snr_threshold_db: v });
    };
  }
  if ($('scan-live-hold-range')) {
    $('scan-live-hold-range').oninput = (e) => {
      const v = Number(e.target.value);
      if ($('scan-live-hold-val')) $('scan-live-hold-val').textContent = `${v.toFixed(1)} s`;
      sendJson({ type: 'bank_scan', action: 'update_params', hold_sec: v });
    };
  }
  if ($('iptv-admin-form')) {
    $('iptv-admin-form').onsubmit = async (e) => {
      e.preventDefault();
      const msgEl = $('iptv-adm-msg');
      if (msgEl) msgEl.textContent = 'Zapisywanie źródła IPTV…';
      const body = {
        kind: $('iptv-adm-kind')?.value || 'stream',
        name: ($('iptv-adm-name')?.value || '').trim(),
        url: ($('iptv-adm-url')?.value || '').trim(),
        group: ($('iptv-adm-group')?.value || 'Polska').trim(),
        country: $('iptv-adm-country')?.value || 'PL',
        logo: ($('iptv-adm-logo')?.value || '').trim() || null,
      };
      try {
        const res = await apiFetch('/api/admin/iptv/sources', {
          method: 'POST',
          body: JSON.stringify(body),
        }).then((r) => r.json());
        if (msgEl) msgEl.textContent = res.message || (res.ok ? 'Zapisano!' : 'Błąd zapisu.');
        if (res.ok) {
          if ($('iptv-adm-name')) $('iptv-adm-name').value = '';
          if ($('iptv-adm-url')) $('iptv-adm-url').value = '';
          if ($('iptv-adm-logo')) $('iptv-adm-logo').value = '';
          iptvState.adminSources = Array.isArray(res.sources) ? res.sources : [];
          renderIptvAdminSources();
          loadIptvCatalog(iptvState.category, { refresh: true });
        }
      } catch (err) {
        if (msgEl) msgEl.textContent = `Błąd: ${err}`;
      }
    };
  }
  if ($('btn-adv-clear-frames')) $('btn-adv-clear-frames').onclick = () => {
    state.advFrames = [];
    renderAdvancedFrames();
  };
  if ($('btn-adv-export-json')) $('btn-adv-export-json').onclick = () => {
    const blob = new Blob([JSON.stringify({ feature_id: state.advActiveFeatureId, frames: state.advFrames }, null, 2)], { type: 'application/json' });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = `mandarinsdr-${state.advActiveFeatureId || 'advanced'}.json`;
    a.click();
    URL.revokeObjectURL(a.href);
  };
  if ($('btn-adv-builder')) $('btn-adv-builder').onclick = openAdvBuilderModal;
  if ($('btn-adv-builder-close')) $('btn-adv-builder-close').onclick = () => $('adv-builder-modal').classList.add('hidden');
  if ($('btn-cb-cancel')) $('btn-cb-cancel').onclick = () => $('adv-builder-modal').classList.add('hidden');
  if ($('adv-builder-form')) $('adv-builder-form').onsubmit = async (e) => {
    e.preventDefault();
    const freqHz = parseFreqInput($('cb-freq').value) || 433_920_000;
    const bw = Math.max(200, Number($('cb-bw').value) || 12500);
    const body = {
      id: '',
      name: $('cb-name').value.trim(),
      description: $('cb-desc').value.trim(),
      default_freq_hz: freqHz,
      default_mode: $('cb-carrier').value || 'fm',
      low_cut_hz: -bw,
      high_cut_hz: bw,
      demod_type: $('cb-demod').value || 'fsk',
      baud_rate: Number($('cb-baud').value) || 1200,
      shift_hz: Number($('cb-shift').value) || 2400,
      sync_hex: ($('cb-sync').value || '2DD4').trim(),
      frame_bytes: Number($('cb-len').value) || 16,
      crc_type: $('cb-crc').value || 'crc16_ccitt',
      created_at: 0,
    };
    const res = await apiFetch('/api/advanced/custom-modes', { method: 'POST', body: JSON.stringify(body) }).then((r) => r.json());
    if (res && res.ok) {
      $('adv-builder-modal').classList.add('hidden');
      await loadAdvancedCatalogAndCodecs();
      const created = getAllAdvancedFeatures().find((x) => x.id === res.mode.id);
      if (created) activateAdvancedFeature(created);
    } else if ($('cb-msg')) {
      $('cb-msg').textContent = (res && res.error) || 'Nie udało się zapisać trybu.';
      $('cb-msg').className = 'auth-msg err';
    }
  };

  // Restore PC Advanced Mode preference on desktop
  if (state.advancedOpen && isDesktopViewport()) {
    setAdvancedModeOpen(true);
  }

  // Sync expected-output checkboxes when selecting modulation in Settings forms
  if ($('pre-mode')) $('pre-mode').addEventListener('change', (e) => applyOutputsCheckboxes('pre-out-voice', 'pre-out-data', 'pre-out-image', defaultOutputsForMode(e.target.value)));
  if ($('usr-cust-mode')) $('usr-cust-mode').addEventListener('change', (e) => applyOutputsCheckboxes('usr-cust-out-voice', 'usr-cust-out-data', 'usr-cust-out-image', defaultOutputsForMode(e.target.value)));

  // =========================================================================
  // WHAT'S NEW / RELEASE NOTES MODAL (Per-user, shows missed updates newest-first)
  // =========================================================================
  const RELEASE_CHANGELOG = [
    {
      version: '0.3.0-beta.31',
      title: 'Ciemna mapa na oryginalnych kafelkach OpenStreetMap',
      items: [
        { type: 'imp', text: 'Przywrócono pełne kafelki OpenStreetMap (tile.openstreetmap.org) w trybie ciemnym zarówno na mapie RF, jak i w kreatorze lokalizacji QTH (zamiast CARTO), z zachowaniem oryginalnych kolorów markerów, tras RF i etykiet.' },
      ],
    },
    {
      version: '0.3.0-beta.30',
      title: 'Darkmode mapy, optymalizacja logotypów & zasobów, Smart Auto-Cut BETA i EPG',
      items: [
        { type: 'new', text: 'Tryb nagrywania Smart Auto-Cut [BETA] — słucha kanału ciągiem, uczy się tła szumu i automatycznie skleja wyłącznie momenty z transmisją (z pre-rollem i płynnym wyciszeniem).' },
        { type: 'new', text: 'Serwerowa optymalizacja logotypów stacji radiowych, IPTV oraz logo aplikacji (SVG + automatyczna konwersja na JPEG XL, AVIF, WebP i PNG z wyborem najmniejszego formatu) + minifikacja i kompresja Brotli/Gzip wszystkich zasobów webowych.' },
        { type: 'new', text: 'Custom dropdown zakładek w Ustawieniach na telefonie z identycznymi ikonkami SVG jak na PC i podziałem na Użytkownik / Administracja.' },
        { type: 'new', text: 'Automatyczna instalacja dekoderów zewnętrznych przy pierwszej konfiguracji (OOBE) oraz przycisk „Zainstaluj” obok każdego dekodera opcjonalnego.' },
        { type: 'imp', text: 'Pełny tryb ciemny mapy RF (CARTO Dark + ciemne kontrolki i etykiety), poprawiony układ pól QTH oraz automatyczna weryfikacja znaków i statków powietrznych równolegle w wielu bazach online.' },
        { type: 'imp', text: 'Tryb dekodera IPTV bez napisu „Buforowanie” (czysty czarny ekran przy przełączaniu + mocniejszy preload sąsiednich kanałów) oraz realne polskie EPG z epg.ovh i programu TV Polsat.pl.' },
        { type: 'fix', text: 'Poprawiona responsywność górnego paska na pośrednich szerokościach ekranu (821–1240 px), dopasowanie kolorów ekranu nagrywania do reszty aplikacji OLED oraz czyszczenie encji HTML (&amp;) w adresach logotypów IPTV.' },
      ],
    },
    {
      version: '0.3.0-beta.29',
      title: 'Poprawka startu interfejsu (stepper Squelch)',
      items: [
        { type: 'fix', text: 'Naprawiono błąd inicjalizacji interfejsu przy uruchamianiu aplikacji (mobSqSteppers ReferenceError) oraz ostrzeżenie meta mobile-web-app-capable.' },
      ],
    },
    {
      version: '0.3.0-beta.28',
      title: 'Stepper Squelch (+ / −) na telefony, mobilny skaner list i odświeżone „Co nowego”',
      items: [
        { type: 'new', text: 'Pionowy, smukły stepper Squelch (+ / wartość / −) na telefonach zamiast suwaka — dostępny zarówno w odsłuchu na żywo, jak i przy planowaniu nagrywania (Auto SNR i ręczny próg dBFS) oraz w edycji kanałów.' },
        { type: 'fix', text: 'Skaner list kanałów jest teraz w pełni dostępny na telefonach bezpośrednio pod listą kanałów wraz z przyciskiem zarządzania listami skanowania.' },
        { type: 'imp', text: 'Dopasowano wygląd okna „Co nowego” do matowej, grafitowej estetyki OLED reszty aplikacji RadioServer.' },
      ],
    },
    {
      version: '0.3.0-beta.27',
      title: 'Adaptacyjny squelch nagrywania, nowy wybór godzin i „Co nowego”',
      items: [
        { type: 'fix', text: 'Adaptacyjny squelch (Auto SNR) w nagrywaniu kanałów — na bieżąco mierzy szum tła i łapie nawet słabsze transmisje widoczne na wodospadzie, bez fałszywego blokowania.' },
        { type: 'new', text: 'Możliwość nadawania i odbierania uprawnień Administratora istniejącym kontom (obsługa wielu administratorów z ochroną ostatniego admina).' },
        { type: 'new', text: 'Szczegółowy edytor permisji użytkownika (Zezwól / Domyślnie / Odmów) osobno dla każdej zakładki Ustawień i każdej funkcji aplikacji.' },
        { type: 'fix', text: 'Poprawiono licznik zapisanych kanałów na liście użytkowników (sumuje teraz wszystkie kanały z grup oraz zakładek).' },
      ],
    },
    {
      version: '0.3.0-beta.25',
      title: 'Czysty dekoder RTTY i weryfikacja stacji na mapie RF',
      items: [
        { type: 'fix', text: 'Nowy wielostopniowy squelch SNR i walidacja ramek Baudot w RTTY — koniec z losowymi śmieciami znakowymi generowanymi z szumu tła.' },
        { type: 'new', text: 'Trójwarstwowa weryfikacja stacji na Mapie RF (walidacja RF/CRC + sprawdzanie online w bazach RadioID, HamDB i adsbdb) z filtrem „Tylko zweryfikowane” i ręczną weryfikacją admina.' },
      ],
    },
    {
      version: '0.3.0-beta.24',
      title: 'Telemetria DMR/TETRA/P25, presety RTTY/PSK31 i poprawki SSTV/DIG',
      items: [
        { type: 'new', text: 'Na żywo Color Code / NAC, Time Slot (TS1–TS4) i dane sieci dla DMR, TETRA oraz P25 na pasku dekodera mowy.' },
        { type: 'new', text: 'Predefiniowane częstotliwości USB dla trybów RTTY oraz PSK31 (pasma 160m–2m).' },
        { type: 'fix', text: 'Naprawiono przycisk „Wyczyść” w galerii SSTV / NOAA APT / METEOR-M2 oraz izolację plików tymczasowych jt9/wsprd.' },
      ],
    },
    {
      version: '0.3.0-beta.23',
      title: 'Stabilizacja dekodera FT8 / FT4 / JT9 (DIG)',
      items: [
        { type: 'fix', text: 'Usunięto błąd „EOF on input file” w dekoderze jt9 dzięki dokładnym 15-sekundowym plikom WAV i osobnym nazwom dla każdego okna czasowego.' },
      ],
    },
    {
      version: '0.3.0-beta.22',
      title: 'Predefiniowane pasma WSPR',
      items: [
        { type: 'new', text: 'Dodano pasek szybkiego wyboru oficjalnych częstotliwości USB dla trybu WSPR (od 2200m do 23cm).' },
      ],
    },
    {
      version: '0.3.0-beta.21',
      title: 'Stabilność Raspberry Pi 4B oraz poprawka dekodera WSPR',
      items: [
        { type: 'fix', text: 'Rozwiązano przyczynę restartów procesu (SIGILL) na Raspberry Pi 4B poprzez bezpieczną konfigurację instrukcji ARM64.' },
        { type: 'fix', text: 'Poprawiono generowanie plików WAV dla dekodera wsprd (eliminacja błędu rozszerzenia pliku).' },
      ],
    },
    {
      version: '0.3.0-beta.20',
      title: 'Niezawodne przejmowanie odbiornika RTL-SDR USB',
      items: [
        { type: 'fix', text: 'Automatyczne blokowanie konfliktujących usług (dump1090/rtl_tcp) w pakiecie instalacyjnym oraz dokładniejsza diagnostyka USB.' },
      ],
    },
    {
      version: '0.3.0-beta.19',
      title: 'Błyskawiczny Tryb Dekodera IPTV i skaner martwych kanałów',
      items: [
        { type: 'imp', text: 'Preload sąsiednich kanałów w Trybie Dekodera IPTV — błyskawiczne przełączanie bez długiego buforowania.' },
        { type: 'new', text: 'Edytor listy kanałów IPTV dla administratora oraz automatyczny skaner usuwający niedziałające strumienie po 30 s.' },
        { type: 'fix', text: 'Uczciwe EPG — brak wymyślonych opisów, gdy przewodnik programu nie jest dostępny.' },
      ],
    },
    {
      version: '0.3.0-beta.18',
      title: 'Tryb Dekodera IPTV, kafelek IPTV i watchdog DAB+',
      items: [
        { type: 'new', text: 'Pełnoekranowy Tryb Dekodera z EPG oraz kafelek IPTV dostępny bezpośrednio w zwykłym trybie (bez wpływu na innych użytkowników radia).' },
        { type: 'fix', text: 'Automatyczna szerokość WFM/DAB w pasmach broadcastowych oraz zabezpieczenie przed zawieszaniem interfejsu na DAB+.' },
      ],
    },
    {
      version: '0.3.0-beta.17',
      title: 'Nowy ekran aktualizacji i automatyczne kodeki',
      items: [
        { type: 'imp', text: 'Minimalistyczny, przyciemniony ekran postępu aktualizacji widoczny u wszystkich zalogowanych użytkowników.' },
        { type: 'imp', text: 'Automatyczna instalacja wymaganych dekoderów SDR podczas instalacji i aktualizacji pakietu.' },
      ],
    },
    {
      version: '0.3.0-beta.16',
      title: 'ACARS, AIS, NOAA APT, METEOR-M2, IPTV oraz Skaner Kanałów',
      items: [
        { type: 'new', text: 'Dekodery lotnicze ACARS (AM-MSK), morskie AIS (GMSK/FM) oraz satelity pogodowe NOAA APT i METEOR-M2.' },
        { type: 'new', text: 'Inteligentny skaner list kanałów w pętli z wykrywaniem rzeczywistej transmisji ponad szum tła.' },
        { type: 'new', text: 'Odtwarzacz IPTV z polskimi kanałami i możliwością dodawania źródeł M3U8 przez administratora.' },
      ],
    },
  ];

  function parseSemverParts(v) {
    const clean = String(v || '').trim().replace(/^[vV]/, '');
    const m = clean.match(/^(\d+)\.(\d+)\.(\d+)(?:-([a-zA-Z]+)\.?(\d+))?/);
    if (!m) return null;
    return {
      major: Number(m[1]),
      minor: Number(m[2]),
      patch: Number(m[3]),
      preTag: m[4] ? m[4].toLowerCase() : '',
      preNum: m[5] !== undefined ? Number(m[5]) : -1,
    };
  }

  function compareSemver(a, b) {
    const pa = parseSemverParts(a);
    const pb = parseSemverParts(b);
    if (!pa || !pb) return String(a || '').localeCompare(String(b || ''));
    if (pa.major !== pb.major) return pa.major - pb.major;
    if (pa.minor !== pb.minor) return pa.minor - pb.minor;
    if (pa.patch !== pb.patch) return pa.patch - pb.patch;
    // Stable release > prerelease
    if (!pa.preTag && pb.preTag) return 1;
    if (pa.preTag && !pb.preTag) return -1;
    if (pa.preTag !== pb.preTag) return pa.preTag.localeCompare(pb.preTag);
    return pa.preNum - pb.preNum;
  }

  function wnStorageKey(username) {
    return `rs_wn_seen_v1:${String(username || '_anon').toLowerCase()}`;
  }

  function getLastSeenVersionForUser(user) {
    const uname = user && user.username ? user.username : (state.user && state.user.username);
    const fromServer = (user && user.last_seen_version) ? String(user.last_seen_version).trim().replace(/^[vV]/, '') : '';
    let fromLocal = '';
    try {
      fromLocal = String(localStorage.getItem(wnStorageKey(uname)) || '').trim().replace(/^[vV]/, '');
    } catch (_) { }
    if (fromServer && fromLocal) {
      return compareSemver(fromServer, fromLocal) >= 0 ? fromServer : fromLocal;
    }
    return fromServer || fromLocal || '';
  }

  function getEffectiveAppVersion() {
    if (state.appVersion) return state.appVersion;
    const first = RELEASE_CHANGELOG[0];
    return first ? first.version : '0.3.0-beta.31';
  }

  function renderWhatsNewModal(lastSeenVersion) {
    const curVer = getEffectiveAppVersion();
    const listEl = $('wn-list');
    if (!listEl) return;
    if ($('wn-cur-ver')) $('wn-cur-ver').textContent = `v${curVer}`;
    if ($('wn-foot-ver')) $('wn-foot-ver').textContent = `V${curVer}`;
    syncCopyrightYearUi();

    // Ensure current running version is always at the very top even if a future build wasn't added yet
    const entries = RELEASE_CHANGELOG.slice();
    if (!entries.some((e) => compareSemver(e.version, curVer) === 0)) {
      entries.unshift({
        version: curVer,
        title: 'Najnowsza aktualizacja systemu RadioServer',
        items: [{ type: 'imp', text: 'Zainstalowano najnowszą wersję oprogramowania RadioServer.' }],
      });
    }
    // Sort strictly newest first
    entries.sort((a, b) => compareSemver(b.version, a.version));

    const unseenEntries = lastSeenVersion
      ? entries.filter((e) => compareSemver(e.version, lastSeenVersion) > 0 && compareSemver(e.version, curVer) <= 0)
      : [entries[0]];

    const subEl = $('wn-subtitle');
    if (subEl) {
      if (lastSeenVersion && unseenEntries.length > 1) {
        subEl.textContent = `Pojawiły się ${unseenEntries.length} nowe aktualizacje od v${lastSeenVersion} — wszystkie zmiany znajdziesz poniżej.`;
      } else if (lastSeenVersion && unseenEntries.length === 1) {
        subEl.textContent = `Zaktualizowano z v${lastSeenVersion} do v${curVer} — zobacz co się zmieniło.`;
      } else {
        subEl.textContent = `Zainstalowana wersja v${curVer} — poniżej historia najnowszych zmian.`;
      }
    }

    const unseenSet = new Set(unseenEntries.map((e) => e.version));

    listEl.innerHTML = entries.map((rel, idx) => {
      const isUnseen = unseenSet.has(rel.version);
      const isCur = idx === 0 || compareSemver(rel.version, curVer) === 0;
      const badgeHtml = isUnseen
        ? `<span class="wn-rel-badge is-new">${isCur ? 'NOWA' : 'PRZEGAPIONA'}</span>`
        : (isCur ? '<span class="wn-rel-badge is-cur">AKTUALNA</span>' : '');
      const itemsHtml = (rel.items || []).map((it) => (
        `<li class="wn-rel-item">${escapeHtml(it.text)}</li>`
      )).join('');
      return `
        <article class="wn-release${isUnseen ? ' is-unseen' : ''}">
          <div class="wn-rel-head">
            <div class="wn-rel-head-left">
              <span class="wn-rel-ver tnum">v${escapeHtml(rel.version)}</span>
              ${badgeHtml}
            </div>
            <span class="wn-rel-title">${escapeHtml(rel.title || '')}</span>
          </div>
          <ul class="wn-rel-items">${itemsHtml}</ul>
        </article>`;
    }).join('');

    if ($('wn-scroll')) $('wn-scroll').scrollTop = 0;
  }

  function openWhatsNewModal(lastSeenOverride) {
    const modal = $('whats-new-modal');
    if (!modal) return;
    const seen = lastSeenOverride !== undefined ? lastSeenOverride : getLastSeenVersionForUser(state.user);
    renderWhatsNewModal(seen);
    modal.classList.remove('hidden');
  }

  function markWhatsNewSeen() {
    const curVer = getEffectiveAppVersion();
    const uname = state.user && state.user.username;
    try {
      localStorage.setItem(wnStorageKey(uname), curVer);
    } catch (_) { }
    if (state.user) {
      state.user.last_seen_version = curVer;
    }
    if (uname) {
      apiFetch('/api/user/whats-new-seen', {
        method: 'POST',
        body: JSON.stringify({ version: curVer }),
      }).catch(() => { });
    }
  }

  function closeWhatsNewModal() {
    const modal = $('whats-new-modal');
    if (modal && !modal.classList.contains('hidden')) {
      modal.classList.add('hidden');
      markWhatsNewSeen();
    }
  }

  function maybeShowWhatsNew(user) {
    if (!user) return;
    // Never interrupt active full-screen system update overlay
    if ($('sys-update-modal') && !$('sys-update-modal').classList.contains('hidden')) return;
    const curVer = getEffectiveAppVersion();
    const lastSeen = getLastSeenVersionForUser(user);
    if (!lastSeen || compareSemver(curVer, lastSeen) > 0) {
      openWhatsNewModal(lastSeen);
    }
  }

  if ($('btn-wn-ok')) $('btn-wn-ok').onclick = closeWhatsNewModal;
  if ($('btn-wn-close')) $('btn-wn-close').onclick = closeWhatsNewModal;
  if ($('whats-new-modal')) {
    $('whats-new-modal').addEventListener('click', (e) => {
      if (e.target === $('whats-new-modal')) closeWhatsNewModal();
    });
  }
  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape' && $('whats-new-modal') && !$('whats-new-modal').classList.contains('hidden')) {
      closeWhatsNewModal();
    }
  });
  if ($('btn-upd-whats-new')) $('btn-upd-whats-new').onclick = () => openWhatsNewModal(getLastSeenVersionForUser(state.user));
  if ($('set-sidebar-ver')) {
    $('set-sidebar-ver').onclick = () => openWhatsNewModal(getLastSeenVersionForUser(state.user));
    $('set-sidebar-ver').onkeydown = (e) => {
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        openWhatsNewModal(getLastSeenVersionForUser(state.user));
      }
    };
  }

  // =========================================================================
  // APPLE-STYLE VERTICAL SQUELCH STEPPER (+ / VALUE / -) FOR MOBILE PHONES
  // =========================================================================
  const MOB_SQ_STEPPER_CONFIGS = {
    'ctl-squelch': {
      title: 'Squelch',
      unit: 'dB',
      offAtMin: true,
      offThreshold: -118,
      hint: (v) => (v <= -118 ? 'Wyłączony — słyszysz pełny szum' : `Blokada szumów aktywna (${Math.round(v)} dB)`),
      formatVal: (v) => (v <= -118 ? 'OFF' : String(Math.round(v))),
      formatUnit: (v) => (v <= -118 ? 'WYŁ.' : 'dB'),
    },
    'rec-sq-snr': {
      title: 'Czułość Auto SNR',
      unit: 'dB',
      offAtMin: false,
      hint: (v) => `Nagrywa sygnały od +${Number(v).toFixed(1)} dB ponad szum tła`,
      formatVal: (v) => `+${Number(v).toFixed(1)}`,
      formatUnit: () => 'dB SNR',
    },
    'rec-sq-db': {
      title: 'Ręczny próg Squelch',
      unit: 'dBFS',
      offAtMin: false,
      hint: (v) => `Nagrywa powyżej stałego progu ${Math.round(v)} dBFS`,
      formatVal: (v) => String(Math.round(v)),
      formatUnit: () => 'dBFS',
    },
    'qrec-sq-snr': {
      title: 'Czułość Auto SNR',
      unit: 'dB',
      offAtMin: false,
      hint: (v) => `Nagrywa sygnały od +${Number(v).toFixed(1)} dB ponad szum tła`,
      formatVal: (v) => `+${Number(v).toFixed(1)}`,
      formatUnit: () => 'dB SNR',
    },
    'qrec-sq-db': {
      title: 'Ręczny próg Squelch',
      unit: 'dBFS',
      offAtMin: false,
      hint: (v) => `Nagrywa powyżej stałego progu ${Math.round(v)} dBFS`,
      formatVal: (v) => String(Math.round(v)),
      formatUnit: () => 'dBFS',
    },
    'usr-cust-sql': {
      title: 'Squelch kanału',
      unit: 'dB',
      offAtMin: true,
      offThreshold: -118,
      hint: (v) => (v <= -118 ? 'Domyślnie wyłączony' : `Ustawi squelch na ${Math.round(v)} dB`),
      formatVal: (v) => (v <= -118 ? 'OFF' : String(Math.round(v))),
      formatUnit: (v) => (v <= -118 ? 'WYŁ.' : 'dB'),
    },
    'savech-sql': {
      title: 'Squelch kanału',
      unit: 'dB',
      offAtMin: true,
      offThreshold: -118,
      hint: (v) => (v <= -118 ? 'Domyślnie wyłączony' : `Ustawi squelch na ${Math.round(v)} dB`),
      formatVal: (v) => (v <= -118 ? 'OFF' : String(Math.round(v))),
      formatUnit: (v) => (v <= -118 ? 'WYŁ.' : 'dB'),
    },
  };

  var mobSqSteppers = mobSqSteppers || {};

  function syncMobileSquelchStepper(inputId) {
    const entry = mobSqSteppers && mobSqSteppers[inputId];
    if (!entry) return;
    const { input, cfg, valEl, unitEl, hintEl, readoutEl, plusBtn, minusBtn, offBtn } = entry;
    const min = Number(input.min);
    const max = Number(input.max);
    const val = Number(input.value);
    const isOff = !!(cfg.offAtMin && val <= (cfg.offThreshold ?? min));
    valEl.textContent = cfg.formatVal(val);
    unitEl.textContent = cfg.formatUnit(val);
    hintEl.textContent = cfg.hint(val);
    readoutEl.classList.toggle('is-off', isOff);
    readoutEl.classList.toggle('is-active', !isOff);
    plusBtn.disabled = val >= max - 1e-6;
    minusBtn.disabled = val <= min + 1e-6;
    if (offBtn) offBtn.classList.toggle('hidden', isOff);
  }

  function initMobileSquelchSteppers() {
    document.querySelectorAll('.has-mob-sq-stepper[data-sq-for]').forEach((row) => {
      const inputId = row.dataset.sqFor;
      const input = $(inputId);
      const cfg = MOB_SQ_STEPPER_CONFIGS[inputId];
      if (!input || !cfg || mobSqSteppers[inputId]) return;

      const wrap = document.createElement('div');
      wrap.className = 'mob-sq-stepper-wrap';
      wrap.innerHTML = `
        <div class="mob-sq-info">
          <span class="mob-sq-title">${escapeHtml(cfg.title)}</span>
          <span class="mob-sq-hint"></span>
          ${cfg.offAtMin ? '<button type="button" class="mob-sq-quick-off hidden">Wyłącz (OFF)</button>' : ''}
        </div>
        <div class="mob-sq-capsule" role="group" aria-label="${escapeHtml(cfg.title)}">
          <button type="button" class="mob-sq-btn is-plus" aria-label="Zwiększ">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round"><path d="M12 5v14M5 12h14"/></svg>
          </button>
          <div class="mob-sq-readout">
            <span class="mob-sq-val tnum"></span>
            <span class="mob-sq-unit"></span>
          </div>
          <button type="button" class="mob-sq-btn is-minus" aria-label="Zmniejsz">
            <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round"><path d="M5 12h14"/></svg>
          </button>
        </div>`;
      row.appendChild(wrap);

      const valEl = wrap.querySelector('.mob-sq-val');
      const unitEl = wrap.querySelector('.mob-sq-unit');
      const hintEl = wrap.querySelector('.mob-sq-hint');
      const readoutEl = wrap.querySelector('.mob-sq-readout');
      const plusBtn = wrap.querySelector('.mob-sq-btn.is-plus');
      const minusBtn = wrap.querySelector('.mob-sq-btn.is-minus');
      const offBtn = wrap.querySelector('.mob-sq-quick-off');

      mobSqSteppers[inputId] = { input, cfg, valEl, unitEl, hintEl, readoutEl, plusBtn, minusBtn, offBtn };

      const applyStep = (dir, mult = 1) => {
        const min = Number(input.min);
        const max = Number(input.max);
        const step = Number(input.step || 1);
        const cur = Number(input.value);
        // When stepping up from OFF (-120) on live squelch, jump cleanly to -115 so user feels immediate response
        let next = cur + dir * step * mult;
        if (cfg.offAtMin && dir > 0 && cur <= (cfg.offThreshold ?? min)) {
          next = Math.min(max, Math.max(cur + step, -110));
        }
        next = Math.min(max, Math.max(min, Math.round(next / step) * step));
        // Clean floating point noise for 0.5 steps
        next = Math.round(next * 10) / 10;
        if (Math.abs(next - cur) < 1e-6) return;
        input.value = String(next);
        input.dispatchEvent(new Event('input', { bubbles: true }));
        syncMobileSquelchStepper(inputId);
      };

      const bindHoldButton = (btn, dir) => {
        let holdTimer = null;
        let repeatTimer = null;
        let ticks = 0;
        const stopHold = () => {
          if (holdTimer) { clearTimeout(holdTimer); holdTimer = null; }
          if (repeatTimer) { clearInterval(repeatTimer); repeatTimer = null; }
          ticks = 0;
        };
        btn.addEventListener('pointerdown', (e) => {
          if (btn.disabled) return;
          e.preventDefault();
          applyStep(dir, 1);
          stopHold();
          holdTimer = setTimeout(() => {
            repeatTimer = setInterval(() => {
              ticks++;
              applyStep(dir, ticks > 10 ? 2 : 1);
            }, 85);
          }, 340);
        });
        btn.addEventListener('pointerup', stopHold);
        btn.addEventListener('pointercancel', stopHold);
        btn.addEventListener('pointerleave', stopHold);
        // Keyboard accessibility (Enter / Space)
        btn.addEventListener('keydown', (e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            applyStep(dir, 1);
          }
        });
      };

      bindHoldButton(plusBtn, 1);
      bindHoldButton(minusBtn, -1);

      if (offBtn) {
        offBtn.onclick = () => {
          input.value = String(input.min);
          input.dispatchEvent(new Event('input', { bubbles: true }));
          syncMobileSquelchStepper(inputId);
        };
      }

      input.addEventListener('input', () => syncMobileSquelchStepper(inputId));
      input.addEventListener('change', () => syncMobileSquelchStepper(inputId));
      syncMobileSquelchStepper(inputId);
    });
  }
  initMobileSquelchSteppers();

  renderFreqDigits();
  checkSession();
})();
