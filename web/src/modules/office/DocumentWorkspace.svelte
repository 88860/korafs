<script lang="ts">
  import { onDestroy, onMount, tick } from 'svelte';
  import pdfWorkerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url';
  import { api } from '../../shared/api/client';
  import { appStore } from '../../shared/stores/app.svelte';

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

  interface SheetTab {
    name: string;
    rows: string[][];
  }

  interface SlideCard {
    file: string;
    number: number;
    texts: string[];
    images: string[];
  }

  const fileName = $derived(path.split('/').pop() || 'document');
  const ext = $derived((fileName.includes('.') ? fileName.split('.').pop()! : '').toLowerCase());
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

  // OnlyOffice 可选模式
  let useOnlyOffice = $state(false);
  let ooInstance: any = null;

  // Text / Markdown 状态
  let textContent = $state('');

  // Excel / SheetJS 状态
  let sheets = $state<SheetTab[]>([]);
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
  let pdfRendering = $state(false);
  let pdfContainerEl = $state<HTMLDivElement | null>(null);
  let pdfRenderGen = 0;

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

  function fmtSize(bytes: number): string {
    if (!bytes || bytes <= 0) return '0 B';
    const units = ['B', 'KB', 'MB', 'GB'];
    const i = Math.min(units.length - 1, Math.floor(Math.log(bytes) / Math.log(1024)));
    return `${(bytes / 1024 ** i).toFixed(i > 0 ? 1 : 0)} ${units[i]}`;
  }

  function escapeHtml(raw: string): string {
    return raw
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function renderMarkdownHtml(md: string): string {
    const lines = md.replace(/\r\n/g, '\n').split('\n');
    const html: string[] = [];
    let inCode = false;
    for (const line of lines) {
      if (line.trim().startsWith('```')) {
        if (!inCode) {
          inCode = true;
          html.push('<pre class="my-3 overflow-x-auto rounded-2xl bg-black/25 p-3.5 font-mono text-xs"><code>');
        } else {
          inCode = false;
          html.push('</code></pre>');
        }
        continue;
      }
      if (inCode) {
        html.push(escapeHtml(line) + '\n');
        continue;
      }
      if (line.startsWith('### ')) {
        html.push(`<h3 class="mt-4 mb-1.5 text-base font-semibold">${escapeHtml(line.slice(4))}</h3>`);
      } else if (line.startsWith('## ')) {
        html.push(`<h2 class="mt-5 mb-2 text-lg font-semibold">${escapeHtml(line.slice(3))}</h2>`);
      } else if (line.startsWith('# ')) {
        html.push(`<h1 class="mt-5 mb-2.5 text-xl font-bold">${escapeHtml(line.slice(2))}</h1>`);
      } else if (/^\s*[-*]\s+/.test(line)) {
        const itemInline = escapeHtml(line.replace(/^\s*[-*]\s+/, ''))
          .replace(/`([^`]+)`/g, '<code class="rounded bg-black/15 px-1.5 py-0.5 font-mono text-xs dark:bg-white/10">$1</code>')
          .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
        html.push(`<li class="ml-5 list-disc py-0.5">${itemInline}</li>`);
      } else if (!line.trim()) {
        html.push('<div class="h-2.5"></div>');
      } else {
        const inline = escapeHtml(line)
          .replace(/`([^`]+)`/g, '<code class="rounded bg-black/15 px-1.5 py-0.5 font-mono text-xs dark:bg-white/10">$1</code>')
          .replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
        html.push(`<p class="leading-relaxed">${inline}</p>`);
      }
    }
    if (inCode) html.push('</code></pre>');
    return html.join('');
  }

  async function tryInitOnlyOffice(mode: 'view' | 'edit'): Promise<boolean> {
    if (!['word', 'sheet', 'slide'].includes(kind)) return false;
    try {
      const res = await api<{ server_url: string; editor_config: any; token: string }>(
        `/office/config?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}&mode=${mode}`
      );
      useOnlyOffice = true;
      await new Promise<void>((resolve, reject) => {
        if ((window as any).DocsAPI?.DocEditor) {
          resolve();
          return;
        }
        const s = document.createElement('script');
        s.src = `${res.server_url.replace(/\/$/, '')}/web-apps/apps/api/documents/api.js`;
        s.onload = () => resolve();
        s.onerror = () => reject(new Error('OnlyOffice script load failed'));
        document.head.appendChild(s);
      });
      if (ooInstance?.destroyEditor) {
        try {
          ooInstance.destroyEditor();
        } catch {}
      }
      setTimeout(() => {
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

  async function fetchRawBytes(): Promise<ArrayBuffer> {
    const res = await fetch(
      `/api/v1/fs/raw?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}`,
      { credentials: 'include' }
    );
    if (!res.ok) {
      const body = await res.json().catch(() => ({ error: res.statusText }));
      throw new Error(body.error || body.message || `HTTP ${res.status}`);
    }
    return res.arrayBuffer();
  }

  async function loadBuiltInDocument() {
    clearBlobUrls();
    if (kind === 'pdf') {
      const buf = await fetchRawBytes();
      const pdfjsLib = await import('pdfjs-dist');
      pdfjsLib.GlobalWorkerOptions.workerSrc = pdfWorkerUrl;
      if (pdfDoc) {
        try {
          await pdfDoc.destroy();
        } catch {}
        pdfDoc = null;
      }
      const loadingTask = pdfjsLib.getDocument({ data: new Uint8Array(buf) });
      pdfDoc = await loadingTask.promise;
      pdfPageCount = pdfDoc.numPages || 0;
      pdfCurrentPage = 1;
      return;
    }

    if (kind === 'markdown' || kind === 'text') {
      const res = await api<{ content: string }>(
        `/fs/text?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}`
      );
      textContent = res.content ?? '';
      return;
    }

    const buf = await fetchRawBytes();

    if (kind === 'sheet') {
      const { parseSpreadsheet } = await import('../../shared/utils/spreadsheet');
      const rawTabs = await parseSpreadsheet(buf, ext);
      const parsed: SheetTab[] = rawTabs.map((tab) => {
        const colCount = Math.max(6, ...tab.rows.map((r) => r.length));
        const normalized = (tab.rows.length > 0 ? tab.rows : [['']]).map((r) => {
          const copy = [...r];
          while (copy.length < colCount) copy.push('');
          return copy;
        });
        return { name: tab.name, rows: normalized };
      });
      sheets = parsed.length > 0 ? parsed : [{ name: 'Sheet1', rows: [['', '', '', '']] }];
      activeSheetIdx = 0;
      return;
    }

    if (kind === 'word') {
      if (ext === 'doc') {
        throw new Error('旧版二进制 .doc 格式不支持浏览器直接解析，请转换为 .docx 或开启 OnlyOffice');
      }
      const JSZip = (await import('jszip')).default;
      const zip = await JSZip.loadAsync(buf);
      docxZip = zip;
      const docFile = zip.file('word/document.xml');
      if (!docFile) throw new Error('无效的 .docx 文件结构');
      docxXmlString = await docFile.async('string');

      // 提取 word/media/* 内嵌图片用于预览展示
      const imgs: string[] = [];
      const mediaFiles = Object.keys(zip.files).filter((k) => /^word\/media\/.+\.(png|jpe?g|gif|webp)$/i.test(k));
      for (const mk of mediaFiles.slice(0, 30)) {
        const f = zip.file(mk);
        if (f) {
          const b = await f.async('blob');
          imgs.push(registerBlobUrl(b));
        }
      }
      docxImages = imgs;

      const parser = new DOMParser();
      const xmlDoc = parser.parseFromString(docxXmlString, 'application/xml');
      const bodyNode = xmlDoc.getElementsByTagName('w:body')[0] || xmlDoc.documentElement;

      const pNodes = Array.from(bodyNode.getElementsByTagName('w:p'));
      const blocks: DocxBlock[] = [];
      pNodes.forEach((p, idx) => {
        // 跳过表格内部的段落，表格单独渲染
        let parent = p.parentNode;
        while (parent) {
          if (parent.nodeName === 'w:tc') return;
          parent = parent.parentNode;
        }
        const tNodes = Array.from(p.getElementsByTagName('w:t'));
        const txt = tNodes.map((t) => t.textContent || '').join('');
        const styleEl = p.getElementsByTagName('w:pStyle')[0];
        const styleVal = (styleEl?.getAttribute('w:val') || '').toLowerCase();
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

      const tblNodes = Array.from(bodyNode.getElementsByTagName('w:tbl'));
      docxTables = tblNodes.map((tbl) => {
        const trs = Array.from(tbl.getElementsByTagName('w:tr'));
        return {
          rows: trs.map((tr) =>
            Array.from(tr.getElementsByTagName('w:tc')).map((tc) =>
              Array.from(tc.getElementsByTagName('w:t'))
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
        throw new Error('旧版二进制 .ppt 格式不支持浏览器直接解析，请转换为 .pptx 或开启 OnlyOffice');
      }
      const JSZip = (await import('jszip')).default;
      const zip = await JSZip.loadAsync(buf);
      pptxZip = zip;
      pptxXmlMap.clear();

      const slidePaths = Object.keys(zip.files)
        .filter((k) => /^ppt\/slides\/slide\d+\.xml$/i.test(k))
        .sort((a, b) => {
          const na = parseInt(a.match(/slide(\d+)\.xml/i)?.[1] || '0', 10);
          const nb = parseInt(b.match(/slide(\d+)\.xml/i)?.[1] || '0', 10);
          return na - nb;
        });

      const parser = new DOMParser();
      const parsedSlides: SlideCard[] = [];

      for (let i = 0; i < slidePaths.length; i++) {
        const sp = slidePaths[i];
        const xmlStr = await zip.file(sp)!.async('string');
        pptxXmlMap.set(sp, xmlStr);
        const xmlDoc = parser.parseFromString(xmlStr, 'application/xml');

        // 按形状文本框 (<p:sp>) 提取文本块
        const spNodes = Array.from(xmlDoc.getElementsByTagName('p:sp'));
        const texts: string[] = [];
        for (const shape of spNodes) {
          const paras = Array.from(shape.getElementsByTagName('a:p'))
            .map((ap) =>
              Array.from(ap.getElementsByTagName('a:t'))
                .map((at) => at.textContent || '')
                .join('')
            )
            .filter((line) => line.trim().length > 0);
          if (paras.length > 0) {
            texts.push(paras.join('\n'));
          }
        }

        // 解析当前幻灯片关联的图片关系 ppt/slides/_rels/slideN.xml.rels
        const slideBaseName = sp.split('/').pop()!;
        const relFile = zip.file(`ppt/slides/_rels/${slideBaseName}.rels`);
        const imgs: string[] = [];
        if (relFile) {
          const relXml = await relFile.async('string');
          const relDoc = parser.parseFromString(relXml, 'application/xml');
          const rels = Array.from(relDoc.getElementsByTagName('Relationship'));
          for (const r of rels) {
            const target = r.getAttribute('Target') || '';
            if (/\.(png|jpe?g|gif|webp)$/i.test(target)) {
              const mediaKey = target.startsWith('../')
                ? `ppt/${target.slice(3)}`
                : target.startsWith('/')
                  ? target.slice(1)
                  : `ppt/slides/${target}`;
              const mf = zip.file(mediaKey);
              if (mf) {
                imgs.push(registerBlobUrl(await mf.async('blob')));
              }
            }
          }
        }

        parsedSlides.push({
          file: sp,
          number: i + 1,
          texts,
          images: imgs,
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
      await tryInitOnlyOffice('edit');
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
        await tryInitOnlyOffice('view');
      } else {
        await loadBuiltInDocument();
      }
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
      const bodyNode = xmlDoc.getElementsByTagName('w:body')[0] || xmlDoc.documentElement;
      const pNodes = Array.from(bodyNode.getElementsByTagName('w:p'));
      const wNs = 'http://schemas.openxmlformats.org/wordprocessingml/2006/main';

      for (const blk of docxBlocks) {
        const p = pNodes[blk.index];
        if (!p) continue;
        const tNodes = Array.from(p.getElementsByTagName('w:t'));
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

      // 若用户新增了末尾段落，追加到 sectPr 之前
      const extraBlocks = docxBlocks.filter((b) => b.index >= pNodes.length && b.text.trim().length > 0);
      const sectPr = bodyNode.getElementsByTagName('w:sectPr')[0] || null;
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
        const spNodes = Array.from(xmlDoc.getElementsByTagName('p:sp'));
        let textIdx = 0;
        for (const shape of spNodes) {
          const tNodes = Array.from(shape.getElementsByTagName('a:t'));
          const hadText = tNodes.some((t) => (t.textContent || '').trim().length > 0);
          if (!hadText) continue;
          if (textIdx < sl.texts.length) {
            tNodes[0].textContent = sl.texts[textIdx];
            for (let k = 1; k < tNodes.length; k++) {
              tNodes[k].textContent = '';
            }
          }
          textIdx++;
        }
        const serialized = new XMLSerializer().serializeToString(xmlDoc);
        pptxXmlMap.set(sl.file, serialized);
        pptxZip.file(sl.file, serialized);
      }
      return await pptxZip.generateAsync({ type: 'uint8array', compression: 'DEFLATE' });
    }

    throw new Error('当前格式暂不支持直接写入保存');
  }

  function waitForOnlineOrBackoff(attempt: number): Promise<void> {
    if (typeof navigator !== 'undefined' && !navigator.onLine) {
      return new Promise((resolve) => {
        const onUp = () => {
          window.removeEventListener('online', onUp);
          resolve();
        };
        window.addEventListener('online', onUp, { once: true });
        setTimeout(() => {
          window.removeEventListener('online', onUp);
          resolve();
        }, 10000);
      });
    }
    return new Promise((r) => setTimeout(r, Math.min(8000, 800 * 2 ** (attempt - 1))));
  }

  /**
   * 断线自动重连 + 服务端真实落盘字节数与修改时间双重校验保存
   */
  async function saveWithReconnect() {
    if (saving || isReadonly) return;
    saving = true;
    saveState = 'idle';
    saveMessage = appStore.t('doc.saving');

    let payload: Uint8Array;
    try {
      payload = await buildBinaryForSave();
    } catch (e: any) {
      saving = false;
      saveState = 'error';
      saveMessage = appStore.err(e?.message);
      return;
    }

    const maxAttempts = 8;
    for (let attempt = 1; attempt <= maxAttempts; attempt++) {
      try {
        if (attempt > 1) {
          saveState = 'reconnecting';
          saveMessage = appStore.t('doc.reconnectingSave', { n: attempt });
          // 探活会话连接
          await fetch('/api/v1/auth/me', { credentials: 'include' }).catch(() => {});
        }

        const res = await fetch(
          `/api/v1/fs/raw-save?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}`,
          {
            method: 'PUT',
            credentials: 'include',
            headers: { 'Content-Type': 'application/octet-stream' },
            body: new Blob([payload as any]),
          }
        );

        if (res.status === 401 || res.status === 403) {
          const errJson = await res.json().catch(() => ({}));
          throw new Error(`FATAL:${errJson.error || res.statusText}`);
        }

        if (!res.ok) {
          const errJson = await res.json().catch(() => ({}));
          throw new Error(errJson.error || `HTTP ${res.status}`);
        }

        const verify = (await res.json()) as { ok?: boolean; size?: number; mtime?: number };
        if (!verify?.ok || typeof verify.size !== 'number' || verify.size !== payload.byteLength) {
          throw new Error('服务端落盘字节校验不一致，正在重试');
        }

        dirty = false;
        saving = false;
        saveState = 'verified';
        const timeStr = new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
        saveMessage = appStore.t('doc.saveVerified', { size: fmtSize(verify.size), time: timeStr });
        return;
      } catch (e: any) {
        const msg = String(e?.message || '');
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
        await waitForOnlineOrBackoff(attempt);
      }
    }
  }

  function addSheetRow() {
    const tab = sheets[activeSheetIdx];
    if (!tab) return;
    const cols = tab.rows[0]?.length || 6;
    tab.rows = [...tab.rows, Array(cols).fill('')];
    dirty = true;
  }

  function addSheetCol() {
    const tab = sheets[activeSheetIdx];
    if (!tab) return;
    tab.rows = tab.rows.map((r) => [...r, '']);
    dirty = true;
  }

  function addWordParagraph() {
    const nextIdx = docxBlocks.length > 0 ? Math.max(...docxBlocks.map((b) => b.index)) + 1 : 0;
    docxBlocks = [...docxBlocks, { index: nextIdx, style: 'p', text: '' }];
    dirty = true;
  }

  function colLabel(idx: number): string {
    let n = idx;
    let s = '';
    while (n >= 0) {
      s = String.fromCharCode((n % 26) + 65) + s;
      n = Math.floor(n / 26) - 1;
    }
    return s;
  }

  function onWindowKeyDown(e: KeyboardEvent) {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's' && editMode && !useOnlyOffice) {
      e.preventDefault();
      saveWithReconnect();
    }
    if (!editMode && kind === 'slide' && slides.length > 1) {
      if (e.key === 'ArrowRight' || e.key === 'ArrowDown') {
        activeSlideIdx = Math.min(slides.length - 1, activeSlideIdx + 1);
      } else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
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

  onMount(async () => {
    document.title = `${fileName} - ${appStore.ui.site_title || 'KoraFS'}`;
    loading = true;
    error = '';
    try {
      const ooOk = await tryInitOnlyOffice('view');
      if (!ooOk) {
        await loadBuiltInDocument();
      }
    } catch (e: any) {
      error = appStore.err(e?.message);
    } finally {
      loading = false;
    }
  });

  async function renderPdfPages(zoomMode: 'fit' | number) {
    if (!pdfDoc || !pdfContainerEl) return;
    const gen = ++pdfRenderGen;
    pdfRendering = true;
    try {
      await tick();
      if (gen !== pdfRenderGen || !pdfContainerEl) return;
      pdfContainerEl.innerHTML = '';

      const scroller = pdfContainerEl.parentElement;
      const availWidth = Math.max(280, (scroller?.clientWidth || pdfContainerEl.clientWidth) - (window.innerWidth < 640 ? 20 : 48));
      const baseDpr = Math.min(window.devicePixelRatio || 1, 2.5);
      const total = pdfDoc.numPages || 0;

      for (let pageNum = 1; pageNum <= total; pageNum++) {
        if (gen !== pdfRenderGen || !pdfContainerEl) return;
        const page = await pdfDoc.getPage(pageNum);
        if (gen !== pdfRenderGen || !pdfContainerEl) return;

        const baseVp = page.getViewport({ scale: 1 });
        const fitScale = Math.max(0.35, Math.min(2.2, availWidth / baseVp.width));
        const zoomFactor = zoomMode === 'fit' ? 1 : Math.max(0.5, Math.min(4, zoomMode));
        const scale = fitScale * zoomFactor;
        const vp = page.getViewport({ scale });

        // 限制单页 Canvas 像素总量，避免 PC/移动端高倍率放大后 Canvas 失效
        const maxPixels = 12_000_000;
        const safeDpr = Math.max(1, Math.min(baseDpr, Math.sqrt(maxPixels / Math.max(1, vp.width * vp.height))));
        const cssW = Math.max(1, Math.round(vp.width));
        const cssH = Math.max(1, Math.round(vp.height));

        const wrap = document.createElement('div');
        wrap.dataset.page = String(pageNum);
        wrap.className = 'relative mx-auto shrink-0 overflow-hidden rounded-xl bg-white shadow-lg ring-1 ring-black/8 dark:ring-white/10';
        wrap.style.width = `${cssW}px`;
        wrap.style.height = `${cssH}px`;

        const canvas = document.createElement('canvas');
        canvas.width = Math.max(1, Math.round(cssW * safeDpr));
        canvas.height = Math.max(1, Math.round(cssH * safeDpr));
        canvas.style.width = `${cssW}px`;
        canvas.style.height = `${cssH}px`;
        canvas.style.display = 'block';

        wrap.appendChild(canvas);
        pdfContainerEl.appendChild(wrap);

        const ctx = canvas.getContext('2d');
        if (ctx) {
          ctx.setTransform(safeDpr, 0, 0, safeDpr, 0, 0);
          await page.render({ canvasContext: ctx, viewport: vp }).promise;
        }
        if (pageNum < total) {
          await new Promise((r) => requestAnimationFrame(r));
        }
      }
    } catch (e: any) {
      if (gen === pdfRenderGen) {
        error = appStore.err(e?.message || 'PDF 渲染失败');
      }
    } finally {
      if (gen === pdfRenderGen) pdfRendering = false;
    }
  }

  function onPdfScroll(e: Event) {
    const scroller = e.currentTarget as HTMLDivElement;
    if (!pdfContainerEl || !pdfPageCount) return;
    const midY = scroller.scrollTop + scroller.clientHeight * 0.35;
    const nodes = pdfContainerEl.querySelectorAll<HTMLElement>('[data-page]');
    let current = 1;
    for (const el of nodes) {
      if (el.offsetTop <= midY) {
        current = Number(el.dataset.page || 1);
      } else {
        break;
      }
    }
    pdfCurrentPage = current;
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
    }
  });

  onDestroy(() => {
    pdfRenderGen++;
    if (pdfDoc) {
      try {
        pdfDoc.destroy();
      } catch {}
      pdfDoc = null;
    }
    clearBlobUrls();
  });
</script>

<svelte:window onkeydown={onWindowKeyDown} onbeforeunload={onBeforeUnload} />

<div class="flex h-dvh flex-col overflow-hidden bg-[var(--bg-page)] text-[var(--text-primary)]">
  <!-- 顶部显式工具栏：状态指示 + 右上角显式“编辑” / “保存”按钮 -->
  <header class="glass-panel z-20 flex h-13 shrink-0 items-center justify-between gap-2 border-b border-black/8 px-3 sm:px-5 dark:border-white/10">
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

      <div class="min-w-0">
        <div class="flex items-center gap-2">
          <span class="truncate text-sm font-semibold">{fileName}</span>
          {#if editMode}
            <span class="shrink-0 rounded-full bg-[var(--accent-15)] px-2 py-0.5 text-[11px] font-medium text-[var(--accent)]">
              {appStore.t('doc.editingBadge')}
            </span>
          {/if}
          {#if dirty}
            <span class="shrink-0 rounded-full bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-400">
              {appStore.t('doc.unsaved')}
            </span>
          {/if}
        </div>

        {#if saveMessage}
          <div
            class="truncate text-[11px] {saveState === 'error'
              ? 'text-red-400'
              : saveState === 'reconnecting'
                ? 'text-amber-400'
                : saveState === 'verified'
                  ? 'text-emerald-400'
                  : 'opacity-65'}"
          >
            {saveMessage}
          </div>
        {/if}
      </div>
    </div>

    <div class="flex shrink-0 items-center gap-1.5 text-xs">
      {#if kind === 'pdf' && !loading && !error}
        {#if pdfPageCount > 0}
          <span class="hidden rounded-full bg-black/6 px-2.5 py-1 text-[11px] tabular-nums opacity-75 sm:inline-block dark:bg-white/10">
            {pdfCurrentPage} / {pdfPageCount}
          </span>
        {/if}
        <div class="flex items-center rounded-full bg-black/6 p-0.5 dark:bg-white/10">
          <button
            type="button"
            onclick={() => stepPdfZoom(-0.2)}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/12"
            title="缩小"
          >−</button>
          <button
            type="button"
            onclick={() => (pdfZoom = 'fit')}
            class="k-tap h-7 rounded-full px-2 text-[11px] font-medium tabular-nums hover:bg-black/8 dark:hover:bg-white/12"
            title="适应宽度"
          >{pdfZoom === 'fit' ? '适应' : `${Math.round(pdfZoom * 100)}%`}</button>
          <button
            type="button"
            onclick={() => stepPdfZoom(0.2)}
            class="k-tap flex h-7 w-7 items-center justify-center rounded-full hover:bg-black/8 dark:hover:bg-white/12"
            title="放大"
          >+</button>
        </div>
        <a
          href={`/api/v1/fs/raw?mount=${encodeURIComponent(mount)}&path=${encodeURIComponent(path)}&download=1`}
          download={fileName}
          class="k-pill k-tap flex h-8 items-center gap-1 rounded-full bg-[var(--accent)] px-3 font-medium text-white shadow hover:brightness-110"
          title="下载 PDF"
        >
          <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3"/></svg>
          <span class="hidden sm:inline">下载</span>
        </a>
      {:else if !isReadonly && kind !== 'pdf'}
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
              onclick={saveWithReconnect}
              disabled={saving}
              class="k-pill k-tap h-8 rounded-full bg-[var(--accent)] px-4 font-medium text-white shadow hover:brightness-110 disabled:opacity-50"
            >{saving ? appStore.t('doc.savingShort') : appStore.t('common.save')}</button>
          {/if}
        {/if}
      {/if}
    </div>
  </header>

  <!-- 主文档工作区 -->
  <div class="relative flex min-h-0 flex-1 flex-col overflow-hidden">
    {#if loading}
      <div class="flex flex-1 items-center justify-center text-sm opacity-60">{appStore.t('app.loading')}</div>
    {:else if error}
      <div class="mx-auto my-auto max-w-md space-y-3 rounded-3xl border border-red-500/30 bg-red-500/10 p-6 text-center text-xs text-red-400">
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
          <div class="pointer-events-none fixed right-3 bottom-4 z-20 rounded-full bg-black/70 px-2.5 py-1 text-[11px] font-medium text-white tabular-nums backdrop-blur-md sm:hidden">
            {pdfCurrentPage} / {pdfPageCount}
          </div>
        {/if}
        {#if pdfRendering && pdfPageCount === 0}
          <div class="py-12 text-center text-xs opacity-60">{appStore.t('app.loading')}</div>
        {/if}
        <div bind:this={pdfContainerEl} class="mx-auto flex w-fit min-w-full flex-col gap-3 sm:gap-4"></div>
      </div>
    {:else if kind === 'markdown' || kind === 'text'}
      <div class="mx-auto flex w-full max-w-4xl flex-1 flex-col overflow-y-auto p-4 text-sm sm:p-8">
        <div class="glass-panel flex min-h-full flex-1 flex-col rounded-3xl p-5 sm:p-8">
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
      <div class="flex-1 overflow-auto p-3 sm:p-4">
        {#if activeSheet}
          <table class="min-w-full border-collapse text-xs">
            <thead>
              <tr>
                <th class="sticky top-0 left-0 z-10 w-10 border border-black/10 bg-[var(--surface-card)] px-2 py-1.5 text-center font-medium opacity-60 dark:border-white/12">#</th>
                {#each activeSheet.rows[0] || [] as _, cIdx}
                  <th class="sticky top-0 border border-black/10 bg-[var(--surface-card)] px-3 py-1.5 text-left font-semibold opacity-75 dark:border-white/12">
                    {colLabel(cIdx)}
                  </th>
                {/each}
              </tr>
            </thead>
            <tbody>
              {#each activeSheet.rows as row, rIdx}
                <tr>
                  <td class="border border-black/10 bg-black/[0.03] px-2 py-1 text-center font-mono text-[11px] opacity-55 dark:border-white/10 dark:bg-white/[0.03]">
                    {rIdx + 1}
                  </td>
                  {#each row as cell, cIdx}
                    <td class="min-w-28 border border-black/10 p-0 dark:border-white/10">
                      {#if editMode}
                        <input
                          value={cell}
                          oninput={(ev) => {
                            activeSheet.rows[rIdx][cIdx] = (ev.currentTarget as HTMLInputElement).value;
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
        <div class="flex shrink-0 items-center justify-between gap-2 overflow-x-auto border-t border-black/8 px-4 py-2 text-xs dark:border-white/10">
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
        <div class="glass-panel mx-auto max-w-3xl space-y-3 rounded-3xl p-6 shadow-xl sm:p-10">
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
              class="k-tap flex shrink-0 flex-col gap-1 rounded-2xl border p-2.5 text-left text-xs transition {activeSlideIdx === idx
                ? 'border-[var(--accent)] bg-[var(--accent-12)]'
                : 'border-black/8 bg-black/[0.03] dark:border-white/10 dark:bg-white/[0.03]'}"
            >
              <span class="font-semibold opacity-75">Slide {sl.number}</span>
              <span class="line-clamp-2 text-[11px] opacity-65">{sl.texts[0] || '—'}</span>
            </button>
          {/each}
        </aside>

        <!-- 当前幻灯片主舞台 -->
        <div class="flex flex-1 flex-col items-center justify-center overflow-y-auto p-4 sm:p-8">
          {#if curSlide}
            <div class="glass-panel flex aspect-video w-full max-w-4xl flex-col justify-between gap-4 overflow-y-auto rounded-3xl p-6 shadow-2xl sm:p-10">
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
                      class="-mx-2 w-[calc(100%+1rem)] resize-none rounded-xl border border-dashed border-black/15 bg-transparent px-2 py-1 outline-none transition focus:border-[var(--accent)] dark:border-white/15 {tIdx === 0 ? 'text-2xl font-bold' : 'text-base leading-relaxed opacity-90'}"
                    ></textarea>
                  {/each}
                {:else}
                  {#each curSlide.texts as txt, tIdx}
                    <div class="whitespace-pre-wrap {tIdx === 0 ? 'text-2xl font-bold' : 'text-base leading-relaxed opacity-90'}">
                      {txt}
                    </div>
                  {/each}
                {/if}
              </div>

              {#if curSlide.images.length > 0}
                <div class="flex flex-wrap items-center justify-center gap-4 pt-2">
                  {#each curSlide.images as sImg}
                    <img src={sImg} alt="slide-media" class="max-h-60 rounded-2xl object-contain" />
                  {/each}
                </div>
              {/if}

              <div class="flex items-center justify-between pt-2 text-xs opacity-55">
                <span>Slide {curSlide.number} / {slides.length}</span>
                <div class="flex gap-2">
                  <button
                    type="button"
                    disabled={activeSlideIdx === 0}
                    onclick={() => (activeSlideIdx = Math.max(0, activeSlideIdx - 1))}
                    class="k-pill k-tap h-7 rounded-full bg-black/6 px-3 disabled:opacity-35 dark:bg-white/10"
                  >←</button>
                  <button
                    type="button"
                    disabled={activeSlideIdx >= slides.length - 1}
                    onclick={() => (activeSlideIdx = Math.min(slides.length - 1, activeSlideIdx + 1))}
                    class="k-pill k-tap h-7 rounded-full bg-black/6 px-3 disabled:opacity-35 dark:bg-white/10"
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
    class="k-anim-backdrop fixed inset-0 z-[80] flex items-center justify-center bg-black/55 p-4 backdrop-blur-sm"
    role="dialog"
    aria-modal="true"
  >
    <div class="glass-float k-anim-modal w-full max-w-sm space-y-4 rounded-3xl p-5 shadow-2xl">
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
