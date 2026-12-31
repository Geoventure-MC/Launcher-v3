// Tests de l'interface du launcher Rust : vraie page (frontend/), faux pont Tauri.
// Lancer : node --test tests/ui/
import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { chromium } = require('playwright');
const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '../../frontend');
const mock = fs.readFileSync(path.join(here, 'mock-tauri.js'), 'utf8');
const TYPES = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.png': 'image/png', '.jpg': 'image/jpeg', '.woff2': 'font/woff2', '.ttf': 'font/ttf' };

let server; let browser; let base;
before(async () => {
  server = http.createServer((req, res) => {
    const rel = decodeURIComponent(new URL(req.url, 'http://x').pathname).replace(/^\/+/, '') || 'index.html';
    const file = path.join(root, rel);
    if (!file.startsWith(root) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) { res.writeHead(404); res.end(); return; }
    res.writeHead(200, { 'Content-Type': TYPES[path.extname(file)] || 'application/octet-stream' });
    fs.createReadStream(file).pipe(res);
  });
  await new Promise((r) => server.listen(0, '127.0.0.1', r));
  base = `http://127.0.0.1:${server.address().port}/index.html`;
  browser = await chromium.launch(process.env.CHROMIUM_PATH ? { executablePath: process.env.CHROMIUM_PATH } : {});
});
after(async () => { await browser?.close(); server?.close(); });

// Ouvre le launcher avec des réponses de commandes remplacées (code source de fonctions).
async function open({ mockSrc = '', locale = 'fr-FR', settings = null } = {}) {
  const context = await browser.newContext({ locale, viewport: { width: 1280, height: 760 } });
  await context.addInitScript(`window.__MOCK__ = {${mockSrc}};` + (settings ? `localStorage.setItem('nexus_rust_settings', ${JSON.stringify(JSON.stringify(settings))});` : ''));
  await context.addInitScript(mock);
  // Pas d'accès à Internet pendant les tests : images et polices externes bloquées.
  await context.route(/^https?:\/\/(?!127\.0\.0\.1)/, (r) => r.abort());
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto(base);
  await page.waitForSelector('#preload.done', { state: 'attached', timeout: 10000 });
  return { page, context, errors };
}
const calls = (page, cmd) => page.evaluate((c) => window.__CALLS__.filter((x) => x.cmd === c).map((x) => x.args), cmd);

test('sans session : écran de connexion, bouton Jouer bloqué', async () => {
  const { page, context, errors } = await open({ mockSrc: 'loggedIn: false' });
  assert.equal(await page.isVisible('#login-screen'), true);
  assert.equal(await page.isDisabled('#btn-play'), true);
  assert.deepEqual(errors, []);
  await context.close();
});

test('accueil : affluence, vidéo, présence Discord', async () => {
  const { page, context, errors } = await open();
  assert.equal(await page.isVisible('#login-screen'), false);
  await page.waitForSelector('#affluence-card:not(.hidden)');
  assert.equal(await page.locator('#affluence-bars .affluence-bar').count(), 3);
  assert.match(await page.textContent('#affluence-peak'), /20 h, 21 h/);
  assert.equal(await page.isVisible('#video-card'), true);
  const presence = (await calls(page, 'discord_presence')).at(-1).presence;
  assert.equal(presence.client_id, '1517422035033395230');
  assert.equal(presence.details, 'Dans le launcher Geoventure');
  assert.deepEqual(errors, []);
  await context.close();
});

test('jouer : arguments du lancement, puis « Fermer le jeu » en deux clics', async () => {
  const { page, context, errors } = await open();
  await page.click('#btn-play');
  await page.waitForFunction(() => document.getElementById('play-label').textContent === 'En jeu');
  const [launch] = await calls(page, 'launch_instance');
  assert.equal(launch.req.username, 'Testeur');
  assert.equal(launch.req.mc_version, '1.20.1');
  assert.equal(launch.req.loader_build, '1.20.1-47.4.23');
  assert.equal(launch.req.ram_max_gb, 6);
  assert.equal(launch.req.light_game_options, false);
  assert.equal((await calls(page, 'discord_presence')).at(-1).presence.details, 'En jeu sur Geoventure');
  // Premier clic : avertissement seulement.
  await page.click('#btn-join');
  assert.equal((await calls(page, 'kill_game')).length, 0);
  await page.click('#btn-join');
  assert.equal((await calls(page, 'kill_game')).length, 1);
  assert.deepEqual(errors, []);
  await context.close();
});

test('plantage : cause et conseil affichés', async () => {
  const { page, context, errors } = await open();
  await page.evaluate(() => window.__emit('launcher://game-crash', {
    exit_code: 1, crash_report: null, excerpt: 'java.lang.OutOfMemoryError: Java heap space',
    cause: { id: 'out_of_memory', title: 'Le jeu a manqué de mémoire', advice: 'Augmentez la RAM allouée.' },
  }));
  await page.waitForSelector('#crash-overlay:not(.hidden)');
  assert.match(await page.textContent('#crash-cause'), /manqué de mémoire/);
  assert.match(await page.textContent('#crash-excerpt'), /OutOfMemoryError/);
  assert.deepEqual(errors, []);
  await context.close();
});

test('mods communauté : filtre et installation', async () => {
  const { page, context, errors } = await open();
  await page.click('.nav-btn[data-tab="game"]');
  await page.click('.tab[data-tab="mods"]');
  await page.waitForSelector('#community-mods .cmod');
  assert.equal(await page.locator('#community-mods .cmod').count(), 2);
  await page.click('#community-filters .chip-btn:has-text("Graphismes")');
  assert.equal(await page.locator('#community-mods .cmod').count(), 1);
  await page.click('#community-mods .cmod button:has-text("Installer")');
  await page.waitForSelector('#community-mods .cmod.installed');
  const [inst] = await calls(page, 'install_community_mod');
  assert.equal(inst.fileName, 'oculus.jar');
  assert.equal(inst.url, 'https://cdn.example/oculus.jar');
  assert.deepEqual(errors, []);
  await context.close();
});

test('anglais : interface traduite', async () => {
  const { page, context, errors } = await open({ locale: 'en-GB' });
  assert.equal(await page.textContent('#play-label'), 'Play');
  assert.equal((await page.textContent('#btn-join')).trim(), 'Join the server');
  await page.click('.nav-btn[data-tab="game"]');
  assert.equal((await page.textContent('.tab[data-tab="perf"]')).trim(), 'Performance');
  assert.deepEqual(errors, []);
  await context.close();
});

