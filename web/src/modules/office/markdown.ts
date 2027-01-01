// Pure GFM Markdown-to-HTML renderer with safe URL sanitization.

function escapeHtml(raw: string): string {
  return raw
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function escapeAttr(raw: string): string {
  return escapeHtml(raw).replace(/'/g, '&#39;');
}

function sanitizeMdUrl(raw: string, allowDataImg = false): string {
  const cleaned = raw.replace(/[\u0000-\u001f\u007f]/g, '').trim();
  if (!cleaned) return '#';
  const lower = cleaned.toLowerCase();
  // 禁止协议相对 URL (//host 或 /\host)，避免绕过外链/同源判断
  if (lower.startsWith('//') || lower.startsWith('/\\')) return '#';
  const allowed =
    lower.startsWith('https://') ||
    lower.startsWith('http://') ||
    lower.startsWith('mailto:') ||
    lower.startsWith('/') ||
    lower.startsWith('./') ||
    lower.startsWith('../') ||
    lower.startsWith('#') ||
    (allowDataImg && /^data:image\/(png|jpe?g|gif|webp);base64,[a-z0-9+/=\s]+$/i.test(lower));
  if (!allowed) return '#';
  return escapeAttr(cleaned);
}

/** 解析平衡的 [...] 括号区间，返回闭合下标或 -1 */
function findClosingBracket(s: string, openIdx: number): number {
  let depth = 0;
  for (let i = openIdx; i < s.length; i++) {
    if (s[i] === '\\' && i + 1 < s.length) {
      i++;
      continue;
    }
    if (s[i] === '[') depth++;
    else if (s[i] === ']') {
      depth--;
      if (depth === 0) return i;
    }
  }
  return -1;
}

/** 解析 Markdown 链接目标 (...)，剥离可选引号标题，返回 { url, endIdx } 或 null */
function parseLinkDest(s: string, openParenIdx: number): { url: string; endIdx: number } | null {
  if (s[openParenIdx] !== '(') return null;
  let depth = 1;
  let i = openParenIdx + 1;
  while (i < s.length && depth > 0) {
    if (s[i] === '\\' && i + 1 < s.length) {
      i += 2;
      continue;
    }
    if (s[i] === '(') depth++;
    else if (s[i] === ')') depth--;
    if (depth === 0) break;
    i++;
  }
  if (depth !== 0) return null;
  const inside = s.slice(openParenIdx + 1, i).trim();
  if (!inside) return null;
  // 兼容 <url> 与 url "title"
  let url = inside;
  if (url.startsWith('<')) {
    const gt = url.indexOf('>');
    if (gt > 1) url = url.slice(1, gt);
  } else {
    const spaceIdx = url.search(/\s/);
    if (spaceIdx > 0) url = url.slice(0, spaceIdx);
  }
  return { url, endIdx: i };
}

/** 单遍词法扫描渲染 Markdown 行内语法：永不对已输出的 HTML 标签二次跑正则，杜绝属性注入与 URL 下划线破坏 */
function renderMdInline(raw: string, depth = 0): string {
  if (depth > 8) return escapeHtml(raw);
  let out = '';
  let i = 0;
  const len = raw.length;

  while (i < len) {
    const ch = raw[i];

    // 1. 反斜杠转义
    if (ch === '\\' && i + 1 < len && /[\\`*_{}[\]()#+\-.!~|<>]/.test(raw[i + 1])) {
      out += escapeHtml(raw[i + 1]);
      i += 2;
      continue;
    }

    // 2. 行内代码 `code`（支持多反引号定界）
    if (ch === '`') {
      let ticks = 1;
      while (i + ticks < len && raw[i + ticks] === '`') ticks++;
      const delim = '`'.repeat(ticks);
      const close = raw.indexOf(delim, i + ticks);
      if (close > i + ticks) {
        const code = raw.slice(i + ticks, close);
        out += `<code class="rounded-md bg-black/8 px-1.5 py-0.5 font-mono text-[0.85em] dark:bg-white/12">${escapeHtml(code)}</code>`;
        i = close + ticks;
        continue;
      }
    }

    // 3. 图片 ![alt](url)
    if (ch === '!' && raw[i + 1] === '[') {
      const closeBracket = findClosingBracket(raw, i + 1);
      if (closeBracket > i + 1 && raw[closeBracket + 1] === '(') {
        const dest = parseLinkDest(raw, closeBracket + 1);
        if (dest) {
          const alt = raw.slice(i + 2, closeBracket);
          out += `<img src="${sanitizeMdUrl(dest.url, true)}" alt="${escapeAttr(alt)}" loading="lazy" class="my-2 max-h-96 max-w-full rounded-xl object-contain" />`;
          i = dest.endIdx + 1;
          continue;
        }
      }
    }

    // 4. 链接 [label](url)
    if (ch === '[') {
      const closeBracket = findClosingBracket(raw, i);
      if (closeBracket > i + 1 && raw[closeBracket + 1] === '(') {
        const dest = parseLinkDest(raw, closeBracket + 1);
        if (dest) {
          const label = raw.slice(i + 1, closeBracket);
          const safe = sanitizeMdUrl(dest.url, false);
          const extAttr = /^https?:\/\//i.test(safe) ? ' target="_blank" rel="noopener noreferrer"' : '';
          out += `<a href="${safe}"${extAttr} class="text-[var(--accent)] underline decoration-[var(--accent-40)] underline-offset-2 hover:decoration-[var(--accent)]">${renderMdInline(label, depth + 1)}</a>`;
          i = dest.endIdx + 1;
          continue;
        }
      }
    }

    // 5. 删除线 ~~text~~
    if (ch === '~' && raw[i + 1] === '~') {
      const close = raw.indexOf('~~', i + 2);
      if (close > i + 2) {
        out += `<del class="opacity-65">${renderMdInline(raw.slice(i + 2, close), depth + 1)}</del>`;
        i = close + 2;
        continue;
      }
    }

    // 6. 粗斜体 ***text***
    if (ch === '*' && raw[i + 1] === '*' && raw[i + 2] === '*') {
      const close = raw.indexOf('***', i + 3);
      if (close > i + 3) {
        out += `<strong><em>${renderMdInline(raw.slice(i + 3, close), depth + 1)}</em></strong>`;
        i = close + 3;
        continue;
      }
    }

    // 7. 粗体 **text** 或 __text__
    if ((ch === '*' && raw[i + 1] === '*') || (ch === '_' && raw[i + 1] === '_')) {
      const prevChar = i > 0 ? raw[i - 1] : '';
      const validOpen = ch === '*' || !/\w/.test(prevChar);
      if (validOpen) {
        const marker = ch + ch;
        const close = raw.indexOf(marker, i + 2);
        const nextChar = close >= 0 && close + 2 < len ? raw[close + 2] : '';
        if (close > i + 2 && (ch === '*' || !/\w/.test(nextChar))) {
          out += `<strong>${renderMdInline(raw.slice(i + 2, close), depth + 1)}</strong>`;
          i = close + 2;
          continue;
        }
      }
    }

    // 8. 斜体 *text* 或 _text_
    if (ch === '*' || ch === '_') {
      const prevChar = i > 0 ? raw[i - 1] : '';
      const validOpen = ch === '*' || !/\w/.test(prevChar);
      if (validOpen) {
        let close = raw.indexOf(ch, i + 1);
        while (close > i + 1 && ch === '*' && raw[close + 1] === '*') {
          close = raw.indexOf(ch, close + 2);
        }
        const nextChar = close >= 0 && close + 1 < len ? raw[close + 1] : '';
        if (close > i + 1 && (ch === '*' || !/\w/.test(nextChar))) {
          out += `<em>${renderMdInline(raw.slice(i + 1, close), depth + 1)}</em>`;
          i = close + 1;
          continue;
        }
      }
    }

    out += escapeHtml(ch);
    i++;
  }

  return out;
}

function splitTableRow(line: string): string[] {
  let s = line.trim();
  if (s.startsWith('|')) s = s.slice(1);
  if (s.endsWith('|')) s = s.slice(0, -1);
  return s.split('|').map((c) => c.trim());
}

function isTableSepLine(line: string): boolean {
  const trimmed = line.trim();
  if (!trimmed.includes('|') || !trimmed.includes('-')) return false;
  const cells = splitTableRow(trimmed);
  return cells.length > 0 && cells.every((c) => /^:?-{3,}:?$/.test(c));
}

export function renderMarkdownHtml(md: string): string {
  const lines = md.replace(/\r\n?/g, '\n').split('\n');
  const html: string[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();

    if (!trimmed) {
      i++;
      continue;
    }

    // Fenced code block (``` or ~~~)
    const fenceMatch = trimmed.match(/^(`{3,}|~{3,})(.*)$/);
    if (fenceMatch) {
      const fenceChar = fenceMatch[1][0];
      const fenceLen = fenceMatch[1].length;
      const lang = fenceMatch[2].trim();
      const codeLines: string[] = [];
      i++;
      while (i < lines.length) {
        const closeTrim = lines[i].trim();
        if (closeTrim.startsWith(fenceChar.repeat(fenceLen)) && closeTrim.replaceAll(fenceChar, '').trim() === '') {
          i++;
          break;
        }
        codeLines.push(lines[i]);
        i++;
      }
      const langBadge = lang
        ? `<div class="border-b border-white/10 px-3.5 py-1.5 font-mono text-[10px] uppercase tracking-wider opacity-60">${escapeHtml(lang)}</div>`
        : '';
      html.push(
        `<div class="my-3 overflow-hidden rounded-2xl border border-black/10 bg-black/[0.06] dark:border-white/10 dark:bg-black/30">${langBadge}<pre class="overflow-x-auto p-3.5 font-mono text-xs leading-relaxed"><code>${escapeHtml(codeLines.join('\n'))}</code></pre></div>`
      );
      continue;
    }

    // Horizontal rule
    if (/^([-*_])(?:\s*\1){2,}$/.test(trimmed)) {
      html.push('<hr class="my-4 border-0 border-t border-black/12 dark:border-white/15" />');
      i++;
      continue;
    }

    // ATX Headings (# to ######) — linear scan avoids backtracking and handles empty headings ("# ")
    const hPrefix = line.match(/^(#{1,6})(?:[ \t]+(.*))?$/);
    if (hPrefix) {
      const lvl = hPrefix[1].length;
      let hText = (hPrefix[2] ?? '').trimEnd();
      if (hText.endsWith('#')) {
        let end = hText.length;
        while (end > 0 && hText[end - 1] === '#') end--;
        if (end === 0 || hText[end - 1] === ' ' || hText[end - 1] === '\t') {
          hText = hText.slice(0, end).trimEnd();
        }
      }
      const clsMap: Record<number, string> = {
        1: 'mt-6 mb-3 border-b border-black/10 pb-2 text-2xl font-bold dark:border-white/12',
        2: 'mt-5 mb-2.5 border-b border-black/8 pb-1.5 text-xl font-semibold dark:border-white/10',
        3: 'mt-4 mb-2 text-lg font-semibold',
        4: 'mt-3.5 mb-1.5 text-base font-semibold',
        5: 'mt-3 mb-1 text-sm font-semibold opacity-90',
        6: 'mt-2.5 mb-1 text-xs font-semibold uppercase tracking-wide opacity-75',
      };
      html.push(`<h${lvl} class="${clsMap[lvl]}">${renderMdInline(hText)}</h${lvl}>`);
      i++;
      continue;
    }

    // GFM Table
    if (line.includes('|') && i + 1 < lines.length && isTableSepLine(lines[i + 1])) {
      const headers = splitTableRow(line);
      const aligns = splitTableRow(lines[i + 1]).map((c) => {
        if (c.startsWith(':') && c.endsWith(':')) return 'text-center';
        if (c.endsWith(':')) return 'text-right';
        return 'text-left';
      });
      i += 2;
      const rows: string[][] = [];
      while (i < lines.length && lines[i].trim() && lines[i].includes('|')) {
        rows.push(splitTableRow(lines[i]));
        i++;
      }
      const ths = headers
        .map((h, idx) => `<th class="border border-black/12 bg-black/[0.04] px-3 py-2 font-semibold dark:border-white/12 dark:bg-white/[0.06] ${aligns[idx] || 'text-left'}">${renderMdInline(h)}</th>`)
        .join('');
      const trs = rows
        .map((r) => {
          const tds = headers
            .map((_, idx) => `<td class="border border-black/10 px-3 py-2 dark:border-white/10 ${aligns[idx] || 'text-left'}">${renderMdInline(r[idx] || '')}</td>`)
            .join('');
          return `<tr class="even:bg-black/[0.015] dark:even:bg-white/[0.02]">${tds}</tr>`;
        })
        .join('');
      html.push(`<div class="my-3.5 overflow-x-auto rounded-xl"><table class="w-full border-collapse text-xs sm:text-[13px]"><thead><tr>${ths}</tr></thead><tbody>${trs}</tbody></table></div>`);
      continue;
    }

    // Blockquote
    if (/^>\s?/.test(trimmed)) {
      const bqLines: string[] = [];
      while (i < lines.length && /^\s*>/.test(lines[i])) {
        bqLines.push(lines[i].replace(/^\s*>\s?/, ''));
        i++;
      }
      html.push(
        `<blockquote class="my-3 rounded-r-xl border-l-4 border-[var(--accent)] bg-black/[0.03] px-4 py-2.5 text-sm leading-relaxed opacity-90 dark:bg-white/[0.04]">${bqLines.map((l) => (l.trim() ? `<p class="my-0.5">${renderMdInline(l)}</p>` : '<div class="h-1.5"></div>')).join('')}</blockquote>`
      );
      continue;
    }

    // Unordered list (including GFM task lists)
    if (/^\s*[-*+]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*[-*+]\s+/.test(lines[i])) {
        const indent = lines[i].match(/^(\s*)/)?.[1].length || 0;
        const body = lines[i].replace(/^\s*[-*+]\s+/, '');
        const taskMatch = body.match(/^\[([ xX])\]\s+(.*)$/);
        const padCls = indent >= 2 ? 'ml-5' : '';
        if (taskMatch) {
          const checked = taskMatch[1].toLowerCase() === 'x';
          items.push(
            `<li class="list-none py-0.5 ${padCls} flex items-start gap-2"><input type="checkbox" disabled ${checked ? 'checked' : ''} class="mt-1 h-3.5 w-3.5 accent-[var(--accent)]" /><span class="${checked ? 'line-through opacity-60' : ''}">${renderMdInline(taskMatch[2])}</span></li>`
          );
        } else {
          items.push(`<li class="py-0.5 ${padCls}">${renderMdInline(body)}</li>`);
        }
        i++;
      }
      html.push(`<ul class="my-2 list-disc pl-5 text-sm leading-relaxed">${items.join('')}</ul>`);
      continue;
    }

    // Ordered list
    if (/^\s*\d+\.\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
        const body = lines[i].replace(/^\s*\d+\.\s+/, '');
        items.push(`<li class="py-0.5">${renderMdInline(body)}</li>`);
        i++;
      }
      html.push(`<ol class="my-2 list-decimal pl-5 text-sm leading-relaxed">${items.join('')}</ol>`);
      continue;
    }

    // Paragraph (always consume at least 1 line to guarantee forward progress)
    const pLines: string[] = [];
    while (
      i < lines.length &&
      (pLines.length === 0 || (
        lines[i].trim() &&
        !/^(`{3,}|~{3,})/.test(lines[i].trim()) &&
        !/^#{1,6}(?:[ \t]+|$)/.test(lines[i]) &&
        !/^\s*>/.test(lines[i]) &&
        !/^\s*[-*+]\s+/.test(lines[i]) &&
        !/^\s*\d+\.\s+/.test(lines[i]) &&
        !/^([-*_])(?:\s*\1){2,}$/.test(lines[i].trim()) &&
        !(lines[i].includes('|') && i + 1 < lines.length && isTableSepLine(lines[i + 1]))
      ))
    ) {
      pLines.push(lines[i]);
      i++;
    }
    html.push(`<p class="my-2 text-sm leading-7">${pLines.map((l) => renderMdInline(l)).join('<br />')}</p>`);
  }

  return html.join('');
}
