import test from 'node:test';
import assert from 'node:assert/strict';

import { renderMarkdownHtml } from '../src/modules/office/markdown.ts';
import {
  colRef,
  parseDelimitedText,
  parseSpreadsheet,
  serializeDelimitedText,
  serializeSpreadsheet,
} from '../src/shared/utils/spreadsheet.ts';
import { formatShortcut, hasPrimaryMod } from '../src/shared/utils/shortcuts.ts';
import {
  fileExt,
  formatBitrate,
  formatBytes,
  formatClock,
  formatDateTimeMinute,
  formatNullableBytes,
  formatSpeed,
} from '../src/shared/utils/format.ts';
import {
  VIEWPORT_LOCK_CACHE_KEY,
  readViewportLockCache,
  resolveLockedHeight,
  viewportBucketKey,
  writeViewportLockCache,
} from '../src/shared/utils/viewport.ts';
import {
  isAndroidCloseWatcherEnv,
  isIosTouchEnv,
  isTouchMobileEnv,
  usesMobileUnderlayCompositorEnv,
} from '../src/shared/utils/platform.ts';
import { ZH_CN } from '../src/shared/i18n/locales/zh-cn.ts';
import { ZH_TW } from '../src/shared/i18n/locales/zh-tw.ts';
import { EN } from '../src/shared/i18n/locales/en.ts';

test('renderMarkdownHtml renders GFM headings, tables, tasks and code blocks', () => {
  const md = [
    '# Title',
    '',
    '- [x] Done',
    '- [ ] Todo',
    '',
    '| A | B |',
    '| --- | --- |',
    '| 1 | 2 |',
    '',
    '```js',
    'const x = "<safe>";',
    '```',
  ].join('\n');
  const html = renderMarkdownHtml(md);
  assert.match(html, /<h1[^>]*>Title<\/h1>/);
  assert.match(html, /type="checkbox" disabled checked/);
  assert.match(html, /<table/);
  assert.match(html, /&lt;safe&gt;/);
});