test('profil Économe : réglages légers demandés seulement avec accord', async () => {
  const { page, context, errors } = await open({ settings: { profile: 'eco', lightGame: true } });
  await page.click('#btn-play');
  await page.waitForFunction(() => window.__CALLS__.some((c) => c.cmd === 'launch_instance'));
  const [launch] = await calls(page, 'launch_instance');
  assert.equal(launch.req.light_game_options, true);
  assert.equal(launch.req.ram_max_gb, 4);
  assert.deepEqual(errors, []);
  await context.close();
});

test('statistiques : rien sans accord, envoi après « D’accord »', async () => {
  const { page, context, errors } = await open();
  await page.waitForSelector('#consent:not(.hidden)', { timeout: 8000 });
  assert.equal((await calls(page, 'send_telemetry')).length, 0);
  await page.click('#consent-yes');
  const [ev] = await calls(page, 'send_telemetry');
  assert.equal(ev.event, 'launch');
  await page.click('#btn-play');
  await page.waitForFunction(() => window.__CALLS__.some((c) => c.cmd === 'send_telemetry' && c.args.event === 'game_launch'));
  assert.deepEqual(errors, []);
  await context.close();
});

test('refus des statistiques : plus jamais demandé, rien envoyé', async () => {
  const { page, context, errors } = await open({ settings: { telemetry: false } });
  await page.click('#btn-play');
  await page.waitForFunction(() => document.getElementById('play-label').textContent === 'En jeu');
  await page.waitForTimeout(4500);
  assert.equal(await page.isVisible('#consent'), false);
  assert.equal((await calls(page, 'send_telemetry')).length, 0);
  assert.deepEqual(errors, []);
  await context.close();
});

test('merveille affichée sur l’accueil', async () => {
  const { page, context, errors } = await open();
  await page.waitForSelector('#wonder-card:not(.hidden)');
  assert.equal(await page.textContent('#wonder-name'), 'Merveille test');
  assert.match(await page.textContent('#wonder-info'), /Ponts · Constructions en cours · fin dans/);
  assert.deepEqual(errors, []);
  await context.close();
});

test('réglages du panel : logo, fond du grade, auteur de la citation, argent', async () => {
  const { page, context, errors } = await open();
  assert.equal(await page.getAttribute('#server-logo', 'src'), 'https://launcher.example/storage/geo.png');
  assert.equal(await page.textContent('#splash'), '« Fonde ton pays ! » — Équipe');
  assert.equal(await page.textContent('#stat-money'), (1234).toLocaleString('fr-FR'));
  assert.equal(await page.evaluate(() => document.getElementById('stat-money-wrap').classList.contains('hidden')), false);
  assert.deepEqual(errors, []);
  await context.close();
});

// ---- Plusieurs comptes ------------------------------------------------------------------
const ACCOUNTS = `accounts: { active: 'geoventure.fr#1', accounts: [
  { key: 'geoventure.fr#1', id: 1, username: 'Testeur', skin_url: null, site_url: 'https://geoventure.fr/', role: null, active: true, needs_login: false },
  { key: 'geoventure.fr#2', id: 2, username: 'Alice', skin_url: null, site_url: 'https://geoventure.fr/', role: null, active: false, needs_login: false },
  { key: 'geoventure.fr#3', id: 3, username: 'Vieux', skin_url: null, site_url: 'https://geoventure.fr/', role: null, active: false, needs_login: true },
] }`;
const openAccounts = async (page) => { await page.click('.nav-btn[data-tab="game"]'); await page.click('.tab[data-tab="advanced"]'); };
const accountRow = (page, name) => page.locator('#account-list .account', { hasText: name });

test('comptes : liste avec compte actif et reconnexion requise', async () => {
  const { page, context, errors } = await open({ mockSrc: ACCOUNTS });
  await openAccounts(page);
  assert.equal(await page.locator('#account-list .account').count(), 3);
  assert.match(await accountRow(page, 'Testeur').textContent(), /Actif/);
  assert.equal(await accountRow(page, 'Testeur').locator('button:has-text("Utiliser")').count(), 0);
  assert.match(await accountRow(page, 'Vieux').textContent(), /Reconnexion requise/);
  assert.equal(await accountRow(page, 'Alice').locator('button:has-text("Utiliser")').count(), 1);
  assert.equal(await page.locator('#login-screen').isVisible(), false);
  assert.deepEqual(errors, []);
  await context.close();
});

test('comptes : « Utiliser » change de compte, le jeu part avec le nouveau pseudo', async () => {
  const { page, context, errors } = await open({ mockSrc: ACCOUNTS });
  await openAccounts(page);
  await accountRow(page, 'Alice').locator('button:has-text("Utiliser")').click();
  await page.waitForFunction(() => document.getElementById('profile-name').textContent === 'Alice');
  assert.deepEqual(await calls(page, 'azuriom_switch_account'), [{ key: 'geoventure.fr#2' }]);
  assert.match(await accountRow(page, 'Alice').textContent(), /Actif/);
  assert.doesNotMatch(await accountRow(page, 'Testeur').textContent(), /Actif/);
  await page.click('#btn-play');
  await page.waitForFunction(() => window.__CALLS__.some((c) => c.cmd === 'launch_instance'));
  const [launch] = await calls(page, 'launch_instance');
  assert.equal(launch.req.username, 'Alice');
  assert.equal(launch.req.uuid, 'uuid-Alice');
  assert.equal(launch.req.access_token, 'jeton-Alice');
  assert.deepEqual(errors, []);
  await context.close();
});

test('comptes : pas de changement de compte pendant la partie', async () => {
  const { page, context, errors } = await open({ mockSrc: ACCOUNTS });
  await page.click('#btn-play');
  await page.waitForFunction(() => document.getElementById('play-label').textContent === 'En jeu');
  await openAccounts(page);
  assert.equal(await accountRow(page, 'Alice').locator('button:has-text("Utiliser")').isDisabled(), true);
  assert.equal(await page.isDisabled('#btn-add-account'), true);
  assert.equal((await calls(page, 'azuriom_switch_account')).length, 0);
  assert.deepEqual(errors, []);
  await context.close();
});

test('comptes : session refusée, le compte est marqué et la reconnexion proposée', async () => {
  const { page, context, errors } = await open({ mockSrc: ACCOUNTS.replace('accounts:', "refusedKeys: ['geoventure.fr#2'], accounts:") });
  await openAccounts(page);
  await accountRow(page, 'Alice').locator('button:has-text("Utiliser")').click();
  await page.waitForSelector('#login-screen:not(.hidden)');
  assert.equal(await page.inputValue('#az-email'), 'Alice');
  assert.match(await page.textContent('#az-status'), /Reconnexion requise pour Alice/);
  // « Annuler » revient au compte actif, qui n'a pas changé.
  await page.click('#btn-login-cancel');
  assert.equal(await page.locator('#login-screen').isVisible(), false);
  assert.equal(await page.textContent('#profile-name'), 'Testeur');
  assert.match(await accountRow(page, 'Alice').textContent(), /Reconnexion requise/);
  assert.deepEqual(errors, []);
  await context.close();
});

