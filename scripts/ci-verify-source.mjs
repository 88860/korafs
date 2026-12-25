import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { extname, join, relative, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const ROOT = resolve(process.cwd());
const EXPECTED_VERSION = '1.0.0';
const EXPECTED_INIT_SQL_SHA256 = '68539cb17bb91a867e5ed6ec040d935e0fe750de9e2becefdabc98e4b1470abc';
const WORKSPACE_CRATES = [
  'korafs-core',
  'korafs-auth',
  'korafs-fs',
  'korafs-media',
  'korafs-office',
  'korafs-downloader',
  'korafs-server',
];

const TEXT_EXTS = new Set([
  '.rs', '.ts', '.svelte', '.mjs', '.js', '.css', '.html',
  '.yaml', '.yml', '.toml', '.json', '.md', '.sh', '.sql',
]);
const SKIP_DIRS = new Set(['.git', 'node_modules', 'target', 'dist']);

const errors = [];
const checks = [];

function record(name, ok, detail = '') {
  checks.push({ name, ok, detail });
  const prefix = ok ? 'PASS' : 'FAIL';
  console.log(`[${prefix}] ${name}${detail ? ` — ${detail}` : ''}`);
  if (!ok) errors.push(`${name}: ${detail}`);
}

function walkFiles(dir, out = []) {
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    if (SKIP_DIRS.has(entry.name)) continue;
    const full = join(dir, entry.name);
    if (entry.isDirectory()) walkFiles(full, out);
    else if (entry.isFile()) out.push(full);
  }
  return out;
}

const allFiles = walkFiles(ROOT);
const textFiles = allFiles.filter((f) => TEXT_EXTS.has(extname(f)));

// 1. UTF-8, LF line endings, and merge-conflict markers
{
  const bad = [];
  const decoder = new TextDecoder('utf-8', { fatal: true });
  for (const f of textFiles) {
    const rel = relative(ROOT, f);
    const buf = readFileSync(f);
    let txt;
    try {
      txt = decoder.decode(buf);
    } catch {
      bad.push(`${rel}: invalid UTF-8`);
      continue;
    }
    if (txt.includes('\r')) bad.push(`${rel}: contains CR/CRLF`);
    const lines = txt.split('\n');
    for (let i = 0; i < lines.length; i++) {
      const l = lines[i];
      if (l.startsWith('<<<<<<< ') || l.startsWith('>>>>>>> ') || (l === '=======' && extname(f) !== '.md')) {
        bad.push(`${rel}:${i + 1}: merge conflict marker`);
      }
    }
  }
  record('File encoding & line endings', bad.length === 0, bad.length ? bad.slice(0, 10).join('; ') : `${textFiles.length} files`);
}

// 2. Shell syntax checks
{
  const bad = [];
  for (const [cmd, script] of [
    ['bash', 'deploy/install.sh'],
    ['sh', 'deploy/korafs-prepare.sh'],
  ]) {
    try {
      execFileSync(cmd, ['-n', join(ROOT, script)], { stdio: 'pipe' });
    } catch (err) {
      bad.push(`${script}: ${err.message}`);
    }
  }
  record('Shell scripts', bad.length === 0, bad.join('; ') || 'install.sh, korafs-prepare.sh');
}

