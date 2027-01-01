<script module lang="ts">
  import pdfWorkerUrl from 'pdfjs-dist/legacy/build/pdf.worker.min.mjs?url';

  let cachedCompatPdfWorkerUrl: string | null = null;

  function getCompatPdfWorkerSrc(): string {
    if (
      typeof (Promise as any).withResolvers === 'function' &&
      typeof (Array.prototype as any).toSpliced === 'function'
    ) {
      return pdfWorkerUrl;
    }
    if (cachedCompatPdfWorkerUrl) return cachedCompatPdfWorkerUrl;
    try {
      const absWorkerUrl = new URL(pdfWorkerUrl, window.location.origin).href;
      const shim = [
        'if (typeof Promise.withResolvers !== "function") {',
        '  Promise.withResolvers = function () {',
        '    var resolve, reject;',
        '    var promise = new Promise(function (res, rej) { resolve = res; reject = rej; });',
        '    return { promise: promise, resolve: resolve, reject: reject };',
        '  };',
        '}',
        'if (typeof Array.prototype.toSpliced !== "function") {',
        '  Object.defineProperty(Array.prototype, "toSpliced", {',
        '    configurable: true, writable: true,',
        '    value: function (start, deleteCount) {',
        '      var copy = Array.prototype.slice.call(this);',
        '      var len = copy.length;',
        '      var s = Number(start) || 0;',
        '      var idx = s < 0 ? Math.max(len + s, 0) : Math.min(s, len);',
        '      var dc = arguments.length === 1 ? len - idx : Math.min(Math.max(Number(deleteCount) || 0, 0), len - idx);',
        '      var items = Array.prototype.slice.call(arguments, 2);',
        '      Array.prototype.splice.apply(copy, [idx, dc].concat(items));',
        '      return copy;',
        '    },',
        '  });',
        '}',
        `import ${JSON.stringify(absWorkerUrl)};`,
      ].join('\n');
      cachedCompatPdfWorkerUrl = URL.createObjectURL(new Blob([shim], { type: 'text/javascript' }));
      return cachedCompatPdfWorkerUrl;
    } catch {
      return pdfWorkerUrl;
    }
  }
</script>