test('comptes : « Retirer » demande confirmation', async () => {
  const { page, context, errors } = await open({ mockSrc: ACCOUNTS });
  await openAccounts(page);
  await accountRow(page, 'Alice').locator('button:has-text("Retirer")').click();
  assert.equal((await calls(page, 'azuriom_remove_account')).length, 0);
  await accountRow(page, 'Alice').locator('button:has-text("Confirmer")').click();
  await page.waitForFunction(() => document.querySelectorAll('#account-list .account').length === 2);
  assert.deepEqual(await calls(page, 'azuriom_remove_account'), [{ key: 'geoventure.fr#2' }]);
  assert.equal(await page.textContent('#profile-name'), 'Testeur');
  assert.deepEqual(errors, []);
  await context.close();
});

test('comptes : « Ajouter un compte » garde les autres, « Annuler » revient au compte actif', async () => {
  const { page, context, errors } = await open({ mockSrc: ACCOUNTS });
  await openAccounts(page);
  await page.click('#btn-add-account');
  await page.waitForSelector('#login-screen:not(.hidden)');
  assert.equal(await page.locator('#login-account-list .account').count(), 3);
  assert.equal(await page.inputValue('#az-email'), '');
  await page.click('#btn-login-cancel');
  assert.equal(await page.locator('#login-screen').isVisible(), false);
  assert.equal(await page.textContent('#profile-name'), 'Testeur');
  // Nouvelle connexion : le nouveau compte s'ajoute et devient actif.
  await page.click('#btn-add-account');
  await page.fill('#az-email', 'Bob');
  await page.fill('#az-password', 'secret');
  await page.click('#btn-login');
  await page.waitForFunction(() => document.getElementById('profile-name').textContent === 'Bob');
  assert.equal(await page.locator('#login-screen').isVisible(), false);
  assert.equal(await page.locator('#account-list .account').count(), 4);
  assert.match(await accountRow(page, 'Bob').textContent(), /Actif/);
  assert.deepEqual(errors, []);
  await context.close();
});

test('comptes : déconnexion du compte actif seulement, les autres sont proposés d’un clic', async () => {
  const { page, context, errors } = await open({ mockSrc: ACCOUNTS });
  await openAccounts(page);
  await page.click('#btn-logout');
  await page.waitForSelector('#login-screen:not(.hidden)');
  // Aucun autre compte n'est activé d'office ; pas d'« Annuler » sans compte actif.
  assert.equal(await page.locator('#btn-login-cancel').isVisible(), false);
  assert.equal(await page.locator('#login-account-list .account').count(), 2);
  assert.equal(await page.locator('#login-account-list .account.active').count(), 0);
  assert.equal(await page.isDisabled('#btn-play'), true);
  await page.locator('#login-account-list .account', { hasText: 'Alice' }).click();
  await page.waitForSelector('#login-screen', { state: 'hidden' });
  assert.equal(await page.textContent('#profile-name'), 'Alice');
  assert.deepEqual(errors, []);
  await context.close();
});

test('comptes : au démarrage sans compte actif mais des comptes gardés, ils sont proposés', async () => {
  const { page, context, errors } = await open({ mockSrc: ACCOUNTS.replace("active: 'geoventure.fr#1'", 'active: null').replace('active: true', 'active: false') });
  assert.equal(await page.locator('#login-screen').isVisible(), true);
  assert.equal(await page.locator('#login-account-list .account').count(), 3);
  // Compte à reconnecter : le formulaire est prérempli avec son pseudo.
  await page.locator('#login-account-list .account', { hasText: 'Vieux' }).click();
  assert.equal(await page.inputValue('#az-email'), 'Vieux');
  assert.equal(await page.isDisabled('#btn-play'), true);
  assert.deepEqual(errors, []);
  await context.close();
});

// Panel qui réserve le canal Test, et joueur dont le grade peut changer pendant le test (window.__ROLE__).
const CANAL_TEST = `
  fetch_panel_config: (a) => ({ offline: false, config: { game_version: a.channel === 'test' ? '26.3' : '1.20.1', loader: { enable: false }, maintenance: false,
    servers: [{ id: 'geoventure', name: 'Geoventure', channel: 'both', test_roles: ['Admin', 'Chasseur de bugs'] }] } }),
  azuriom_restore_session: () => ({ verified_online: true, account: { id: 1, username: 'Testeur', uuid: 'u', access_token: 'j', email_verified: true, money: 0, banned: false,
    role: { name: window.__ROLE__ || window.__MOCK__.role }, site_url: 'https://geoventure.fr/', skin_url: null } }),
`;
const canalActif = (page) => page.getAttribute('#channel-switch .channel-pill.active', 'data-channel');

test('canal Test : un grade autorisé le garde au redémarrage du launcher', async () => {
  const { page, context, errors } = await open({ mockSrc: `${CANAL_TEST} role: 'Chasseur de bugs'`, settings: { instance: 'geoventure', channel: 'test' } });
  assert.equal(await canalActif(page), 'test');
  assert.match(await page.textContent('#info-version'), /26\.3/);
  assert.deepEqual(errors, []);
  await context.close();
});

test('canal Test : un grade non autorisé revient sur Stable, avec la configuration Stable', async () => {
  const { page, context } = await open({ mockSrc: `${CANAL_TEST} role: 'Membre'`, settings: { instance: 'geoventure', channel: 'test' } });
  await page.waitForFunction(() => /1\.20\.1/.test(document.getElementById('info-version').textContent));
  assert.equal(await canalActif(page), 'stable');
  assert.equal(await page.isDisabled('.channel-pill[data-channel="test"]'), true);
  await context.close();
});

test('canal Test : grade donné pendant que le launcher est ouvert, pris en compte au retour sur la fenêtre', async () => {
  const { page, context } = await open({ mockSrc: `${CANAL_TEST} role: 'Membre'`, settings: { instance: 'geoventure' } });
  assert.equal(await page.isDisabled('.channel-pill[data-channel="test"]'), true);
  await page.evaluate(() => { window.__ROLE__ = 'Chasseur de bugs'; window.dispatchEvent(new Event('focus')); });
  await page.waitForSelector('.channel-pill[data-channel="test"]:not([disabled])', { timeout: 3000 });
  assert.equal(await page.textContent('#az-role'), 'Chasseur de bugs');
  await context.close();
});

