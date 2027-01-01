import { execFileSync, spawn } from 'node:child_process';
import http from 'node:http';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import assert from 'node:assert/strict';

const BIN = resolve(process.env.KORAFS_BIN || 'target/release/korafs');
const EXPECTED_VERSION = process.env.KORAFS_EXPECTED_VERSION || 'v1.0.0';
const REPORT_PATH = resolve(process.env.KORAFS_REPORT_PATH || 'dist-ci/ui-regression-report.json');
const PORT = 18090;
const BASE_URL = `http://127.0.0.1:${PORT}`;
const ADMIN_USER = 'admin';
const ADMIN_PASS = 'CiTestAdmin!2026';

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function findChrome() {
  for (const cand of [
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (existsSync(cand)) return cand;
  }
  throw new Error('No Chromium/Chrome binary found');
}

function cookieFromHeaders(res) {
  const arr = typeof res.headers.getSetCookie === 'function'
    ? res.headers.getSetCookie()
    : [res.headers.get('set-cookie')].filter(Boolean);
  for (const raw of arr) {
    const m = raw.match(/(korafs_token=[^;]+)/);
    if (m) return m[1];
  }
  return '';
}

async function apiReq(path, { method = 'GET', cookie = '', body = undefined, headers = {} } = {}) {
  const h = { ...headers };
  if (cookie) h.Cookie = cookie;
  let payload = body;
  if (body !== undefined && !(body instanceof Uint8Array) && !Buffer.isBuffer(body) && typeof body !== 'string') {
    h['Content-Type'] = 'application/json';
    payload = JSON.stringify(body);
  }
  return fetch(`${BASE_URL}${path}`, { method, headers: h, body: payload, redirect: 'manual' });
}

function rawGet(path) {
  return new Promise((resolve, reject) => {
    const req = http.request({ hostname: '127.0.0.1', port: PORT, path, method: 'GET' }, (res) => {
      res.resume();
      res.on('end', () => resolve({ status: res.statusCode ?? 0 }));
    });
    req.on('error', reject);
    req.end();
  });
}

class CDP {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.seq = 0;
    this.pending = new Map();
    this.consoleErrors = [];
    this.pageErrors = [];
    this.server5xx = [];
    this.ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(ev.data);
      if (msg.id) {
        const p = this.pending.get(msg.id);
        if (p) {
          this.pending.delete(msg.id);
          if (msg.error) p.reject(new Error(JSON.stringify(msg.error)));
          else p.resolve(msg.result);
        }
      } else if (msg.method === 'Runtime.exceptionThrown') {
        this.pageErrors.push(msg.params?.exceptionDetails?.text || 'exception');
      } else if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.type === 'error') {
        const txt = (msg.params.args || []).map((a) => a.value ?? a.description ?? '').join(' ');
        this.consoleErrors.push(txt);
      } else if (msg.method === 'Network.responseReceived' && (msg.params?.response?.status ?? 0) >= 500) {
        this.server5xx.push(`${msg.params.response.status} ${msg.params.response.url}`);
      }
    });
  }
  ready() {
    return new Promise((res, rej) => {
      this.ws.addEventListener('open', res, { once: true });
      this.ws.addEventListener('error', rej, { once: true });
    });
  }
  send(method, params = {}) {
    const id = ++this.seq;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }
  async eval(expression) {
    const r = await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error('JS exception: ' + JSON.stringify(r.exceptionDetails));
    return r.result?.value;
  }
  async inspectView(label) {
    return this.eval(`(() => {
      const root = document.documentElement;
      const bodyText = document.body.innerText || '';
      const panel = document.querySelector('.glass-panel, .glass-toolbar, .glass-float');
      const panelStyle = panel ? getComputedStyle(panel) : null;
      return {
        label: ${JSON.stringify(label)},
        innerW: window.innerWidth,
        innerH: window.innerHeight,
        scrollW: root.scrollWidth,
        overflowX: root.scrollWidth - window.innerWidth,
        glassCount: document.querySelectorAll('.glass-panel, .glass-toolbar, .glass-float').length,
        backdropFilter: panelStyle ? (panelStyle.backdropFilter || panelStyle.webkitBackdropFilter || '') : '',
        theme: root.classList.contains('dark') ? 'dark' : 'light',
        version: bodyText.match(/v\\d+\\.\\d+\\.\\d+/)?.[0] || null,
        bodyTextLen: bodyText.length,
      };
    })()`);
  }
  close() { this.ws.close(); }
}