// 3. Single-source version parity
{
  const bad = [];
  const cargoToml = readFileSync(join(ROOT, 'Cargo.toml'), 'utf8');
  const wsMatch = cargoToml.match(/\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"/m);
  const wsVer = wsMatch?.[1] ?? null;
  if (wsVer !== EXPECTED_VERSION) bad.push(`Cargo.toml workspace.package.version=${wsVer}`);

  const cargoLock = readFileSync(join(ROOT, 'Cargo.lock'), 'utf8');
  for (const crate of WORKSPACE_CRATES) {
    const re = new RegExp(`\\[\\[package\\]\\]\\nname = "${crate}"\\nversion = "([^"]+)"`);
    const m = cargoLock.match(re);
    if (m?.[1] !== EXPECTED_VERSION) bad.push(`Cargo.lock ${crate}=${m?.[1] ?? 'missing'}`);
  }

  const pkgJson = JSON.parse(readFileSync(join(ROOT, 'web/package.json'), 'utf8'));
  if (pkgJson.version !== EXPECTED_VERSION) bad.push(`web/package.json=${pkgJson.version}`);

  const pkgLock = JSON.parse(readFileSync(join(ROOT, 'web/package-lock.json'), 'utf8'));
  if (pkgLock.version !== EXPECTED_VERSION) bad.push(`web/package-lock.json root=${pkgLock.version}`);
  if (pkgLock.packages?.['']?.version !== EXPECTED_VERSION) {
    bad.push(`web/package-lock.json packages[""]=${pkgLock.packages?.['']?.version}`);
  }

  record('Workspace version', bad.length === 0, bad.join('; ') || EXPECTED_VERSION);
}

// 4. Baseline SQLite schema SHA-256 (ARC-02)
{
  const sqlBytes = readFileSync(join(ROOT, 'crates/korafs-core/migrations/0001_init.sql'));
  const sha = createHash('sha256').update(sqlBytes).digest('hex');
  record('Migration 0001_init.sql', sha === EXPECTED_INIT_SQL_SHA256, sha);
}

// 5. Crate DAG (ARC-01) and State<AppState> handler coupling ban
{
  const bad = [];
  const forbiddenEdges = {
    'korafs-core': ['korafs-auth', 'korafs-fs', 'korafs-media', 'korafs-office', 'korafs-downloader', 'korafs-server'],
    'korafs-auth': ['korafs-fs', 'korafs-media', 'korafs-office', 'korafs-downloader', 'korafs-server'],
    'korafs-fs': ['korafs-media', 'korafs-office', 'korafs-downloader', 'korafs-server'],
    'korafs-media': ['korafs-fs', 'korafs-office', 'korafs-downloader', 'korafs-server'],
    'korafs-office': ['korafs-fs', 'korafs-media', 'korafs-downloader', 'korafs-server'],
    'korafs-downloader': ['korafs-fs', 'korafs-media', 'korafs-office', 'korafs-server'],
  };
  for (const [crate, banned] of Object.entries(forbiddenEdges)) {
    const toml = readFileSync(join(ROOT, 'crates', crate, 'Cargo.toml'), 'utf8');
    const depsBlock = toml.match(/\[dependencies\]([\s\S]*?)(?:\n\[|$)/)?.[1] ?? '';
    for (const target of banned) {
      if (new RegExp(`^${target}\\s*=`, 'm').test(depsBlock)) {
        bad.push(`${crate} -> ${target}`);
      }
    }
  }
  const rsFiles = textFiles.filter((f) => f.endsWith('.rs'));
  for (const f of rsFiles) {
    const rel = relative(ROOT, f);
    if (rel === 'crates/korafs-server/src/state.rs') continue;
    const txt = readFileSync(f, 'utf8');
    if (txt.includes('State<AppState>')) bad.push(`${rel}: contains State<AppState>`);
  }
  record('Crate dependencies & state extractors', bad.length === 0, bad.join('; ') || 'ok');
}

// 6. Rust & Svelte source checks (dead_code, todo!, unimplemented!, Svelte 4 legacy syntax)
{
  const bad = [];
  const rsFiles = textFiles.filter((f) => f.endsWith('.rs'));
  for (const f of rsFiles) {
    const rel = relative(ROOT, f);
    const lines = readFileSync(f, 'utf8').split('\n');
    for (let i = 0; i < lines.length; i++) {
      const l = lines[i];
      if (l.includes('#[allow(dead_code)]')) bad.push(`${rel}:${i + 1}: #[allow(dead_code)]`);
      if (/\btodo!\(/.test(l)) bad.push(`${rel}:${i + 1}: todo!()`);
      if (/\bunimplemented!\(/.test(l)) bad.push(`${rel}:${i + 1}: unimplemented!()`);
    }
  }
  const svelteFiles = textFiles.filter((f) => f.endsWith('.svelte'));
  for (const f of svelteFiles) {
    const rel = relative(ROOT, f);
    const txt = readFileSync(f, 'utf8');
    const scriptMatches = [...txt.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)];
    const script = scriptMatches.map((m) => m[1]).join('\n');
    if (/\bexport\s+let\s+/.test(script)) bad.push(`${rel}: legacy export let`);
    if (script.includes('createEventDispatcher')) bad.push(`${rel}: legacy createEventDispatcher`);
    if (/^\s*\$:/m.test(script)) bad.push(`${rel}: legacy $: reactive statement`);
    if (/<slot[\s>]/.test(txt)) bad.push(`${rel}: legacy <slot>`);
  }
  record('Rust & Svelte source checks', bad.length === 0, bad.slice(0, 10).join('; ') || `${rsFiles.length} .rs, ${svelteFiles.length} .svelte`);
}

// 7. 3-locale i18n key & {placeholder} parity
{
  const zhCnMod = await import(pathToFileURL(join(ROOT, 'web/src/shared/i18n/locales/zh-cn.ts')).href);
  const zhTwMod = await import(pathToFileURL(join(ROOT, 'web/src/shared/i18n/locales/zh-tw.ts')).href);
  const enMod = await import(pathToFileURL(join(ROOT, 'web/src/shared/i18n/locales/en.ts')).href);
  const dicts = { ZH_CN: zhCnMod.ZH_CN, ZH_TW: zhTwMod.ZH_TW, EN: enMod.EN };
  const baseKeys = Object.keys(dicts.ZH_CN).sort();
  const bad = [];
  const placeholders = (s) => [...String(s).matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort().join(',');

  for (const [name, dict] of Object.entries(dicts)) {
    const keys = Object.keys(dict).sort();
    const missing = baseKeys.filter((k) => !(k in dict));
    const extra = keys.filter((k) => !(k in dicts.ZH_CN));
    if (missing.length) bad.push(`${name} missing: ${missing.slice(0, 5).join(',')}`);
    if (extra.length) bad.push(`${name} extra: ${extra.slice(0, 5).join(',')}`);
    for (const k of baseKeys) {
      if (!(k in dict)) continue;
      if (!String(dict[k]).trim()) bad.push(`${name}[${k}] empty`);
      if (placeholders(dict[k]) !== placeholders(dicts.ZH_CN[k])) {
        bad.push(`${name}[${k}] placeholder mismatch`);
      }
    }
  }
  record('Locale dictionaries', bad.length === 0, bad.slice(0, 10).join('; ') || `${baseKeys.length} keys × 3 locales`);
}

// 8. Safari glassmorphism rule (-webkit-backdrop-filter before backdrop-filter)
{
  const bad = [];
  const styleSources = textFiles.filter((f) => f.endsWith('.css') || f.endsWith('.svelte'));
  const checkCss = (rel, css) => {
    const stripped = css.replace(/\/\*[\s\S]*?\*\//g, '');
    const blocks = [...stripped.matchAll(/\{([^{}]+)\}/g)];
    for (const m of blocks) {
      const body = m[1];
      if (!/(^|[\s;])backdrop-filter\s*:/i.test(body)) continue;
      const bfIdx = body.search(/(?:^|[\s;])backdrop-filter\s*:/i);
      const wbfIdx = body.search(/-webkit-backdrop-filter\s*:/i);
      if (wbfIdx === -1 || wbfIdx > bfIdx) {
        bad.push(`${rel}: backdrop-filter missing preceding -webkit-backdrop-filter`);
      }
    }
  };
  for (const f of styleSources) {
    const rel = relative(ROOT, f);
    const txt = readFileSync(f, 'utf8');
    if (f.endsWith('.css')) {
      checkCss(rel, txt);
    } else {
      for (const sm of txt.matchAll(/<style[^>]*>([\s\S]*?)<\/style>/g)) {
        checkCss(rel, sm[1]);
      }
    }
  }
  record('CSS backdrop-filter order', bad.length === 0, bad.slice(0, 10).join('; ') || `${styleSources.length} style files`);
}

// 9. Repository content checks
{
  const bad = [];
  const hostAliasRe = new RegExp(`\\b${String.fromCharCode(110, 108, 100)}\\b`, 'i');
  const needles = [
    ['env-domain', String.fromCharCode(50, 55, 48, 46, 99, 99, 46, 99, 100)],
    ['env-pass', String.fromCharCode(76, 105, 89, 118, 48, 49, 48, 50, 48, 51)],
    ['gh-classic-token', String.fromCharCode(103, 104, 112, 95)],
    ['gh-fine-token', String.fromCharCode(103, 105, 116, 104, 117, 98, 95, 112, 97, 116, 95)],
  ];
  const bannedPhrases = [
    '\u5168\u9762\u5de5\u7a0b',
    '\u521d\u59cb\u6b63\u5f0f\u7248',
    '\u4ea7\u54c1\u51bb\u7ed3',
    '\u51bb\u7ed3\u7ea2\u7ebf',
    '\u4ea4\u4ed8\u95e8\u7981',
    '\u552f\u4e00\u5408\u6cd5',
    '\u5f71\u9662\u7ea7',
    '\u4f01\u4e1a\u7ea7',
    '\u96f6\u8b66\u544a',
    '\u96f6\u9519\u8bef',
    '\u96f6\u62a5\u9519',
  ];
  const bannedCaseInsensitive = [
    String.fromCharCode(122, 101, 114, 111, 32, 119, 97, 114, 110, 105, 110, 103, 115),
    String.fromCharCode(122, 101, 114, 111, 32, 101, 114, 114, 111, 114, 115),
  ];
  for (const f of textFiles) {
    const rel = relative(ROOT, f);
    const txt = readFileSync(f, 'utf8');
    const lower = txt.toLowerCase();
    if (hostAliasRe.test(txt)) bad.push(`${rel}: matched private host alias`);
    for (const [label, needle] of needles) {
      if (txt.includes(needle)) bad.push(`${rel}: matched ${label}`);
    }
    for (const phrase of bannedPhrases) {
      if (txt.includes(phrase)) bad.push(`${rel}: matched disallowed phrase`);
    }
    for (const phrase of bannedCaseInsensitive) {
      if (lower.includes(phrase)) bad.push(`${rel}: matched disallowed phrase`);
    }
  }
  record('Repository content check', bad.length === 0, bad.join('; ') || `${textFiles.length} files`);
}

// 10. Required distribution assets exist
{
  const required = ['LICENSE', 'README.md', 'README_EN.md', 'ARCHITECTURE.md', 'BOUNDARIES.md', 'config.example.yaml', 'deploy/install.sh', 'deploy/korafs-prepare.sh', 'deploy/korafs.service', 'deploy/nginx.conf'];
  const missing = required.filter((p) => {
    try { return !statSync(join(ROOT, p)).isFile(); } catch { return true; }
  });
  record('Distribution files', missing.length === 0, missing.join(', ') || `${required.length} files`);
}

console.log(`\n${checks.filter((c) => c.ok).length}/${checks.length} checks passed.`);
if (errors.length > 0) {
  console.error('\nFailed checks:\n' + errors.map((e) => ` - ${e}`).join('\n'));
  process.exit(1);
}