test('icônes : plus d’emoji dans le launcher, ceux du panel sont convertis', async () => {
  const { page, context, errors } = await open({ mockSrc: `panel_get: (a) => ({
    'utils/launcher-content': { shortcuts: [{ title: 'Boutique', icon: '🛒', url: 'https://exemple.fr/a' }, { title: 'Divers', icon: '🦄', url: 'https://exemple.fr/b' }] },
    'utils/achievements': [{ id: 1, name: 'Premier pas', icon: 'bi-map', points: 5 }, { id: 2, name: 'Caché', icon: '🏅', secret: true, points: 5 }],
    'utils/notifications': [{ id: 1, type: 'warning', message: 'Attention' }],
  }[a.endpoint] ?? [])` });
  await page.waitForSelector('.shortcut-icon', { state: 'attached' });
  const left = await page.evaluate(() => (document.body.textContent.match(/[\u{1F000}-\u{1FAFF}\u2600-\u27BF\u2B00-\u2BFF]/gu) || []));
  assert.deepEqual(left, ['🦄'], 'un emoji inconnu du panel reste affiché');
  assert.equal(await page.evaluate(() => document.querySelectorAll('.shortcut-icon svg.ico').length), 1);
  await page.click('.nav-btn[data-page="profile"]');
  await page.waitForFunction(() => document.querySelectorAll('.ach .icon svg.ico').length === 2);
  assert.ok(await page.$('.notif.warning svg.ico'));
  assert.equal(await page.evaluate(() => document.querySelectorAll('[data-icon]').length), 0);
  assert.ok(await page.evaluate(() => document.querySelectorAll('svg.ico').length) > 15);
  assert.deepEqual(await page.evaluate(() => ['🏆', '⚖️', '🗺️', 'texte'].map(ICONS.nameFor)), ['trophy', 'scale', 'map', null]);
  assert.deepEqual(errors, []);
  await context.close();
});

test('diagnostic : identifiant affiché et copiable après l’envoi', async () => {
  const { page, context, errors } = await open();
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await page.click('#btn-diag-nav');
  await page.waitForSelector('#diag-send:not([disabled])');
  assert.equal(await page.isVisible('#diag-id-row'), false);
  await page.click('#diag-send');
  await page.waitForSelector('#diag-id-row:not(.hidden)');
  assert.equal(await page.textContent('#diag-id'), 'GV-7K3M-Q9TP');
  await page.click('#diag-id-copy');
  await page.waitForFunction(() => document.getElementById('diag-status').textContent === 'Identifiant copié.');
  assert.equal(await page.evaluate(() => navigator.clipboard.readText()), 'GV-7K3M-Q9TP');
  // Panel qui ne reçoit pas encore les rapports : rien à recopier.
  await page.evaluate(() => { window.__MOCK__.send_diagnostic = () => ({ sent: false, unsupported: true, status: 404 }); });
  await page.click('#diag-send');
  await page.waitForFunction(() => /ne reçoit pas encore/.test(document.getElementById('diag-status').textContent));
  assert.equal(await page.isVisible('#diag-id-row'), false);
  assert.deepEqual(errors, []);
  await context.close();
});

// Une étape de téléchargement simulée : 2 Mo/s pendant un peu plus de 3 secondes, 120 Mo restants (loin de la limite Ko/Mo).
async function download(page) {
  await page.evaluate(async () => {
    const start = Date.now();
    for (let i = 0; i <= 17; i += 1) {
      window.__emit('launcher://install-progress', { phase: 'modpack', label: 'Modpack', completed: 0, total: 3, current_file: 'mods/gros.jar',
        bytes: Math.round((Date.now() - start) * 2097.152), bytes_left: 120 * 1048576 });
      await new Promise((r) => setTimeout(r, 200));
    }
  });
  return page.textContent('#progress-text');
}

test('téléchargement : vitesse et temps restant, même pendant un seul gros fichier', async () => {
  const { page, context, errors } = await open();
  assert.match(await download(page), /^0 \/ 3 · (1,9|2,0|2,1) Mo\/s · encore (5\d s|1 min) · gros\.jar$/);
  assert.deepEqual(errors, []);
  await context.close();
});

test('téléchargement : vitesse et temps restant en anglais', async () => {
  const { page, context, errors } = await open({ locale: 'en-GB' });
  assert.match(await download(page), /^0 \/ 3 · (1\.9|2\.0|2\.1) MB\/s · (5\d s|1 min) left · gros\.jar$/);
  assert.deepEqual(errors, []);
  await context.close();
});

// ---- Apparence composée dans le panel (UI Studio) ----
const withLayout = (layout) => `fetch_panel_config: () => ({ offline: false, config: { game_version: '1.20.1', servers: [{ id: 'geoventure', name: 'Geoventure', theme_color: '#4ade80' }], ui_layout: ${JSON.stringify(layout)} } })`;
const zonesOf = (page) => page.evaluate(() => Object.fromEntries([...document.querySelectorAll('#page-home [data-zone]')].map((z) => [z.dataset.zone, [...z.children].map((n) => n.dataset.ui)])));
const ORIGIN = { haut: ['actualite', 'raccourcis'], principal: ['decouvrir', 'articles'], cote: ['serveur', 'affluence', 'video', 'merveille', 'evenements', 'installation'] };

test('apparence du panel : thème, blocs, textes, menu et page ajoutée', async () => {
  const { page, context, errors } = await open({ mockSrc: withLayout({
    version: 1,
    theme: { accent: '#38bdf8', bg: '#07141f', panel: '#0e2233', radius: 6 },
    home: { side: 'gauche', zones: { haut: ['c_abcd1234'], principal: ['articles'] }, hidden: ['installation'] },
    nav: { side: 'droite', hidden: ['console'] },
    texts: { play: 'Partir', join: 'Entrer en jeu' },
    blocks: { c_abcd1234: { title: 'Annonce', text: '<b>texte brut</b>', button: 'Voir', url: 'https://geoventure.fr/' }, c_page1234: { title: 'Règle 1' } },
    pages: [{ id: 'p_regles12', title: 'Règles', icon: 'scale', blocks: ['c_page1234'] }],
  }) });
  assert.equal(await page.evaluate(() => document.documentElement.style.getPropertyValue('--accent')), '#38bdf8');
  assert.deepEqual(await zonesOf(page), { haut: ['c_abcd1234', 'actualite', 'raccourcis'], principal: ['articles', 'decouvrir'], cote: ORIGIN.cote });
  assert.equal(await page.textContent('[data-ui="c_abcd1234"] .ui-text'), '<b>texte brut</b>');
  assert.equal(await page.locator('[data-ui="installation"]').isVisible(), false);
  assert.equal(await page.locator('[data-nav="console"]').isVisible(), false);
  assert.equal(await page.textContent('#play-label'), 'Partir');
  assert.equal(await page.textContent('#btn-join'), 'Entrer en jeu');
  await page.click('[data-ui="c_abcd1234"] button');
  assert.deepEqual(await calls(page, 'open_url'), [{ url: 'https://geoventure.fr/' }]);
  await page.click('.ui-nav[title="Règles"]');
  assert.equal(await page.locator('#page-p_regles12 [data-ui="c_page1234"]').isVisible(), true);
  assert.equal(await page.locator('#page-home').isVisible(), false);
  assert.deepEqual(errors, []);
  await context.close();
});