const tmpRoot = mkdtempSync(join(tmpdir(), 'korafs-ci-'));
const storageDir = join(tmpRoot, 'files');
const rwDir = join(tmpRoot, 'files', 'user_rw');
const roDir = join(tmpRoot, 'files', 'user_ro');
const dataDir = join(tmpRoot, 'data');
const chromeDir = join(tmpRoot, 'chrome');
const cfgPath = join(tmpRoot, 'config.yaml');
mkdirSync(rwDir, { recursive: true });
mkdirSync(roDir, { recursive: true });
mkdirSync(dataDir, { recursive: true });
mkdirSync(chromeDir, { recursive: true });

// Create sample fixtures
writeFileSync(join(storageDir, 'readme.md'), '# KoraFS CI\n\n- [x] Ready\n\n[link](https://example.com)\n');
writeFileSync(join(storageDir, 'table.csv'), 'name,score\nalpha,10\nbeta,20\n');
writeFileSync(join(storageDir, '.hidden_admin.txt'), 'secret-admin-only');
writeFileSync(join(roDir, 'visible.txt'), 'readonly-user-visible');
writeFileSync(join(roDir, '.hidden_ro.txt'), 'readonly-hidden');
execFileSync('ffmpeg', [
  '-y', '-loglevel', 'error',
  '-f', 'lavfi', '-i', 'testsrc=size=320x180:rate=10',
  '-f', 'lavfi', '-i', 'sine=frequency=440',
  '-t', '1',
  '-c:v', 'libx264', '-pix_fmt', 'yuv420p',
  '-c:a', 'aac',
  join(storageDir, 'sample.mp4'),
]);
execFileSync('7z', ['a', '-tzip', '-bso0', '-bsp0', join(storageDir, 'sample.zip'), join(storageDir, 'readme.md')]);

const cfgYaml = [
  'server:',
  `  listen: "127.0.0.1:${PORT}"`,
  `  db_path: "${join(dataDir, 'korafs.db')}"`,
  '  use_x_accel: false',
  'auth:',
  '  jwt_secret: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"',
  '  share_hmac_secret: "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210"',
  '  token_ttl_hours: 24',
  'mounts:',
  '  - name: "root"',
  `    path: "${storageDir}"`,
  '    readonly: false',
  'media:',
  `  hls_tmp_dir: "${join(tmpRoot, 'hls')}"`,
  `  thumbs_dir: "${join(dataDir, 'thumbs')}"`,
  '  probe_workers: 2',
  '  thumb_workers: 2',
  '  sevenzip_bin: "7z"',
  'downloaders:',
  '  qbittorrent: { enabled: false }',
  '  aria2: { enabled: false }',
  '  transmission: { enabled: false }',
  '  xunlei: { enabled: false }',
  'ui:',
  '  language: "zh-cn"',
  '  site_title: "KoraFS"',
  '  default_theme: "dark"',
  '',
].join('\n');
writeFileSync(cfgPath, cfgYaml);

execFileSync(BIN, ['--config', cfgPath, '--init-admin', `${ADMIN_USER}:${ADMIN_PASS}`], { stdio: 'inherit' });

const report = {
  expectedVersion: EXPECTED_VERSION,
  apiChecks: [],
  securityChecks: [],
  uiViews: [],
  consoleErrors: [],
  pageErrors: [],
  server5xx: [],
};

let server = null;
let chrome = null;
let cdp = null;

