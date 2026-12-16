// Pure GFM Markdown-to-HTML renderer with safe URL sanitization.

function escapeHtml(raw: string): string {
  return raw
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

function sanitizeMdUrl(raw: string, allowDataImg = false): string {
  const cleaned = raw.replace(/[\u0000-\u001f\u007f]/g, '').trim();
  if (!cleaned) return '#';
  const lower = cleaned.toLowerCase();
  const allowed =
    lower.startsWith('https://') ||
    lower.startsWith('http://') ||
    lower.startsWith('mailto:') ||
    lower.startsWith('/') ||
    lower.startsWith('./') ||
    lower.startsWith('../') ||
    lower.startsWith('#') ||
    (allowDataImg && /^data:image\/(png|jpe?g|gif|webp);base64,/i.test(lower));
  if (!allowed) return '#';
  return cleaned.replace(/"/g, '&quot;');
}

function renderMdInline(raw: string): string {
  const codeTokens: string[] = [];
  let out = raw.replace(/`([^`]+)`/g, (_m, code: string) => {
    const idx = codeTokens.length;
    codeTokens.push(
      `<code class="rounded-md bg-black/8 px-1.5 py-0.5 font-mono text-[0.85em] dark:bg-white/12">${escapeHtml(code)}</code>`
    );
    return `\u0000CODE${idx}\u0000`;
  });
  out = escapeHtml(out);
  // Images ![alt](url)
  out = out.replace(/!\[([^\]]*)\]\(([^)\s]+)(?:\s+&quot;[^&]*&quot;)?\)/g, (_m, alt: string, url: string) => {
    return `<img src="${sanitizeMdUrl(url, true)}" alt="${alt}" loading="lazy" class="my-2 max-h-96 max-w-full rounded-xl object-contain" />`;
  });
  // Links [text](url)
  out = out.replace(/\[([^\]]+)\]\(([^)\s]+)(?:\s+&quot;[^&]*&quot;)?\)/g, (_m, label: string, url: string) => {
    const safe = sanitizeMdUrl(url);
    const extAttr = /^https?:\/\//i.test(safe) ? ' target="_blank" rel="noopener noreferrer"' : '';
    return `<a href="${safe}"${extAttr} class="text-[var(--accent)] underline decoration-[var(--accent-40)] underline-offset-2 hover:decoration-[var(--accent)]">${label}</a>`;
  });
  // Strikethrough ~~text~~
  out = out.replace(/~~([^~]+)~~/g, '<del class="opacity-65">$1</del>');
  // Bold + Italic ***text***
  out = out.replace(/\*\*\*([^*]+)\*\*\*/g, '<strong><em>$1</em></strong>');
  // Bold **text** or __text__
  out = out.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
  out = out.replace(/__([^_]+)__/g, '<strong>$1</strong>');
  // Italic *text* or _text_
  out = out.replace(/(?<!\*)\*([^*]+)\*(?!\*)/g, '<em>$1</em>');
  out = out.replace(/(?<![\w])_([^_]+)_(?![\w])/g, '<em>$1</em>');
  out = out.replace(/\u0000CODE(\d+)\u0000/g, (_m, i: string) => codeTokens[Number(i)] || '');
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

    // ATX Headings (# to ######)
    const hMatch = line.match(/^(#{1,6})\s+(.+?)\s*#*$/);
    if (hMatch) {
      const lvl = hMatch[1].length;
      const clsMap: Record<number, string> = {
        1: 'mt-6 mb-3 border-b border-black/10 pb-2 text-2xl font-bold dark:border-white/12',
        2: 'mt-5 mb-2.5 border-b border-black/8 pb-1.5 text-xl font-semibold dark:border-white/10',
        3: 'mt-4 mb-2 text-lg font-semibold',
        4: 'mt-3.5 mb-1.5 text-base font-semibold',
        5: 'mt-3 mb-1 text-sm font-semibold opacity-90',
        6: 'mt-2.5 mb-1 text-xs font-semibold uppercase tracking-wide opacity-75',
      };
      html.push(`<h${lvl} class="${clsMap[lvl]}">${renderMdInline(hMatch[2])}</h${lvl}>`);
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

    // Paragraph
    const pLines: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !/^(`{3,}|~{3,})/.test(lines[i].trim()) &&
      !/^#{1,6}\s+/.test(lines[i]) &&
      !/^\s*>/.test(lines[i]) &&
      !/^\s*[-*+]\s+/.test(lines[i]) &&
      !/^\s*\d+\.\s+/.test(lines[i]) &&
      !/^([-*_])(?:\s*\1){2,}$/.test(lines[i].trim()) &&
      !(lines[i].includes('|') && i + 1 < lines.length && isTableSepLine(lines[i + 1]))
    ) {
      pLines.push(lines[i]);
      i++;
    }
    html.push(`<p class="my-2 text-sm leading-7">${pLines.map((l) => renderMdInline(l)).join('<br />')}</p>`);
  }

  return html.join('');
}