test('apparence du panel : contenu dangereux ou illisible refusé, le bouton Rejoindre reste', async () => {
  const { page, context, errors } = await open({ mockSrc: withLayout({
    version: 1,
    theme: { bg: '#ffffff', image: 'javascript:alert(1)' },
    home: { zones: 'x', hidden: ['serveur', 'video'] },
    nav: { hidden: ['settings', 'home'] },
    blocks: { c_abcd1234: { title: 'x', image: 'http://exemple.fr/a.png', button: 'Clic', url: 'javascript:alert(1)' }, constructor: { title: 'x' } },
    pages: [null, { id: 'home', title: 'x' }],
  }) });
  assert.equal(await page.evaluate(() => document.documentElement.style.getPropertyValue('--bg')), '');
  assert.deepEqual(await zonesOf(page), ORIGIN);
  assert.equal(await page.locator('#btn-join').isVisible(), true);
  assert.equal(await page.locator('.nav-btn[data-page="home"]').isVisible(), true);
  assert.equal(await page.locator('.ui-page, .ui-nav').count(), 0);
  assert.deepEqual(errors, []);
  await context.close();
});

test('apparence du panel : version inconnue ou absente = apparence d’origine', async () => {
  for (const layout of [null, 'x', [], { version: 2, theme: { accent: '#38bdf8' } }]) {
    const { page, context, errors } = await open({ mockSrc: withLayout(layout) });
    assert.deepEqual(await zonesOf(page), ORIGIN);
    assert.equal(await page.evaluate(() => document.documentElement.style.getPropertyValue('--accent')), '#4ade80');
    assert.equal(await page.textContent('#play-label'), 'Jouer');
    assert.deepEqual(errors, []);
    await context.close();
  }
});

// ---- Séparation des instances, sites & comptes ------------------------------------------
const MULTI_SERVERS_MOCK = `
  fetch_panel_config: (a) => {
    const inst = (a && a.instance) || 'geoventure';
    const servers = [
      { id: 'geoventure', name: 'Geoventure', is_default: true, theme_color: '#4ade80', azauth: 'https://geoventure.fr', own_azauth: 'https://geoventure.fr', site_url: 'https://geoventure.fr', news_url: 'https://geoventure.fr', map_url: 'https://map.geoventure.fr', has_own_site: true, allow_fallback_account: true, geoventure_features: true },
      { id: 'pokeland', name: 'Pokéland', is_default: false, theme_color: '#fb923c', azauth: 'https://pokeland.fr', own_azauth: 'https://pokeland.fr', site_url: 'https://pokeland.fr', news_url: 'https://pokeland.fr', map_url: '', discord_url: 'https://discord.gg/pokeland', has_own_site: true, allow_fallback_account: false, geoventure_features: false },
      { id: 'elandor', name: 'Elandor Chronicles', is_default: false, theme_color: '#a78bfa', azauth: 'https://geoventure.fr', own_azauth: '', site_url: '', news_url: '', map_url: '', has_own_site: false, allow_fallback_account: true, geoventure_features: false },
    ];
    const cur = servers.find((s) => s.id === inst) || servers[0];
    return { offline: false, config: {
      dataDirectory: 'Nexus', game_version: '1.20.1', instance: cur.id, loader: { enable: true, type: 'forge', build: '1.20.1-47.4.23' },
      maintenance: false, status: { ip: 'play.example', port: 25565 }, servers, ignored: [],
      azauth: cur.azauth, own_azauth: cur.own_azauth, site_url: cur.site_url, news_url: cur.news_url, map_url: cur.map_url,
      has_own_site: cur.has_own_site, allow_fallback_account: cur.allow_fallback_account, geoventure_features: cur.geoventure_features,
      video_activate: cur.geoventure_features, video_url: 'dQw4w9WgXcQ', money: true, role: true,
    } };
  },
  fetch_news: ({ siteUrl }) => siteUrl.includes('pokeland.fr')
    ? [{ title: 'Tournoi Pokéland', link: 'https://pokeland.fr/news/1', summary: 'Actu Pokéland', image: null, timestamp: Date.now() }]
    : [{ title: 'Actu Geoventure', link: 'https://geoventure.fr/news/1', summary: 'Actu Geo', image: null, timestamp: Date.now() }],
`;

test('instances : bascule auto vers le compte Pokéland, actualités et widgets isolés', async () => {
  const mockSrc = `${MULTI_SERVERS_MOCK}
    accounts: { active: 'geoventure.fr#1', accounts: [
      { key: 'geoventure.fr#1', id: 1, username: 'GeoUser', skin_url: null, site_url: 'https://geoventure.fr/', role: null, active: true, needs_login: false },
      { key: 'pokeland.fr#7', id: 7, username: 'PokeTrainer', skin_url: null, site_url: 'https://pokeland.fr/', role: null, active: false, needs_login: false },
    ] },
  `;
  const { page, context, errors } = await open({ mockSrc });
  assert.equal(await page.textContent('#server-name'), 'Geoventure');
  assert.match(await page.textContent('#btn-instance-site'), /geoventure\.fr/);
  assert.equal(await page.isVisible('#wonder-card'), true);

  // Clic sur Pokéland : bascule auto sur PokeTrainer, actus Pokéland, modules Geoventure masqués.
  await page.locator('#server-pills .server-pill[aria-label*="Pokéland"]').click();
  await page.waitForFunction(() => document.getElementById('server-name').textContent === 'Pokéland');
  await page.waitForFunction(() => document.getElementById('profile-name').textContent === 'PokeTrainer');
  assert.match(await page.textContent('#btn-instance-site'), /pokeland\.fr/);
  assert.equal(await page.textContent('#news-hero-title'), 'Tournoi Pokéland');
  assert.equal(await page.isVisible('#wonder-card'), false);
  assert.equal(await page.isVisible('#events-card'), false);
  assert.equal(await page.isVisible('#video-card'), false);
  assert.equal(await page.isDisabled('#btn-play'), false);

  // Profil sur Pokéland : pas de Factions/Saison/GeoCoins Geoventure.
  await page.click('.nav-btn[data-page="profile"]');
  assert.equal(await page.evaluate(() => document.getElementById('profile-geo-col').classList.contains('hidden')), true);
  assert.equal(await page.evaluate(() => document.getElementById('stat-money-wrap').classList.contains('hidden')), true);

  // Clic sur Elandor (sans site propre) : pas de bouton geoventure.fr, pas d'actus Geoventure.
  await page.click('.nav-btn[data-page="home"]');
  await page.locator('#server-pills .server-pill[aria-label*="Elandor"]').click();
  await page.waitForFunction(() => document.getElementById('server-name').textContent === 'Elandor Chronicles');
  assert.equal(await page.isVisible('#btn-instance-site'), false);
  assert.match(await page.textContent('#news-hero-title'), /Elandor Chronicles/);
  assert.deepEqual(errors, []);
  await context.close();
});