<script lang="ts">
  import { renderMarkdownHtml } from './markdown';
  import { onDestroy, onMount, tick } from 'svelte';
  import { api, notifyUnauthorized } from '../../shared/api/client';
  import { appStore } from '../../shared/stores/app.svelte';
  import { fileExt, formatBytes } from '../../shared/utils/format';
  import { formatShortcut } from '../../shared/utils/shortcuts';
  import type { SheetTab } from '../../shared/utils/spreadsheet';
  import { portal } from '../../shared/actions/portal';
  import { backdropClose } from '../../shared/actions/backdrop';
  import ActivitySpinner from '../../shared/components/ActivitySpinner.svelte';
  import StaleVersionConfirm from './StaleVersionConfirm.svelte';

  let { mount, path, onClose }: { mount: string; path: string; onClose?: () => void } = $props();

  type DocKind = 'word' | 'sheet' | 'slide' | 'pdf' | 'markdown' | 'text';

  interface DocxBlock {
    index: number;
    style: 'h1' | 'h2' | 'h3' | 'p';
    text: string;
  }

  interface DocxTable {
    rows: string[][];
  }

  interface SlideCard {
    file: string;
    number: number;
    texts: string[];
    shapeIndices: number[];
    tables: string[][][];
    images: string[];
    notes: string;
  }

  const fileName = $derived(path.split('/').pop() || 'document');
  const ext = $derived(fileExt(fileName));
  const isReadonly = $derived(Boolean(appStore.user?.readonly) && appStore.user?.role !== 'admin');

  const kind = $derived<DocKind>(
    ['docx', 'doc'].includes(ext)
      ? 'word'
      : ['xlsx', 'xls', 'csv', 'tsv', 'ods'].includes(ext)
        ? 'sheet'
        : ['pptx', 'ppt'].includes(ext)
          ? 'slide'
          : ext === 'pdf'
            ? 'pdf'
            : ext === 'md' || ext === 'markdown'
              ? 'markdown'
              : 'text'
  );

  // 默认严格只读预览状态，点击右上角显式“编辑”按钮才进入编辑态
  let editMode = $state(false);
  let dirty = $state(false);
  let loading = $state(true);
  let discardConfirm = $state<'cancelEdit' | 'close' | null>(null);
  let error = $state('');

  let saving = $state(false);
  let saveState = $state<'idle' | 'reconnecting' | 'verified' | 'error'>('idle');
  let saveMessage = $state('');

  // 在线保存乐观锁基线版本 & 冲突确认弹窗状态
  let baseVersion: string | null = null;
  let baseMtime = $state(0);
  let baseSize = $state(0);
  let staleConflict = $state<{
    currentVersion: string | null;
    currentMtime: number | null;
    currentSize: number | null;
    deleted: boolean;
  } | null>(null);

  // OnlyOffice 可选模式
  let useOnlyOffice = $state(false);
  let ooInstance: any = null;
  let ooInitTimer: ReturnType<typeof setTimeout> | null = null;
  let isDestroyed = false;

  // Text / Markdown 状态
  let textContent = $state('');

  // Excel / SheetJS 状态
  let sheets = $state.raw<SheetTab[]>([]);
  let colRefFn = $state<((idx: number) => string) | null>(null);
  let activeSheetIdx = $state(0);

  // Word (.docx) 状态
  let docxZip: any = null;
  let docxXmlString = '';
  let docxBlocks = $state<DocxBlock[]>([]);
  let docxTables = $state<DocxTable[]>([]);
  let docxImages = $state<string[]>([]);

  // PPT (.pptx) 状态
  let pptxZip: any = null;
  let pptxXmlMap = new Map<string, string>();
  let slides = $state<SlideCard[]>([]);
  let activeSlideIdx = $state(0);

  // PDF (pdf.js Canvas 跨端渲染，兼容安卓/iOS/PC)
  let pdfDoc: any = null;
  let pdfPageCount = $state(0);
  let pdfCurrentPage = $state(1);
  let pdfZoom = $state<'fit' | number>('fit');
  let pdfContainerEl = $state<HTMLDivElement | null>(null);
  let pdfRenderGen = 0;
  let activePdfLoadingTask: any = null;
  let activePdfRenderTasks = new Map<number, any>();
  let pdfPageOffsets: Array<{ page: number; top: number }> = [];
  let pdfObserver: IntersectionObserver | null = null;
  let pdfScrollRaf: number | null = null;
  let pdfRenderedPages = new Set<number>();
  let saveAbortCtrl: AbortController | null = null;
  let loadedOoOrigin = '';

  function disconnectPdfObserver() {
    if (pdfObserver) {
      pdfObserver.disconnect();
      pdfObserver = null;
    }
  }

  function cancelPdfRenderTasks() {
    disconnectPdfObserver();
    for (const t of activePdfRenderTasks.values()) {
      try { t?.cancel?.(); } catch {}
    }
    activePdfRenderTasks.clear();
    pdfRenderedPages.clear();
    pdfPageOffsets = [];
  }

  let blobUrls: string[] = [];

  function registerBlobUrl(blob: Blob): string {
    const u = URL.createObjectURL(blob);
    blobUrls.push(u);
    return u;
  }

  function clearBlobUrls() {
    for (const u of blobUrls) {
      try {
        URL.revokeObjectURL(u);
      } catch {}
    }
    blobUrls = [];
  }

  const fmtSize = formatBytes;


  async function tryInitOnlyOffice(mode: 'view' | 'edit'): Promise<boolean> {
    if (!['word', 'sheet', 'slide'].includes(kind)) return false;
    try {
      const res = await api<{ server_url: string; editor_config: any; token: string }>(
        `/office/config?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}&mode=${mode}`
      );
      if (isDestroyed) return false;
      const parsedOoUrl = new URL(res.server_url, window.location.origin);
      if (parsedOoUrl.protocol !== 'https:' && parsedOoUrl.protocol !== 'http:') {
        throw new Error('OnlyOffice server_url protocol rejected');
      }
      if (window.location.protocol === 'https:' && parsedOoUrl.protocol !== 'https:') {
        throw new Error('OnlyOffice insecure HTTP URL blocked on HTTPS page');
      }
      const ooOrigin = parsedOoUrl.origin;
      const ooBase = res.server_url.replace(/\/$/, '');
      useOnlyOffice = true;
      await new Promise<void>((resolve, reject) => {
        if ((window as any).DocsAPI?.DocEditor && loadedOoOrigin === ooOrigin) {
          resolve();
          return;
        }
        if (loadedOoOrigin && loadedOoOrigin !== ooOrigin) {
          try { delete (window as any).DocsAPI; } catch {}
        }
        const s = document.createElement('script');
        s.src = `${ooBase}/web-apps/apps/api/documents/api.js`;
        s.onload = () => {
          loadedOoOrigin = ooOrigin;
          resolve();
        };
        s.onerror = () => {
          s.remove();
          reject(new Error('OnlyOffice script load failed'));
        };
        document.head.appendChild(s);
      });
      if (isDestroyed) return false;
      if (ooInitTimer) {
        clearTimeout(ooInitTimer);
        ooInitTimer = null;
      }
      if (ooInstance?.destroyEditor) {
        try {
          ooInstance.destroyEditor();
        } catch {}
        ooInstance = null;
      }
      ooInitTimer = setTimeout(() => {
        ooInitTimer = null;
        if (isDestroyed) return;
        const el = document.getElementById('korafs-oo-host');
        if (el && (window as any).DocsAPI?.DocEditor) {
          ooInstance = new (window as any).DocsAPI.DocEditor('korafs-oo-host', {
            ...res.editor_config,
            token: res.token,
            type: window.innerWidth < 768 ? 'mobile' : 'desktop',
            width: '100%',
            height: '100%',
          });
        }
      }, 20);
      return true;
    } catch {
      useOnlyOffice = false;
      return false;
    }
  }

  function getDocxBodyParagraphs(bodyNode: Element): Element[] {
    return Array.from(bodyNode.getElementsByTagNameNS('*', 'p')).filter((p) => {
      let parent: Node | null = p.parentNode;
      while (parent && parent !== bodyNode) {
        if ((parent as Element).localName === 'tc' || parent.nodeName === 'w:tc') return false;
        parent = parent.parentNode;
      }
      return true;
    });
  }

  async function fetchRawBytes(): Promise<ArrayBuffer> {
    const res = await fetch(
      `/api/v1/fs/raw?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}`,
      { credentials: 'include', cache: 'no-store' }
    );
    if (!res.ok) {
      const body = await res.json().catch(() => ({ error: res.statusText }));
      throw new Error(body.error || body.message || `HTTP ${res.status}`);
    }
    const verHdr = res.headers.get('X-Korafs-Version') || res.headers.get('ETag')?.replace(/^"|"$/g, '') || null;
    const mtimeHdr = Number(res.headers.get('X-Korafs-Mtime') || '0');
    const buf = await res.arrayBuffer();
    if (!isDestroyed) {
      baseVersion = verHdr;
      baseMtime = Number.isFinite(mtimeHdr) && mtimeHdr > 0 ? mtimeHdr : 0;
      baseSize = buf.byteLength;
    }
    return buf;
  }

  async function loadBuiltInDocument() {
    clearBlobUrls();
    if (kind === 'pdf') {
      const buf = await fetchRawBytes();
      if (isDestroyed) return;
      const pdfjsLib = await import('pdfjs-dist/legacy/build/pdf.mjs');
      if (isDestroyed) return;
      pdfjsLib.GlobalWorkerOptions.workerSrc = getCompatPdfWorkerSrc();
      if (pdfDoc) {
        try {
          await pdfDoc.destroy();
        } catch {}
        pdfDoc = null;
      }
      if (activePdfLoadingTask) {
        try { void activePdfLoadingTask.destroy(); } catch {}
        activePdfLoadingTask = null;
      }
      const loadingTask = pdfjsLib.getDocument({ data: new Uint8Array(buf) });
      activePdfLoadingTask = loadingTask;
      const loadedDoc: any = await loadingTask.promise;
      if (activePdfLoadingTask === loadingTask) activePdfLoadingTask = null;
      if (isDestroyed) {
        try {
          await loadedDoc?.destroy?.();
        } catch {}
        return;
      }
      pdfDoc = loadedDoc;
      pdfPageCount = pdfDoc.numPages || 0;
      pdfCurrentPage = 1;
      return;
    }

    if (kind === 'markdown' || kind === 'text') {
      const res = await api<{ content: string; mtime?: number; size?: number; version?: string }>(
        `/fs/text?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}`
      );
      if (isDestroyed) return;
      textContent = res.content ?? '';
      baseVersion = res.version || null;
      baseMtime = typeof res.mtime === 'number' ? res.mtime : 0;
      baseSize = typeof res.size === 'number' ? res.size : new TextEncoder().encode(textContent).byteLength;
      return;
    }

    const buf = await fetchRawBytes();
    if (isDestroyed) return;

    if (kind === 'sheet') {
      const { parseSpreadsheet, colRef } = await import('../../shared/utils/spreadsheet');
      colRefFn = colRef;
      const parsed = await parseSpreadsheet(buf, ext, appStore.t('office.legacyXlsErr'));
      if (isDestroyed) return;
      sheets = parsed.length > 0 ? parsed : [{ name: 'Sheet1', rows: [['', '', '', '', '', '']] }];
      activeSheetIdx = 0;
      return;
    }

    if (kind === 'word') {
      if (ext === 'doc') {
        throw new Error(appStore.t('office.legacyDocErr'));
      }
      const JSZip = (await import('jszip')).default;
      const zip = await JSZip.loadAsync(buf);
      docxZip = zip;
      const docFile = zip.file('word/document.xml');
      if (!docFile) throw new Error(appStore.t('office.invalidDocx'));
      docxXmlString = await docFile.async('string');

      // 提取 word/media/* 内嵌图片用于预览展示
      const imgs: string[] = [];
      const mediaFiles = Object.keys(zip.files).filter((k) => /^word\/media\/.+\.(png|jpe?g|gif|webp)$/i.test(k));
      for (const mk of mediaFiles.slice(0, 30)) {
        if (isDestroyed) {
          clearBlobUrls();
          return;
        }
        const f = zip.file(mk);
        if (f) {
          const b = await f.async('blob');
          if (isDestroyed) {
            clearBlobUrls();
            return;
          }
          imgs.push(registerBlobUrl(b));
        }
      }
      docxImages = imgs;

      const parser = new DOMParser();
      const xmlDoc = parser.parseFromString(docxXmlString, 'application/xml');
      const bodyNode = xmlDoc.getElementsByTagNameNS('*', 'body')[0] || xmlDoc.documentElement;

      const pNodes = getDocxBodyParagraphs(bodyNode);
      const blocks: DocxBlock[] = [];
      pNodes.forEach((p, idx) => {
        const tNodes = Array.from(p.getElementsByTagNameNS('*', 't'));
        const txt = tNodes.map((t) => t.textContent || '').join('');
        const styleEl = p.getElementsByTagNameNS('*', 'pStyle')[0];
        const styleVal = (
          styleEl?.getAttribute('w:val') ||
          styleEl?.getAttributeNS('http://schemas.openxmlformats.org/wordprocessingml/2006/main', 'val') ||
          styleEl?.getAttribute('val') ||
          ''
        ).toLowerCase();
        const style: DocxBlock['style'] = styleVal.includes('1') || styleVal.includes('title')
          ? 'h1'
          : styleVal.includes('2')
            ? 'h2'
            : styleVal.includes('3')
              ? 'h3'
              : 'p';
        blocks.push({ index: idx, style, text: txt });
      });
      docxBlocks = blocks.length > 0 ? blocks : [{ index: 0, style: 'p', text: '' }];

      const tblNodes = Array.from(bodyNode.getElementsByTagNameNS('*', 'tbl'));
      docxTables = tblNodes.map((tbl) => {
        const trs = Array.from(tbl.getElementsByTagNameNS('*', 'tr'));
        return {
          rows: trs.map((tr) =>
            Array.from(tr.getElementsByTagNameNS('*', 'tc')).map((tc) =>
              Array.from(tc.getElementsByTagNameNS('*', 't'))
                .map((t) => t.textContent || '')
                .join('')
            )
          ),
        };
      });
      return;
    }

    if (kind === 'slide') {
      if (ext === 'ppt') {
        throw new Error(appStore.t('office.legacyPptErr'));
      }
      const JSZip = (await import('jszip')).default;
      const zip = await JSZip.loadAsync(buf);
      pptxZip = zip;
      pptxXmlMap.clear();

      const parser = new DOMParser();
      const zipKeysLower = new Map<string, string>();
      for (const k of Object.keys(zip.files)) {
        zipKeysLower.set(k.toLowerCase(), k);
      }
      const getZipFile = (targetPath: string) => {
        const norm = targetPath.replace(/^\/+/, '').replace(/\/+/g, '/');
        const actual = zipKeysLower.get(norm.toLowerCase());
        return actual ? zip.file(actual) : null;
      };
      const resolveRelPath = (baseDir: string, target: string): string => {
        if (target.startsWith('/')) return target.slice(1);
        const parts = baseDir.split('/').filter(Boolean);
        for (const seg of target.split('/')) {
          if (!seg || seg === '.') continue;
          if (seg === '..') parts.pop();
          else parts.push(seg);
        }
        return parts.join('/');
      };
      const mediaMime = (name: string): string => {
        const extm = fileExt(name);
        const map: Record<string, string> = {
          png: 'image/png',
          jpg: 'image/jpeg',
          jpeg: 'image/jpeg',
          gif: 'image/gif',
          webp: 'image/webp',
          bmp: 'image/bmp',
        };
        return map[extm] || 'application/octet-stream';
      };

      // 优先从 ppt/presentation.xml + _rels/presentation.xml.rels 读取真实幻灯片顺序
      let slidePaths: string[] = [];
      const presFile = getZipFile('ppt/presentation.xml');
      const presRelsFile = getZipFile('ppt/_rels/presentation.xml.rels');
      if (presFile && presRelsFile) {
        try {
          const presDoc = parser.parseFromString(await presFile.async('string'), 'application/xml');
          const relsDoc = parser.parseFromString(await presRelsFile.async('string'), 'application/xml');
          const ridToPath = new Map<string, string>();
          for (const r of Array.from(relsDoc.getElementsByTagName('Relationship'))) {
            const id = r.getAttribute('Id') || '';
            const target = r.getAttribute('Target') || '';
            if (id && target) {
              const resolved = resolveRelPath('ppt', target);
              const actual = zipKeysLower.get(resolved.toLowerCase());
              if (actual) ridToPath.set(id, actual);
            }
          }
          const sldIds = Array.from(presDoc.getElementsByTagNameNS('*', 'sldId'));
          for (const node of sldIds) {
            const rid =
              node.getAttribute('r:id') ||
              node.getAttributeNS('http://schemas.openxmlformats.org/officeDocument/2006/relationships', 'id') ||
              '';
            const mapped = ridToPath.get(rid);
            if (mapped && !slidePaths.includes(mapped)) {
              slidePaths.push(mapped);
            }
          }
        } catch {}
      }
      if (slidePaths.length === 0) {
        slidePaths = Object.keys(zip.files)
          .filter((k) => /^ppt\/slides\/slide\d+\.xml$/i.test(k))
          .sort((a, b) => {
            const na = parseInt(a.match(/slide(\d+)\.xml/i)?.[1] || '0', 10);
            const nb = parseInt(b.match(/slide(\d+)\.xml/i)?.[1] || '0', 10);
            return na - nb;
          });
      }

      const parsedSlides: SlideCard[] = [];

      for (let i = 0; i < slidePaths.length; i++) {
        const sp = slidePaths[i];
        const xmlStr = await zip.file(sp)!.async('string');
        pptxXmlMap.set(sp, xmlStr);
        const xmlDoc = parser.parseFromString(xmlStr, 'application/xml');

        // 提取全部形状文本框 (<p:sp>，记录原始形状索引，清空再保存不串位)
        const spNodes = Array.from(xmlDoc.getElementsByTagNameNS('*', 'sp'));
        const texts: string[] = [];
        const shapeIndices: number[] = [];
        for (let si = 0; si < spNodes.length; si++) {
          const shape = spNodes[si];
          const paras = Array.from(shape.getElementsByTagNameNS('*', 'p'))
            .map((ap) =>
              Array.from(ap.getElementsByTagNameNS('*', 't'))
                .map((at) => at.textContent || '')
                .join('')
            )
            .filter((line) => line.trim().length > 0);
          if (paras.length > 0) {
            texts.push(paras.join('\n'));
            shapeIndices.push(si);
          }
        }

        // 提取幻灯片中的表格 (<a:tbl>)
        const tables: string[][][] = [];
        for (const tbl of Array.from(xmlDoc.getElementsByTagNameNS('*', 'tbl'))) {
          const rows: string[][] = [];
          for (const tr of Array.from(tbl.getElementsByTagNameNS('*', 'tr'))) {
            const cells: string[] = [];
            for (const tc of Array.from(tr.getElementsByTagNameNS('*', 'tc'))) {
              const cellText = Array.from(tc.getElementsByTagNameNS('*', 'p'))
                .map((ap) =>
                  Array.from(ap.getElementsByTagNameNS('*', 't'))
                    .map((at) => at.textContent || '')
                    .join('')
                )
                .filter((l) => l.trim().length > 0)
                .join('\n');
              cells.push(cellText);
            }
            if (cells.length > 0) rows.push(cells);
          }
          if (rows.length > 0) tables.push(rows);
        }

        // 解析当前幻灯片关联的图片与演讲者备注 ppt/slides/_rels/slideN.xml.rels
        const slideBaseName = sp.split('/').pop()!;
        const relFile = getZipFile(`ppt/slides/_rels/${slideBaseName}.rels`);
        const imgs: string[] = [];
        const seenMedia = new Set<string>();
        let notes = '';
        if (relFile) {
          const relXml = await relFile.async('string');
          const relDoc = parser.parseFromString(relXml, 'application/xml');
          const rels = Array.from(relDoc.getElementsByTagName('Relationship'));
          for (const r of rels) {
            const target = r.getAttribute('Target') || '';
            const relType = r.getAttribute('Type') || '';
            if (!target || r.getAttribute('TargetMode') === 'External') continue;
            if (/\.(png|jpe?g|gif|webp|bmp)$/i.test(target)) {
              const mediaKey = resolveRelPath('ppt/slides', target);
              if (seenMedia.has(mediaKey.toLowerCase())) continue;
              const mf = getZipFile(mediaKey);
              if (mf) {
                seenMedia.add(mediaKey.toLowerCase());
                const ab = await mf.async('arraybuffer');
                if (isDestroyed) { clearBlobUrls(); return; }
                imgs.push(registerBlobUrl(new Blob([ab], { type: mediaMime(mediaKey) })));
              }
            } else if (relType.includes('notesSlide')) {
              const notesKey = resolveRelPath('ppt/slides', target);
              const nf = getZipFile(notesKey);
              if (nf) {
                const xmlStr = await nf.async('string');
                if (isDestroyed) { clearBlobUrls(); return; }
                const nDoc = parser.parseFromString(xmlStr, 'application/xml');
                notes = Array.from(nDoc.getElementsByTagNameNS('*', 'p'))
                  .map((ap) =>
                    Array.from(ap.getElementsByTagNameNS('*', 't'))
                      .map((at) => at.textContent || '')
                      .join('')
                  )
                  .filter((l) => l.trim().length > 0)
                  .join('\n');
              }
            }
          }
        }

        parsedSlides.push({
          file: sp,
          number: i + 1,
          texts,
          shapeIndices,
          tables,
          images: imgs,
          notes,
        });
      }

      slides = parsedSlides;
      activeSlideIdx = 0;
    }
  }

  async function enterEditMode() {
    if (isReadonly) return;
    if (useOnlyOffice) {
      editMode = true;
      const ooOk = await tryInitOnlyOffice('edit');
      if (!ooOk) {
        loading = true;
        error = '';
        try {
          await loadBuiltInDocument();
        } catch (e: unknown) {
          error = appStore.err(e);
          editMode = false;
        } finally {
          loading = false;
        }
      }
      return;
    }
    editMode = true;
  }

  function performCloseDoc() {
    if (onClose) {
      onClose();
      return;
    }
    if (window.opener || window.history.length <= 1) {
      window.close();
    }
    window.location.href = '/';
  }

  async function cancelEditMode() {
    if (dirty) {
      discardConfirm = 'cancelEdit';
      return;
    }
    await performCancelEditMode();
  }

  async function performCancelEditMode() {
    editMode = false;
    dirty = false;
    saveState = 'idle';
    saveMessage = '';
    loading = true;
    try {
      if (useOnlyOffice) {
        const ooOk = await tryInitOnlyOffice('view');
        if (!ooOk) {
          await loadBuiltInDocument();
        }
      } else {
        await loadBuiltInDocument();
      }
    } catch (e: unknown) {
      if (!isDestroyed) error = appStore.err(e);
    } finally {
      loading = false;
    }
  }

  async function buildBinaryForSave(): Promise<Uint8Array> {
    if (kind === 'markdown' || kind === 'text') {
      return new TextEncoder().encode(textContent);
    }

    if (kind === 'sheet') {
      const { serializeSpreadsheet } = await import('../../shared/utils/spreadsheet');
      return await serializeSpreadsheet(sheets, ext);
    }

    if (kind === 'word' && docxZip) {
      const parser = new DOMParser();
      const xmlDoc = parser.parseFromString(docxXmlString, 'application/xml');
      const bodyNode = xmlDoc.getElementsByTagNameNS('*', 'body')[0] || xmlDoc.documentElement;
      const pNodes = getDocxBodyParagraphs(bodyNode);
      const wNs = 'http://schemas.openxmlformats.org/wordprocessingml/2006/main';

      for (const blk of docxBlocks) {
        const p = pNodes[blk.index];
        if (!p) continue;
        const tNodes = Array.from(p.getElementsByTagNameNS('*', 't'));
        if (tNodes.length > 0) {
          tNodes[0].textContent = blk.text;
          tNodes[0].setAttribute('xml:space', 'preserve');
          for (let k = 1; k < tNodes.length; k++) {
            tNodes[k].textContent = '';
          }
        } else if (blk.text.length > 0) {
          const rEl = xmlDoc.createElementNS(wNs, 'w:r');
          const tEl = xmlDoc.createElementNS(wNs, 'w:t');
          tEl.setAttribute('xml:space', 'preserve');
          tEl.textContent = blk.text;
          rEl.appendChild(tEl);
          p.appendChild(rEl);
        }
      }

      // 若用户新增了末尾段落，按顺序追加到 sectPr 之前（保持空段索引同步不错位）
      const extraBlocks = docxBlocks.filter((b) => b.index >= pNodes.length);
      const sectPr = bodyNode.getElementsByTagNameNS('*', 'sectPr')[0] || null;
      let nextIdx = pNodes.length;
      for (const blk of extraBlocks) {
        const pEl = xmlDoc.createElementNS(wNs, 'w:p');
        const rEl = xmlDoc.createElementNS(wNs, 'w:r');
        const tEl = xmlDoc.createElementNS(wNs, 'w:t');
        tEl.setAttribute('xml:space', 'preserve');
        tEl.textContent = blk.text;
        rEl.appendChild(tEl);
        pEl.appendChild(rEl);
        if (sectPr) bodyNode.insertBefore(pEl, sectPr);
        else bodyNode.appendChild(pEl);
        blk.index = nextIdx++;
      }

      const serialized = new XMLSerializer().serializeToString(xmlDoc);
      docxXmlString = serialized;
      docxZip.file('word/document.xml', serialized);
      return await docxZip.generateAsync({ type: 'uint8array', compression: 'DEFLATE' });
    }

    if (kind === 'slide' && pptxZip) {
      const parser = new DOMParser();
      for (const sl of slides) {
        const origXml = pptxXmlMap.get(sl.file);
        if (!origXml) continue;
        const xmlDoc = parser.parseFromString(origXml, 'application/xml');
        const spNodes = Array.from(xmlDoc.getElementsByTagNameNS('*', 'sp'));
        for (let textIdx = 0; textIdx < sl.texts.length; textIdx++) {
          const shapeIdx = sl.shapeIndices[textIdx];
          const shape = shapeIdx !== undefined ? spNodes[shapeIdx] : undefined;
          if (!shape) continue;
          const tNodes = Array.from(shape.getElementsByTagNameNS('*', 't'));
          if (tNodes.length === 0) continue;
          const lines = sl.texts[textIdx].split('\n');
          const txBody = shape.getElementsByTagNameNS('*', 'txBody')[0];
          const firstP = txBody?.getElementsByTagNameNS('*', 'p')[0];
          if (lines.length > 1 && txBody && firstP) {
            const aNs = firstP.namespaceURI || 'http://schemas.openxmlformats.org/drawingml/2006/main';
            const existingPs = Array.from(txBody.getElementsByTagNameNS('*', 'p'));
            for (let idx = 1; idx < existingPs.length; idx++) {
              existingPs[idx].parentNode?.removeChild(existingPs[idx]);
            }
            const firstTNodes = Array.from(firstP.getElementsByTagNameNS('*', 't'));
            if (firstTNodes.length > 0) {
              firstTNodes[0].textContent = lines[0];
              for (let k = 1; k < firstTNodes.length; k++) firstTNodes[k].textContent = '';
            }
            for (let li = 1; li < lines.length; li++) {
              const newP = xmlDoc.createElementNS(aNs, 'a:p');
              const newR = xmlDoc.createElementNS(aNs, 'a:r');
              const newT = xmlDoc.createElementNS(aNs, 'a:t');
              newT.textContent = lines[li];
              newR.appendChild(newT);
              newP.appendChild(newR);
              txBody.appendChild(newP);
            }
          } else {
            tNodes[0].textContent = sl.texts[textIdx];
            for (let k = 1; k < tNodes.length; k++) {
              tNodes[k].textContent = '';
            }
          }
        }
        const serialized = new XMLSerializer().serializeToString(xmlDoc);
        pptxXmlMap.set(sl.file, serialized);
        pptxZip.file(sl.file, serialized);
      }
      return await pptxZip.generateAsync({ type: 'uint8array', compression: 'DEFLATE' });
    }

    throw new Error(appStore.t('office.saveUnsupported'));
  }

  function waitForOnlineOrBackoff(attempt: number, signal?: AbortSignal): Promise<void> {
    if (signal?.aborted) return Promise.resolve();
    const waitMs = (typeof navigator !== 'undefined' && !navigator.onLine)
      ? 10000
      : Math.min(8000, 800 * 2 ** (attempt - 1));
    return new Promise((resolve) => {
      let settled = false;
      let timer: ReturnType<typeof setTimeout> | null = null;
      const done = () => {
        if (settled) return;
        settled = true;
        if (timer) clearTimeout(timer);
        if (typeof window !== 'undefined') window.removeEventListener('online', done);
        signal?.removeEventListener('abort', done);
        resolve();
      };
      if (typeof window !== 'undefined' && typeof navigator !== 'undefined' && !navigator.onLine) {
        window.addEventListener('online', done, { once: true });
      }
      signal?.addEventListener('abort', done, { once: true });
      timer = setTimeout(done, waitMs);
    });
  }

  function buildConflictCopyPath(): string {
    const dir = path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '';
    const dot = fileName.lastIndexOf('.');
    const hasExt = dot > 0 && dot < fileName.length - 1;
    const stem = hasExt ? fileName.slice(0, dot) : fileName;
    const suffixExt = hasExt ? fileName.slice(dot) : '';
    const d = new Date();
    const stamp = `${String(d.getMonth() + 1).padStart(2, '0')}${String(d.getDate()).padStart(2, '0')}-${String(d.getHours()).padStart(2, '0')}${String(d.getMinutes()).padStart(2, '0')}${String(d.getSeconds()).padStart(2, '0')}`;
    const copyName = `${stem} (${appStore.t('doc.conflictCopyTag')} ${stamp})${suffixExt}`;
    return dir ? `${dir}/${copyName}` : copyName;
  }

  /**
   * 断线自动重连 + 乐观锁版本防覆盖 + 服务端真实落盘字节数与修改时间双重校验保存
   */
  async function saveWithReconnect(opts?: { force?: boolean; targetPath?: string }) {
    if (saving || isReadonly) return;
    const isCopySave = Boolean(opts?.targetPath);
    const targetPath = opts?.targetPath || path;
    const force = Boolean(opts?.force);

    saveAbortCtrl?.abort();
    const ctrl = new AbortController();
    saveAbortCtrl = ctrl;

    saving = true;
    saveState = 'idle';
    saveMessage = appStore.t('doc.saving');

    let payload: Uint8Array;
    try {
      payload = await buildBinaryForSave();
    } catch (e: unknown) {
      if (isDestroyed || ctrl.signal.aborted) return;
      saving = false;
      saveState = 'error';
      saveMessage = appStore.err(e);
      return;
    }

    const qs = new URLSearchParams({ mount, path: targetPath });
    if (force) {
      qs.set('force', '1');
    } else if (!isCopySave) {
      if (baseVersion) qs.set('expected_version', baseVersion);
      else if (baseMtime > 0) qs.set('expected_mtime', String(baseMtime));
    }

    const maxAttempts = 8;
    for (let attempt = 1; attempt <= maxAttempts; attempt++) {
      if (isDestroyed || ctrl.signal.aborted) return;
      try {
        if (attempt > 1) {
          saveState = 'reconnecting';
          saveMessage = appStore.t('doc.reconnectingSave', { n: attempt });
          // 探活会话连接
          await fetch('/api/v1/auth/me', { credentials: 'include', signal: ctrl.signal }).catch(() => {});
        }
        if (isDestroyed || ctrl.signal.aborted) return;

        const res = await fetch(`/api/v1/fs/raw-save?${qs.toString()}`, {
          method: 'PUT',
          credentials: 'include',
          signal: ctrl.signal,
          headers: { 'Content-Type': 'application/octet-stream' },
          body: new Blob([payload as any]),
        });

        if (res.status === 409) {
          const errJson = await res.json().catch(() => ({}));
          if (errJson?.code === 'STALE_VERSION') {
            saving = false;
            saveState = 'error';
            saveMessage = errJson.message || appStore.t('doc.staleTitle');
            staleConflict = {
              currentVersion: errJson.current_version ?? null,
              currentMtime: typeof errJson.current_mtime === 'number' ? errJson.current_mtime : null,
              currentSize: typeof errJson.current_size === 'number' ? errJson.current_size : null,
              deleted: Boolean(errJson.deleted),
            };
            return;
          }
          throw new Error(`FATAL:${errJson.message || errJson.error || res.statusText}`);
        }

        if (res.status === 401) {
          notifyUnauthorized();
          const errJson = await res.json().catch(() => ({}));
          throw new Error(`FATAL:${errJson.message || errJson.error || res.statusText}`);
        }

        if (res.status === 403 || res.status === 400) {
          const errJson = await res.json().catch(() => ({}));
          throw new Error(`FATAL:${errJson.message || errJson.error || res.statusText}`);
        }

        if (!res.ok) {
          const errJson = await res.json().catch(() => ({}));
          throw new Error(errJson.message || errJson.error || `HTTP ${res.status}`);
        }

        const verify = (await res.json()) as { ok?: boolean; size?: number; mtime?: number; version?: string };
        if (!verify?.ok || typeof verify.size !== 'number' || verify.size !== payload.byteLength) {
          throw new Error(appStore.t('office.saveVerifyRetry'));
        }
        if (isDestroyed || ctrl.signal.aborted) return;

        staleConflict = null;
        dirty = false;
        saving = false;
        saveState = 'verified';
        if (isCopySave) {
          const copyName = targetPath.split('/').pop() || targetPath;
          saveMessage = appStore.t('doc.staleCopySaved', { name: copyName });
        } else {
          if (verify.version) baseVersion = verify.version;
          if (typeof verify.mtime === 'number') baseMtime = verify.mtime;
          baseSize = verify.size;
          const timeStr = new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
          saveMessage = appStore.t('doc.saveVerified', { size: fmtSize(verify.size), time: timeStr });
        }
        return;
      } catch (e: unknown) {
        if (isDestroyed || ctrl.signal.aborted) return;
        const msg = e instanceof Error ? e.message : String(e ?? '');
        if (msg.startsWith('FATAL:')) {
          saving = false;
          saveState = 'error';
          saveMessage = appStore.err(msg.slice(6));
          return;
        }
        if (attempt >= maxAttempts) {
          saving = false;
          saveState = 'error';
          saveMessage = `${appStore.t('doc.saveFailed')}：${appStore.err(msg)}`;
          return;
        }
        saveState = 'reconnecting';
        saveMessage = appStore.t('doc.reconnectingSave', { n: attempt + 1 });
        await waitForOnlineOrBackoff(attempt, ctrl.signal);
      } finally {
        if (saveAbortCtrl === ctrl && !saving) saveAbortCtrl = null;
      }
    }
  }

  async function handleStaleSaveCopy() {
    staleConflict = null;
    await saveWithReconnect({ targetPath: buildConflictCopyPath() });
  }

  async function handleStaleForceOverwrite() {
    staleConflict = null;
    await saveWithReconnect({ force: true });
  }

  async function handleStaleReloadLatest() {
    staleConflict = null;
    loading = true;
    error = '';
    try {
      await loadBuiltInDocument();
      dirty = false;
      saveState = 'idle';
      saveMessage = '';
    } catch (e: unknown) {
      error = appStore.err(e);
    } finally {
      loading = false;
    }
  }

  function addSheetRow() {
    const tab = sheets[activeSheetIdx];
    if (!tab) return;
    const cols = tab.rows[0]?.length || 6;
    const nextSheets = [...sheets];
    nextSheets[activeSheetIdx] = { ...tab, rows: [...tab.rows, Array(cols).fill('')] };
    sheets = nextSheets;
    dirty = true;
  }

  function addSheetCol() {
    const tab = sheets[activeSheetIdx];
    if (!tab) return;
    const nextSheets = [...sheets];
    nextSheets[activeSheetIdx] = { ...tab, rows: tab.rows.map((r) => [...r, '']) };
    sheets = nextSheets;
    dirty = true;
  }

  function addWordParagraph() {
    const nextIdx = docxBlocks.length > 0 ? Math.max(...docxBlocks.map((b) => b.index)) + 1 : 0;
    docxBlocks = [...docxBlocks, { index: nextIdx, style: 'p', text: '' }];
    dirty = true;
  }

  function onWindowKeyDown(e: KeyboardEvent) {
    if (e.defaultPrevented) return;
    if (e.key === 'Escape') {
      if (staleConflict && !saving) {
        e.preventDefault();
        e.stopPropagation();
        staleConflict = null;
        return;
      }
      if (discardConfirm) {
        e.preventDefault();
        e.stopPropagation();
        discardConfirm = null;
        return;
      }
    }
    if (staleConflict || discardConfirm) return;
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's' && editMode && !useOnlyOffice) {
      e.preventDefault();
      void saveWithReconnect();
      return;
    }
    if (kind === 'pdf' && (e.ctrlKey || e.metaKey)) {
      if (e.key === '+' || e.key === '=') {
        e.preventDefault();
        stepPdfZoom(0.2);
        return;
      }
      if (e.key === '-') {
        e.preventDefault();
        stepPdfZoom(-0.2);
        return;
      }
      if (e.key === '0') {
        e.preventDefault();
        pdfZoom = 'fit';
        return;
      }
    }
    if (!editMode && kind === 'slide' && slides.length > 1) {
      if (e.key === 'ArrowRight' || e.key === 'ArrowDown') {
        e.preventDefault();
        activeSlideIdx = Math.min(slides.length - 1, activeSlideIdx + 1);
      } else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
        e.preventDefault();
        activeSlideIdx = Math.max(0, activeSlideIdx - 1);
      }
    }
  }

  function onBeforeUnload(e: BeforeUnloadEvent) {
    if (dirty) {
      e.preventDefault();
      e.returnValue = '';
    }
  }

  const docBackHandler = () => {
    if (staleConflict && !saving) {
      staleConflict = null;
      appStore.pushNavLayer('doc-stay');
      return true;
    }
    if (discardConfirm) {
      discardConfirm = null;
      appStore.pushNavLayer('doc-stay');
      return true;
    }
    if (dirty) {
      discardConfirm = 'close';
      appStore.pushNavLayer('doc-dirty');
      return true;
    }
    return false;
  };

  onMount(async () => {
    appStore.backHandler = docBackHandler;
    document.title = `${fileName} - ${appStore.ui.site_title || 'KoraFS'}`;
    loading = true;
    error = '';
    try {
      const ooOk = await tryInitOnlyOffice('view');
      if (!ooOk) {
        await loadBuiltInDocument();
      }
    } catch (e: unknown) {
      error = appStore.err(e);
    } finally {
      loading = false;
    }
  });

  async function renderPdfPages(zoomMode: 'fit' | number) {
    if (!pdfDoc || !pdfContainerEl) return;
    const gen = ++pdfRenderGen;
    cancelPdfRenderTasks();
    try {
      await tick();
      if (gen !== pdfRenderGen || !pdfContainerEl) return;
      pdfContainerEl.innerHTML = '';

      const scroller = pdfContainerEl.parentElement;
      const availWidth = Math.max(280, (scroller?.clientWidth || pdfContainerEl.clientWidth) - (window.innerWidth < 640 ? 20 : 48));
      const baseDpr = Math.min(window.devicePixelRatio || 1, 2.5);
      const total = pdfDoc.numPages || 0;
      const zoomFactor = zoomMode === 'fit' ? 1 : Math.max(0.5, Math.min(4, zoomMode));
      const maxPixels = 12_000_000;
      const pageMeta = new Map<number, { page: any; vp: any; cssW: number; cssH: number; safeDpr: number; wrap: HTMLDivElement }>();

      const firstPage = total > 0 ? await pdfDoc.getPage(1) : null;
      if (gen !== pdfRenderGen || !pdfContainerEl) return;
      const fallbackBaseVp = firstPage ? firstPage.getViewport({ scale: 1 }) : { width: 595, height: 842 };
      const fallbackFit = Math.max(0.35, Math.min(2.2, availWidth / fallbackBaseVp.width));
      const estW = Math.max(1, Math.round(fallbackBaseVp.width * fallbackFit * zoomFactor));
      const estH = Math.max(1, Math.round(fallbackBaseVp.height * fallbackFit * zoomFactor));

      const frag = document.createDocumentFragment();
      for (let pageNum = 1; pageNum <= total; pageNum++) {
        const wrap = document.createElement('div');
        wrap.dataset.page = String(pageNum);
        wrap.className = 'relative mx-auto shrink-0 overflow-hidden rounded-xl bg-white shadow-lg ring-1 ring-black/8 dark:ring-white/10';
        wrap.style.width = `${estW}px`;
        wrap.style.height = `${estH}px`;
        frag.appendChild(wrap);
        pageMeta.set(pageNum, { page: pageNum === 1 ? firstPage : null, vp: null, cssW: estW, cssH: estH, safeDpr: 1, wrap });
      }
      pdfContainerEl.appendChild(frag);
      const refreshPageOffsets = () => {
        if (!pdfContainerEl) return;
        const offsets: Array<{ page: number; top: number }> = [];
        for (const [pNum, meta] of pageMeta) {
          offsets.push({ page: pNum, top: meta.wrap.offsetTop });
        }
        offsets.sort((a, b) => a.page - b.page);
        pdfPageOffsets = offsets;
      };
      refreshPageOffsets();

      const renderOne = async (pageNum: number) => {
        if (gen !== pdfRenderGen || !pdfDoc || pdfRenderedPages.has(pageNum)) return;
        const entry = pageMeta.get(pageNum);
        if (!entry) return;
        pdfRenderedPages.add(pageNum);
        try {
          const page = entry.page || (await pdfDoc.getPage(pageNum));
          if (gen !== pdfRenderGen || !pdfRenderedPages.has(pageNum)) return;
          entry.page = page;
          const baseVp = page.getViewport({ scale: 1 });
          const fitScale = Math.max(0.35, Math.min(2.2, availWidth / baseVp.width));
          const vp = page.getViewport({ scale: fitScale * zoomFactor });
          const safeDpr = Math.max(1, Math.min(baseDpr, Math.sqrt(maxPixels / Math.max(1, vp.width * vp.height))));
          const cssW = Math.max(1, Math.round(vp.width));
          const cssH = Math.max(1, Math.round(vp.height));
          entry.vp = vp;
          entry.cssW = cssW;
          entry.cssH = cssH;
          entry.safeDpr = safeDpr;
          entry.wrap.style.width = `${cssW}px`;
          entry.wrap.style.height = `${cssH}px`;
          refreshPageOffsets();

          const canvas = document.createElement('canvas');
          canvas.width = Math.max(1, Math.round(cssW * safeDpr));
          canvas.height = Math.max(1, Math.round(cssH * safeDpr));
          canvas.style.width = `${cssW}px`;
          canvas.style.height = `${cssH}px`;
          canvas.style.display = 'block';
          entry.wrap.innerHTML = '';
          entry.wrap.appendChild(canvas);

          const ctx = canvas.getContext('2d');
          if (ctx) {
            ctx.setTransform(safeDpr, 0, 0, safeDpr, 0, 0);
            const task = page.render({ canvasContext: ctx, viewport: vp });
            activePdfRenderTasks.set(pageNum, task);
            try {
              await task.promise;
            } finally {
              if (activePdfRenderTasks.get(pageNum) === task) {
                activePdfRenderTasks.delete(pageNum);
              }
            }
          }
        } catch (e: unknown) {
          pdfRenderedPages.delete(pageNum);
          if (gen === pdfRenderGen && (e as any)?.name !== 'RenderingCancelledException') {
            error = appStore.err(e instanceof Error ? e.message : appStore.t('office.pdfRenderFail'));
          }
        }
      };

      const recycleFar = (centerPage: number) => {
        for (const num of Array.from(pdfRenderedPages)) {
          if (Math.abs(num - centerPage) > 5) {
            const rt = activePdfRenderTasks.get(num);
            if (rt) {
              try { rt.cancel?.(); } catch {}
              activePdfRenderTasks.delete(num);
            }
            const entry = pageMeta.get(num);
            if (entry) {
              const oldCanvas = entry.wrap.querySelector('canvas');
              if (oldCanvas) {
                oldCanvas.width = 0;
                oldCanvas.height = 0;
              }
              entry.wrap.innerHTML = '';
              try { entry.page?.cleanup?.(); } catch {}
            }
            pdfRenderedPages.delete(num);
          }
        }
      };

      if (typeof IntersectionObserver !== 'undefined') {
        pdfObserver = new IntersectionObserver(
          (obsEntries) => {
            if (gen !== pdfRenderGen) return;
            for (const oe of obsEntries) {
              if (!oe.isIntersecting) continue;
              const num = Number((oe.target as HTMLElement).dataset.page || 0);
              if (num > 0) {
                void renderOne(num);
                recycleFar(num);
              }
            }
          },
          { root: scroller || null, rootMargin: '800px 0px' }
        );
        for (const entry of pageMeta.values()) {
          pdfObserver.observe(entry.wrap);
        }
      } else {
        for (let pageNum = 1; pageNum <= total; pageNum++) {
          if (gen !== pdfRenderGen) return;
          await renderOne(pageNum);
        }
      }
      if (total > 0) void renderOne(Math.min(total, Math.max(1, pdfCurrentPage)));
    } catch (e: unknown) {
      if (gen === pdfRenderGen && (e as any)?.name !== 'RenderingCancelledException') {
        error = appStore.err(e instanceof Error ? e.message : appStore.t('office.pdfRenderFail'));
      }
    }
  }

  function onPdfScroll(e: Event) {
    const scroller = e.currentTarget as HTMLDivElement;
    if (!pdfContainerEl || !pdfPageCount || pdfScrollRaf !== null) return;
    pdfScrollRaf = requestAnimationFrame(() => {
      pdfScrollRaf = null;
      if (!pdfContainerEl || !pdfPageCount) return;
      const midY = scroller.scrollTop + scroller.clientHeight * 0.35;
      let current = 1;
      const offsets = pdfPageOffsets;
      if (offsets.length > 0) {
        let lo = 0;
        let hi = offsets.length - 1;
        while (lo <= hi) {
          const mid = (lo + hi) >> 1;
          if (offsets[mid].top <= midY) {
            current = offsets[mid].page;
            lo = mid + 1;
          } else {
            hi = mid - 1;
          }
        }
      }
      if (current !== pdfCurrentPage) pdfCurrentPage = current;
    });
  }

  function stepPdfZoom(delta: number) {
    const cur = pdfZoom === 'fit' ? 1 : pdfZoom;
    const next = Math.round(Math.max(0.6, Math.min(2.4, cur + delta)) * 100) / 100;
    pdfZoom = Math.abs(next - 1) < 0.05 ? 'fit' : next;
  }

  $effect(() => {
    const z = pdfZoom;
    if (!loading && !error && !useOnlyOffice && kind === 'pdf' && pdfDoc && pdfContainerEl) {
      void renderPdfPages(z);
      let lastW = pdfContainerEl.clientWidth;
      let resizeTimer: ReturnType<typeof setTimeout> | null = null;
      const ro = typeof ResizeObserver !== 'undefined'
        ? new ResizeObserver(() => {
            if (!pdfContainerEl || z !== 'fit') return;
            const nextW = pdfContainerEl.clientWidth;
            if (Math.abs(nextW - lastW) < 24) return;
            lastW = nextW;
            if (resizeTimer) clearTimeout(resizeTimer);
            resizeTimer = setTimeout(() => {
              if (!isDestroyed && pdfDoc && pdfContainerEl) void renderPdfPages('fit');
            }, 160);
          })
        : null;
      ro?.observe(pdfContainerEl);
      return () => {
        if (resizeTimer) clearTimeout(resizeTimer);
        ro?.disconnect();
      };
    }
  });

  onDestroy(() => {
    isDestroyed = true;
    saveAbortCtrl?.abort();
    saveAbortCtrl = null;
    if (appStore.backHandler === docBackHandler) {
      appStore.backHandler = null;
    }
    if (ooInitTimer) {
      clearTimeout(ooInitTimer);
      ooInitTimer = null;
    }
    if (ooInstance?.destroyEditor) {
      try {
        ooInstance.destroyEditor();
      } catch {}
      ooInstance = null;
    }
    if (pdfScrollRaf !== null) {
      cancelAnimationFrame(pdfScrollRaf);
      pdfScrollRaf = null;
    }
    pdfRenderGen++;
    cancelPdfRenderTasks();
    if (activePdfLoadingTask) {
      try { void activePdfLoadingTask.destroy(); } catch {}
      activePdfLoadingTask = null;
    }
    if (pdfDoc) {
      const d = pdfDoc;
      pdfDoc = null;
      try {
        void Promise.resolve(d.destroy?.()).catch(() => {});
      } catch {}
    }
    clearBlobUrls();
  });