test('renderMarkdownHtml neutralizes XSS vectors and unsafe URL schemes', () => {
  const md = [
    '<script>alert(1)</script>',
    '[bad1](javascript:alert(1))',
    '[bad2](vbscript:msgbox(1))',
    '[bad3](data:text/html,<script>alert(1)</script>)',
    '[bad4](//evil.example/payload)',
    '[ok](https://example.com/docs?a=1&b=2)',
  ].join('\n');
  const html = renderMarkdownHtml(md);
  assert.doesNotMatch(html, /<script>/i);
  assert.match(html, /&lt;script&gt;alert\(1\)&lt;\/script&gt;/);
  assert.doesNotMatch(html, /href="javascript:/i);
  assert.doesNotMatch(html, /href="vbscript:/i);
  assert.doesNotMatch(html, /href="data:text\/html/i);
  assert.doesNotMatch(html, /href="\/\/evil\.example/i);
  assert.match(html, /href="https:\/\/example\.com\/docs\?a=1&amp;b=2" target="_blank" rel="noopener noreferrer"/);
});

test('spreadsheet colRef and delimited roundtrip', () => {
  assert.equal(colRef(0), 'A');
  assert.equal(colRef(25), 'Z');
  assert.equal(colRef(26), 'AA');
  assert.equal(colRef(27), 'AB');

  const rows = [
    ['Name', 'Note'],
    ['Alpha', 'hello, "world"\nline2'],
  ];
  const csv = serializeDelimitedText(rows, ',');
  assert.deepEqual(parseDelimitedText('\uFEFF' + csv, ','), rows);
});

test('parseSpreadsheet and serializeSpreadsheet handle CSV and XLSX ZIP output', async () => {
  const csvBytes = new TextEncoder().encode('col1,col2\n10,20\n');
  const tabs = await parseSpreadsheet(csvBytes.buffer, 'csv');
  assert.equal(tabs.length, 1);
  assert.equal(tabs[0].name, 'CSV');
  assert.equal(tabs[0].rows[0][0], 'col1');
  assert.equal(tabs[0].rows[1][1], '20');

  const xlsxBytes = await serializeSpreadsheet([{ name: 'Sheet1', rows: [['K', 'V'], ['a', '1']] }], 'xlsx');
  assert.equal(xlsxBytes[0], 0x50);
  assert.equal(xlsxBytes[1], 0x4b);
  assert.equal(xlsxBytes[2], 0x03);
  assert.equal(xlsxBytes[3], 0x04);

  await assert.rejects(
    () => parseSpreadsheet(new ArrayBuffer(0), 'xls', 'NO_LEGACY_XLS'),
    /NO_LEGACY_XLS/
  );
});

test('shortcuts helpers respect platform and alt modifier', () => {
  assert.equal(formatShortcut('copy', true), '⌘C');
  assert.equal(formatShortcut('copy', false), 'Ctrl+C');
  assert.equal(hasPrimaryMod({ metaKey: true, ctrlKey: false, altKey: false }), true);
  assert.equal(hasPrimaryMod({ metaKey: false, ctrlKey: true, altKey: true }), false);
});

test('i18n locales maintain 100% key and placeholder parity', () => {
  const keysCn = Object.keys(ZH_CN).sort();
  assert.deepEqual(Object.keys(ZH_TW).sort(), keysCn);
  assert.deepEqual(Object.keys(EN).sort(), keysCn);
  const ph = (s) => [...s.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort().join(',');
  for (const k of keysCn) {
    assert.ok(ZH_CN[k].trim().length > 0, `ZH_CN empty: ${k}`);
    assert.ok(ZH_TW[k].trim().length > 0, `ZH_TW empty: ${k}`);
    assert.ok(EN[k].trim().length > 0, `EN empty: ${k}`);
    assert.equal(ph(ZH_TW[k]), ph(ZH_CN[k]), `ZH_TW placeholder mismatch: ${k}`);
    assert.equal(ph(EN[k]), ph(ZH_CN[k]), `EN placeholder mismatch: ${k}`);
  }
});

test('viewportBucketKey and resolveLockedHeight stabilize mobile reopen heights', () => {
  assert.equal(viewportBucketKey(390, 390, 844), '390x390x844');
  assert.equal(viewportBucketKey(844, 844, 390), '844x390x844');

  // Reopen with expanded toolbar (664px svh) keeps 100lvh (844px)
  assert.equal(
    resolveLockedHeight({ innerH: 664, visualH: 664, clientH: 664, lvh: 844, cachedH: null, screenMax: 844 }),
    844
  );
  // Lagging WebView 100lvh (664px) falls back to valid cached height (844px)
  assert.equal(
    resolveLockedHeight({ innerH: 664, visualH: 664, clientH: 664, lvh: 664, cachedH: 844, screenMax: 844 }),
    844
  );
  // Split-screen (< 72% of cached) ignores cached height instead of over-stretching
  assert.equal(
    resolveLockedHeight({ innerH: 480, visualH: 480, clientH: 480, lvh: 480, cachedH: 844, screenMax: 844 }),
    480
  );
  // Bogus oversized cache (> screenMax + 120) is ignored
  assert.equal(
    resolveLockedHeight({ innerH: 797, visualH: 797, clientH: 797, lvh: 797, cachedH: 1400, screenMax: 844 }),
    797
  );
  // Zero / non-finite dimensions return 0 safely
  assert.equal(
    resolveLockedHeight({ innerH: 0, visualH: Number.NaN, clientH: 0, lvh: 0, cachedH: 844, screenMax: 844 }),
    0
  );
});

test('viewport lock cache reads, bounds entries and handles broken storage', () => {
  const store = new Map();
  const storage = {
    getItem: (k) => store.get(k) ?? null,
    setItem: (k, v) => store.set(k, v),
  };
  for (let i = 1; i <= 8; i++) {
    writeViewportLockCache(storage, `390x${i}`, 800 + i);
  }
  const saved = JSON.parse(store.get(VIEWPORT_LOCK_CACHE_KEY));
  assert.equal(Object.keys(saved).length, 6);
  assert.equal(readViewportLockCache(storage, '390x1'), null);
  assert.equal(readViewportLockCache(storage, '390x2'), null);
  assert.equal(readViewportLockCache(storage, '390x8'), 808);

  const broken = {
    getItem: () => '{bad-json',
    setItem: () => { throw new Error('quota'); },
  };
  assert.equal(readViewportLockCache(broken, '390x8'), null);
  assert.doesNotThrow(() => writeViewportLockCache(broken, '390x8', 844));
});

test('shared format helpers handle bytes, speeds, clocks, bitrates, timestamps and extensions', () => {
  assert.equal(formatBytes(0), '0 B');
  assert.equal(formatBytes(-10), '0 B');
  assert.equal(formatBytes(512.4), '512 B');
  assert.equal(formatBytes(2048), '2 KB');
  assert.equal(formatBytes(5 * 1024 * 1024), '5.0 MB');
  assert.equal(formatBytes(2.5 * 1024 * 1024 * 1024), '2.50 GB');
  assert.equal(formatBytes(1.25 * 1099511627776), '1.25 TB');
  assert.equal(formatNullableBytes(null), '—');
  assert.equal(formatNullableBytes(-1), '—');
  assert.equal(formatNullableBytes(0), '0 B');
  assert.equal(formatSpeed(0), '0 B/s');
  assert.equal(formatSpeed(1024), '1 KB/s');
  assert.equal(formatClock(0), '00:00');
  assert.equal(formatClock(65), '01:05');
  assert.equal(formatClock(3661), '1:01:01');
  assert.equal(formatBitrate(0), '');
  assert.equal(formatBitrate(0, '—'), '—');
  assert.equal(formatBitrate(250_000), '250 kbps');
  assert.equal(formatBitrate(1_500_000), '1.50 Mbps');
  assert.equal(formatDateTimeMinute(null, 'never'), 'never');
  assert.match(formatDateTimeMinute(1700000000), /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/);
  assert.equal(formatDateTimeMinute(1700000000), formatDateTimeMinute(1700000000000));
  assert.equal(fileExt('movie.MKV'), 'mkv');
  assert.equal(fileExt('archive.tar.gz'), 'gz');
  assert.equal(fileExt('README'), '');
  assert.equal(fileExt('trailing.'), '');
});

test('platform helpers cover Android, HarmonyOS NEXT, desktop-site mode and desktop PCs', () => {
  const cases = [
    {
      name: 'Android Chrome 136',
      env: {
        userAgent: 'Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Mobile Safari/537.36',
        uaDataPlatform: 'Android',
        maxTouchPoints: 5,
        coarsePointer: true,
        anyCoarsePointer: true,
        hasCloseWatcher: true,
      },
      ios: false, mobile: true, cw: true, underlay: true,
    },
    {
      name: 'Legacy Android Chrome 120',
      env: {
        userAgent: 'Mozilla/5.0 (Linux; Android 13; Pixel 7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Mobile Safari/537.36',
        uaDataPlatform: 'Android',
        maxTouchPoints: 5,
        coarsePointer: true,
        anyCoarsePointer: true,
        hasCloseWatcher: false,
      },
      ios: false, mobile: true, cw: false, underlay: true,
    },
    {
      name: 'Android Tablet desktop-site mode (touch)',
      env: {
        userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36',
        uaDataPlatform: 'Linux',
        maxTouchPoints: 5,
        coarsePointer: true,
        anyCoarsePointer: true,
        hasCloseWatcher: true,
      },
      ios: false, mobile: true, cw: true, underlay: true,
    },
    {
      name: 'Android Tablet desktop-site mode (Bluetooth mouse)',
      env: {
        userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36',
        uaDataPlatform: 'Linux',
        maxTouchPoints: 5,
        coarsePointer: false,
        anyCoarsePointer: true,
        hasCloseWatcher: true,
      },
      ios: false, mobile: false, cw: false, underlay: true,
    },
    {
      name: 'HarmonyOS 4.x HuaweiBrowser',
      env: {
        userAgent: 'Mozilla/5.0 (Linux; Android 12; HarmonyOS; ALN-AL00) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/114.0.0.0 HuaweiBrowser/15.0.4.312 Mobile Safari/537.36',
        uaDataPlatform: '',
        maxTouchPoints: 5,
        coarsePointer: true,
        anyCoarsePointer: true,
        hasCloseWatcher: true,
      },
      ios: false, mobile: true, cw: true, underlay: true,
    },
    {
      name: 'HarmonyOS NEXT OpenHarmony 6.0 Phone',
      env: {
        userAgent: 'Mozilla/5.0 (Phone; OpenHarmony 6.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/132.0.0.0 Safari/537.36 ArkWeb/6.0.0.130 Mobile',
        uaDataPlatform: '',
        maxTouchPoints: 5,
        coarsePointer: true,
        anyCoarsePointer: true,
        hasCloseWatcher: true,
      },
      ios: false, mobile: true, cw: true, underlay: true,
    },
    {
      name: 'HarmonyOS NEXT OpenHarmony 6.0 Tablet',
      env: {
        userAgent: 'Mozilla/5.0 (Tablet; OpenHarmony 6.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/132.0.0.0 Safari/537.36 ArkWeb/6.0.0.130',
        uaDataPlatform: '',
        maxTouchPoints: 5,
        coarsePointer: true,
        anyCoarsePointer: true,
        hasCloseWatcher: true,
      },
      ios: false, mobile: true, cw: true, underlay: true,
    },
    {
      name: 'HarmonyOS NEXT OpenHarmony 5.0 older ArkWeb',
      env: {
        userAgent: 'Mozilla/5.0 (Phone; OpenHarmony 5.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/114.0.0.0 Safari/537.36 ArkWeb/4.1.6.1 Mobile',
        uaDataPlatform: '',
        maxTouchPoints: 5,
        coarsePointer: true,
        anyCoarsePointer: true,
        hasCloseWatcher: false,
      },
      ios: false, mobile: true, cw: false, underlay: true,
    },
    {
      name: 'HarmonyOS NEXT OpenHarmony 6.0 PC',
      env: {
        userAgent: 'Mozilla/5.0 (PC; OpenHarmony 6.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/132.0.0.0 Safari/537.36 ArkWeb/6.0.0.130',
        uaDataPlatform: '',
        maxTouchPoints: 0,
        coarsePointer: false,
        anyCoarsePointer: false,
        hasCloseWatcher: true,
      },
      ios: false, mobile: false, cw: false, underlay: true,
    },
    {
      name: 'iPhone Safari',
      env: {
        userAgent: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_2 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Mobile/15E148 Safari/604.1',
        uaDataPlatform: '',
        maxTouchPoints: 5,
        coarsePointer: true,
        anyCoarsePointer: true,
        hasCloseWatcher: false,
      },
      ios: true, mobile: true, cw: false, underlay: false,
    },
    {
      name: 'iPadOS desktop-class Safari',
      env: {
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15',
        uaDataPlatform: '',
        maxTouchPoints: 5,
        coarsePointer: true,
        anyCoarsePointer: true,
        hasCloseWatcher: false,
      },
      ios: true, mobile: true, cw: false, underlay: false,
    },
    {
      name: 'Windows 2-in-1 touchscreen laptop',
      env: {
        userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36',
        uaDataPlatform: 'Windows',
        maxTouchPoints: 10,
        coarsePointer: false,
        anyCoarsePointer: true,
        hasCloseWatcher: true,
      },
      ios: false, mobile: false, cw: false, underlay: false,
    },
    {
      name: 'Linux Desktop PC',
      env: {
        userAgent: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36',
        uaDataPlatform: 'Linux',
        maxTouchPoints: 0,
        coarsePointer: false,
        anyCoarsePointer: false,
        hasCloseWatcher: true,
      },
      ios: false, mobile: false, cw: false, underlay: false,
    },
    {
      name: 'macOS Desktop',
      env: {
        userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36',
        uaDataPlatform: 'macOS',
        maxTouchPoints: 0,
        coarsePointer: false,
        anyCoarsePointer: false,
        hasCloseWatcher: true,
      },
      ios: false, mobile: false, cw: false, underlay: false,
    },
    {
      name: 'ChromeOS touch device',
      env: {
        userAgent: 'Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36',
        uaDataPlatform: 'Chrome OS',
        maxTouchPoints: 5,
        coarsePointer: false,
        anyCoarsePointer: true,
        hasCloseWatcher: true,
      },
      ios: false, mobile: false, cw: false, underlay: false,
    },
  ];
  for (const c of cases) {
    assert.equal(isIosTouchEnv(c.env), c.ios, `${c.name}: ios`);
    assert.equal(isTouchMobileEnv(c.env), c.mobile, `${c.name}: mobile`);
    assert.equal(isAndroidCloseWatcherEnv(c.env), c.cw, `${c.name}: closeWatcher`);
    assert.equal(usesMobileUnderlayCompositorEnv(c.env), c.underlay, `${c.name}: underlay`);
  }
});

test('renderMarkdownHtml handles empty ATX headings and long whitespace linearly', () => {
  const md = ['# ', '##   ', '### ###', '# ' + ' '.repeat(2000) + 'x', 'Paragraph after'].join('\n');
  const t0 = Date.now();
  const html = renderMarkdownHtml(md);
  assert.ok(Date.now() - t0 < 500, 'markdown heading parsing took too long');
  assert.match(html, /<h1[^>]*><\/h1>/);
  assert.match(html, /<h2[^>]*><\/h2>/);
  assert.match(html, /<h3[^>]*><\/h3>/);
  assert.match(html, /<p[^>]*>Paragraph after<\/p>/);
});

test('parseSpreadsheet CSV roundtrip preserves narrow column count and XLSX strips XML control chars', async () => {
  const csvBytes = new TextEncoder().encode('a,b\n1,2\n');
  const tabs = await parseSpreadsheet(csvBytes.buffer, 'csv');
  const outBytes = await serializeSpreadsheet(tabs, 'csv');
  const outText = new TextDecoder().decode(outBytes).replace(/^\uFEFF/, '');
  assert.equal(outText.trim(), 'a,b\r\n1,2');

  const dirtyTabs = [
    { name: "'Sheet1'", rows: [['ok\x00\x08bad', ' 123 ']] },
    { name: 'sheet1', rows: [['dup']] },
  ];
  const xlsxBuf = await serializeSpreadsheet(dirtyTabs, 'xlsx');
  assert.ok(xlsxBuf.byteLength > 0);
  const { default: JSZip } = await import('jszip');
  const zip = await JSZip.loadAsync(xlsxBuf);
  const wbXml = await zip.file('xl/workbook.xml').async('string');
  assert.match(wbXml, /name="Sheet1"/);
  assert.match(wbXml, /name="sheet1_1"/);
  const sheetXml = await zip.file('xl/worksheets/sheet1.xml').async('string');
  assert.ok(sheetXml.includes('okbad'), 'control chars should be stripped');
  assert.ok(!sheetXml.includes('\x00') && !sheetXml.includes('\x08'), 'no XML control chars allowed');
  assert.match(sheetXml, /t="inlineStr"><is><t xml:space="preserve"> 123 <\/t>/);
});