test('instances : Pokéland sans compte pokeland.fr bloque le jeu et propose la connexion dédiée', async () => {
  const { page, context, errors } = await open({ mockSrc: MULTI_SERVERS_MOCK });
  await page.locator('#server-pills .server-pill[aria-label*="Pokéland"]').click();
  await page.waitForFunction(() => document.getElementById('server-name').textContent === 'Pokéland');
  await page.waitForSelector('#instance-account-banner:not(.hidden)');
  assert.match(await page.textContent('#instance-account-text'), /pokeland\.fr/);
  assert.equal(await page.isDisabled('#btn-play'), true);

  await page.click('#btn-instance-login');
  await page.waitForSelector('#login-screen:not(.hidden)');
  assert.equal(await page.textContent('#login-site'), 'pokeland.fr');
  assert.equal(await page.locator('#login-site-picker .site-chip').count(), 2);
  assert.deepEqual(errors, []);
  await context.close();
});

// ---- Système social complet : Amis, Groupes & Messagerie --------------------------------
test('social : amis multi-instances, demandes, rejoindre, groupe, lancement synchronisé et chat sûr', async () => {
  const mockSrc = `${MULTI_SERVERS_MOCK}
    accounts: { active: 'geoventure.fr#1', accounts: [
      { key: 'geoventure.fr#1', id: 1, username: 'Testeur', skin_url: null, site_url: 'https://geoventure.fr/', role: null, active: true, needs_login: false },
      { key: 'pokeland.fr#7', id: 7, username: 'TesteurPoke', skin_url: null, site_url: 'https://pokeland.fr/', role: null, active: false, needs_login: false },
    ] },
    social_heartbeat: () => {
      window.__SOC__ = window.__SOC__ || {
        me: { id: 1, username: 'Testeur', site_host: 'geoventure.fr', status: 'online', presence_mode: 'online', current_instance: 'geoventure' },
        friends: [
          { id: 2, username: 'BobPoke', site_host: 'pokeland.fr', status: 'in_game', current_instance: 'pokeland', current_channel: 'stable', custom_status: 'Chasse shiny', friendship_id: 10, unread_count: 1 },
        ],
        incoming_requests: [
          { friendship_id: 20, profile: { id: 3, username: 'Clara', site_host: 'geoventure.fr', status: 'online' } },
        ],
        outgoing_requests: [],
        blocked: [],
        party: null,
        party_invites: [],
        unread_dm_total: 1,
      };
      return JSON.parse(JSON.stringify(window.__SOC__));
    },
    social_friend_action: ({ payload }) => {
      if (payload.action === 'accept' && payload.friendship_id === 20) {
        window.__SOC__.incoming_requests = [];
        window.__SOC__.friends.push({ id: 3, username: 'Clara', site_host: 'geoventure.fr', status: 'online', current_instance: 'geoventure', friendship_id: 20, unread_count: 0 });
      }
      return { ok: true, snapshot: JSON.parse(JSON.stringify(window.__SOC__)) };
    },
    social_party_action: ({ payload }) => {
      if (payload.action === 'create') {
        window.__SOC__.party = {
          id: 99, code: 'NX-7K4P', name: payload.name || 'Escouade', leader_id: 1, is_leader: true,
          instance_slug: payload.instance_slug || 'pokeland', channel: 'stable', max_members: 8,
          members: [{ id: 1, username: 'Testeur', site_host: 'geoventure.fr', status: 'online', is_leader: true }],
          invited: [],
        };
      } else if (payload.action === 'launch') {
        window.__SOC__.party.launch_nonce = 'nonce-abc';
        window.__SOC__.party.launch_requested_at = new Date().toISOString();
        return { ok: true, launch_nonce: 'nonce-abc', snapshot: JSON.parse(JSON.stringify(window.__SOC__)) };
      }
      return { ok: true, snapshot: JSON.parse(JSON.stringify(window.__SOC__)) };
    },
    social_messages_get: () => ({ messages: window.__MSGS__ || [] }),
    social_messages_send: ({ payload }) => {
      window.__MSGS__ = window.__MSGS__ || [];
      const msg = { id: window.__MSGS__.length + 1, sender_id: 1, sender_name: 'Testeur', body: payload.body, created_at: new Date().toISOString() };
      window.__MSGS__.push(msg);
      return { ok: true, message: msg };
    },
  `;

  const { page, context, errors } = await open({ mockSrc });

  // Pastille sur la barre latérale : 1 demande + 1 DM non lu = 2.
  await page.waitForSelector('#social-badge:not(.hidden)');
  assert.equal(await page.textContent('#social-badge'), '2');

  // Ouvrir la page Amis & Groupes.
  await page.click('#btn-social-nav');
  await page.waitForSelector('#page-social:not(.hidden)');
  assert.match(await page.textContent('#social-friends-list'), /BobPoke/);
  assert.match(await page.textContent('#social-friends-list'), /pokeland\.fr/);
  assert.match(await page.textContent('#social-friends-list'), /En jeu · Pokéland/);

  // Accepter la demande de Clara.
  await page.locator('#social-incoming-list button:has-text("Accepter")').click();
  await page.waitForFunction(() => document.getElementById('social-friends-list').textContent.includes('Clara'));

  // Créer un groupe sur Pokéland et envoyer un message contenant du HTML (anti-XSS).
  await page.fill('#party-create-name', 'Team Poké');
  await page.selectOption('#party-create-instance', 'pokeland');
  await page.click('#btn-party-create');
  await page.waitForSelector('#social-active-party:not(.hidden)');
  assert.match(await page.textContent('#party-code-btn'), /NX-7K4P/);

  const xss = '<img src=x onerror="window.__XSS__=1">';
  await page.fill('#social-chat-input', xss);
  await page.click('#btn-chat-send');
  await page.waitForFunction(() => document.getElementById('social-chat-messages').textContent.includes('<img src=x'));
  assert.equal(await page.evaluate(() => Boolean(window.__XSS__)), false);

  // Cliquer « Rejoindre » sur BobPoke (en jeu sur Pokéland) => bascule sur Pokéland + compte PokeTrainer + lance !
  await page.locator('#social-friends-list .social-item', { hasText: 'BobPoke' }).locator('button:has-text("Rejoindre")').click();
  await page.waitForFunction(() => window.__CALLS__.some((c) => c.cmd === 'launch_instance'));
  const [launch] = await calls(page, 'launch_instance');
  assert.equal(launch.req.instance, 'pokeland');
  assert.equal(launch.req.username, 'TesteurPoke');

  assert.deepEqual(errors, []);
  await context.close();
});

