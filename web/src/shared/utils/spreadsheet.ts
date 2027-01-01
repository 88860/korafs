export interface SheetTab {
  name: string;
  rows: string[][];
}

function xmlEscape(str: string): string {
  return str
    .replace(/[\x00-\x08\x0B\x0C\x0E-\x1F]/g, '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&apos;');
}

export function colRef(colIdx: number): string {
  let n = colIdx;
  let s = '';
  while (n >= 0) {
    s = String.fromCharCode((n % 26) + 65) + s;
    n = Math.floor(n / 26) - 1;
  }
  return s;
}

export function parseDelimitedText(text: string, delimiter: string): string[][] {
  const clean = text.replace(/^\uFEFF/, '');
  const rows: string[][] = [];
  let row: string[] = [];
  let cell = '';
  let inQuotes = false;

  for (let i = 0; i < clean.length; i++) {
    const ch = clean[i];
    if (inQuotes) {
      if (ch === '"') {
        if (clean[i + 1] === '"') {
          cell += '"';
          i++;
        } else {
          inQuotes = false;
        }
      } else {
        cell += ch;
      }
    } else if (ch === '"' && cell.length === 0) {
      inQuotes = true;
    } else if (ch === delimiter) {
      row.push(cell);
      cell = '';
    } else if (ch === '\r') {
      if (clean[i + 1] === '\n') i++;
      row.push(cell);
      rows.push(row);
      row = [];
      cell = '';
    } else if (ch === '\n') {
      row.push(cell);
      rows.push(row);
      row = [];
      cell = '';
    } else {
      cell += ch;
    }
  }
  if (cell.length > 0 || row.length > 0) {
    row.push(cell);
    rows.push(row);
  }
  return rows.length > 0 ? rows : [['']];
}

export function serializeDelimitedText(rows: string[][], delimiter: string): string {
  let maxCol = 0;
  for (let r = 0; r < rows.length; r++) {
    const row = rows[r];
    for (let c = row.length - 1; c >= maxCol; c--) {
      if (String(row[c] ?? '') !== '') {
        maxCol = c + 1;
        break;
      }
    }
  }
  return rows
    .map((row) =>
      row
        .slice(0, maxCol)
        .map((val) => {
          const s = String(val ?? '');
          if (s.includes('"') || s.includes('\n') || s.includes('\r') || s.includes(delimiter)) {
            return `"${s.replace(/"/g, '""')}"`;
          }
          return s;
        })
        .join(delimiter)
    )
    .join('\r\n');
}

function normalizeRows(rawRows: string[][]): string[][] {
  let colCount = 6;
  for (let i = 0; i < rawRows.length; i++) {
    if (rawRows[i].length > colCount) colCount = rawRows[i].length;
  }
  const base = rawRows.length > 0 ? rawRows : [['']];
  return base.map((r) => {
    const copy = [...r];
    while (copy.length < colCount) copy.push('');
    return copy;
  });
}

function formatCellValue(cell: unknown): string {
  if (cell === null || cell === undefined) return '';
  if (cell instanceof Date) {
    return Number.isNaN(cell.getTime()) ? '' : cell.toISOString().slice(0, 10);
  }
  return String(cell);
}

export async function parseSpreadsheet(
  buf: ArrayBuffer,
  ext: string,
  legacyXlsErrMsg = 'Legacy .xls/.ods formats are not supported'
): Promise<SheetTab[]> {
  const lower = ext.toLowerCase();
  if (lower === 'csv' || lower === 'tsv') {
    let text = new TextDecoder('utf-8', { fatal: false }).decode(buf);
    if (text.includes('\uFFFD')) {
      try {
        text = new TextDecoder('gb18030').decode(buf);
      } catch {
        // keep utf-8
      }
    }
    const rows = parseDelimitedText(text, lower === 'tsv' ? '\t' : ',');
    return [{ name: lower.toUpperCase(), rows: normalizeRows(rows) }];
  }

  if (lower === 'xls' || lower === 'ods') {
    throw new Error(legacyXlsErrMsg);
  }

  const { default: readXlsxFile } = await import('read-excel-file/browser');
  const blob = new Blob([buf], {
    type: 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet',
  });
  const sheets = await readXlsxFile(blob);
  const tabs: SheetTab[] = [];
  if (Array.isArray(sheets)) {
    for (let idx = 0; idx < sheets.length; idx++) {
      const entry: any = sheets[idx];
      if (entry && Array.isArray(entry.data)) {
        const name = typeof entry.sheet === 'string' && entry.sheet.trim() ? entry.sheet : `Sheet${idx + 1}`;
        const aoa = entry.data.map((row: unknown) =>
          Array.isArray(row) ? row.map((cell) => formatCellValue(cell)) : []
        );
        tabs.push({ name, rows: normalizeRows(aoa) });
      }
    }
  }
  return tabs.length > 0 ? tabs : [{ name: 'Sheet1', rows: normalizeRows([['']]) }];
}

