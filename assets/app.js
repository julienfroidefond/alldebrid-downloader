/* AllDebrid Downloader — interface web */
(function () {
  "use strict";

  // ---------------------------------------------------------------------------
  // Icônes (SVG internes, aucune ressource externe)
  // ---------------------------------------------------------------------------
  const ICONS = {
    torrent: '<path d="M12 3v12m0 0 4-4m-4 4-4-4"/><path d="M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2"/>',
    download: '<path d="M12 3v12m0 0 4-4m-4 4-4-4"/><path d="M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2"/>',
    upload: '<path d="M12 16V4m0 0 4 4m-4-4-4 4"/><path d="M4 17v2a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-2"/>',
    settings: '<path d="M4 6h10M18 6h2M4 12h2M10 12h10M4 18h8M16 18h4"/><circle cx="16" cy="6" r="2"/><circle cx="8" cy="12" r="2"/><circle cx="14" cy="18" r="2"/>',
    logs: '<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5M9 13h6M9 17h4"/>',
    logout: '<path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><path d="m16 17 5-5-5-5M21 12H9"/>',
    refresh: '<path d="M3 12a9 9 0 0 1 15-6.7L21 8M21 3v5h-5M21 12a9 9 0 0 1-15 6.7L3 16M3 21v-5h5"/>',
    retry: '<path d="M3 12a9 9 0 1 0 3-6.7L3 8"/><path d="M3 3v5h5"/>',
    plus: '<path d="M12 5v14M5 12h14"/>',
    search: '<circle cx="11" cy="11" r="7"/><path d="m20 20-3.5-3.5"/>',
    chevron: '<path d="m9 6 6 6-6 6"/>',
    pause: '<rect x="6" y="5" width="4" height="14" rx="1" fill="currentColor" stroke="none"/><rect x="14" y="5" width="4" height="14" rx="1" fill="currentColor" stroke="none"/>',
    play: '<path d="M7 4.5v15l12-7.5z" fill="currentColor" stroke="none"/>',
    trash: '<path d="M3 6h18M8 6V4h8v2M19 6l-1 14H6L5 6M10 11v6M14 11v6"/>',
    alert: '<path d="M12 3 2.5 20h19z"/><path d="M12 9v5M12 17.5v.5"/>',
    check: '<circle cx="12" cy="12" r="9"/><path d="m8 12 3 3 5-6"/>',
    clock: '<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>',
    bolt: '<path d="M13 2 4 14h7l-1 8 9-12h-7z"/>',
    cloud: '<path d="M7 18a5 5 0 0 1-.8-9.9A6 6 0 0 1 18 9a4.5 4.5 0 0 1 .5 9z"/>',
    disk: '<rect x="3" y="5" width="18" height="14" rx="2"/><path d="M3 15h18"/><path d="M7 11h.01M11 11h.01"/>',
    users: '<circle cx="9" cy="8" r="3.5"/><path d="M2.5 20a6.5 6.5 0 0 1 13 0"/><path d="M16 5a3 3 0 0 1 0 6M18 14a5 5 0 0 1 3.5 6"/>',
    file: '<path d="M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z"/><path d="M14 3v5h5"/>',
    copy: '<rect x="9" y="9" width="11" height="11" rx="2"/><path d="M5 15V6a2 2 0 0 1 2-2h9"/>',
    key: '<circle cx="7.5" cy="15.5" r="4.5"/><path d="m11 12 9-9M17 6l3 3M14 9l2 2"/>',
    server: '<rect x="4" y="4" width="16" height="7" rx="2"/><rect x="4" y="13" width="16" height="7" rx="2"/><path d="M8 7.5h.01M8 16.5h.01"/>',
    folder: '<path d="M3 7a2 2 0 0 1 2-2h4l2 2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>',
    lock: '<rect x="4" y="11" width="16" height="10" rx="2"/><path d="M8 11V8a4 4 0 0 1 8 0v3"/>',
    user: '<circle cx="12" cy="8" r="4"/><path d="M4 21a8 8 0 0 1 16 0"/>',
    info: '<circle cx="12" cy="12" r="9"/><path d="M12 11v6M12 7.5v.5"/>',
    external: '<path d="M14 4h6v6M20 4l-9 9"/><path d="M18 13v5a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h5"/>',
    x: '<path d="M6 6l12 12M18 6 6 18"/>',
    link: '<path d="M10 13a5 5 0 0 0 7.5.5l2-2a5 5 0 0 0-7-7l-1 1"/><path d="M14 11a5 5 0 0 0-7.5-.5l-2 2a5 5 0 0 0 7 7l1-1"/>',
    list: '<path d="M8 6h13M8 12h13M8 18h13"/><path d="M3 6h.01M3 12h.01M3 18h.01"/>'
  };

  function svg(name) {
    return `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${ICONS[name] || ""}</svg>`;
  }
  function iconSpan(name) {
    return `<span class="icon" aria-hidden="true">${svg(name)}</span>`;
  }
  function hydrateIcons(root) {
    (root || document).querySelectorAll("[data-icon]").forEach((el) => {
      el.innerHTML = svg(el.dataset.icon);
    });
  }

  // ---------------------------------------------------------------------------
  // Utilitaires
  // ---------------------------------------------------------------------------
  const $ = (sel, root) => (root || document).querySelector(sel);
  const $$ = (sel, root) => Array.from((root || document).querySelectorAll(sel));

  function esc(value) {
    return String(value == null ? "" : value)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  const nfCache = {};
  function fmtNum(v, maxDigits) {
    const d = maxDigits == null ? 0 : maxDigits;
    if (!nfCache[d]) {
      nfCache[d] = new Intl.NumberFormat("fr-FR", { maximumFractionDigits: d });
    }
    return nfCache[d].format(v);
  }

  function fmtBytes(n) {
    n = Number(n) || 0;
    if (n <= 0) return "0 o";
    const units = ["o", "Ko", "Mo", "Go", "To", "Po"];
    const i = Math.min(units.length - 1, Math.floor(Math.log(n) / Math.log(1024)));
    const v = n / Math.pow(1024, i);
    const d = i === 0 ? 0 : v >= 100 ? 0 : v >= 10 ? 1 : 2;
    return `${fmtNum(v, d)} ${units[i]}`;
  }

  function fmtSpeed(n) {
    n = Number(n) || 0;
    return n > 0 ? `${fmtBytes(n)}/s` : "0 o/s";
  }

  function fmtDuration(sec) {
    if (sec == null || isNaN(sec)) return "—";
    sec = Math.max(0, Math.floor(sec));
    if (sec < 60) return `${sec} s`;
    const m = Math.floor(sec / 60);
    if (m < 60) return `${m} min`;
    const h = Math.floor(m / 60);
    const rm = m % 60;
    if (h < 24) return rm ? `${h} h ${rm}` : `${h} h`;
    const d = Math.floor(h / 24);
    const rh = h % 24;
    return rh ? `${d} j ${rh} h` : `${d} j`;
  }

  function fmtAge(ts) {
    if (!ts) return "—";
    const diff = Math.max(0, Math.floor(Date.now() / 1000) - ts);
    if (diff < 10) return "à l'instant";
    return `il y a ${fmtDuration(diff)}`;
  }

  function fmtDate(ts) {
    if (!ts) return "—";
    return new Date(ts * 1000).toLocaleString("fr-FR", {
      day: "2-digit", month: "2-digit", year: "numeric", hour: "2-digit", minute: "2-digit"
    });
  }

  function fmtDateOnly(ts) {
    if (!ts) return "—";
    return new Date(ts * 1000).toLocaleDateString("fr-FR", { day: "numeric", month: "long", year: "numeric" });
  }

  async function copyText(text) {
    try {
      await navigator.clipboard.writeText(text);
      showToast("Copié dans le presse-papiers", "success");
    } catch (_e) {
      const ta = document.createElement("textarea");
      ta.value = text;
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      document.body.appendChild(ta);
      ta.select();
      try {
        document.execCommand("copy");
        showToast("Copié dans le presse-papiers", "success");
      } catch (_e2) {
        showToast("Copie impossible", "error");
      }
      ta.remove();
    }
  }

  function showToast(message, type) {
    const t = type || "info";
    const host = $("#toasts");
    if (!host) return;
    const el = document.createElement("div");
    el.className = `toast ${t}`;
    const iconName = t === "success" ? "check" : t === "error" ? "alert" : "info";
    el.innerHTML = `${iconSpan(iconName)}<span>${esc(message)}</span>`;
    host.appendChild(el);
    while (host.children.length > 5) host.removeChild(host.firstElementChild);
    setTimeout(() => {
      el.classList.add("leaving");
      setTimeout(() => el.remove(), 220);
    }, 4500);
  }

  // ---------------------------------------------------------------------------
  // État
  // ---------------------------------------------------------------------------
  const state = {
    loggedIn: false,
    me: null,
    dashboard: null,
    settings: null,
    logs: [],
    view: "torrents",
    filter: "all",
    search: "",
    expanded: new Set(),
    pollTimer: null,
    polling: false,
    logsAuto: true,
    modalHash: null,
    pin: null,
    pinTimer: null,
    loginInFlight: false,
    compactList: (() => {
      try { return localStorage.getItem("ad-torrent-list-density") === "compact"; }
      catch (_e) { return false; }
    })(),
    logsLevel: "ALL"
  };

  const FILTERS = [
    { id: "all", label: "Tous" },
    { id: "active", label: "En cours" },
    { id: "waiting", label: "En attente" },
    { id: "completed", label: "Terminés" },
    { id: "paused", label: "En pause" },
    { id: "unavailable", label: "Indisponibles", alert: true },
    { id: "error", label: "Erreurs", alert: true }
  ];

  function matchesFilter(t, filter) {
    switch (filter) {
      case "active": return t.state === "downloading" || t.state === "fetching";
      case "waiting": return t.state === "queued";
      case "completed": return t.state === "completed";
      case "paused": return t.state === "paused";
      case "unavailable": return t.availability === "unavailable";
      case "error": return t.state === "error" && t.availability !== "unavailable";
      default: return true;
    }
  }

  async function api(path, opts) {
    opts = opts || {};
    const init = { method: opts.method || "GET", headers: {}, credentials: "same-origin" };
    if (opts.json !== undefined) {
      init.headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(opts.json);
    } else if (opts.form !== undefined) {
      init.headers["Content-Type"] = "application/x-www-form-urlencoded";
      init.body = new URLSearchParams(opts.form).toString();
    } else if (opts.body !== undefined) {
      init.body = opts.body;
    }
    const res = await fetch(path, init);
    if (res.status === 401) {
      showLogin();
      throw new Error("Session expirée, reconnectez-vous");
    }
    return res;
  }

  async function apiJson(path, opts) {
    const res = await api(path, opts);
    let data = {};
    try { data = await res.json(); } catch (_e) { data = {}; }
    if (!res.ok) throw new Error(data.error || `Erreur HTTP ${res.status}`);
    return data;
  }

  // ---------------------------------------------------------------------------
  // Authentification
  // ---------------------------------------------------------------------------
  function showLogin(message) {
    state.loggedIn = false;
    if (state.pollTimer) { clearTimeout(state.pollTimer); state.pollTimer = null; }
    if (state.pinTimer) { clearInterval(state.pinTimer); state.pinTimer = null; }
    state.pin = null;
    $("#boot").classList.add("hidden");
    $("#app-view").classList.add("hidden");
    $("#login-view").classList.remove("hidden");
    const err = $("#login-error");
    if (message) {
      err.textContent = message;
      err.hidden = false;
    } else {
      err.hidden = true;
    }
    const user = $("#login-username");
    const pass = $("#login-password");
    if (pass) pass.value = "";
    setTimeout(() => { if (user && !user.value) user.focus(); else if (pass) pass.focus(); }, 30);
  }

  async function loginSubmit(e) {
    e.preventDefault();
    if (state.loginInFlight) return;
    const username = $("#login-username").value.trim();
    const password = $("#login-password").value;
    const err = $("#login-error");
    const card = $(".login-card");
    err.hidden = true;
    if (!username || !password) {
      err.textContent = "Renseignez l'identifiant et le mot de passe.";
      err.hidden = false;
      return;
    }
    const btn = e.target.querySelector('button[type="submit"]');
    state.loginInFlight = true;
    if (btn) btn.disabled = true;
    try {
      const body = new URLSearchParams({ username, password }).toString();
      const res = await fetch("/api/v2/auth/login", {
        method: "POST",
        headers: { "Content-Type": "application/x-www-form-urlencoded" },
        credentials: "same-origin",
        body
      });
      const text = (await res.text()).trim();
      if (text === "Ok.") {
        state.me = { authenticated: true, username };
        await enterApp();
      } else {
        err.textContent = "Identifiant ou mot de passe incorrect.";
        err.hidden = false;
        if (card) {
          card.classList.remove("shake");
          void card.offsetWidth;
          card.classList.add("shake");
        }
        $("#login-password").value = "";
        $("#login-password").focus();
      }
    } catch (_e) {
      err.textContent = "Impossible de joindre le serveur.";
      err.hidden = false;
    } finally {
      state.loginInFlight = false;
      if (btn) btn.disabled = false;
    }
  }

  async function logout() {
    try {
      await fetch("/api/v2/auth/logout", { method: "POST", credentials: "same-origin" });
    } catch (_e) { /* ignore */ }
    state.dashboard = null;
    state.settings = null;
    state.logs = [];
    state.expanded.clear();
    state.filter = "all";
    state.search = "";
    const search = $("#search-input");
    if (search) search.value = "";
    showLogin();
  }

  async function enterApp() {
    state.loggedIn = true;
    state.view = "torrents";
    $("#login-view").classList.add("hidden");
    $("#app-view").classList.remove("hidden");
    setViewButtons("torrents");
    try {
      await Promise.all([loadSettings(true), loadDashboard(false)]);
    } catch (_e) { /* les erreurs sont signalées par les fonctions */ }
    startPolling();
  }

  // ---------------------------------------------------------------------------
  // Tableau de bord
  // ---------------------------------------------------------------------------
  async function loadDashboard(silent) {
    if (!state.loggedIn || state.polling) return;
    state.polling = true;
    try {
      const data = await apiJson("/api/ui/dashboard");
      state.dashboard = data;
      renderAccount(data.overview);
      if (state.view === "torrents") {
        renderStats(data.overview);
        renderFilterChips(data);
        renderTorrents(data);
      }
      const navCount = $("#nav-count");
      if (navCount) navCount.textContent = String(data.overview.total);
    } catch (e) {
      if (!silent) showToast(e.message || "Erreur de chargement", "error");
    } finally {
      state.polling = false;
    }
  }

  function renderAccount(ov) {
    const nameEl = $("#account-name");
    const subEl = $("#account-sub");
    const av = $("#account-avatar");
    const dot = $("#account-dot");
    const pill = $("#conn-pill");
    if (!nameEl) return;
    if (ov.ad_user) {
      const u = ov.ad_user;
      av.textContent = (u.username || "A").slice(0, 1).toUpperCase();
      nameEl.textContent = u.username || "AllDebrid";
      if (u.is_premium) {
        subEl.textContent = "Premium" + (u.premium_until ? ` · jusqu'au ${fmtDateOnly(u.premium_until)}` : "");
        dot.className = "dot dot-green";
      } else {
        subEl.textContent = u.is_trial ? "Essai" : "Compte standard";
        dot.className = "dot dot-amber";
      }
      pill.innerHTML = `<span class="dot ${u.is_premium ? "dot-green" : "dot-amber"}"></span>AllDebrid · ${esc(u.username || "")}`;
    } else if (!ov.ad_configured) {
      av.textContent = "?";
      nameEl.textContent = "AllDebrid";
      subEl.textContent = "Non configuré";
      dot.className = "dot dot-red";
      pill.innerHTML = `<span class="dot dot-amber"></span>AllDebrid non configuré`;
    } else if (ov.ad_user_error) {
      av.textContent = "!";
      nameEl.textContent = "AllDebrid";
      subEl.textContent = "Connexion échouée";
      dot.className = "dot dot-red";
      pill.innerHTML = `<span class="dot dot-red"></span>AllDebrid indisponible`;
    } else {
      av.textContent = "…";
      nameEl.textContent = "AllDebrid";
      subEl.textContent = "Connexion…";
      dot.className = "dot dot-amber";
      pill.innerHTML = `<span class="dot dot-amber"></span>AllDebrid…`;
    }
  }

  function renderStats(ov) {
    const host = $("#stats-grid");
    if (!host) return;
    const total = ov.total_space || 0;
    const free = ov.free_space || 0;
    const usedPct = total > 0 ? Math.min(100, Math.max(0, ((total - free) / total) * 100)) : 0;
    const cards = [
      {
        cls: "accent", icon: "bolt", label: "Vitesse actuelle",
        value: fmtSpeed(ov.dl_speed),
        sub: `${ov.downloading} téléchargement${ov.downloading > 1 ? "s" : ""} actif${ov.downloading > 1 ? "s" : ""}`
      },
      {
        cls: "blue", icon: "cloud", label: "En préparation",
        value: String(ov.fetching + ov.queued),
        sub: `${ov.fetching} chez AllDebrid · ${ov.queued} en attente`
      },
      {
        cls: "green", icon: "check", label: "Terminés",
        value: String(ov.completed),
        sub: `sur ${ov.total} torrent${ov.total > 1 ? "s" : ""}`
      },
      {
        cls: ov.unavailable > 0 ? "red" : "", icon: "alert", label: "Indisponibles",
        value: String(ov.unavailable),
        sub: `${ov.errored} erreur${ov.errored > 1 ? "s" : ""}`
      },
      {
        cls: "", icon: "disk", label: "Espace disque",
        value: fmtBytes(free),
        sub: total > 0 ? `libre sur ${fmtBytes(total)}` : "dossier de destination",
        extra: `<div class="stat-diskbar" aria-hidden="true"><span style="width:${usedPct.toFixed(1)}%"></span></div>`
      }
    ];
    host.innerHTML = cards.map((c) => `
      <div class="stat ${c.cls}">
        <div class="stat-top">
          <span class="stat-label">${esc(c.label)}</span>
          <span class="stat-icon">${svg(c.icon)}</span>
        </div>
        <div class="stat-value">${esc(c.value)}</div>
        <div class="stat-sub">${esc(c.sub)}</div>
        ${c.extra || ""}
      </div>`).join("");
  }

  function renderFilterChips(data) {
    const host = $("#filter-chips");
    if (!host) return;
    const list = (data && data.torrents) || [];
    host.innerHTML = FILTERS.map((f) => {
      const count = list.filter((t) => matchesFilter(t, f.id)).length;
      const active = state.filter === f.id ? " active" : "";
      const alert = f.alert && count > 0 ? " alert" : "";
      return `<button type="button" class="chip${active}${alert}" role="tab" aria-selected="${state.filter === f.id}" data-filter="${f.id}">${esc(f.label)} <span class="chip-count">${count}</span></button>`;
    }).join("");
  }

  function primaryBadge(t) {
    if (t.state === "completed") {
      return `<span class="badge badge-green"><span class="dot"></span>Terminé</span>`;
    }
    if (t.state === "paused") {
      return `<span class="badge badge-amber"><span class="dot"></span>En pause</span>`;
    }
    switch (t.availability) {
      case "available":
        return `<span class="badge badge-green"><span class="dot"></span>Disponible</span>`;
      case "debrid_downloading": {
        let extra = "";
        if (t.total_size > 0 && t.ad_downloaded > 0) {
          extra = ` ${Math.min(100, Math.round((t.ad_downloaded / t.total_size) * 100))}%`;
        }
        return `<span class="badge badge-blue"><span class="dot"></span>Préparation AllDebrid${extra}</span>`;
      }
      case "unavailable":
        return `<span class="badge badge-red"><span class="dot"></span>Indisponible</span>`;
      case "error":
        return `<span class="badge badge-red"><span class="dot"></span>Erreur</span>`;
      default:
        return `<span class="badge badge-neutral"><span class="dot"></span>Inconnu</span>`;
    }
  }

  function toneFor(t) {
    if (t.state === "completed") return { cls: "green", icon: "check" };
    if (t.availability === "unavailable" || t.state === "error") return { cls: "red", icon: "alert" };
    if (t.state === "paused") return { cls: "amber", icon: "pause" };
    if (t.state === "downloading") return { cls: "accent", icon: "download" };
    if (t.state === "fetching") return { cls: "blue", icon: "cloud" };
    if (t.state === "queued") return { cls: "muted", icon: "clock" };
    return { cls: "muted", icon: "clock" };
  }

  function fileStatusInfo(status) {
    switch (status) {
      case "done": return { label: "Terminé", icon: "check", cls: "done" };
      case "downloading": return { label: "En cours", icon: "download", cls: "downloading" };
      case "error": return { label: "Erreur", icon: "alert", cls: "error" };
      case "skipped": return { label: "Ignoré", icon: "x", cls: "skipped" };
      default: return { label: "En attente", icon: "clock", cls: "pending" };
    }
  }

  function filesHtml(t) {
    if (!t.files || !t.files.length) {
      return `<p class="help">Les fichiers seront listés dès qu'AllDebrid aura préparé le torrent.</p>`;
    }
    const rows = t.files.map((f) => {
      const info = fileStatusInfo(f.status);
      let pct = 0;
      if (f.status === "done") pct = 100;
      else if (f.selected && f.size > 0) pct = Math.min(100, Math.round((f.downloaded / f.size) * 100));
      const progressCell = f.status === "skipped"
        ? `<span class="help">—</span>`
        : `<div class="col-progress-inner"><span class="help">${pct} %</span><div class="mini-progress"><span style="width:${pct}%"></span></div></div>`;
      return `<tr class="file-row ${f.status === "skipped" ? "skipped" : ""}">
        <td><div class="file-name">${iconSpan(f.status === "skipped" ? "x" : "file")}<span>${esc(f.rel_path || f.name)}</span></div>${f.error ? `<span class="help">${esc(f.error)}</span>` : ""}</td>
        <td class="col-size">${f.size > 0 ? fmtBytes(f.size) : "—"}</td>
        <td class="col-progress">${progressCell}</td>
        <td class="col-state"><span class="file-state ${info.cls}">${iconSpan(info.icon)}${info.label}</span></td>
      </tr>`;
    }).join("");
    const done = t.files.filter((f) => f.selected && f.status === "done").length;
    const selected = t.files.filter((f) => f.selected).length;
    return `<div class="files-block">
      <div class="files-title"><span>${iconSpan("folder")} Fichiers du torrent</span><span class="files-count">${done}/${selected} sélectionné${selected > 1 ? "s" : ""}</span></div>
      <div class="files-scroll">
        <table class="files-table">
          <thead><tr><th>Fichier</th><th class="col-size">Taille</th><th class="col-progress">Progression</th><th class="col-state">État</th></tr></thead>
          <tbody>${rows}</tbody>
        </table>
      </div>
    </div>`;
  }

  function detailsHtml(t) {
    const items = [];
    const add = (label, value, mono) => items.push({ label, value, mono: !!mono });
    add("Hash", `<code>${esc(t.hash)}</code>`);
    add("ID AllDebrid", t.alldebrid_id != null ? String(t.alldebrid_id) : "—", true);
    let adState = "—";
    if (t.alldebrid_id != null) {
      adState = esc(t.ad_status || "—") + (t.ad_status_code >= 0 ? ` (code ${t.ad_status_code})` : "");
    }
    add("État AllDebrid", adState);
    add("Pairs (seeders)", t.seeders != null ? String(t.seeders) : "—", true);
    add("Taille totale", fmtBytes(t.total_size || t.size));
    add("Taille sélectionnée", fmtBytes(t.size));
    if (t.ad_speed > 0) add("Vitesse AllDebrid", fmtSpeed(t.ad_speed));
    add("Dossier", esc(t.save_path), true);
    add("Contenu", esc(t.content_path || "—"), true);
    add("Catégorie", t.category ? esc(t.category) : "—");
    add("Tags", t.tags ? esc(t.tags) : "—");
    add("Ajouté le", fmtDate(t.added_on));
    add("Terminé le", t.completion_on ? fmtDate(t.completion_on) : "—");
    add("Dernière activité", t.last_activity ? fmtAge(t.last_activity) : "—");

    return `<div class="torrent-details">
      <div class="detail-grid">
        ${items.map((i) => `<div class="detail-item"><span class="detail-label">${esc(i.label)}</span><span class="detail-value ${i.mono ? "mono" : ""}">${i.value}</span></div>`).join("")}
      </div>
      ${filesHtml(t)}
    </div>`;
  }

  function progressInfo(t) {
    if (t.state === "completed") return { cls: "done", pct: 100, label: "100 %" };
    const pct = Math.round((Number(t.progress) || 0) * 100);
    if (t.state === "error") return { cls: "error", pct, label: `${pct} %` };
    if (t.state === "paused") return { cls: "paused", pct, label: `${pct} %` };
    if (t.state === "fetching" || (t.state === "queued" && !t.ad_ready) || (t.ad_ready && !t.files_fetched)) {
      let label = "…";
      if (t.total_size > 0 && t.ad_downloaded > 0) {
        label = `${Math.min(100, Math.round((t.ad_downloaded / t.total_size) * 100))} %`;
      }
      return { cls: "indeterminate", pct: 0, label };
    }
    return { cls: t.state === "downloading" ? "" : "blue", pct, label: `${pct} %` };
  }

  function actionButtons(t, expanded) {
    const h = esc(t.hash);
    let buttons = "";
    if (t.state === "error") {
      buttons += `<button type="button" class="icon-btn accent" data-action="retry" data-hash="${h}" title="Réessayer" aria-label="Réessayer">${iconSpan("retry")}</button>`;
    } else if (t.state === "completed") {
      // rien d'autre que suppression / détails
    } else if (t.state === "paused") {
      buttons += `<button type="button" class="icon-btn accent" data-action="resume" data-hash="${h}" title="Reprendre" aria-label="Reprendre">${iconSpan("play")}</button>`;
    } else {
      buttons += `<button type="button" class="icon-btn" data-action="pause" data-hash="${h}" title="Mettre en pause" aria-label="Mettre en pause">${iconSpan("pause")}</button>`;
    }
    buttons += `<button type="button" class="icon-btn danger" data-action="delete" data-hash="${h}" data-name="${esc(t.name)}" title="Supprimer" aria-label="Supprimer">${iconSpan("trash")}</button>`;
    buttons += `<button type="button" class="icon-btn" data-action="toggle" data-hash="${h}" title="${expanded ? "Masquer les détails" : "Voir les détails"}" aria-label="Détails du torrent" aria-expanded="${expanded}">${iconSpan("chevron")}</button>`;
    return buttons;
  }

  function torrentCardHtml(t) {
    const expanded = state.expanded.has(t.hash);
    const tone = toneFor(t);
    const prog = progressInfo(t);
    const h = esc(t.hash);
    const size = t.size > 0 ? t.size : t.total_size;
    const tags = (t.tags || "").split(",").map((s) => s.trim()).filter(Boolean);
    const badges = [
      primaryBadge(t),
      t.category ? `<span class="badge badge-cat">${iconSpan("folder")}${esc(t.category)}</span>` : "",
      ...tags.map((tag) => `<span class="badge badge-outline">#${esc(tag)}</span>`)
    ].filter(Boolean).join("");

    const meta = [];
    meta.push(`<span class="meta-item">${iconSpan("download")}<span><strong>${fmtBytes(t.downloaded)}</strong> / ${fmtBytes(size)}</span></span>`);
    if (t.state === "downloading" || t.dlspeed > 0) {
      meta.push(`<span class="meta-item">${iconSpan("bolt")}<span><strong>${fmtSpeed(t.dlspeed)}</strong></span></span>`);
    }
    if (t.state === "downloading" && t.eta_seconds != null && t.eta_seconds > 0) {
      meta.push(`<span class="meta-item">${iconSpan("clock")}<span>reste ${fmtDuration(t.eta_seconds)}</span></span>`);
    }
    if (t.seeders != null) {
      meta.push(`<span class="meta-item">${iconSpan("users")}<span>${t.seeders} pair${t.seeders > 1 ? "s" : ""}</span></span>`);
    }
    if (t.state === "downloading" && t.files_total > 0) {
      meta.push(`<span class="meta-item">${iconSpan("file")}<span>${t.files_done}/${t.files_total} fichier${t.files_total > 1 ? "s" : ""}</span></span>`);
    }
    meta.push(`<span class="meta-item">${iconSpan("clock")}<span>ajouté ${fmtAge(t.added_on)}</span></span>`);

    let errorHtml = "";
    if (t.error) {
      const unavailable = t.availability === "unavailable";
      const retry = t.state === "error"
        ? `<button type="button" class="btn btn-secondary btn-sm" data-action="retry" data-hash="${h}">${iconSpan("retry")}<span>Réessayer</span></button>`
        : "";
      errorHtml = `<div class="torrent-error ${unavailable ? "unavailable" : ""}">${iconSpan("alert")}<div class="torrent-error-body">${esc(t.error)}</div>${retry}</div>`;
    }

    return `<article class="torrent-card ${expanded ? "expanded" : ""}" data-hash="${h}">
      <div class="torrent-main">
        <div class="tone tone-${tone.cls}">${svg(tone.icon)}</div>
        <div class="torrent-body">
          <div class="torrent-top">
            <div class="torrent-heading">
              <button type="button" class="torrent-toggle" data-action="toggle" data-hash="${h}" aria-label="Afficher les détails" aria-expanded="${expanded}">${iconSpan("chevron")}</button>
              <div class="torrent-title-block">
                <button type="button" class="torrent-name" data-action="toggle" data-hash="${h}">${esc(t.name)}</button>
                <div class="torrent-badges">${badges}</div>
              </div>
            </div>
            <div class="torrent-actions">${actionButtons(t, expanded)}</div>
          </div>
          <div class="progress-row">
            <div class="progress ${prog.cls}" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${prog.cls === "indeterminate" ? 0 : prog.pct}"><span style="width:${prog.cls === "indeterminate" ? 34 : prog.pct}%"></span></div>
            <span class="progress-pct">${esc(prog.label)}</span>
          </div>
          <div class="stage">${esc(t.stage || "")}</div>
          ${errorHtml}
          <div class="torrent-meta">${meta.join("")}</div>
        </div>
      </div>
      ${expanded ? detailsHtml(t) : ""}
    </article>`;
  }

  function renderTorrents(data) {
    const host = $("#torrent-list");
    if (!host) return;
    host.classList.toggle("torrent-list-compact", state.compactList);
    updateDensityButton();
    const all = (data && data.torrents) || [];
    if (!all.length) {
      host.innerHTML = `<div class="empty-state">
        <div class="empty-icon">${svg("download")}</div>
        <div class="empty-title">Aucun torrent pour le moment</div>
        <p class="empty-text">Ajoutez un lien magnet ci-dessus, ou connectez Sonarr / Radarr à l'API qBittorrent de ce serveur pour envoyer vos téléchargements automatiquement.</p>
        <button type="button" class="btn btn-primary" data-action="open-add">${iconSpan("plus")}<span>Ajouter un torrent</span></button>
      </div>`;
      return;
    }
    const needle = state.search.trim().toLowerCase();
    const filtered = all.filter((t) => {
      if (!matchesFilter(t, state.filter)) return false;
      if (!needle) return true;
      const hay = `${t.name} ${t.hash} ${t.category} ${t.tags} ${t.ad_status} ${t.error || ""}`.toLowerCase();
      return hay.includes(needle);
    });
    if (!filtered.length) {
      host.innerHTML = `<div class="empty-state">
        <div class="empty-icon">${svg("search")}</div>
        <div class="empty-title">Aucun résultat</div>
        <p class="empty-text">Aucun torrent ne correspond à ce filtre ou à cette recherche.</p>
        <button type="button" class="btn btn-secondary" data-action="reset-filter">Réinitialiser les filtres</button>
      </div>`;
      return;
    }
    host.innerHTML = filtered.map(torrentCardHtml).join("");
  }

  function updateDensityButton() {
    const button = $("#toggle-density-btn");
    if (!button) return;
    const compact = state.compactList;
    button.title = compact ? "Vue détaillée" : "Vue compacte";
    button.setAttribute("aria-label", compact ? "Activer la vue détaillée" : "Activer la vue compacte");
    button.setAttribute("aria-pressed", String(compact));
    button.classList.toggle("active", compact);
  }

  // ---------------------------------------------------------------------------
  // Actions torrents
  // ---------------------------------------------------------------------------
  async function torrentAction(action, hash, name) {
    if (action === "toggle") {
      if (state.expanded.has(hash)) state.expanded.delete(hash);
      else state.expanded.add(hash);
      if (state.dashboard) renderTorrents(state.dashboard);
      return;
    }
    if (action === "delete") {
      openDeleteModal(hash, name || hash);
      return;
    }
    if (action === "open-add") {
      openAddPanel();
      return;
    }
    if (action === "reset-filter") {
      state.filter = "all";
      state.search = "";
      const input = $("#search-input");
      if (input) input.value = "";
      if (state.dashboard) {
        renderFilterChips(state.dashboard);
        renderTorrents(state.dashboard);
      }
      return;
    }
    try {
      if (action === "pause" || action === "resume") {
        await api(`/api/v2/torrents/${action}`, { method: "POST", form: { hashes: hash } });
        showToast(action === "pause" ? "Torrent mis en pause" : "Torrent repris", "success");
      } else if (action === "retry") {
        await apiJson(`/api/ui/torrents/${encodeURIComponent(hash)}/retry`, { method: "POST" });
        showToast("Nouvelle tentative lancée", "success");
      }
      await loadDashboard(true);
    } catch (e) {
      showToast(e.message || "Action impossible", "error");
    }
  }

  function openDeleteModal(hash, name) {
    state.modalHash = hash;
    $("#modal-text").innerHTML = `Supprimer <strong>${esc(name)}</strong> ? Le magnet sera également retiré du compte AllDebrid.`;
    $("#modal-delete-files").checked = false;
    $("#modal").classList.remove("hidden");
    $("#modal-cancel").focus();
  }

  function closeModal() {
    $("#modal").classList.add("hidden");
    state.modalHash = null;
  }

  async function confirmDelete() {
    const hash = state.modalHash;
    if (!hash) return;
    const deleteFiles = $("#modal-delete-files").checked;
    const btn = $("#modal-confirm");
    if (btn) btn.disabled = true;
    try {
      await api("/api/v2/torrents/delete", {
        method: "POST",
        form: { hashes: hash, deleteFiles: deleteFiles ? "true" : "false" }
      });
      state.expanded.delete(hash);
      closeModal();
      showToast("Torrent supprimé", "success");
      await loadDashboard(true);
    } catch (e) {
      showToast(e.message || "Suppression impossible", "error");
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  // ---------------------------------------------------------------------------
  // Ajout de torrent
  // ---------------------------------------------------------------------------
  function openAddPanel() {
    const panel = $("#add-panel");
    if (!panel) return;
    panel.classList.remove("hidden");
    const btn = $("#toggle-add-btn");
    if (btn) btn.setAttribute("aria-expanded", "true");
    loadSettings(true);
    setTimeout(() => { const ta = $("#add-magnet"); if (ta) ta.focus(); }, 40);
  }

  function closeAddPanel() {
    const panel = $("#add-panel");
    if (!panel) return;
    panel.classList.add("hidden");
    const form = $("#add-form");
    if (form) form.reset();
    const btn = $("#toggle-add-btn");
    if (btn) btn.setAttribute("aria-expanded", "false");
  }

  function populateAddCategories() {
    const sel = $("#add-category");
    if (!sel) return;
    const current = sel.value;
    const cats = (state.settings && state.settings.categories) || [];
    sel.innerHTML = `<option value="">Dossier par défaut</option>` + cats.map((c) =>
      `<option value="${esc(c.name)}">${esc(c.name)}${c.save_path ? " — " + esc(c.save_path) : ""}</option>`
    ).join("");
    if (cats.some((c) => c.name === current)) sel.value = current;
  }

  async function submitAddForm(e) {
    e.preventDefault();
    const magnet = $("#add-magnet").value.trim();
    const fileInput = $("#add-file");
    const file = fileInput && fileInput.files && fileInput.files[0];
    const category = $("#add-category").value;
    const savepath = $("#add-savepath").value.trim();
    const tags = $("#add-tags").value.trim();
    if (!magnet && !file) {
      showToast("Ajoutez un lien magnet ou un fichier .torrent", "error");
      $("#add-magnet").focus();
      return;
    }
    const btn = e.target.querySelector('button[type="submit"]');
    if (btn) btn.disabled = true;
    try {
      if (file) {
        const fd = new FormData();
        fd.append("torrents", file, file.name);
        if (magnet) fd.append("urls", magnet);
        fd.append("category", category);
        if (savepath) fd.append("savepath", savepath);
        if (tags) fd.append("tags", tags);
        const res = await fetch("/api/v2/torrents/add", { method: "POST", body: fd, credentials: "same-origin" });
        if (res.status === 401) { showLogin(); return; }
        const text = (await res.text()).trim();
        if (text === "Ok.") {
          showToast("Torrent envoyé à AllDebrid", "success");
          closeAddPanel();
          await loadDashboard(true);
        } else {
          showToast("Ajout refusé. Vérifiez le fichier .torrent et la connexion AllDebrid.", "error");
        }
      } else {
        const data = await apiJson("/api/ui/torrents/add", {
          method: "POST",
          json: { magnet, category, save_path: savepath, tags }
        });
        if (data.ok) {
          showToast(`${data.added} torrent${data.added > 1 ? "s" : ""} ajouté${data.added > 1 ? "s" : ""} — envoi à AllDebrid`, "success");
          if (data.errors && data.errors.length) showToast(data.errors.join(" · "), "error");
          closeAddPanel();
          await loadDashboard(true);
        } else {
          showToast((data.errors && data.errors[0]) || "Ajout impossible", "error");
        }
      }
    } catch (err) {
      showToast(err.message || "Erreur lors de l'ajout", "error");
    } finally {
      if (btn) btn.disabled = false;
    }
  }

  // ---------------------------------------------------------------------------
  // Réglages
  // ---------------------------------------------------------------------------
  async function loadSettings(silent) {
    try {
      const s = await apiJson("/api/ui/settings");
      state.settings = s;
      populateAddCategories();
      if (state.view === "settings") renderSettings();
      return s;
    } catch (e) {
      if (!silent) showToast(e.message || "Chargement des réglages impossible", "error");
      return null;
    }
  }

  function adStatusHtml(s) {
    const u = s.alldebrid_user;
    if (!s.alldebrid_token_set) {
      return `<div class="ad-status err">
        <div class="ad-avatar">?</div>
        <div class="ad-info"><div class="ad-name">Aucun compte AllDebrid lié</div><div class="ad-sub">Ajoutez votre jeton API ou connectez-vous avec un code PIN.</div></div>
      </div>`;
    }
    if (u) {
      const badge = u.is_premium
        ? `<span class="badge badge-green"><span class="dot"></span>${u.is_trial ? "Essai premium" : "Premium"}</span>`
        : `<span class="badge badge-amber"><span class="dot"></span>Standard</span>`;
      return `<div class="ad-status ok">
        <div class="ad-avatar">${esc((u.username || "A").slice(0, 1).toUpperCase())}</div>
        <div class="ad-info">
          <div class="ad-name">${esc(u.username || "Compte AllDebrid")} ${badge}</div>
          <div class="ad-sub">${esc(u.email || "")}${u.premium_until ? ` · expire le ${fmtDateOnly(u.premium_until)}` : ""}${u.fidelity_points ? ` · ${u.fidelity_points} points` : ""}</div>
        </div>
      </div>`;
    }
    if (s.alldebrid_user_error) {
      return `<div class="ad-status err">
        <div class="ad-avatar">!</div>
        <div class="ad-info"><div class="ad-name">Connexion AllDebrid impossible</div><div class="ad-sub">${esc(s.alldebrid_user_error)}</div></div>
      </div>`;
    }
    return `<div class="ad-status warn">
      <div class="ad-avatar">…</div>
      <div class="ad-info"><div class="ad-name">Jeton enregistré</div><div class="ad-sub">Testez la connexion pour vérifier votre compte.</div></div>
    </div>`;
  }

  function renderSettings() {
    const host = $("#settings-content");
    if (!host) return;
    const s = state.settings;
    if (!s) {
      host.innerHTML = `<div class="card span-2"><div class="card-body"><p class="help">Chargement des réglages…</p></div></div>`;
      return;
    }
    const cats = s.categories || [];
    const catsHtml = cats.length
      ? `<div class="cat-list">${cats.map((c) => `
          <div class="cat-row">
            <span class="cat-name">${esc(c.name)}</span>
            <span class="cat-path" title="${esc(c.save_path)}">${esc(c.save_path || "Dossier par défaut")}</span>
            <button type="button" class="icon-btn danger" data-action="cat-delete" data-name="${esc(c.name)}" title="Supprimer la catégorie" aria-label="Supprimer la catégorie ${esc(c.name)}">${iconSpan("trash")}</button>
          </div>`).join("")}</div>`
      : `<p class="help">Aucune catégorie configurée. Ajoutez par exemple <code>tv</code> pour Sonarr ou <code>movies</code> pour Radarr.</p>`;

    host.innerHTML = `
      <!-- Compte AllDebrid -->
      <section class="card" aria-labelledby="set-ad-title">
        <div class="card-head">
          <span class="icon-wrap">${svg("key")}</span>
          <div><h2 id="set-ad-title">Compte AllDebrid</h2><p>Jeton API et connexion au compte</p></div>
        </div>
        <div class="card-body">
          ${adStatusHtml(s)}
          <form data-settings-form="token" class="stack">
            <div class="field">
              <label for="s-token">Jeton API AllDebrid</label>
              <input id="s-token" type="password" autocomplete="off" spellcheck="false"
                placeholder="${s.alldebrid_token_set ? `Jeton enregistré (${esc(s.alldebrid_token_hint)}) — laisser vide pour conserver` : "Collez votre jeton API AllDebrid"}">
              <p class="help">Générez votre jeton sur <a href="https://alldebrid.com/apikeys" target="_blank" rel="noopener noreferrer">alldebrid.com/apikeys</a>. Il est stocké dans <code>${esc(s.data_dir)}/config.json</code>.</p>
            </div>
            <div class="row gap-sm wrap">
              <button type="submit" class="btn btn-primary">Enregistrer le jeton</button>
              <button type="button" class="btn btn-secondary" data-action="test-token">Tester la connexion</button>
              <button type="button" class="btn btn-secondary" data-action="pin-start">${iconSpan("link")}<span>Code PIN</span></button>
              ${s.alldebrid_token_set ? `<button type="button" class="btn btn-ghost btn-danger-text" data-action="clear-token">Supprimer le jeton</button>` : ""}
            </div>
          </form>
          <div id="pin-box" class="pin-box hidden"></div>
        </div>
      </section>

      <!-- Connexion arr -->
      <section class="card" aria-labelledby="set-arr-title">
        <div class="card-head">
          <span class="icon-wrap">${svg("server")}</span>
          <div><h2 id="set-arr-title">Connexion Sonarr / Radarr / Lidarr</h2><p>Ce serveur expose l'API Web qBittorrent v2</p></div>
        </div>
        <div class="card-body">
          <div class="kv"><span>URL du client</span><span class="kv-value"><code>${esc(location.origin)}</code><button type="button" class="btn btn-ghost btn-sm" data-action="copy-url">${iconSpan("copy")}<span>Copier</span></button></span></div>
          <div class="kv"><span>Type de client</span><span>qBittorrent</span></div>
          <div class="kv"><span>Nom d'utilisateur</span><code>${esc(s.web_username)}</code></div>
          <div class="kv"><span>Mot de passe</span><span class="help">celui défini dans « Serveur &amp; accès » ci-dessous</span></div>
          <div class="callout">
            Dans Sonarr / Radarr : <strong>Téléchargements → Client de téléchargement → qBittorrent</strong>, renseignez l'URL, l'identifiant et le mot de passe ci-dessus (ou ceux modifiés dans « Serveur &amp; accès »). Créez dans le client une catégorie portant le même nom que celle de Sonarr/Radarr (ex. <code>tv</code>, <code>movies</code>).
          </div>
        </div>
      </section>

      <!-- Téléchargements -->
      <form class="card span-2" data-settings-form="downloads" aria-labelledby="set-dl-title">
        <div class="card-head">
          <span class="icon-wrap">${svg("download")}</span>
          <div><h2 id="set-dl-title">Téléchargements</h2><p>Dossier de destination, parallélisme et filtres de fichiers</p></div>
        </div>
        <div class="card-body">
          <div class="form-grid">
            <div class="field field-full">
              <label for="s-default-path">Dossier de téléchargement par défaut</label>
              <input id="s-default-path" type="text" value="${esc(s.default_save_path)}" spellcheck="false">
              <p class="help">Utilisé quand aucune catégorie ni dossier spécifique n'est fourni par Sonarr/Radarr.</p>
            </div>
            <div class="field">
              <label for="s-max-dl">Torrents simultanés</label>
              <input id="s-max-dl" type="number" min="1" max="20" value="${s.max_concurrent_downloads}">
              <p class="help">Nombre de téléchargements lancés en même temps (les autres attendent).</p>
            </div>
            <div class="field">
              <label for="s-parallelism">Fichiers en parallèle par torrent</label>
              <input id="s-parallelism" type="number" min="1" max="8" value="${s.download_parallelism}">
              <p class="help">Nombre de fichiers déverrouillés et téléchargés simultanément dans un même torrent.</p>
            </div>
            <div class="field">
              <label for="s-poll">Intervalle de suivi AllDebrid (secondes)</label>
              <input id="s-poll" type="number" min="1" max="60" value="${s.ad_poll_interval_secs}">
            </div>
            <div class="field">
              <label for="s-retry-interval">Intervalle de nouvelle tentative (secondes)</label>
              <input id="s-retry-interval" type="number" min="60" max="604800" value="${s.auto_retry_interval_secs}">
              <p class="help">Délai avant de relancer un torrent indisponible (si l'option est activée).</p>
            </div>
            <div class="field field-full">
              <label for="s-extensions">Extensions autorisées <span class="label-hint">— vide = tous les fichiers</span></label>
              <input id="s-extensions" type="text" value="${esc((s.allowed_extensions || []).join(", "))}" placeholder="mkv, mp4, avi, srt" spellcheck="false">
              <p class="help">Séparez les extensions par des virgules, sans point. Les autres fichiers du torrent sont ignorés (s'ils sont tous ignorés, tout est téléchargé).</p>
            </div>
            <div class="field field-full toggle-list">
              <label class="check"><input id="s-exclude-samples" type="checkbox" ${s.exclude_samples ? "checked" : ""}><span>Exclure les fichiers « sample »</span></label>
              <label class="check"><input id="s-add-paused" type="checkbox" ${s.add_paused_default ? "checked" : ""}><span>Ajouter les nouveaux torrents en pause</span></label>
              <label class="check"><input id="s-auto-retry" type="checkbox" ${s.auto_retry_unavailable ? "checked" : ""}><span>Relancer automatiquement les torrents indisponibles (sans pairs)</span></label>
            </div>
          </div>
          <div class="form-actions"><button type="submit" class="btn btn-primary">Enregistrer les réglages</button></div>
        </div>
      </form>

      <!-- Catégories -->
      <section class="card" aria-labelledby="set-cat-title">
        <div class="card-head">
          <span class="icon-wrap">${svg("folder")}</span>
          <div><h2 id="set-cat-title">Catégories</h2><p>Nom de catégorie → dossier de destination</p></div>
        </div>
        <div class="card-body">
          ${catsHtml}
          <form data-settings-form="category-add" class="cat-add">
            <div class="field"><label for="cat-name">Nom</label><input id="cat-name" type="text" placeholder="tv" spellcheck="false"></div>
            <div class="field"><label for="cat-path">Dossier</label><input id="cat-path" type="text" placeholder="/downloads/tv" spellcheck="false"></div>
            <button type="submit" class="btn btn-secondary">${iconSpan("plus")}<span>Ajouter</span></button>
          </form>
          <p class="help">Le nom doit correspondre à la catégorie définie dans Sonarr/Radarr. Laissez le dossier vide pour utiliser le dossier par défaut.</p>
        </div>
      </section>

      <!-- Serveur -->
      <form class="card" data-settings-form="server" aria-labelledby="set-srv-title">
        <div class="card-head">
          <span class="icon-wrap">${svg("lock")}</span>
          <div><h2 id="set-srv-title">Serveur &amp; accès</h2><p>Écoute réseau et identifiants de connexion</p></div>
        </div>
        <div class="card-body">
          <div class="form-grid">
            <div class="field">
              <label for="s-listen-addr">Adresse d'écoute</label>
              <input id="s-listen-addr" type="text" value="${esc(s.listen_addr)}" spellcheck="false">
            </div>
            <div class="field">
              <label for="s-listen-port">Port d'écoute</label>
              <input id="s-listen-port" type="number" min="1" max="65535" value="${s.listen_port}">
            </div>
            <div class="field">
              <label for="s-web-username">Nom d'utilisateur web</label>
              <input id="s-web-username" type="text" value="${esc(s.web_username)}" autocomplete="off" spellcheck="false">
            </div>
            <div class="field">
              <label for="s-web-password">Nouveau mot de passe</label>
              <input id="s-web-password" type="password" placeholder="Laisser vide pour conserver" autocomplete="new-password">
            </div>
            <div class="field field-full">
              <p class="callout warn">La modification de l'adresse ou du port nécessite un redémarrage du serveur. Les identifiants servent à la fois à l'interface web et à Sonarr/Radarr.</p>
            </div>
          </div>
          <div class="form-actions"><button type="submit" class="btn btn-primary">Enregistrer l'accès</button></div>
        </div>
      </form>

      <p class="settings-footer">
        <span>AllDebrid Downloader v${esc(s.version)}</span>
        <span>·</span>
        <span>Données : <code>${esc(s.data_dir)}</code></span>
      </p>`;

    if (state.pin) renderPinBox();
  }

  async function updateSettings(payload, opts) {
    opts = opts || {};
    try {
      const resp = await apiJson("/api/ui/settings", { method: "POST", json: payload });
      state.settings = resp;
      populateAddCategories();
      if (state.view === "settings") renderSettings();
      if (opts.successMsg) showToast(opts.successMsg, "success");
      loadDashboard(true);
      return resp;
    } catch (e) {
      showToast(e.message || "Enregistrement impossible", "error");
      return null;
    }
  }

  function intVal(id, fallback) {
    const el = $(id);
    const v = el ? parseInt(el.value, 10) : NaN;
    return isNaN(v) ? fallback : v;
  }

  async function onSettingsSubmit(e) {
    const form = e.target.closest("form[data-settings-form]");
    if (!form) return;
    e.preventDefault();
    const kind = form.dataset.settingsForm;

    if (kind === "token") {
      const value = ($("#s-token") && $("#s-token").value.trim()) || "";
      if (!value) {
        showToast("Saisissez un jeton API AllDebrid", "error");
        return;
      }
      await updateSettings({ alldebrid_token: value }, { successMsg: "Jeton enregistré" });
      return;
    }

    if (kind === "downloads") {
      const s = state.settings || {};
      const exts = (($("#s-extensions") && $("#s-extensions").value) || "")
        .split(",").map((x) => x.trim()).filter(Boolean);
      const payload = {
        default_save_path: ($("#s-default-path") && $("#s-default-path").value.trim()) || s.default_save_path,
        max_concurrent_downloads: intVal("#s-max-dl", s.max_concurrent_downloads || 2),
        download_parallelism: intVal("#s-parallelism", s.download_parallelism || 2),
        ad_poll_interval_secs: intVal("#s-poll", s.ad_poll_interval_secs || 3),
        auto_retry_interval_secs: intVal("#s-retry-interval", s.auto_retry_interval_secs || 3600),
        allowed_extensions: exts,
        exclude_samples: !!($("#s-exclude-samples") && $("#s-exclude-samples").checked),
        add_paused_default: !!($("#s-add-paused") && $("#s-add-paused").checked),
        auto_retry_unavailable: !!($("#s-auto-retry") && $("#s-auto-retry").checked)
      };
      await updateSettings(payload, { successMsg: "Réglages de téléchargement enregistrés" });
      return;
    }

    if (kind === "category-add") {
      const name = (($("#cat-name") && $("#cat-name").value) || "").trim();
      const path = (($("#cat-path") && $("#cat-path").value) || "").trim();
      if (!name) {
        showToast("Indiquez un nom de catégorie", "error");
        return;
      }
      const cats = ((state.settings && state.settings.categories) || []).map((c) => ({ name: c.name, save_path: c.save_path }));
      if (cats.some((c) => c.name === name)) {
        showToast(`La catégorie « ${name} » existe déjà`, "error");
        return;
      }
      cats.push({ name, save_path: path });
      await updateSettings({ categories: cats }, { successMsg: `Catégorie « ${name} » ajoutée` });
      return;
    }

    if (kind === "server") {
      const payload = {
        listen_addr: ($("#s-listen-addr") && $("#s-listen-addr").value.trim()) || undefined,
        listen_port: intVal("#s-listen-port", 3000),
        web_username: ($("#s-web-username") && $("#s-web-username").value.trim()) || undefined
      };
      const pwd = ($("#s-web-password") && $("#s-web-password").value) || "";
      if (pwd) payload.web_password = pwd;
      await updateSettings(payload, { successMsg: "Accès serveur enregistrés — redémarrage requis si le port a changé" });
      return;
    }
  }

  function renderPinBox() {
    const box = $("#pin-box");
    if (!box) return;
    if (!state.pin) {
      box.classList.add("hidden");
      box.innerHTML = "";
      return;
    }
    const remaining = Math.max(0, Math.round((state.pin.deadline - Date.now()) / 1000));
    box.classList.remove("hidden");
    box.innerHTML = `
      <div class="pin-head">
        <span class="badge badge-orange"><span class="dot"></span>Connexion par code PIN</span>
        <button type="button" class="btn btn-ghost btn-sm" data-action="pin-cancel">Annuler</button>
      </div>
      <p class="pin-desc">Ouvrez la page AllDebrid et saisissez ce code pour lier votre compte :</p>
      <div class="pin-code" aria-label="Code PIN">${esc(state.pin.pin)}</div>
      <div class="pin-actions">
        <a class="btn btn-secondary btn-sm" href="${esc(state.pin.user_url)}" target="_blank" rel="noopener noreferrer">${iconSpan("external")}<span>Ouvrir alldebrid.com/pin</span></a>
        <span class="help" id="pin-status">En attente de validation… (${remaining} s)</span>
      </div>`;
  }

  function startPinPolling() {
    if (state.pinTimer) clearInterval(state.pinTimer);
    state.pinTimer = setInterval(async () => {
      if (!state.pin) {
        clearInterval(state.pinTimer);
        state.pinTimer = null;
        return;
      }
      try {
        const res = await fetch("/api/ui/alldebrid/pin/check", { method: "POST", credentials: "same-origin" });
        if (res.status === 401) {
          clearInterval(state.pinTimer);
          state.pinTimer = null;
          showLogin();
          return;
        }
        const data = await res.json().catch(() => ({}));
        if (res.ok && data.activated && data.ok) {
          clearInterval(state.pinTimer);
          state.pinTimer = null;
          state.pin = null;
          showToast("Compte AllDebrid lié avec succès", "success");
          await loadSettings(true);
          await loadDashboard(true);
          return;
        }
        if (!res.ok || data.ok === false) {
          clearInterval(state.pinTimer);
          state.pinTimer = null;
          state.pin = null;
          renderSettings();
          showToast(data.error || "Code PIN expiré ou invalide", "error");
          return;
        }
        const statusEl = $("#pin-status");
        const remaining = Math.max(0, Math.round((state.pin.deadline - Date.now()) / 1000));
        if (statusEl) statusEl.textContent = `En attente de validation… (${remaining} s)`;
      } catch (_e) { /* nouvelle tentative au prochain tick */ }
    }, 3000);
  }

  async function onSettingsClick(e) {
    const btn = e.target.closest("[data-action]");
    if (!btn) return;
    const action = btn.dataset.action;
    if (action === "test-token") {
      const inp = $("#s-token");
      const token = inp ? inp.value.trim() : "";
      btn.disabled = true;
      try {
        const data = await apiJson("/api/ui/alldebrid/test", { method: "POST", json: { token: token || null } });
        if (data.ok) {
          showToast(`Connexion AllDebrid réussie : ${data.user.username}`, "success");
          if (!token) await loadSettings(true);
        } else {
          showToast(data.error || "Connexion AllDebrid impossible", "error");
        }
      } catch (err) {
        showToast(err.message || "Test impossible", "error");
      } finally {
        btn.disabled = false;
      }
      return;
    }
    if (action === "clear-token") {
      if (!confirm("Supprimer le jeton API AllDebrid enregistré ?")) return;
      await updateSettings({ clear_alldebrid_token: true }, { successMsg: "Jeton supprimé" });
      return;
    }
    if (action === "pin-start") {
      btn.disabled = true;
      try {
        const data = await apiJson("/api/ui/alldebrid/pin/start", { method: "POST" });
        if (data.ok) {
          state.pin = {
            pin: data.pin,
            user_url: data.user_url,
            expires_in: data.expires_in,
            deadline: Date.now() + (Number(data.expires_in) || 600) * 1000
          };
          renderPinBox();
          startPinPolling();
        } else {
          showToast(data.error || "Impossible de générer un code PIN", "error");
        }
      } catch (err) {
        showToast(err.message || "Impossible de générer un code PIN", "error");
      } finally {
        btn.disabled = false;
      }
      return;
    }
    if (action === "pin-cancel") {
      if (state.pinTimer) clearInterval(state.pinTimer);
      state.pinTimer = null;
      state.pin = null;
      renderSettings();
      return;
    }
    if (action === "cat-delete") {
      const name = btn.dataset.name;
      if (!confirm(`Supprimer la catégorie « ${name} » ?`)) return;
      const cats = ((state.settings && state.settings.categories) || [])
        .filter((c) => c.name !== name)
        .map((c) => ({ name: c.name, save_path: c.save_path }));
      await updateSettings({ categories: cats }, { successMsg: "Catégorie supprimée" });
      return;
    }
    if (action === "copy-url") {
      copyText(location.origin);
      return;
    }
  }

  // ---------------------------------------------------------------------------
  // Journaux
  // ---------------------------------------------------------------------------
  async function loadLogs(silent) {
    try {
      const logs = await apiJson("/api/ui/logs");
      state.logs = Array.isArray(logs) ? logs : [];
      if (state.view === "logs") renderLogs();
    } catch (e) {
      if (!silent) showToast(e.message || "Chargement des journaux impossible", "error");
    }
  }

  function renderLogs() {
    const host = $("#logs-list");
    if (!host) return;
    const filtered = state.logs.filter((log) =>
      state.logsLevel === "ALL" || log.level === state.logsLevel
    );
    const count = $("#logs-count");
    if (count) {
      count.textContent = `${filtered.length} affiché${filtered.length > 1 ? "s" : ""}`;
    }
    if (!filtered.length) {
      host.innerHTML = `<div class="logs-empty">Aucun événement pour ce filtre.</div>`;
      return;
    }
    const levelClass = { INFO: "badge-blue", WARN: "badge-amber", ERROR: "badge-red", DEBUG: "badge-neutral" };
    const rows = filtered.slice().reverse().map((l) => `
      <div class="log-row">
        <span class="log-time">${esc(fmtDate(l.ts))}</span>
        <span class="badge ${levelClass[l.level] || "badge-neutral"} log-level">${esc(l.level || "INFO")}</span>
        <span class="log-msg">${esc(l.message)}</span>
      </div>`).join("");
    host.innerHTML = rows;
  }

  // ---------------------------------------------------------------------------
  // Navigation & polling
  // ---------------------------------------------------------------------------
  function setViewButtons(view) {
    $$(".nav-item").forEach((b) => b.classList.toggle("active", b.dataset.view === view));
  }

  function setView(view) {
    state.view = view;
    setViewButtons(view);
    $$(".view").forEach((v) => v.classList.toggle("hidden", v.id !== `view-${view}`));
    const titles = {
      torrents: ["Torrents", "Suivi des téléchargements AllDebrid"],
      settings: ["Réglages", "Connexion AllDebrid, téléchargements et accès qBittorrent"],
      logs: ["Journaux", "Journal d'activité du serveur"]
    };
    const t = titles[view] || titles.torrents;
    $("#page-title").textContent = t[0];
    $("#page-subtitle").textContent = t[1];
    if (view === "torrents") {
      if (state.dashboard) {
        renderStats(state.dashboard.overview);
        renderFilterChips(state.dashboard);
        renderTorrents(state.dashboard);
      }
      loadDashboard(true);
    } else if (view === "settings") {
      if (state.settings) renderSettings();
      loadSettings(false);
    } else if (view === "logs") {
      loadLogs(false);
    }
    window.scrollTo(0, 0);
  }

  function startPolling() {
    if (state.pollTimer) clearTimeout(state.pollTimer);
    const tick = async () => {
      if (!state.loggedIn) return;
      if (document.visibilityState !== "hidden") {
        await loadDashboard(true);
        if (state.view === "logs" && state.logsAuto) await loadLogs(true);
      }
      const delay = state.view === "torrents" ? 1500 : state.view === "logs" ? 2500 : 5000;
      state.pollTimer = setTimeout(tick, delay);
    };
    state.pollTimer = setTimeout(tick, 1500);
  }

  // ---------------------------------------------------------------------------
  // Événements globaux
  // ---------------------------------------------------------------------------
  function bindEvents() {
    $("#login-form").addEventListener("submit", loginSubmit);
    $("#logout-btn").addEventListener("click", logout);
    $("#account-card").addEventListener("click", () => setView("settings"));

    $$(".nav-item").forEach((btn) => {
      btn.addEventListener("click", () => setView(btn.dataset.view));
    });

    $("#refresh-btn").addEventListener("click", async () => {
      if (state.view === "torrents") await loadDashboard(false);
      else if (state.view === "logs") await loadLogs(false);
      else if (state.view === "settings") await loadSettings(false);
    });

    $("#toggle-density-btn").addEventListener("click", () => {
      state.compactList = !state.compactList;
      try {
        localStorage.setItem("ad-torrent-list-density", state.compactList ? "compact" : "detailed");
      } catch (_e) { /* préférence visuelle non persistée */ }
      updateDensityButton();
      if (state.dashboard) renderTorrents(state.dashboard);
    });

    $("#toggle-add-btn").addEventListener("click", () => {
      const panel = $("#add-panel");
      if (panel.classList.contains("hidden")) openAddPanel();
      else closeAddPanel();
    });
    $("#add-cancel-btn").addEventListener("click", closeAddPanel);
    $("#add-form").addEventListener("submit", submitAddForm);

    $("#filter-chips").addEventListener("click", (e) => {
      const chip = e.target.closest("[data-filter]");
      if (!chip) return;
      state.filter = chip.dataset.filter;
      if (state.dashboard) {
        renderFilterChips(state.dashboard);
        renderTorrents(state.dashboard);
      }
    });

    $("#search-input").addEventListener("input", (e) => {
      state.search = e.target.value;
      if (state.dashboard) renderTorrents(state.dashboard);
    });

    $("#torrent-list").addEventListener("click", (e) => {
      const target = e.target.closest("[data-action]");
      if (!target) return;
      const action = target.dataset.action;
      const hash = target.dataset.hash || "";
      const name = target.dataset.name || "";
      torrentAction(action, hash, name);
    });

    $("#modal-cancel").addEventListener("click", closeModal);
    $("#modal-confirm").addEventListener("click", confirmDelete);
    $("#modal").addEventListener("click", (e) => {
      if (e.target === $("#modal")) closeModal();
    });
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape") {
        if (!$("#modal").classList.contains("hidden")) closeModal();
        else if (!$("#add-panel").classList.contains("hidden")) closeAddPanel();
      }
    });

    $("#settings-content").addEventListener("submit", onSettingsSubmit);
    $("#settings-content").addEventListener("click", onSettingsClick);

    $("#logs-refresh").addEventListener("click", () => loadLogs(false));
    $("#logs-level").addEventListener("change", (e) => {
      state.logsLevel = e.target.value;
      renderLogs();
    });
    $("#logs-auto").addEventListener("change", (e) => {
      state.logsAuto = e.target.checked;
      if (state.logsAuto) loadLogs(true);
    });

    document.addEventListener("visibilitychange", () => {
      if (document.visibilityState === "visible" && state.loggedIn) loadDashboard(true);
    });
  }

  async function boot() {
    hydrateIcons();
    bindEvents();
    try {
      const res = await fetch("/api/ui/me", { credentials: "same-origin" });
      const me = await res.json();
      state.me = me;
      $("#boot").classList.add("hidden");
      if (me.authenticated) {
        await enterApp();
      } else {
        showLogin();
      }
    } catch (_e) {
      $("#boot").classList.add("hidden");
      showLogin("Serveur injoignable.");
    }
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", boot);
  } else {
    boot();
  }
})();
