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
  VIEWPORT_LOCK_CACHE_KEY,
  readViewportLockCache,
  resolveLockedHeight,
  viewportBucketKey,
  writeViewportLockCache,
} from '../src/shared/utils/viewport.ts';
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
