/* Apparence composée dans le panel (page « UI Studio ») : thème, ordre des blocs, textes, blocs et pages ajoutés.
   Rien de ce qui arrive du panel n'est cru sur parole : tout passe par normalize(), les textes sont posés en TEXTE
   (jamais en HTML), les images et liens doivent être en https. Une valeur refusée laisse l'apparence d'origine.
   Règles identiques côté panel : app/Support/LauncherLayout.php. */
(() => {
  'use strict';

  const ZONES = ['haut', 'principal', 'cote'];
  // Place d'origine de chaque bloc fourni. Un bloc absent d'une mise en page enregistrée (launcher plus récent)
  // reprend sa place d'origine au lieu de disparaître.
  const DEFAULT_ZONES = {
    haut: ['actualite', 'raccourcis'],
    principal: ['decouvrir', 'articles'],
    cote: ['serveur', 'affluence', 'video', 'merveille', 'evenements', 'installation'],
  };
  const BUILTIN = Object.values(DEFAULT_ZONES).flat();
  const LOCKED = ['serveur']; // porte « Rejoindre le serveur » : jamais masqué
  const NAV_HIDEABLE = ['profile', 'perf', 'diag', 'console']; // Accueil et Réglages restent toujours là
  const TEXTS = {
    login_title: 60, login_text: 160, play: 14, join: 40,
    raccourcis: 40, decouvrir: 40, articles: 40, affluence: 40, video: 40, merveille: 40, evenements: 40, installation: 40,
  };
  const FONTS = {
    poppins: "'Poppins', system-ui, sans-serif",
    systeme: "system-ui, 'Segoe UI', sans-serif",
    serif: "Georgia, 'Times New Roman', serif",
  };
  const STYLES = ['carte', 'accent', 'nu'];
  const MAX = { blocks: 24, pages: 3, pageBlocks: 12 };
  const BASE = { accent: '#4ade80', gold: '#d6b26e', bg: '#0c1320', panel: '#121c2d', text: '#f3efe6', muted: '#9aa7bc' };

  // ---- Outils ----
  const isObj = (v) => !!v && typeof v === 'object' && !Array.isArray(v);
  const obj = (v) => (isObj(v) ? v : {});
  const list = (v) => (Array.isArray(v) ? v : []);
  const text = (v, max) => (typeof v === 'string' ? [...v.replace(/[\u0000-\u0009\u000b-\u001f\u007f\u202a-\u202e\u2066-\u2069]/g, '').trim()].slice(0, max).join('') : '');
  const color = (v) => (typeof v === 'string' && /^#[0-9a-f]{6}$/i.test(v) ? v.toLowerCase() : null);
  const number = (v, min, max) => (typeof v === 'number' && Number.isFinite(v) ? Math.min(max, Math.max(min, Math.round(v))) : null);
  const https = (v) => {
    if (typeof v !== 'string' || v.length > 500) return null;
    try { const u = new URL(v); return u.protocol === 'https:' && !u.username && !u.password ? u.href : null; } catch (_) { return null; }
  };
  const rgb = (hex) => { const n = parseInt(hex.slice(1), 16); return [(n >> 16) & 255, (n >> 8) & 255, n & 255]; };
  const luminance = (hex) => {
    const [r, g, b] = rgb(hex).map((c) => { const s = c / 255; return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4; });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const contrast = (a, b) => { const [x, y] = [luminance(a), luminance(b)].sort((m, n) => n - m); return (x + 0.05) / (y + 0.05); };
  const mix = (a, b, t) => rgb(a).map((c, i) => Math.round(c + (rgb(b)[i] - c) * t));

  /** Couleurs refusées si l'ensemble devient illisible : l'interface est dessinée pour un fond sombre. */
  function readable(theme) {
    const c = { ...BASE };
    for (const k of Object.keys(BASE)) if (theme[k]) c[k] = theme[k];
    return luminance(c.bg) <= 0.12 && luminance(c.panel) <= 0.12
      && [c.bg, c.panel].every((f) => contrast(c.text, f) >= 4.5 && contrast(c.muted, f) >= 4.5 && contrast(c.accent, f) >= 3 && contrast(c.gold, f) >= 3);
  }

  function normalize(raw) {
    const src = obj(raw);
    const out = {
      version: 1,
      theme: { accent: null, gold: null, bg: null, panel: null, text: null, muted: null, radius: null, font: 'poppins', image: null, image_opacity: 18, glow: true },
      home: { side: 'droite', side_width: 324, zones: {}, hidden: [] },
      nav: { side: 'gauche', hidden: [] },
      texts: {}, blocks: {}, pages: [],
    };
    if (src.version !== 1) { for (const z of ZONES) out.home.zones[z] = DEFAULT_ZONES[z].slice(); return out; }

    const t = obj(src.theme);
    const colors = {};
    for (const k of Object.keys(BASE)) colors[k] = color(t[k]);
    if (readable(colors)) Object.assign(out.theme, colors);
    out.theme.radius = number(t.radius, 0, 28);
    if (Object.hasOwn(FONTS, t.font)) out.theme.font = t.font;
    out.theme.image = https(t.image);
    out.theme.image_opacity = number(t.image_opacity, 0, 60) ?? 18;
    out.theme.glow = t.glow !== false;

    for (const [id, b] of Object.entries(obj(src.blocks)).slice(0, MAX.blocks)) {
      if (!/^c_[a-z0-9]{4,12}$/.test(id) || !isObj(b)) continue;
      const block = {
        title: text(b.title, 60), text: text(b.text, 600), icon: /^[a-z0-9-]{2,40}$/.test(b.icon) ? b.icon : '',
        image: https(b.image), button: text(b.button, 40), url: https(b.url),
        style: STYLES.includes(b.style) ? b.style : 'carte', half: b.half === true,
      };
      if (block.title || block.text || block.image || (block.button && block.url)) out.blocks[id] = block;
    }

    const h = obj(src.home);
    const placed = new Set();
    const take = (ids, max, allowed) => list(ids).filter((id) => typeof id === 'string' && !placed.has(id) && allowed(id) && placed.add(id)).slice(0, max);
    const zones = obj(h.zones);
    for (const z of ZONES) out.home.zones[z] = take(zones[z], 40, (id) => BUILTIN.includes(id) || Object.hasOwn(out.blocks, id));
    for (const z of ZONES) for (const id of DEFAULT_ZONES[z]) if (!placed.has(id)) { placed.add(id); out.home.zones[z].push(id); }
    out.home.hidden = [...new Set(list(h.hidden))].filter((id) => BUILTIN.includes(id) && !LOCKED.includes(id));
    out.home.side = h.side === 'gauche' ? 'gauche' : 'droite';
    out.home.side_width = number(h.side_width, 260, 420) ?? 324;

    const n = obj(src.nav);
    out.nav.side = n.side === 'droite' ? 'droite' : 'gauche';
    out.nav.hidden = [...new Set(list(n.hidden))].filter((id) => NAV_HIDEABLE.includes(id));

    const texts = obj(src.texts);
    for (const [k, max] of Object.entries(TEXTS)) { const v = text(texts[k], max); if (v) out.texts[k] = v; }

    const seen = new Set();
    for (const p of list(src.pages)) {
      if (out.pages.length >= MAX.pages) break;
      if (!isObj(p) || !/^p_[a-z0-9]{4,12}$/.test(p.id) || seen.has(p.id) || !text(p.title, 30)) continue;
      seen.add(p.id);
      out.pages.push({
        id: p.id, title: text(p.title, 30), icon: /^[a-z0-9-]{2,40}$/.test(p.icon) ? p.icon : 'document-text',
        blocks: take(p.blocks, MAX.pageBlocks, (id) => Object.hasOwn(out.blocks, id)),
      });
    }
    return out;
  }

  // ---- Application ----
  let current = normalize(null);
  const rootStyle = document.documentElement.style;
  const setVar = (name, value) => (value == null ? rootStyle.removeProperty(name) : rootStyle.setProperty(name, value));
  const triple = (c) => c.join(', ');

  function applyTheme(t) {
    setVar('--gold', t.gold);
    setVar('--gold-rgb', t.gold && triple(rgb(t.gold)));
    setVar('--gold-hi', t.gold && `rgb(${triple(mix(t.gold, '#ffffff', 0.32))})`);
    setVar('--gold-hi-rgb', t.gold && triple(mix(t.gold, '#ffffff', 0.32)));
    setVar('--bg', t.bg);
    setVar('--bg-rgb', t.bg && triple(rgb(t.bg)));
    setVar('--console-bg', t.bg && `rgb(${triple(mix(t.bg, '#000000', 0.35))})`);
    setVar('--glass-strong', t.bg && `rgba(${triple(rgb(t.bg))}, .96)`);
    setVar('--side-bg', t.bg && `rgba(${triple(mix(t.bg, '#000000', 0.2))}, .97)`);
    setVar('--panel', t.panel && `rgba(${triple(rgb(t.panel))}, .9)`);
    setVar('--panel-solid', t.panel);
    setVar('--panel-deep', t.panel && `rgb(${triple(mix(t.panel, '#000000', 0.22))})`);
    setVar('--panel-hover', t.panel && `rgba(${triple(mix(t.panel, '#ffffff', 0.08))}, .96)`);
    setVar('--text', t.text);
    setVar('--paper', t.text);
    const second = t.text && `rgb(${triple(mix(t.text, t.panel || BASE.panel, 0.14))})`;
    setVar('--text-2', second);
    setVar('--paper-2', second);
    setVar('--muted', t.muted);
    setVar('--paper-muted', t.muted);
    setVar('--r-lg', t.radius == null ? null : `${t.radius}px`);
    setVar('--r-md', t.radius == null ? null : `${Math.round(t.radius * 0.78)}px`);
    setVar('--r-sm', t.radius == null ? null : `${Math.round(t.radius * 0.55)}px`);
    setVar('--font', t.font === 'poppins' ? null : FONTS[t.font]);
    setVar('--backdrop-opacity', t.image ? String(t.image_opacity / 100) : null);
    document.body.classList.toggle('ui-bg', !!t.bg);
    document.body.classList.toggle('ui-no-glow', !t.glow);
  }

  function customBlock(id, b, ctx) {
    const node = document.createElement('div');
    node.className = `card ui-custom ui-${b.style}`;
    node.dataset.ui = id;
    if (b.image) {
      const img = document.createElement('img');
      img.className = 'ui-image'; img.alt = b.title; img.loading = 'lazy';
      img.addEventListener('error', () => img.remove());
      img.src = b.image;
      node.append(img);
    }
    if (b.title) {
      const h = document.createElement('h3');
      h.className = 'card-title';
      if (b.icon) h.append(window.ICONS.icon(b.icon));
      h.append(document.createTextNode(b.title));
      node.append(h);
    }
    if (b.text) { const p = document.createElement('p'); p.className = 'ui-text'; p.textContent = b.text; node.append(p); }
    if (b.button && b.url) {
      const btn = document.createElement('button');
      btn.type = 'button'; btn.className = 'btn btn-primary'; btn.textContent = b.button;
      btn.addEventListener('click', () => ctx.openUrl(b.url));
      node.append(btn);
    }
    return node;
  }

  function applyHome(l, ctx) {
    const grid = document.querySelector('#page-home .home-grid');
    const zoneNodes = Object.fromEntries(ZONES.map((z) => [z, document.querySelector(`#page-home [data-zone="${z}"]`)]));
    const builtin = {};
    for (const id of BUILTIN) builtin[id] = document.querySelector(`#page-home [data-ui="${id}"]`);
    document.querySelectorAll('#page-home .ui-custom').forEach((x) => x.remove());
    for (const z of ZONES) {
      let i = 0;
      for (const id of l.home.zones[z]) {
        const node = builtin[id] || (l.blocks[id] && customBlock(id, l.blocks[id], ctx));
        if (!node) continue;
        // Un bloc déjà à sa place n'est pas touché : le déplacer relancerait son animation et rechargerait la vidéo.
        const there = zoneNodes[z].children[i++];
        if (there !== node) zoneNodes[z].insertBefore(node, there || null);
      }
    }
    for (const id of BUILTIN) if (builtin[id]) builtin[id].classList.toggle('ui-off', l.home.hidden.includes(id));
    const shown = (z) => l.home.zones[z].some((id) => !l.home.hidden.includes(id));
    grid.classList.toggle('side-left', l.home.side === 'gauche');
    grid.classList.toggle('only-main', !shown('cote'));
    grid.classList.toggle('only-side', !shown('principal'));
    setVar('--side-w', l.home.side_width === 324 ? null : `${l.home.side_width}px`);
  }

  function applyNav(l) {
    document.querySelector('.shell').classList.toggle('nav-right', l.nav.side === 'droite');
    document.querySelectorAll('[data-nav]').forEach((b) => b.classList.toggle('ui-off', l.nav.hidden.includes(b.dataset.nav)));
  }

  function applyTexts(l) {
    document.querySelectorAll('[data-ui-text]').forEach((node) => {
      const key = node.dataset.uiText;
      if (node.uiDefault === undefined) node.uiDefault = [...node.childNodes].map((c) => c.cloneNode(true));
      const custom = l.texts[key];
      if ((node.uiCustom || '') === (custom || '')) return; // ne pas défaire une traduction déjà posée
      node.uiCustom = custom || '';
      if (custom) node.textContent = custom; else node.replaceChildren(...node.uiDefault.map((c) => c.cloneNode(true)));
    });
  }

  function applyPages(l, ctx) {
    const wasOn = document.querySelector('.page.ui-page:not(.hidden)');
    const open = wasOn && wasOn.id.slice(5);
    document.querySelectorAll('.ui-page, .ui-nav').forEach((x) => x.remove());
    const settings = document.querySelector('.sidebar-bottom .nav-btn[data-page="settings"][data-tab="game"]');
    for (const p of l.pages) {
      const btn = document.createElement('button');
      btn.className = 'nav-btn ui-nav'; btn.dataset.page = p.id; btn.title = p.title; btn.setAttribute('aria-label', p.title);
      btn.append(window.ICONS.icon(p.icon));
      btn.addEventListener('click', () => ctx.showPage(p.id));
      settings.before(btn);

      const page = document.createElement('section');
      page.id = `page-${p.id}`; page.className = 'page ui-page hidden';
      const head = document.createElement('header'); head.className = 'page-head';
      const h1 = document.createElement('h1'); h1.textContent = p.title; head.append(h1);
      const body = document.createElement('div'); body.className = 'ui-page-grid'; body.dataset.zone = p.id;
      for (const id of p.blocks) { const node = customBlock(id, l.blocks[id], ctx); node.classList.toggle('ui-half', l.blocks[id].half); body.append(node); }
      page.append(head, body);
      document.getElementById('content').append(page);
    }
    if (open) ctx.showPage(l.pages.some((p) => p.id === open) ? open : 'home');
  }

  function apply(raw, ctx) {
    current = normalize(raw);
    applyTheme(current.theme);
    applyHome(current, ctx);
    applyNav(current);
    applyTexts(current);
    applyPages(current, ctx);
    return current;
  }

  window.UILAYOUT = {
    normalize, apply,
    accent: () => current.theme.accent,
    background: () => current.theme.image,
    text: (key, fallback) => current.texts[key] || fallback,
    ZONES, DEFAULT_ZONES, LOCKED, NAV_HIDEABLE, TEXTS, FONTS: Object.keys(FONTS), BASE, MAX, readable, contrast, luminance,
  };
})();