try {
  server = spawn(BIN, ['--config', cfgPath], { stdio: ['ignore', 'pipe', 'pipe'] });
  let serverLog = '';
  server.stdout.on('data', (c) => { serverLog += c.toString(); });
  server.stderr.on('data', (c) => { serverLog += c.toString(); });

  // Wait for server
  let ready = false;
  for (let i = 0; i < 60; i++) {
    try {
      const r = await apiReq('/api/v1/public/ui');
      if (r.ok) { ready = true; break; }
    } catch {}
    await sleep(200);
  }
  if (!ready) throw new Error(`KoraFS failed to start:\n${serverLog}`);

  // 1. Public UI metadata & auth login
  const pubUi = await (await apiReq('/api/v1/public/ui')).json();
  assert.equal(pubUi.app_version, EXPECTED_VERSION, `public/ui app_version mismatch: ${pubUi.app_version}`);
  report.apiChecks.push('public/ui app_version');

  const unauthHealth = await apiReq('/api/v1/health');
  assert.equal(unauthHealth.status, 401, 'unauthenticated /health must return 401');
  report.securityChecks.push('unauth /health 401');

  const loginRes = await apiReq('/api/v1/auth/login', {
    method: 'POST',
    body: { username: ADMIN_USER, password: ADMIN_PASS },
  });
  assert.equal(loginRes.status, 200, 'admin login failed');
  const adminCookie = cookieFromHeaders(loginRes);
  assert.ok(adminCookie, 'admin cookie missing');

  const health = await (await apiReq('/api/v1/health', { cookie: adminCookie })).json();
  assert.equal(health.version, EXPECTED_VERSION, `health.version mismatch: ${health.version}`);
  assert.ok(health.commit && health.commit.length >= 7, `health.commit missing: ${health.commit}`);
  report.apiChecks.push('health version + commit');

  // 1b. Cross-origin CSRF protection, WebDAV password non-disclosure, and logout JWT revocation
  const csrfOriginRes = await fetch(`${BASE_URL}/api/v1/fs/mkdir`, {
    method: 'POST',
    headers: {
      Cookie: adminCookie,
      'Content-Type': 'application/json',
      Origin: 'https://evil.example',
    },
    body: JSON.stringify({ mount: 'root', path: 'csrf_probe' }),
  });
  assert.equal(csrfOriginRes.status, 403, `cross-origin POST must return 403, got ${csrfOriginRes.status}`);
  report.securityChecks.push('cross-origin CSRF 403');

  const davRes = await apiReq('/api/v1/settings/webdav', { cookie: adminCookie });
  assert.equal(davRes.status, 200, 'settings/webdav failed');
  const davJson = await davRes.json();
  assert.equal(typeof davJson.has_password, 'boolean', 'settings/webdav missing has_password boolean');
  assert.equal('password' in davJson, false, 'settings/webdav must not expose plaintext password');
  report.securityChecks.push('webdav has_password without plaintext');

  // 2. Traversal probes (use raw TCP/HTTP path so client URL normalizer does not rewrite %2e%2e)
  const trav1 = await rawGet('/%2e%2e/%2e%2e/etc/passwd');
  assert.ok([400, 403, 404].includes(trav1.status), `traversal status unexpected: ${trav1.status}`);
  const trav1Double = await rawGet('/%252e%252e/%252e%252e/etc/passwd');
  assert.ok([400, 403, 404].includes(trav1Double.status), `double-encoded traversal status unexpected: ${trav1Double.status}`);
  const trav2 = await apiReq('/api/v1/fs/list?mount=root&path=../../etc', { cookie: adminCookie });
  assert.ok([400, 401, 403].includes(trav2.status), `fs traversal status unexpected: ${trav2.status}`);
  report.securityChecks.push('path traversal blocked');

  // 3. Multi-user isolation, readonly & password-change JWT revocation
  const mkRo = await apiReq('/api/v1/admin/users', {
    method: 'POST',
    cookie: adminCookie,
    body: { username: 'ci_ro', password: 'RoPassword!1', role: 'user', root_dir: roDir, readonly: true, allow_hidden: false },
  });
  assert.equal(mkRo.status, 200, 'create ro user failed');
  const roLogin = await apiReq('/api/v1/auth/login', {
    method: 'POST',
    body: { username: 'ci_ro', password: 'RoPassword!1' },
  });
  const roCookie = cookieFromHeaders(roLogin);
  const roMkdir = await apiReq('/api/v1/fs/mkdir', {
    method: 'POST',
    cookie: roCookie,
    body: { mount: 'root', path: '/blocked' },
  });
  assert.equal(roMkdir.status, 403, 'ro user mkdir must be 403');
  const roHidden = await apiReq('/api/v1/fs/text?mount=root&path=/.hidden_ro.txt', { cookie: roCookie });
  assert.ok([403, 404].includes(roHidden.status), `ro hidden read unexpected: ${roHidden.status}`);
  report.securityChecks.push('readonly write 403 & hidden blocked');

  const roLogoutRes = await apiReq('/api/v1/auth/logout', { method: 'POST', cookie: roCookie });
  assert.equal(roLogoutRes.status, 200, 'logout failed');
  const afterLogoutMe = await apiReq('/api/v1/auth/me', { cookie: roCookie });
  assert.equal(afterLogoutMe.status, 401, `revoked cookie after logout must return 401, got ${afterLogoutMe.status}`);
  report.securityChecks.push('logout JWT revoked 401');

  const mkRw = await apiReq('/api/v1/admin/users', {
    method: 'POST',
    cookie: adminCookie,
    body: { username: 'ci_rw', password: 'RwPassword!1', role: 'user', root_dir: rwDir, readonly: false, allow_hidden: false },
  });
  assert.equal(mkRw.status, 200, 'create rw user failed');
  const rwLogin = await apiReq('/api/v1/auth/login', {
    method: 'POST',
    body: { username: 'ci_rw', password: 'RwPassword!1' },
  });
  const oldRwCookie = cookieFromHeaders(rwLogin);
  const rwListAdmin = await apiReq('/api/v1/fs/list?mount=root&path=/', { cookie: oldRwCookie });
  const rwItems = await rwListAdmin.json();
  assert.ok(!JSON.stringify(rwItems).includes('readme.md'), 'rw user must not see admin root files');
  const pwChange = await apiReq('/api/v1/auth/account', {
    method: 'POST',
    cookie: oldRwCookie,
    body: { current_password: 'RwPassword!1', new_password: 'RwPassword!2' },
  });
  assert.equal(pwChange.status, 200, 'rw password change failed');
  const staleJwt = await apiReq('/api/v1/auth/me', { cookie: oldRwCookie });
  assert.equal(staleJwt.status, 401, 'old JWT after password change must return 401');
  report.securityChecks.push('user isolation & JWT revocation on password change');

  // 4. Direct upload, chunked upload, archive list, share ZIP + tamper, media probe + thumb
  const directUp = await apiReq('/api/v1/fs/upload/direct?mount=root&path=/direct_ci.txt&conflict=overwrite', {
    method: 'PUT',
    cookie: adminCookie,
    body: Buffer.from('korafs-1.0.0-direct'),
  });
  assert.equal(directUp.status, 200, 'direct upload failed');

  const chunk0 = Buffer.alloc(262144, 0x41);
  const chunk1 = Buffer.from('TAIL12');
  const initUp = await (await apiReq('/api/v1/fs/upload/init', {
    method: 'POST',
    cookie: adminCookie,
    body: { mount: 'root', path: '/chunked_ci.txt', total_size: chunk0.length + chunk1.length, chunk_size: chunk0.length, conflict: 'overwrite' },
  })).json();
  assert.ok(initUp.upload_id, 'chunked init failed');
  assert.equal((await apiReq(`/api/v1/fs/upload/${initUp.upload_id}/0`, { method: 'PUT', cookie: adminCookie, body: chunk0 })).status, 200);
  assert.equal((await apiReq(`/api/v1/fs/upload/${initUp.upload_id}/1`, { method: 'PUT', cookie: adminCookie, body: chunk1 })).status, 200);
  assert.equal((await apiReq(`/api/v1/fs/upload/${initUp.upload_id}/complete`, { method: 'POST', cookie: adminCookie })).status, 200);
  const chunkedDl = await (await apiReq('/api/v1/fs/raw?mount=root&path=/chunked_ci.txt', { cookie: adminCookie })).text();
  assert.equal(chunkedDl.length, chunk0.length + chunk1.length);
  assert.equal(chunkedDl.slice(-6), 'TAIL12');
  report.apiChecks.push('direct + chunked upload roundtrip');

  const archList = await (await apiReq('/api/v1/fs/archive/list?mount=root&path=/sample.zip', { cookie: adminCookie })).json();
  assert.ok(Array.isArray(archList.entries) && archList.entries.length >= 1, 'archive list empty');
  report.apiChecks.push('7z archive list');

  const share = await (await apiReq('/api/v1/shares', {
    method: 'POST',
    cookie: adminCookie,
    body: { mount: 'root', path: '/user_ro', ttl_hours: 1 },
  })).json();
  assert.ok(share.token, 'create share failed');
  const shareUrl = new URL(share.direct_url, BASE_URL);
  const shareZipRes = await fetch(`${BASE_URL}${shareUrl.pathname}${shareUrl.search}`);
  assert.equal(shareZipRes.status, 200, 'share ZIP download failed');
  const zipBuf = Buffer.from(await shareZipRes.arrayBuffer());
  assert.equal(zipBuf[0], 0x50);
  assert.equal(zipBuf[1], 0x4b);
  assert.equal(zipBuf[2], 0x03);
  assert.equal(zipBuf[3], 0x04);
  const badSign = (shareUrl.searchParams.get('sign') || 'x').slice(0, -1) + ((shareUrl.searchParams.get('sign') || 'x').endsWith('a') ? 'b' : 'a');
  const badUrl = new URL(shareUrl.toString());
  badUrl.searchParams.set('sign', badSign);
  const tamperedRes = await fetch(`${BASE_URL}${badUrl.pathname}${badUrl.search}`);
  assert.ok([401, 403, 404].includes(tamperedRes.status), `tampered share status unexpected: ${tamperedRes.status}`);
  report.securityChecks.push('share streaming ZIP & tamper rejection');

  const probeRes = await apiReq('/api/v1/media/probe?mount=root&path=/sample.mp4', { cookie: adminCookie });
  assert.equal(probeRes.status, 200, 'media probe failed');
  const thumbRes = await apiReq('/api/v1/fs/thumb?mount=root&path=/sample.mp4', { cookie: adminCookie });
  assert.equal(thumbRes.status, 200, 'video thumbnail failed');
  const thumbCt = thumbRes.headers.get('content-type') || '';
  assert.match(thumbCt, /image\/(webp|jpeg|png)/);
  report.apiChecks.push('media probe + thumbnail');

  // 5. Headless Chromium multi-viewport UI checks
  const chromeBin = findChrome();
  const cdpPort = 9400 + Math.floor(Math.random() * 200);
  let chromeErr = '';
  chrome = spawn(chromeBin, [
    '--headless=new',
    '--no-sandbox',
    '--disable-setuid-sandbox',
    '--disable-gpu',
    '--disable-dev-shm-usage',
    `--remote-debugging-port=${cdpPort}`,
    `--user-data-dir=${chromeDir}`,
    'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe'] });
  chrome.stderr.on('data', (c) => { chromeErr += c.toString(); });

  let targets = null;
  for (let i = 0; i < 125; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${cdpPort}/json/list`);
      if (r.ok) { targets = await r.json(); break; }
    } catch {}
    await sleep(200);
  }
  assert.ok(targets, `Chrome CDP failed to start: ${chromeErr.slice(-500)}`);
  const page = targets.find((t) => t.type === 'page') || targets[0];
  cdp = new CDP(page.webSocketDebuggerUrl);
  await cdp.ready();
  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Network.enable');

  const viewports = [
    { name: 'pc-1440x900', width: 1440, height: 900, mobile: false },
    { name: 'mobile-390x844', width: 390, height: 844, mobile: true },
    { name: 'mobile-375x812', width: 375, height: 812, mobile: true },
  ];

  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  await cdp.send('Page.navigate', { url: BASE_URL });
  await sleep(1800);

  for (const vp of viewports) {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: vp.mobile });
    await sleep(300);
    const m = await cdp.inspectView(`login-${vp.name}`);
    assert.ok(m.overflowX <= 0, `${m.label} overflowX=${m.overflowX}`);
    assert.ok(m.glassCount > 0, `${m.label} missing glass panels`);
    report.uiViews.push(m);
  }

  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
  await cdp.eval(`(() => {
    const pw = document.querySelector('input[type="password"]');
    const user = document.querySelector('input[type="text"], input:not([type="password"]):not([type="checkbox"]):not([type="hidden"])');
    const setVal = (el, val) => {
      Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value').set.call(el, val);
      el.dispatchEvent(new Event('input', { bubbles: true }));
      el.dispatchEvent(new Event('change', { bubbles: true }));
    };
    if (user) setVal(user, ${JSON.stringify(ADMIN_USER)});
    setVal(pw, ${JSON.stringify(ADMIN_PASS)});
    const btn = document.querySelector('button[type="submit"]') || [...document.querySelectorAll('button')].find(b => /登录|Sign/i.test(b.textContent || ''));
    if (btn) btn.click();
  })()`);
  await sleep(2200);

  const loginState = await cdp.eval(`(() => {
    const pw = document.querySelector('input[type="password"]');
    const bodyText = document.body?.innerText || '';
    return {
      hasPasswordInput: Boolean(pw && pw.offsetParent !== null),
      hasSampleFile: bodyText.includes('readme.md') || bodyText.includes('sample.mp4') || bodyText.includes('table.csv'),
    };
  })()`);
  assert.equal(loginState.hasPasswordInput, false, 'login password input still visible after login');
  assert.equal(loginState.hasSampleFile, true, 'post-login file browser did not render sample files');

  for (const vp of viewports) {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.width, height: vp.height, deviceScaleFactor: 1, mobile: vp.mobile });
    await sleep(400);
    const m = await cdp.inspectView(`files-${vp.name}`);
    assert.ok(m.overflowX <= 0, `${m.label} overflowX=${m.overflowX}`);
    assert.ok(m.bodyTextLen > 20, `${m.label} empty body`);
    report.uiViews.push(m);
  }

  report.consoleErrors = cdp.consoleErrors;
  report.pageErrors = cdp.pageErrors;
  report.server5xx = cdp.server5xx;
  assert.equal(cdp.pageErrors.length, 0, `pageErrors: ${cdp.pageErrors.join('; ')}`);
  assert.equal(cdp.consoleErrors.length, 0, `consoleErrors: ${cdp.consoleErrors.join('; ')}`);
  assert.equal(cdp.server5xx.length, 0, `server5xx: ${cdp.server5xx.join('; ')}`);

  mkdirSync(dirname(REPORT_PATH), { recursive: true });
  writeFileSync(REPORT_PATH, JSON.stringify(report, null, 2) + '\n');
  console.log(`Integration tests passed (${report.apiChecks.length} API, ${report.securityChecks.length} auth/sandbox, ${report.uiViews.length} views).`);
} finally {
  if (cdp) try { cdp.close(); } catch {}
  if (chrome) try { chrome.kill('SIGTERM'); } catch {}
  if (server) try { server.kill('SIGTERM'); } catch {}
  await sleep(200);
  try { rmSync(tmpRoot, { recursive: true, force: true }); } catch {}
}