test('social : bannière de lancement de groupe synchronisé, rejoindre par code et blocage', async () => {
  const mockSrc = `${MULTI_SERVERS_MOCK}
    accounts: { active: 'geoventure.fr#1', accounts: [
      { key: 'geoventure.fr#1', id: 1, username: 'Membre', skin_url: null, site_url: 'https://geoventure.fr/', role: null, active: true, needs_login: false },
      { key: 'pokeland.fr#7', id: 7, username: 'MembrePoke', skin_url: null, site_url: 'https://pokeland.fr/', role: null, active: false, needs_login: false },
    ] },
    social_heartbeat: () => {
      window.__SOC2__ = window.__SOC2__ || {
        me: { id: 1, username: 'Membre', site_host: 'geoventure.fr', status: 'online', presence_mode: 'online', current_instance: 'geoventure' },
        friends: [],
        incoming_requests: [],
        outgoing_requests: [],
        blocked: [{ id: 88, username: 'Troll99', site_host: 'geoventure.fr', skin_url: null }],
        party: {
          id: 55, code: 'NX-9999', name: 'Raid Poké', leader_id: 2, is_leader: false,
          instance_slug: 'pokeland', channel: 'stable', max_members: 8,
          launch_nonce: 'go-now-1', launch_requested_at: new Date().toISOString(),
          members: [
            { id: 2, username: 'Chef', site_host: 'pokeland.fr', status: 'online', is_leader: true },
            { id: 1, username: 'Membre', site_host: 'geoventure.fr', status: 'online', is_leader: false },
          ],
          invited: [],
        },
        party_invites: [],
        unread_dm_total: 0,
      };
      return JSON.parse(JSON.stringify(window.__SOC2__));
    },
    social_friend_action: ({ payload }) => {
      if (payload.action === 'unblock' && payload.target_id === 88) {
        window.__SOC2__.blocked = [];
      }
      return { ok: true, snapshot: JSON.parse(JSON.stringify(window.__SOC2__)) };
    },
  `;

  const { page, context, errors } = await open({ mockSrc });

  // La bannière globale de lancement du groupe apparaît immédiatement sur l'accueil.
  await page.waitForSelector('#party-launch-banner:not(.hidden)');
  assert.match(await page.textContent('#party-launch-text'), /Raid Poké/);
  assert.match(await page.textContent('#party-launch-text'), /Pokéland/);

  // Débloquer un utilisateur depuis la page Amis & Groupes.
  await page.click('#btn-social-nav');
  await page.waitForSelector('#social-blocked-card:not(.hidden)');
  assert.match(await page.textContent('#social-blocked-list'), /Troll99/);
  await page.locator('#social-blocked-list button:has-text("Débloquer")').click();
  await page.waitForSelector('#social-blocked-card', { state: 'hidden' });

  // Accepter le lancement synchronisé du groupe => bascule Pokéland + compte Pokéland + lance !
  await page.click('#btn-party-launch-accept');
  await page.waitForFunction(() => window.__CALLS__.some((c) => c.cmd === 'launch_instance'));
  const [launch] = await calls(page, 'launch_instance');
  assert.equal(launch.req.instance, 'pokeland');
  assert.equal(launch.req.username, 'MembrePoke');

  assert.deepEqual(errors, []);
  await context.close();
});

// ---- Amis : pannes, mises à jour pendant l'usage, compte principal -------------------------
const SOCIAL_MOCK = `${MULTI_SERVERS_MOCK}
    social_heartbeat: () => {
      if (window.__DOWN__) throw new Error('Le site ne répond pas.');
      if (window.__OFF__) return { unsupported: true, disabled: true };
      window.__S__ = window.__S__ || {
        me: { id: 1, username: 'Testeur', site_host: 'geoventure.fr' },
        friends: [
          { id: 2, username: 'Un_Pseudo_Bien_Long', site_host: 'geoventure.fr', status: 'in_game', current_instance: 'pokeland', current_channel: 'stable', unread_count: 0 },
          { id: 3, username: 'Clara', site_host: 'geoventure.fr', status: 'online', current_instance: 'geoventure', custom_status: 'pause', unread_count: 0 },
        ],
        incoming_requests: [], outgoing_requests: [], blocked: [], party: null, party_invites: [], unread_dm_total: 0,
      };
      return JSON.parse(JSON.stringify(window.__S__));
    },
    social_party_action: ({ payload }) => {
      if (payload.action === 'create') window.__S__.party = { id: 9, code: 'NX-ABCDEFGHIJ', name: 'Raid', is_leader: true, instance_slug: payload.instance_slug, channel: payload.channel, max_members: 8, members: [{ id: 1, username: 'Testeur', status: 'online', is_leader: true }, { id: 3, username: 'Clara', status: 'online' }], invited: [] };
      return { ok: true, snapshot: JSON.parse(JSON.stringify(window.__S__)) };
    },
    social_messages_get: ({ payload }) => ({ messages: (window.__M__ || []).filter((m) => m.id > (payload.after_id || 0)) }),
`;
const beat = (page) => page.evaluate(() => document.getElementById('btn-social-refresh').click());

test('amis : une panne n’est pas une liste vide, service coupé expliqué', async () => {
  const { page, context, errors } = await open({ mockSrc: SOCIAL_MOCK });
  await page.evaluate(() => { window.__DOWN__ = true; });
  await page.click('#btn-social-nav');
  await page.waitForSelector('#social-unavailable:not(.hidden)');
  assert.match(await page.textContent('#social-friends-list'), /Clara/, 'la dernière liste connue reste affichée');
  await page.evaluate(() => { window.__DOWN__ = false; });
  await page.click('#btn-social-retry');
  await page.waitForSelector('#social-unavailable', { state: 'hidden' });
  await page.evaluate(() => { window.__OFF__ = true; });
  await beat(page);
  await page.waitForSelector('#social-grid', { state: 'hidden' });
  assert.match(await page.textContent('#social-unavailable-text'), /désactivés/);
  assert.equal(await page.isVisible('#btn-social-retry'), false);
  assert.deepEqual(errors, []);
  await context.close();

  const down = await open({ mockSrc: `social_heartbeat: () => { throw new Error('x'); }` });
  await down.page.click('#btn-social-nav');
  await down.page.waitForFunction(() => /indisponible/.test(document.getElementById('social-friends-list').textContent));
  assert.doesNotMatch(await down.page.textContent('#social-friends-list'), /Aucun ami/);
  await down.context.close();
});