export async function serializeSpreadsheet(tabs: SheetTab[], ext: string): Promise<Uint8Array> {
  const lower = ext.toLowerCase();
  const safeTabs = tabs.length > 0 ? tabs : [{ name: 'Sheet1', rows: [['']] }];
  if (lower === 'csv' || lower === 'tsv') {
    const text = serializeDelimitedText(safeTabs[0].rows, lower === 'tsv' ? '\t' : ',');
    return new TextEncoder().encode(text);
  }

  const { default: JSZip } = await import('jszip');
  const zip = new JSZip();
  const usedNames = new Set<string>();
  const sheetEntries = safeTabs.map((tab, idx) => {
    const fallback = `Sheet${idx + 1}`;
    const cleaned = (tab.name || fallback)
      .replace(/[\\/*?:[\]]/g, '_')
      .replace(/^'+|'+$/g, '')
      .slice(0, 31) || fallback;
    let name = cleaned;
    let suffix = 1;
    while (usedNames.has(name.toLowerCase())) {
      const tag = `_${suffix++}`;
      name = `${cleaned.slice(0, 31 - tag.length)}${tag}`;
    }
    usedNames.add(name.toLowerCase());
    return {
      id: idx + 1,
      rId: `rId${idx + 1}`,
      path: `worksheets/sheet${idx + 1}.xml`,
      name,
      rows: tab.rows,
    };
  });

  const contentTypes = [
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>',
    '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">',
    '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>',
    '<Default Extension="xml" ContentType="application/xml"/>',
    '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>',
    ...sheetEntries.map(
      (s) =>
        `<Override PartName="/xl/${s.path}" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>`
    ),
    '</Types>',
  ].join('');
  zip.file('[Content_Types].xml', contentTypes);

  const rootRels = [
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>',
    '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">',
    '<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>',
    '</Relationships>',
  ].join('');
  zip.file('_rels/.rels', rootRels);

  const workbookXml = [
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>',
    '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">',
    '<sheets>',
    ...sheetEntries.map(
      (s) => `<sheet name="${xmlEscape(s.name)}" sheetId="${s.id}" r:id="${s.rId}"/>`
    ),
    '</sheets>',
    '</workbook>',
  ].join('');
  zip.file('xl/workbook.xml', workbookXml);

  const wbRels = [
    '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>',
    '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">',
    ...sheetEntries.map(
      (s) =>
        `<Relationship Id="${s.rId}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="${s.path}"/>`
    ),
    '</Relationships>',
  ].join('');
  zip.file('xl/_rels/workbook.xml.rels', wbRels);

  for (const s of sheetEntries) {
    const rowsXml = s.rows
      .map((row, rIdx) => {
        const cellsXml = row
          .map((val, cIdx) => {
            const text = String(val ?? '');
            if (!text) return '';
            const ref = `${colRef(cIdx)}${rIdx + 1}`;
            const hasLeadingZero = /^-?0\d/.test(text);
            const digitsOnly = text.replace(/[^0-9]/g, '');
            const num = Number(text);
            if (
              !hasLeadingZero &&
              digitsOnly.length <= 15 &&
              Number.isFinite(num) &&
              /^-?\d+(\.\d+)?$/.test(text)
            ) {
              return `<c r="${ref}"><v>${text}</v></c>`;
            }
            return `<c r="${ref}" t="inlineStr"><is><t xml:space="preserve">${xmlEscape(text)}</t></is></c>`;
          })
          .filter(Boolean)
          .join('');
        return `<row r="${rIdx + 1}">${cellsXml}</row>`;
      })
      .join('');
    const sheetXml = [
      '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>',
      '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">',
      `<sheetData>${rowsXml}</sheetData>`,
      '</worksheet>',
    ].join('');
    zip.file(`xl/${s.path}`, sheetXml);
  }

  return await zip.generateAsync({ type: 'uint8array', compression: 'DEFLATE' });
}