</script>

<svelte:window onkeydown={onWindowKeyDown} onbeforeunload={onBeforeUnload} />

<div class="flex h-dvh flex-col overflow-hidden bg-[var(--bg-page)] text-[var(--text-primary)]">
  <!-- 顶部显式工具栏：状态指示 + 右上角显式“编辑” / “保存”按钮 -->
  <header class="glass-toolbar is-scrolled k-view-enter z-20 shrink-0 pt-[env(safe-area-inset-top,0px)]">
    <div class="flex h-13 items-center justify-between gap-2 px-3 sm:px-5">
    <div class="flex min-w-0 items-center gap-2.5">
      <button
        type="button"
        onclick={() => {
          if (dirty) {
            discardConfirm = 'close';
            return;
          }
          performCloseDoc();
        }}
        class="k-tap flex h-8 w-8 shrink-0 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/10"
        title={appStore.t('common.back')}
      >
        <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M19 12H5M12 19l-7-7 7-7" /></svg>
      </button>

      <div class="min-w-0 flex-1">
        <div class="flex min-w-0 items-center gap-1.5 sm:gap-2">
          <span class="min-w-0 truncate text-sm font-semibold">{fileName}</span>
          {#if editMode}
            <span class="hidden shrink-0 rounded-full bg-[var(--accent-15)] px-2 py-0.5 text-[11px] font-medium text-[var(--accent)] sm:inline-block">
              {appStore.t('doc.editingBadge')}
            </span>
          {/if}
          {#if dirty}
            <span class="h-2 w-2 shrink-0 rounded-full bg-amber-500 sm:hidden" title={appStore.t('doc.unsaved')}></span>
            <span class="hidden shrink-0 rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-600 sm:inline-block dark:text-amber-400">
              {appStore.t('doc.unsaved')}
            </span>
          {/if}
        </div>

        {#if saveMessage}
          <div
            class="truncate text-[11px] {saveState === 'error'
              ? 'text-red-500 dark:text-red-400'
              : saveState === 'reconnecting'
                ? 'text-amber-600 dark:text-amber-400'
                : saveState === 'verified'
                  ? 'text-emerald-600 dark:text-emerald-400'
                  : 'opacity-65'}"
          >
            {saveMessage}
          </div>
        {/if}
      </div>
    </div>

    <div class="flex shrink-0 items-center gap-1.5 text-xs">
      {#if kind === 'pdf'}
        {#if pdfPageCount > 0}
          <span class="hidden rounded-full bg-black/6 px-2.5 py-1 text-[11px] tabular-nums opacity-75 sm:inline-block dark:bg-white/10">
            {pdfCurrentPage} / {pdfPageCount}
          </span>
        {/if}
        <div class="flex items-center rounded-full bg-black/6 p-0.5 dark:bg-white/10">
          <button
            type="button"
            disabled={loading || Boolean(error)}
            onclick={() => stepPdfZoom(-0.2)}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-full leading-none hover:bg-black/8 disabled:opacity-40 dark:hover:bg-white/12"
            title={appStore.t('office.zoomOut')}
          >−</button>
          <button
            type="button"
            disabled={loading || Boolean(error)}
            onclick={() => (pdfZoom = 'fit')}
            class="k-tap h-7 rounded-full px-2 text-[11px] font-medium tabular-nums hover:bg-black/8 disabled:opacity-40 dark:hover:bg-white/12"
            title={appStore.t('office.fitWidth')}
          >{pdfZoom === 'fit' ? appStore.t('office.fit') : `${Math.round(pdfZoom * 100)}%`}</button>
          <button
            type="button"
            disabled={loading || Boolean(error)}
            onclick={() => stepPdfZoom(0.2)}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-full leading-none hover:bg-black/8 disabled:opacity-40 dark:hover:bg-white/12"
            title={appStore.t('office.zoomIn')}
          >+</button>
        </div>
        <a
          href={`/api/v1/fs/raw?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}&download=1`}
          download={fileName}
          class="k-pill k-tap flex h-8 w-8 items-center justify-center gap-1 rounded-full bg-[var(--accent)] font-medium text-white shadow hover:brightness-110 sm:w-auto sm:px-3"
          title={appStore.t('office.downloadPdf')}
        >
          <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>
          <span class="hidden sm:inline">{appStore.t('office.download')}</span>
        </a>
      {:else}
        <a
          href={`/api/v1/fs/raw?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}&download=1`}
          download={fileName}
          class="k-tap flex h-8 w-8 items-center justify-center rounded-full bg-black/6 hover:bg-black/10 dark:bg-white/10 dark:hover:bg-white/15"
          title={appStore.t('office.download')}
          aria-label={appStore.t('office.download')}
        >
          <svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>
        </a>
        {#if !isReadonly}
        {#if !editMode}
          <button
            type="button"
            onclick={enterEditMode}
            disabled={loading || Boolean(error)}
            class="k-pill k-tap flex h-8 items-center gap-1.5 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow hover:brightness-110 disabled:opacity-45"
          >
            <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 20h9" /><path d="M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4Z" /></svg>
            <span>{appStore.t('common.edit')}</span>
          </button>
        {:else}
          <button
            type="button"
            onclick={cancelEditMode}
            disabled={saving}
            class="k-pill k-tap h-8 rounded-full bg-black/6 px-3.5 font-medium dark:bg-white/10"
          >{appStore.t('doc.exitEdit')}</button>
          {#if !useOnlyOffice}
            <button
              type="button"
              onclick={() => void saveWithReconnect()}
              disabled={saving}
              title={`${appStore.t('common.save')} (${formatShortcut('save')})`}
              class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
            >{saving ? appStore.t('doc.savingShort') : appStore.t('common.save')}</button>
          {/if}
        {/if}
        {/if}
      {/if}
    </div>
    </div>
  </header>

  <!-- 主文档工作区 -->
  <div class="relative flex min-h-0 flex-1 flex-col overflow-hidden">
    {#if loading}
      <div class="pointer-events-none fixed inset-0 z-10 flex items-center justify-center"><ActivitySpinner class="h-7 w-7 opacity-75" label={appStore.t('app.loading')} /></div>
    {:else if error}
      <div class="mx-auto my-auto max-w-md space-y-3 rounded-xl border border-red-500/30 bg-red-500/10 p-6 text-center text-xs text-red-600 dark:text-red-400">
        <div class="text-sm font-semibold">{appStore.t('doc.openError')}</div>
        <p>{error}</p>
      </div>
    {:else if useOnlyOffice}
      <div id="korafs-oo-host" class="h-full w-full flex-1"></div>
    {:else if kind === 'pdf'}
      <div
        onscroll={onPdfScroll}
        class="relative flex-1 overflow-auto bg-black/[0.04] px-2 py-3 sm:px-6 sm:py-5 dark:bg-black/30"
      >
        {#if pdfPageCount > 0}
          <div class="pointer-events-none fixed right-3 z-20 rounded-full bg-black/70 px-2.5 py-1 text-[11px] font-medium text-white tabular-nums backdrop-blur-md sm:hidden" style="bottom: calc(1rem + env(safe-area-inset-bottom, 0px));">
            {pdfCurrentPage} / {pdfPageCount}
          </div>
        {/if}
        <div bind:this={pdfContainerEl} class="k-view-enter mx-auto flex w-fit min-w-full flex-col gap-3 sm:gap-4"></div>
      </div>
    {:else if kind === 'markdown' || kind === 'text'}
      <div class="mx-auto flex w-full max-w-4xl flex-1 flex-col overflow-y-auto p-4 text-sm sm:p-8">
        <div class="glass-panel k-view-enter flex min-h-full flex-1 flex-col rounded-xl p-5 sm:p-8">
          {#if editMode}
            <textarea
              bind:value={textContent}
              oninput={() => {
                dirty = true;
                saveState = 'idle';
              }}
              spellcheck="false"
              class="min-h-[calc(100dvh-11.5rem)] w-full flex-1 resize-none bg-transparent font-mono text-[13px] leading-relaxed outline-none"
            ></textarea>
          {:else if kind === 'markdown'}
            <article class="space-y-1">
              {@html renderMarkdownHtml(textContent)}
            </article>
          {:else}
            <pre class="min-h-full overflow-x-auto font-mono text-[13px] leading-relaxed whitespace-pre-wrap">{textContent}</pre>
          {/if}
        </div>
      </div>
    {:else if kind === 'sheet'}
      {@const activeSheet = sheets[activeSheetIdx]}
      <div class="k-view-enter flex-1 overflow-auto p-3 sm:p-4">
        {#if activeSheet}
          <table class="min-w-full border-collapse text-xs">
            <thead>
              <tr>
                <th class="sticky top-0 left-0 z-20 w-10 border border-black/10 bg-[var(--bg-page)] px-2 py-1.5 text-center font-medium text-[var(--text-secondary)] dark:border-white/12">#</th>
                {#each activeSheet.rows[0] || [] as _, cIdx}
                  <th class="sticky top-0 z-10 border border-black/10 bg-[var(--bg-page)] px-3 py-1.5 text-left font-semibold text-[var(--text-secondary)] dark:border-white/12">
                    {colRefFn ? colRefFn(cIdx) : ''}
                  </th>
                {/each}
              </tr>
            </thead>
            <tbody>
              {#each activeSheet.rows as row, rIdx}
                <tr>
                  <td class="sticky left-0 z-10 border border-black/10 bg-[var(--bg-page)] px-2 py-1 text-center font-mono text-[11px] text-[var(--text-secondary)] dark:border-white/10">
                    {rIdx + 1}
                  </td>
                  {#each row as cell, cIdx}
                    <td class="min-w-28 border border-black/10 p-0 dark:border-white/10">
                      {#if editMode}
                        <input
                          value={cell}
                          oninput={(ev) => {
                            const val = (ev.currentTarget as HTMLInputElement).value;
                            const nextSheets = [...sheets];
                            const cur = nextSheets[activeSheetIdx];
                            if (cur) {
                              const nextRows = [...cur.rows];
                              const nextRow = [...nextRows[rIdx]];
                              nextRow[cIdx] = val;
                              nextRows[rIdx] = nextRow;
                              nextSheets[activeSheetIdx] = { ...cur, rows: nextRows };
                              sheets = nextSheets;
                            }
                            dirty = true;
                            saveState = 'idle';
                          }}
                          class="w-full bg-transparent px-2.5 py-1.5 text-xs outline-none focus:bg-[var(--accent-10)]"
                        />
                      {:else}
                        <div class="px-2.5 py-1.5 whitespace-pre-wrap">{cell}</div>
                      {/if}
                    </td>
                  {/each}
                </tr>
              {/each}
            </tbody>
          </table>
        {/if}
      </div>
      {#if sheets.length > 0 || editMode}
        <div class="flex shrink-0 items-center justify-between gap-2 overflow-x-auto border-t border-black/8 px-4 py-2 pb-[calc(0.5rem+env(safe-area-inset-bottom,0px))] text-xs dark:border-white/10">
          <div class="flex items-center gap-1.5">
            {#each sheets as s, idx}
              <button
                type="button"
                onclick={() => (activeSheetIdx = idx)}
                class="k-pill k-tap h-7 shrink-0 rounded-full px-3.5 font-medium {activeSheetIdx === idx
                  ? 'bg-[var(--accent)] text-white'
                  : 'bg-black/6 dark:bg-white/10'}"
              >{s.name}</button>
            {/each}
          </div>
          {#if editMode}
            <div class="flex shrink-0 items-center gap-1.5">
              <button type="button" onclick={addSheetRow} class="k-pill k-tap h-7 rounded-full bg-black/6 px-3 dark:bg-white/10">+ {appStore.t('doc.addRow')}</button>
              <button type="button" onclick={addSheetCol} class="k-pill k-tap h-7 rounded-full bg-black/6 px-3 dark:bg-white/10">+ {appStore.t('doc.addCol')}</button>
            </div>
          {/if}
        </div>
      {/if}
    {:else if kind === 'word'}
      <div class="flex-1 overflow-y-auto p-4 sm:p-8">
        <div class="glass-panel k-view-enter mx-auto max-w-3xl space-y-3 rounded-xl p-6 shadow-xl sm:p-10">
          {#if editMode}
            {#each docxBlocks as blk, bIdx}
              <textarea
                rows={Math.max(1, Math.ceil((blk.text.length || 1) / 48))}
                value={blk.text}
                oninput={(ev) => {
                  docxBlocks[bIdx].text = (ev.currentTarget as HTMLTextAreaElement).value;
                  dirty = true;
                  saveState = 'idle';
                }}
                class="-mx-2 w-[calc(100%+1rem)] resize-none rounded-lg border border-transparent bg-transparent px-2 py-0.5 outline-none transition focus:border-[var(--accent-40)] focus:bg-black/[0.02] dark:focus:bg-white/[0.03] {blk.style === 'h1'
                  ? 'pt-2 text-2xl font-bold'
                  : blk.style === 'h2'
                    ? 'pt-1.5 text-xl font-semibold'
                    : blk.style === 'h3'
                      ? 'pt-1 text-base font-semibold'
                      : 'text-sm leading-7'}"
              ></textarea>
            {/each}
            <div class="pt-2">
              <button type="button" onclick={addWordParagraph} class="k-pill k-tap h-7 rounded-full bg-black/6 px-3 text-xs dark:bg-white/10">
                + {appStore.t('doc.addParagraph')}
              </button>
            </div>
          {:else}
            {#each docxBlocks as blk}
              {#if blk.style === 'h1'}
                <h1 class="pt-2 text-2xl font-bold">{blk.text}</h1>
              {:else if blk.style === 'h2'}
                <h2 class="pt-1.5 text-xl font-semibold">{blk.text}</h2>
              {:else if blk.style === 'h3'}
                <h3 class="pt-1 text-base font-semibold">{blk.text}</h3>
              {:else if blk.text.trim()}
                <p class="text-sm leading-7 whitespace-pre-wrap">{blk.text}</p>
              {:else}
                <div class="h-2"></div>
              {/if}
            {/each}
          {/if}

          {#each docxTables as tbl}
            <div class="my-4 overflow-x-auto">
              <table class="w-full border-collapse text-xs">
                <tbody>
                  {#each tbl.rows as r}
                    <tr>
                      {#each r as c}
                        <td class="border border-black/15 px-3 py-2 dark:border-white/15">{c}</td>
                      {/each}
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/each}

          {#if docxImages.length > 0}
            <div class="grid grid-cols-1 gap-4 pt-3 sm:grid-cols-2">
              {#each docxImages as imgUrl}
                <img src={imgUrl} alt="doc-media" class="max-h-80 w-full rounded-2xl object-contain" />
              {/each}
            </div>
          {/if}
        </div>
      </div>
    {:else if kind === 'slide'}
      {@const curSlide = slides[activeSlideIdx]}
      <div class="flex min-h-0 flex-1 flex-col sm:flex-row">
        <!-- 左侧幻灯片缩略导航 -->
        <aside class="flex shrink-0 gap-2 overflow-x-auto border-b border-black/8 p-3 sm:w-52 sm:flex-col sm:overflow-y-auto sm:border-r sm:border-b-0 dark:border-white/10">
          {#each slides as sl, idx}
            <button
              type="button"
              onclick={() => (activeSlideIdx = idx)}
              class="k-tap flex w-36 shrink-0 flex-col gap-1 rounded-2xl border p-2.5 text-left text-xs transition sm:w-full {activeSlideIdx === idx
                ? 'border-[var(--accent)] bg-[var(--accent-12)]'
                : 'border-black/8 bg-black/[0.03] dark:border-white/10 dark:bg-white/[0.03]'}"
            >
              <span class="font-semibold opacity-75">{appStore.t('office.slideLabel', { n: sl.number })}</span>
              <span class="line-clamp-2 text-[11px] opacity-65">{sl.texts[0] || '—'}</span>
            </button>
          {/each}
        </aside>

        <!-- 当前幻灯片主舞台 -->
        <div class="flex min-h-0 flex-1 flex-col items-center overflow-y-auto p-4 sm:p-8">
          {#if curSlide}
            <div class="flex w-full max-w-4xl flex-col gap-3 my-auto">
              <div class="glass-panel k-view-enter flex min-h-[320px] sm:min-h-[460px] w-full flex-col gap-5 rounded-xl p-6 shadow-lg sm:p-10">
                {#if curSlide.texts.length > 0}
                  <div class="space-y-3">
                    {#if editMode}
                      {#each curSlide.texts as txt, tIdx}
                        <textarea
                          rows={Math.max(1, Math.ceil((txt.length || 1) / 42))}
                          value={txt}
                          oninput={(ev) => {
                            slides[activeSlideIdx].texts[tIdx] = (ev.currentTarget as HTMLTextAreaElement).value;
                            dirty = true;
                            saveState = 'idle';
                          }}
                          class="-mx-2 w-[calc(100%+1rem)] resize-none rounded-xl border border-dashed border-black/15 bg-transparent px-2 py-1 outline-none transition focus:border-[var(--accent)] dark:border-white/15 {tIdx === 0 ? 'text-xl sm:text-2xl font-bold' : 'text-sm sm:text-base leading-relaxed opacity-90'}"
                        ></textarea>
                      {/each}
                    {:else}
                      {#each curSlide.texts as txt, tIdx}
                        <div class="break-words whitespace-pre-wrap {tIdx === 0 ? 'text-xl sm:text-2xl font-bold' : 'text-sm sm:text-base leading-relaxed opacity-90'}">
                          {txt}
                        </div>
                      {/each}
                    {/if}
                  </div>
                {/if}

                {#if curSlide.tables.length > 0}
                  <div class="space-y-3">
                    {#each curSlide.tables as tbl}
                      <div class="overflow-x-auto rounded-xl">
                        <table class="w-full border-collapse text-xs sm:text-[13px]">
                          <tbody>
                            {#each tbl as row, rIdx}
                              <tr class={rIdx === 0 ? 'bg-black/[0.05] font-semibold dark:bg-white/[0.07]' : ''}>
                                {#each row as cell}
                                  <td class="border border-black/12 px-3 py-2 align-top whitespace-pre-wrap dark:border-white/12">{cell}</td>
                                {/each}
                              </tr>
                            {/each}
                          </tbody>
                        </table>
                      </div>
                    {/each}
                  </div>
                {/if}

                {#if curSlide.images.length > 0}
                  <div class="flex flex-wrap items-center justify-center gap-4 pt-1">
                    {#each curSlide.images as sImg}
                      <img src={sImg} alt="slide-media" class="max-h-72 max-w-full rounded-2xl object-contain" />
                    {/each}
                  </div>
                {/if}

                {#if curSlide.texts.length === 0 && curSlide.tables.length === 0 && curSlide.images.length === 0}
                  <div class="my-auto text-center text-sm opacity-50">—</div>
                {/if}
              </div>

              {#if curSlide.notes}
                <div class="rounded-2xl border border-black/8 bg-black/[0.03] px-4 py-3 text-xs leading-relaxed opacity-80 whitespace-pre-wrap dark:border-white/10 dark:bg-white/[0.04]">
                  {curSlide.notes}
                </div>
              {/if}

              <div class="flex items-center justify-between px-1 text-xs opacity-65 tabular-nums">
                <span>{appStore.t('office.slideLabel', { n: curSlide.number })} / {slides.length}</span>
                <div class="flex gap-2">
                  <button
                    type="button"
                    disabled={activeSlideIdx === 0}
                    onclick={() => (activeSlideIdx = Math.max(0, activeSlideIdx - 1))}
                    class="k-pill k-tap h-8 rounded-full bg-black/6 px-3.5 disabled:opacity-35 dark:bg-white/10"
                  >←</button>
                  <button
                    type="button"
                    disabled={activeSlideIdx >= slides.length - 1}
                    onclick={() => (activeSlideIdx = Math.min(slides.length - 1, activeSlideIdx + 1))}
                    class="k-pill k-tap h-8 rounded-full bg-black/6 px-3.5 disabled:opacity-35 dark:bg-white/10"
                  >→</button>
                </div>
              </div>
            </div>
          {:else}
            <div class="text-sm opacity-60">{appStore.t('doc.emptySlides')}</div>
          {/if}
        </div>
      </div>
    {/if}
  </div>
</div>

{#if discardConfirm}
  <div
    use:portal
    use:backdropClose={() => (discardConfirm = null)}
    class="k-anim-backdrop fixed inset-0 z-[80] flex items-center justify-center bg-black/55 p-4"
    role="dialog"
    aria-modal="true"
  >
    <div class="glass-float k-anim-modal w-full max-w-sm space-y-4 rounded-xl p-5 shadow-lg">
      <div class="space-y-1">
        <div class="text-sm font-semibold">{appStore.t('doc.discardConfirm')}</div>
      </div>
      <div class="flex justify-end gap-2 text-xs">
        <button
          type="button"
          onclick={() => (discardConfirm = null)}
          class="k-pill k-tap h-8 rounded-full px-4 opacity-75 hover:bg-black/8 hover:opacity-100 dark:hover:bg-white/10"
        >{appStore.t('common.cancel')}</button>
        <button
          type="button"
          onclick={() => {
            const act = discardConfirm;
            discardConfirm = null;
            if (act === 'cancelEdit') void performCancelEditMode();
            else if (act === 'close') performCloseDoc();
          }}
          class="k-pill k-tap h-8 rounded-full bg-red-600 px-4 font-medium text-white shadow hover:bg-red-500"
        >{appStore.t('common.confirm')}</button>
      </div>
    </div>
  </div>
{/if}

{#if staleConflict}
  <StaleVersionConfirm
    {fileName}
    {baseMtime}
    {baseSize}
    remoteMtime={staleConflict.currentMtime}
    remoteSize={staleConflict.currentSize}
    remoteDeleted={staleConflict.deleted}
    busy={saving}
    onSaveCopy={() => void handleStaleSaveCopy()}
    onForceOverwrite={() => void handleStaleForceOverwrite()}
    onReloadLatest={() => void handleStaleReloadLatest()}
    onCancel={() => { if (!saving) staleConflict = null; }}
  />
{/if}