test('amis : le choix du serveur, le focus et le chat survivent aux mises à jour', async () => {
  const { page, context, errors } = await open({ mockSrc: SOCIAL_MOCK });
  await page.click('#btn-social-nav');
  await page.waitForFunction(() => document.getElementById('social-friends-list').textContent.includes('Clara'));

  // Serveur choisi pour créer un groupe.
  await page.selectOption('#party-create-instance', 'pokeland');
  await beat(page);
  await page.waitForTimeout(150);
  assert.equal(await page.inputValue('#party-create-instance'), 'pokeland');

  // Focus clavier gardé même quand la liste change.
  await page.focus('[data-fk="dm3"]');
  await page.evaluate(() => { window.__S__.friends[0].status = 'offline'; document.getElementById('btn-social-refresh').click(); });
  await page.waitForFunction(() => document.getElementById('social-friends-list').textContent.includes('Hors ligne'));
  assert.equal(await page.evaluate(() => document.activeElement.dataset.fk), 'dm3');

  // Discussion : un nouveau message ne ramène pas en bas quand on relit.
  await page.evaluate(() => { window.__M__ = Array.from({ length: 40 }, (_, i) => ({ id: i + 1, sender_id: 3, sender_name: 'Clara', body: `message ${i + 1}`, created_at: new Date().toISOString() })); });
  await page.click('[data-fk="dm3"]');
  await page.waitForFunction(() => document.querySelectorAll('.chat-msg').length === 40);
  const box = '#social-chat-messages';
  assert.ok(await page.$eval(box, (b) => b.scrollHeight - b.scrollTop - b.clientHeight < 5), 'ouverture en bas');
  await page.$eval(box, (b) => { b.scrollTop = 0; });
  await page.evaluate(() => { window.__M__.push({ id: 41, sender_id: 3, sender_name: 'Clara', body: 'nouveau', created_at: new Date().toISOString() }); });
  await beat(page);
  await page.waitForFunction(() => document.querySelectorAll('.chat-msg').length === 41);
  assert.equal(await page.$eval(box, (b) => b.scrollTop), 0);
  assert.equal((await calls(page, 'social_messages_get')).at(-1).payload.after_id, 40);

  // Signalement en deux clics.
  await page.locator('.chat-report').first().click();
  assert.equal((await calls(page, 'social_message_report')).length, 0);
  await page.locator('.chat-report').first().click();
  await page.waitForFunction(() => window.__CALLS__.some((c) => c.cmd === 'social_message_report'));
  assert.equal((await calls(page, 'social_message_report'))[0].messageId, 1);
  assert.deepEqual(errors, []);
  await context.close();
});

test('amis : ils restent ceux du compte principal quand on joue ailleurs', async () => {
  const { page, context, errors } = await open({ mockSrc: `${SOCIAL_MOCK}
    accounts: { active: 'geoventure.fr#1', accounts: [
      { key: 'geoventure.fr#1', id: 1, username: 'Testeur', skin_url: null, site_url: 'https://geoventure.fr/', role: null, active: true, needs_login: false },
      { key: 'pokeland.fr#7', id: 7, username: 'TesteurPoke', skin_url: null, site_url: 'https://pokeland.fr/', role: null, active: false, needs_login: false },
    ] },` });
  await page.locator('.server-pill[aria-label^="Pokéland"]').click();
  await page.waitForFunction(() => window.__CALLS__.some((c) => c.cmd === 'azuriom_switch_account'));
  await page.click('#btn-social-nav');
  await page.waitForFunction(() => document.getElementById('social-friends-list').textContent.includes('Clara'));
  await page.waitForTimeout(150);
  const last = (await calls(page, 'social_heartbeat')).at(-1);
  assert.equal(last.account, 'geoventure.fr#1');
  assert.equal(last.payload.current_instance, 'pokeland');
  assert.match(await page.textContent('#social-me-info'), /^Testeur · geoventure\.fr$/);
  assert.deepEqual(errors, []);
  await context.close();
});

test('amis : homonymes à choisir, pseudos lisibles, aucun emoji', async () => {
  const { page, context, errors } = await open({ mockSrc: `${SOCIAL_MOCK}
    social_friend_action: ({ payload }) => (payload.username
      ? { error: 'Plusieurs joueurs portent ce pseudo.', choices: [{ id: 20, username: 'Peter', site_host: 'geoventure.fr' }, { id: 21, username: 'Peter', site_host: 'pokeland.fr' }] }
      : { ok: true, accepted: false }),` });
  await page.click('#btn-social-nav');
  await page.waitForFunction(() => document.getElementById('social-friends-list').textContent.includes('Clara'));
  await page.fill('#social-search-input', 'Peter');
  await page.click('#btn-social-add');
  await page.waitForFunction(() => document.querySelectorAll('#social-search-results .social-item').length === 2);
  await page.locator('#social-search-results .social-item', { hasText: 'pokeland.fr' }).locator('button').click();
  await page.waitForFunction(() => window.__CALLS__.some((c) => c.cmd === 'social_friend_action' && c.args.payload.target_id === 21));

  await page.fill('#party-create-name', 'Raid');
  await page.click('#btn-party-create');
  await page.waitForSelector('#social-active-party:not(.hidden)');
  await page.click('[data-fk="me2"]');
  await page.waitForSelector('.social-more');
  if (process.env.SHOTS) await page.evaluate(() => { document.querySelectorAll('.toast').forEach((t) => t.remove()); });
  for (const width of [960, 1200, 1600]) {
    await page.setViewportSize({ width, height: 860 });
    const cut = await page.evaluate(() => [...document.querySelectorAll('#social-friends-list strong')].filter((n) => n.scrollWidth > n.clientWidth).map((n) => n.textContent));
    assert.deepEqual(cut, [], `pseudo coupé à ${width} px`);
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), `débordement à ${width} px`);
    if (process.env.SHOTS) await page.screenshot({ path: `${process.env.SHOTS}/amis-${width}.png` });
  }
  const emojis = await page.evaluate(() => (document.body.textContent.match(/[\u{1F000}-\u{1FAFF}\u2600-\u27BF\u2B00-\u2BFF\u2139]/gu) || []));
  assert.deepEqual(emojis, []);
  assert.deepEqual(errors, []);
  await context.close();
});
