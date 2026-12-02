// 工作室级弹簧模态弹窗套件：
// - 手写字体真迹画廊选择器（秒级展示 .gfont 原生笔迹采样、分类检索、多字体权重与实时造句预览）
// - 文字框编辑（11 类教学/制图符号盘 + 派生音标实时字形检测 + TXT/Word 文档导入）
// - LaTeX 公式实时轮廓预览、Excel/WPS/Word 表格与批量导出、交互式多工具矢量画板、流程图编辑器
// - 一体化多标签系统偏好设置（坐标系 / 字体抖动 / 四类固件笔控 / 起止宏）

import { icon } from "./icons.js";

export function escHtml(val) {
  return String(val ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

export function numOr(val, fallback) {
  const n = typeof val === "number" ? val : parseFloat(String(val ?? "").trim());
  return Number.isFinite(n) ? n : fallback;
}

export function intOr(val, fallback) {
  const n = typeof val === "number" ? Math.trunc(val) : parseInt(String(val ?? "").trim(), 10);
  return Number.isFinite(n) ? n : fallback;
}

const SYMBOL_GROUPS = [
  ["希腊字母", "αβγδεζηθικλμνξοπρστυφχψω\u03C2ΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠΡΣΤΥΦΧΨΩ"],
  ["IPA 音标", "əɪʊæɑɔʌʃʒθðŋɹɾʔʰʲʷˈˌːˑɛɜɒɐɞɘɨɯɤɵøœɶɲɳɴɽʀʁħʕʢǀǁǂǃ"],
  ["罗马数字", "ⅠⅡⅢⅣⅤⅥⅦⅧⅨⅩⅪⅫⅰⅱⅲⅳⅴⅵⅶⅷⅸⅹⅺⅻ"],
  ["数学符号", "±×÷≠≈≡≤≥∞∑∏∫∮√∛∜∂∇∈∉⊂⊃⊆⊇∪∩∧∨¬∀∃∅∴∵∠⊥∥°′″‴℃"],
  ["电气单位", "Ωμµ∆∿⏚⏛⎓⌐∼≁≂≃≄≅‰‱Ǻ%㎡㎥㎜㎝㎞㎏"],
  ["机械制图", "⌀⌖⊥∥⌓⌭⌒∠∟⌐⊿△▽○□◇◎●◆※〓≌∽≅⊥⌇⌌⌍⌎⌏"],
  ["电气制图", "⏚⏛⎓⌁⊖⊕⊗⌬⌇⌦⌫⌧⌨⊥∠∟⌒℧℮⎔∘∙⏥⏦"],
  ["公差标注", "±∓≈≡≢⌓⌀⏤⅓⅔¼¾⅛⅜⅝⅞⁻⁺⁰¹²³⁴⁵⁶⁷⁸⁹₀₁₂₃₄₅₆₇₈₉"],
  ["箭头符号", "←↑→↓↔↕⇐⇑⇒⇓⇔⇕↖↗↘↙⇦⇧⇨⇩➔➜➤▶◀▲▼↺↻⟲⟳⤴⤵⇄⇆"],
  ["序号符号", "①②③④⑤⑥⑦⑧⑨⑩⑪⑫⑬⑭⑮⑴⑵⑶⑷⑸⑹⑺⑻⑼⑽⒈⒉⒊⒋⒌⒍⒎⒏⒐⒑"],
];

let activeCleanup = null;
let fontCatalogMemCache = null;

export function invalidateFontCatalog() {
  fontCatalogMemCache = null;
}

export async function ensureFontCatalog(invoke, forceReload = false) {
  if (forceReload) fontCatalogMemCache = null;
  if (fontCatalogMemCache) return fontCatalogMemCache;
  try {
    fontCatalogMemCache = await invoke("list_font_catalog");
    return fontCatalogMemCache;
  } catch {
    return [];
  }
}

export function fontDisplayName(fname) {
  if (fontCatalogMemCache) {
    const hit = fontCatalogMemCache.find((x) => x.fileName === fname);
    if (hit && hit.displayName) return hit.displayName;
  }
  return String(fname || "").replace(/\.gfont$/i, "");
}

export function openModal(title, buildFn, opts = {}) {
  if (activeCleanup) {
    try { activeCleanup(true); } catch {}
    activeCleanup = null;
  }
  const backdrop = document.getElementById("modal-backdrop");
  const card = document.getElementById("modal-card");
  const titleEl = document.getElementById("modal-title");
  const bodyEl = document.getElementById("modal-body");
  const footEl = document.getElementById("modal-foot");
  const closeBtn = document.getElementById("modal-close");

  card.classList.toggle("modal-wide", !!opts.wide);
  closeBtn.innerHTML = icon("close", 16);
  titleEl.textContent = title;
  bodyEl.innerHTML = "";
  footEl.innerHTML = "";

  const cleanups = [];
  const onClean = (fn) => cleanups.push(fn);

  const close = (immediate = false) => {
    backdrop.classList.remove("open");
    while (cleanups.length) {
      const fn = cleanups.pop();
      try { fn(); } catch {}
    }
    activeCleanup = null;
    if (!immediate) {
      setTimeout(() => {
        if (!backdrop.classList.contains("open")) {
          bodyEl.innerHTML = "";
          footEl.innerHTML = "";
        }
      }, 220);
    }
  };
  activeCleanup = close;

  const isProtectedEditor = () =>
    Boolean(opts.noEscape) ||
    Boolean(bodyEl.querySelector("textarea, .sheet-edit-table, #fl-canvas, #vec-canvas"));

  const onEsc = (e) => {
    if (e.isComposing) return;
    if (e.key === "Escape") {
      if (isProtectedEditor()) return; // 含编辑区弹窗禁止 Esc 误关丢稿
      e.stopPropagation();
      close();
    }
  };
  window.addEventListener("keydown", onEsc);
  cleanups.push(() => window.removeEventListener("keydown", onEsc));

  closeBtn.onclick = () => close();
  let downOnBackdrop = false;
  backdrop.onmousedown = (e) => { downOnBackdrop = e.target === backdrop; };
  backdrop.onclick = (e) => {
    if (downOnBackdrop && e.target === backdrop && !isProtectedEditor()) close();
    downOnBackdrop = false;
  };

  buildFn(bodyEl, footEl, () => close(), onClean, titleEl);
  requestAnimationFrame(() => backdrop.classList.add("open"));
}

function addBtn(parent, label, cls, onClick) {
  const b = document.createElement("button");
  b.type = "button";
  b.className = `btn ${cls || ""}`;
  b.innerHTML = label;
  b.onclick = onClick;
  parent.appendChild(b);
  return b;
}

function drawPolysOnCanvas(cvs, polylines, wMm, hMm, strokeCol) {
  const dpr = window.devicePixelRatio || 1;
  const cssW = cvs.clientWidth || Number(cvs.getAttribute("width")) || 240;
  const cssH = cvs.clientHeight || Number(cvs.getAttribute("height")) || 40;
  cvs.width = Math.round(cssW * dpr);
  cvs.height = Math.round(cssH * dpr);
  const c = cvs.getContext("2d");
  c.scale(dpr, dpr);
  c.clearRect(0, 0, cssW, cssH);
  if (!polylines || !polylines.length) return;

  let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
  for (const poly of polylines) {
    for (const [x, y] of poly) {
      if (x < minX) minX = x;
      if (y < minY) minY = y;
      if (x > maxX) maxX = x;
      if (y > maxY) maxY = y;
    }
  }
  if (!Number.isFinite(minX)) return;
  const spanW = Math.max(1, maxX - minX, (wMm || 1) * 0.35);
  const spanH = Math.max(1, maxY - minY, (hMm || 1) * 0.5);
  const padX = 10;
  const padY = 6;
  const sc = Math.min((cssW - padX * 2) / spanW, (cssH - padY * 2) / spanH);
  const ox = (cssW - (maxX - minX) * sc) * 0.5 - minX * sc;
  const oy = (cssH - (maxY - minY) * sc) * 0.5 - minY * sc;

  c.strokeStyle = strokeCol || (getComputedStyle(document.documentElement).getPropertyValue("--ink").trim() || "#1b2028");
  c.lineWidth = 1.25;
  c.lineCap = "round";
  c.lineJoin = "round";
  c.beginPath();
  for (const poly of polylines) {
    if (poly.length < 2) continue;
    c.moveTo(ox + poly[0][0] * sc, oy + poly[0][1] * sc);
    for (let i = 1; i < poly.length; i++) {
      c.lineTo(ox + poly[i][0] * sc, oy + poly[i][1] * sc);
    }
  }
  c.stroke();
}

// ==================== 0. 缺字明细弹窗 + 手写字体真迹画廊与字体管理 ====================
export function openMissingCharsModal(ctx, report, onDone = null) {
  openModal("字体缺字提示", (body, foot, close, onClean) => {
    let closedHandled = false;
    const finish = () => {
      if (closedHandled) return;
      closedHandled = true;
      close();
      if (onDone) onDone();
    };
    onClean(() => {
      if (!closedHandled && onDone) {
        closedHandled = true;
        queueMicrotask(() => onDone());
      }
    });

    const brokenHtml = Array.isArray(report.brokenFonts) && report.brokenFonts.length > 0
      ? `<div class="status-note" style="color:var(--danger);margin-bottom:8px;">警告：以下字体文件无法加载或已损坏：${escHtml(report.brokenFonts.join("、"))}</div>`
      : "";
    const perFontHtml = Array.isArray(report.perFont) && report.perFont.length > 0
      ? report.perFont.map(([fn, miss]) => `<div style="margin-bottom:6px;"><strong>${escHtml(fn)}：</strong><span style="word-break:break-all;color:var(--muted);">${escHtml(miss || "无缺字")}</span></div>`).join("")
      : "";

    body.innerHTML = `
      ${brokenHtml}
      <div class="field">
        <label>缺少如下字体（所选全部字体均无字形，写出时将跳过）：</label>
        <textarea id="mc-common" rows="4" readonly style="font-size:13px;letter-spacing:1px;">${escHtml(`缺少如下字体：\n${report.commonMissing || ""}`)}</textarea>
      </div>
      ${perFontHtml ? `
        <div class="card" style="max-height:150px;overflow:auto;padding:8px 10px;font-size:12px;">
          <div style="font-weight:600;margin-bottom:4px;">各字体缺字明细</div>
          ${perFontHtml}
        </div>
      ` : ""}
    `;

    addBtn(foot, `${icon("copy", 13)} 复制详细信息`, "btn-tonal", async () => {
      const txt = report.clipboardText || `缺少如下字体：\n${report.commonMissing || ""}`;
      try {
        await navigator.clipboard.writeText(txt);
        ctx.toast("已按「字体名：缺字」格式复制到剪贴板");
      } catch {
        const ta = body.querySelector("#mc-common");
        ta.value = txt;
        ta.select();
        document.execCommand("copy");
        ctx.toast("已复制详细信息");
      }
    });
    addBtn(foot, "知道了", "btn-primary", finish);
  });
}

export async function checkAndWarnMissingChars(ctx, fonts, text, onDone = null) {
  if (!text || !text.trim()) {
    if (onDone) onDone();
    return false;
  }
  try {
    const report = await ctx.invoke("inspect_missing_text_chars", { fonts, text });
    if ((report.commonMissing && report.commonMissing.length > 0) || (report.brokenFonts && report.brokenFonts.length > 0)) {
      openMissingCharsModal(ctx, report, onDone);
      return true;
    }
  } catch {}
  if (onDone) onDone();
  return false;
}

export async function openFontCatalogModal(ctx, initFonts, initChances, onPicked, singleSelect = false, onCancel = null, extraOpts = {}) {
  let catalog = await ensureFontCatalog(ctx.invoke);
  const selected = new Map();
  const dialogFonts = ctx.profile?.fontsDialog?.fontsName;
  const dialogChances = ctx.profile?.fontsDialog?.chance;
  const fallbackFonts = Array.isArray(dialogFonts) && dialogFonts.length ? dialogFonts : (ctx.fonts[0] ? [ctx.fonts[0]] : []);
  const baseFonts = Array.isArray(initFonts) && initFonts.length ? initFonts : fallbackFonts;
  const baseChances = Array.isArray(initFonts) && initFonts.length ? initChances : dialogChances;
  baseFonts.slice(0, singleSelect ? 1 : 5).forEach((fn, idx) => {
    const rawW = baseChances?.[idx];
    const w = rawW === undefined || rawW === null ? 20 : Math.max(0, intOr(rawW, 20));
    selected.set(fn, w);
  });

  let filterCat = "ALL";
  let searchText = "";
  let sampleTimer = null;
  let liveSeq = 0;
  let applied = false;

  const title = extraOpts.manageOnly
    ? "字体管理（导入 / 删除 / 默认字体组合）"
    : (singleSelect ? "选择书写字体" : "手写字体真迹库与多字体混排（最多 5 款）");

  openModal(title, (body, foot, close, onClean) => {
    onClean(() => {
      clearTimeout(sampleTimer);
      liveSeq++;
      if (!applied && onCancel) {
        queueMicrotask(() => onCancel());
      }
    });
    body.innerHTML = `
      <div class="field-row" style="flex-wrap:wrap;gap:8px;">
        <div style="position:relative;flex:1;min-width:190px;">
          <input id="fc-search" type="text" placeholder="搜索字体名 / 文件名 / 作者..." style="padding-left:30px;" />
          <span style="position:absolute;left:9px;top:50%;transform:translateY(-50%);color:var(--muted);pointer-events:none;">${icon("search", 14)}</span>
        </div>
        <div class="seg-mini" id="fc-cats">
          <button class="seg-mini-btn active" data-cat="ALL" type="button">全部 (<span id="fc-total-cnt">${catalog.length}</span>)</button>
          <button class="seg-mini-btn" data-cat="6900字" type="button">6900字</button>
          <button class="seg-mini-btn" data-cat="3500字" type="button">3500字</button>
          <button class="seg-mini-btn" data-cat="2500字" type="button">2500字</button>
          <button class="seg-mini-btn" data-cat="英文" type="button">英文</button>
        </div>
        <button class="btn btn-xs btn-tonal" id="fc-import-btn" type="button">${icon("folderOpen", 12)} 导入 .gfont</button>
        <span id="fc-count-pill" class="font-tag">已选 ${selected.size} / ${singleSelect ? 1 : 5} 款</span>
      </div>
      <div style="font-size:11px;color:var(--muted);margin-top:-4px;">提示：权重设为 <code>0</code> 时平时不参与随机抽取，仅在其他已选字体缺字时作为替补字库兜底。</div>

      <div class="font-catalog-grid" id="fc-grid"></div>

      <div class="card" style="padding:9px 11px;">
        <div class="field-row">
          <span style="font-weight:650;font-size:12px;">实时混排笔迹试写</span>
          <input id="fc-live-input" type="text" value="笔绘工坊 春风十里 2026" style="max-width:280px;" placeholder="输入试写语句..." />
        </div>
        <canvas id="fc-live-canvas" style="width:100%;height:56px;border-radius:7px;background:var(--paper);border:1px solid var(--line);display:block;"></canvas>
      </div>
    `;

    const gridEl = body.querySelector("#fc-grid");
    const countPill = body.querySelector("#fc-count-pill");
    const totalCntEl = body.querySelector("#fc-total-cnt");
    const liveInput = body.querySelector("#fc-live-input");
    const liveCanvas = body.querySelector("#fc-live-canvas");

    const refreshLiveSentence = () => {
      clearTimeout(sampleTimer);
      sampleTimer = setTimeout(async () => {
        const seq = ++liveSeq;
        const fonts = Array.from(selected.keys());
        const chances = Array.from(selected.values());
        try {
          const resp = await ctx.invoke("preview_font_text", {
            fonts,
            chances,
            text: liveInput.value,
          });
          if (seq !== liveSeq) return;
          drawPolysOnCanvas(liveCanvas, resp.polylinesMm, resp.widthMm, resp.heightMm);
        } catch {}
      }, 90);
    };

    const reloadCatalogAfterMutation = async (newFontsList) => {
      catalog = await ensureFontCatalog(ctx.invoke, true);
      totalCntEl.textContent = String(catalog.length);
      for (const k of Array.from(selected.keys())) {
        if (!catalog.some((it) => it.fileName === k)) selected.delete(k);
      }
      if (selected.size === 0 && catalog[0]) {
        selected.set(catalog[0].fileName, 20);
      }
      if (ctx.onFontsReloaded) ctx.onFontsReloaded(newFontsList || catalog.map((c) => c.fileName));
      renderCards();
      refreshLiveSentence();
    };

    body.querySelector("#fc-import-btn").onclick = async () => {
      const files = await ctx.invoke("pick_open_files", {
        title: "选择要导入的 .gfont 字体文件（可多选）",
        extensions: ["gfont"],
      });
      if (!files || !files.length) return;
      try {
        let res = await ctx.invoke("import_gfont_files", { paths: files, overwrite: false });
        if (res.skippedConflicts && res.skippedConflicts.length > 0) {
          if (window.confirm(`以下字体已存在：\n${res.skippedConflicts.join("、")}\n是否覆盖同名文件？`)) {
            res = await ctx.invoke("import_gfont_files", { paths: files, overwrite: true });
          }
        }
        await reloadCatalogAfterMutation(res.fonts);
        ctx.toast(`成功导入 ${res.imported} 款手写字体`);
      } catch (e) {
        ctx.toast(String(e));
      }
    };

    const renderCards = () => {
      countPill.textContent = `已选 ${selected.size} / ${singleSelect ? 1 : 5} 款`;
      const q = searchText.trim().toLowerCase();
      const filtered = catalog.filter((item) => {
        if (filterCat !== "ALL" && item.kindLabel !== filterCat) return false;
        if (!q) return true;
        return (
          item.displayName.toLowerCase().includes(q) ||
          item.fileName.toLowerCase().includes(q) ||
          (item.author || "").toLowerCase().includes(q)
        );
      });

      gridEl.innerHTML = "";
      if (filtered.length === 0) {
        gridEl.innerHTML = `<div style="grid-column:1/-1;padding:24px;text-align:center;color:var(--muted);font-size:12.5px;">${catalog.length === 0 ? "未检测到手写字库 (.gfont)" : "未找到匹配的字体"}</div>`;
        return;
      }
      filtered.forEach((item) => {
        const isSel = selected.has(item.fileName);
        const weight = selected.has(item.fileName) ? selected.get(item.fileName) : 20;
        const card = document.createElement("div");
        card.className = `font-card ${isSel ? "selected" : ""}`;
        card.innerHTML = `
          <div class="font-card-top">
            <span class="font-card-name" title="${escHtml([item.fileName, item.version, item.description].filter(Boolean).join(" · "))}">${escHtml(item.displayName)}</span>
            <span style="display:inline-flex;align-items:center;gap:4px;">
              <span class="font-card-badge">${escHtml(item.kindLabel)} ${item.glyphCount > 0 ? item.glyphCount : ""}${item.version ? ` ${escHtml(item.version)}` : ""}</span>
              ${catalog.length > 1 ? `<button class="tool-btn icon-only fc-del-btn" style="width:20px;height:20px;color:var(--muted);" title="删除此字体文件" type="button">${icon("trash", 12)}</button>` : ""}
            </span>
          </div>
          <canvas class="font-card-sample"></canvas>
          ${item.description ? `<div style="font-size:10.5px;color:var(--muted);white-space:nowrap;overflow:hidden;text-overflow:ellipsis;" title="${escHtml(item.description)}">${escHtml(item.description)}</div>` : ""}
          <div class="font-card-foot">
            <span>${escHtml(item.author ? `作者: ${item.author}` : item.fileName.replace(/\.gfont$/i, ""))}</span>
            ${isSel && !singleSelect ? `
              <label class="weight-wrap" style="display:inline-flex;align-items:center;gap:4px;" title="权重 0 表示仅缺字时兜底">
                <span>权重</span>
                <input type="number" class="fc-w-in" min="0" max="100" value="${weight}" style="width:48px;padding:1px 4px;font-size:11px;" />
              </label>
            ` : `<span>${isSel ? "已选中 ✓" : "点击选用"}</span>`}
          </div>
        `;
        card.onclick = () => {
          if (singleSelect) {
            selected.clear();
            selected.set(item.fileName, 20);
          } else if (selected.has(item.fileName)) {
            if (selected.size > 1) selected.delete(item.fileName);
          } else {
            if (selected.size >= 5) {
              ctx.toast("最多选择5个字体");
              return;
            }
            selected.set(item.fileName, 20);
          }
          renderCards();
          refreshLiveSentence();
        };
        const delBtn = card.querySelector(".fc-del-btn");
        if (delBtn) {
          delBtn.onclick = async (e) => {
            e.stopPropagation();
            if (!window.confirm(`确定从字库目录永久删除「${item.displayName} (${item.fileName})」吗？`)) return;
            try {
              const res = await ctx.invoke("delete_gfont_file", { fileName: item.fileName });
              await reloadCatalogAfterMutation(res.fonts);
              ctx.toast(`已删除字体：${item.displayName}`);
            } catch (err) {
              ctx.toast(String(err));
            }
          };
        }
        const wWrap = card.querySelector(".weight-wrap");
        if (wWrap) wWrap.onclick = (e) => e.stopPropagation();
        const wIn = card.querySelector(".fc-w-in");
        if (wIn) {
          wIn.oninput = (e) => {
            e.stopPropagation();
            selected.set(item.fileName, Math.max(0, intOr(wIn.value, 0)));
            refreshLiveSentence();
          };
        }
        gridEl.appendChild(card);
        const sampleCvs = card.querySelector(".font-card-sample");
        requestAnimationFrame(() => {
          drawPolysOnCanvas(sampleCvs, item.samplePolylines, item.sampleWidth, item.sampleHeight);
        });
      });
    };

    body.querySelector("#fc-search").oninput = (e) => {
      searchText = e.target.value;
      renderCards();
    };
    body.querySelectorAll("#fc-cats .seg-mini-btn").forEach((b) => {
      b.onclick = () => {
        filterCat = b.dataset.cat;
        body.querySelectorAll("#fc-cats .seg-mini-btn").forEach((x) => x.classList.toggle("active", x === b));
        renderCards();
      };
    });
    liveInput.oninput = refreshLiveSentence;

    renderCards();
    refreshLiveSentence();

    addBtn(foot, extraOpts.manageOnly ? "关闭" : "取消", "", close);
    addBtn(foot, extraOpts.manageOnly ? "保存为默认混排字体" : "应用所选字体", "btn-primary", async () => {
      const fonts = Array.from(selected.keys());
      const chances = Array.from(selected.values());
      if (!fonts.length) {
        ctx.toast("请至少选择 1 款字体");
        return;
      }
      if (!singleSelect) {
        try {
          await ctx.invoke("save_fonts_dialog_data", { fonts, chances });
          if (ctx.profile?.fontsDialog) {
            ctx.profile.fontsDialog.fontsName = fonts;
            ctx.profile.fontsDialog.chance = chances;
          }
        } catch {}
      }
      applied = true;
      close(true);
      if (onPicked) onPicked(fonts, chances);
    });
  }, { wide: true });
}

// ==================== 1. 文字框新建/修改弹窗 ====================
export function openTextModal(ctx, existingEl, onSaved) {
  const isEditing = existingEl?.id !== undefined;
  const raw = existingEl?.raw || {};
  const pi = raw.pageInfo || {};
  // 新建文字框沿用全局「编辑内容」格式
  let fmt = { autoGp: true, gpNum: 1, firstLineAlign: "LEFT", ...(ctx.profile?.wordFormat || {}) };
  try { if (raw.contentFormat) fmt = { ...fmt, ...JSON.parse(raw.contentFormat) }; } catch {}

  const dlgFonts = ctx.profile?.fontsDialog?.fontsName;
  const dlgChances = ctx.profile?.fontsDialog?.chance;
  const defFonts = Array.isArray(dlgFonts) && dlgFonts.length ? [...dlgFonts] : (ctx.fonts[0] ? [ctx.fonts[0]] : []);
  let pickedFonts = Array.isArray(pi.fontPath) && pi.fontPath.length ? [...pi.fontPath] : defFonts;
  let pickedChances = Array.isArray(pi.fontChance) && pi.fontChance.length === pickedFonts.length
    ? pi.fontChance.map((c) => Math.max(0, intOr(c, 20)))
    : (Array.isArray(dlgChances) && dlgChances.length === pickedFonts.length ? dlgChances.map((c) => Math.max(0, intOr(c, 20))) : pickedFonts.map(() => 20));
  let curAlign = fmt.firstLineAlign || "LEFT";

  const allGroups = [
    ["派生音标", (ctx.derivedChars || []).join("")],
    ...SYMBOL_GROUPS,
  ];
  let activeGroupIdx = 0;

  ensureFontCatalog(ctx.invoke).then(() => {});

  openModal(isEditing ? "编辑手写文字框" : "添加手写文字框", (body, foot, close) => {
    const defaultText = raw.text !== undefined ? raw.text : "春眠不觉晓，处处闻啼鸟。\n夜来风雨声，花落知多少。";
    body.innerHTML = `
      <div class="field-grid" style="grid-template-columns:repeat(4,1fr);">
        <div class="field"><label>元素名称</label><input id="tm-name" type="text" value="${escHtml(existingEl?.name || "文字框")}" /></div>
        <div class="field"><label>排版框宽 (mm)</label><input id="tm-w" type="number" step="1" value="${Math.round(numOr(raw.maxWidthMm ?? existingEl?.wMm, 120) * 10) / 10}" /></div>
        <div class="field"><label>坐标 X (mm)</label><input id="tm-x" type="number" step="1" value="${Math.round(numOr(existingEl?.xMm, 20) * 10) / 10}" /></div>
        <div class="field"><label>坐标 Y (mm)</label><input id="tm-y" type="number" step="1" value="${Math.round(numOr(existingEl?.yMm, 20) * 10) / 10}" /></div>
        <div class="field"><label>字号 / 行高 (mm)</label><input id="tm-size" type="number" step="0.5" value="${numOr(pi.lineGap, 8)}" /></div>
        <div class="field"><label>字间距 (mm)</label><input id="tm-space" type="number" step="0.2" value="${numOr(pi.space, 1)}" /></div>
        <div class="field"><label>行距微调 (mm)</label><input id="tm-lgo" type="number" step="0.5" value="${numOr(pi.lineGapOffset, 1)}" /></div>
        <div class="field"><label>旋转角度 (°)</label><input id="tm-rot" type="number" step="1" value="${Math.round(numOr(existingEl?.rotationDeg, 0) * 10) / 10}" /></div>
      </div>

      <div class="field-grid">
        <div class="field">
          <label>首行对齐方式</label>
          <div class="seg-control" id="tm-align-seg">
            <button class="seg-btn ${curAlign === "LEFT" ? "active" : ""}" data-al="LEFT" type="button">左对齐</button>
            <button class="seg-btn ${curAlign === "CENTER" ? "active" : ""}" data-al="CENTER" type="button">居中</button>
            <button class="seg-btn ${curAlign === "RIGHT" ? "active" : ""}" data-al="RIGHT" type="button">右对齐</button>
            <button class="seg-btn ${curAlign === "TAB" ? "active" : ""}" data-al="TAB" type="button">首行缩进</button>
          </div>
        </div>
        <div class="field">
          <label>段首自动空格缩进</label>
          <div class="field-row" style="height:31px;">
            <label style="display:inline-flex;align-items:center;gap:6px;cursor:pointer;color:var(--text);">
              <input type="checkbox" id="tm-autogp" ${fmt.autoGp ? "checked" : ""}/> 启用自动段首缩进
            </label>
            <div style="display:inline-flex;align-items:center;gap:4px;">
              <input id="tm-gpnum" type="number" min="1" max="5" value="${intOr(fmt.gpNum, 1)}" style="width:58px;" />
              <span style="font-size:11px;color:var(--muted);">格</span>
            </div>
          </div>
        </div>
      </div>

      <div class="field">
        <div class="field-row">
          <label>手写字体组合（支持多款字体按权重自然混排）</label>
          <button class="btn btn-xs btn-tonal" id="tm-open-font-gallery" type="button">${icon("font", 13)} 打开真迹字体画廊选择...</button>
        </div>
        <div id="tm-font-summary" class="font-picker-summary"></div>
      </div>

      <div class="field">
        <div class="field-row">
          <label>文字内容</label>
          <div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap;">
            <button class="btn btn-xs" id="tm-clear-text" type="button">清除</button>
            <button class="btn btn-xs" id="tm-paste-text" type="button">粘贴</button>
            <select id="tm-doc-enc" style="width:108px;padding:3px 6px;font-size:11.5px;">
              <option value="">自动探测编码</option>
              <option value="UTF-8" ${(ctx.profile?.wordFormat?.charset || "") === "UTF-8" ? "selected" : ""}>UTF-8</option>
              <option value="GBK" ${(ctx.profile?.wordFormat?.charset || "") === "GBK" ? "selected" : ""}>GBK</option>
            </select>
            <button class="btn btn-sm" id="tm-import-doc" type="button">${icon("folderOpen", 13)} 导入 TXT / Word 正文</button>
          </div>
        </div>
        <textarea id="tm-text" rows="5" placeholder="输入要书写的中英文段落...">${escHtml(defaultText)}</textarea>
      </div>

      <div class="card" style="padding:9px 11px;">
        <div class="card-head">
          <span>专业符号面板（点击插入光标处）</span>
          <span id="tm-sym-note" style="font-weight:400;font-size:11px;color:var(--muted);"></span>
        </div>
        <div class="sym-tabs" id="tm-sym-tabs"></div>
        <div class="chip-grid" id="tm-derived-chips"></div>
      </div>
    `;

    const ta = body.querySelector("#tm-text");
    const fontSumEl = body.querySelector("#tm-font-summary");

    body.querySelectorAll("#tm-align-seg .seg-btn").forEach((b) => {
      b.onclick = () => {
        curAlign = b.dataset.al;
        body.querySelectorAll("#tm-align-seg .seg-btn").forEach((x) => x.classList.toggle("active", x === b));
      };
    });

    const renderFontTags = () => {
      fontSumEl.innerHTML = `
        <div class="font-picker-tags">
          ${pickedFonts.map((fn, i) => `<span class="font-tag">${escHtml(fontDisplayName(fn))}${pickedFonts.length > 1 ? ` ×${pickedChances[i] ?? 20}` : ""}</span>`).join("")}
        </div>
        <span style="font-size:11.5px;color:var(--accent-text);font-weight:600;flex-shrink:0;">更换 / 混排 ▸</span>
      `;
    };
    renderFontTags();

    body.querySelector("#tm-clear-text").onclick = () => { ta.value = ""; ta.focus(); };
    body.querySelector("#tm-paste-text").onclick = async () => {
      try {
        const clip = await navigator.clipboard.readText();
        if (clip) {
          // 粘贴按钮直接替换为剪贴板内容
          ta.value = clip;
          ta.focus();
        }
      } catch {
        ctx.toast("无法直接读取剪贴板，请使用 Ctrl+V 粘贴");
      }
    };

    const launchFontPicker = () => {
      // 暂存当前弹窗已编辑字段，选择完字体后无缝恢复打开文字框弹窗
      const draft = {
        name: body.querySelector("#tm-name").value,
        wMm: numOr(body.querySelector("#tm-w").value, 120),
        xMm: numOr(body.querySelector("#tm-x").value, 20),
        yMm: numOr(body.querySelector("#tm-y").value, 20),
        size: numOr(body.querySelector("#tm-size").value, 8),
        space: numOr(body.querySelector("#tm-space").value, 1),
        lgo: numOr(body.querySelector("#tm-lgo").value, 1),
        rot: numOr(body.querySelector("#tm-rot").value, 0),
        autoGp: body.querySelector("#tm-autogp").checked,
        gpNum: Math.min(5, Math.max(1, intOr(body.querySelector("#tm-gpnum").value, 1))),
        text: ta.value,
      };
      const buildDraftEl = (nextFonts, nextChances) => ({
        id: isEditing ? existingEl.id : undefined,
        name: draft.name,
        wMm: draft.wMm,
        xMm: draft.xMm,
        yMm: draft.yMm,
        rotationDeg: draft.rot,
        raw: {
          ...raw,
          text: draft.text,
          maxWidthMm: draft.wMm,
          contentFormat: JSON.stringify({ autoGp: draft.autoGp, gpNum: draft.gpNum, firstLineAlign: curAlign }),
          pageInfo: { ...pi, lineGap: draft.size, space: draft.space, lineGapOffset: draft.lgo, fontPath: nextFonts, fontChance: nextChances },
        },
      });
      openFontCatalogModal(
        ctx,
        pickedFonts,
        pickedChances,
        (nextFonts, nextChances) => openTextModal(ctx, buildDraftEl(nextFonts, nextChances), onSaved),
        false,
        () => openTextModal(ctx, buildDraftEl(pickedFonts, pickedChances), onSaved),
      );
    };
    fontSumEl.onclick = launchFontPicker;
    body.querySelector("#tm-open-font-gallery").onclick = launchFontPicker;

    let lastImportedDocPath = null;
    const loadDocWithEnc = async (fp) => {
      const encVal = body.querySelector("#tm-doc-enc").value;
      const text = await ctx.invoke("import_document_text", { path: fp, encoding: encVal || null });
      if (!text.trim()) {
        ctx.toast("文档中没有可提取的正文文字");
        return;
      }
      ta.value = text;
      ctx.toast(`已导入 ${text.length} 个字符`);
    };
    body.querySelector("#tm-doc-enc").onchange = async () => {
      const encVal = body.querySelector("#tm-doc-enc").value;
      if (encVal && ctx.profile?.wordFormat) {
        const nextFmt = { ...ctx.profile.wordFormat, charset: encVal };
        ctx.profile.wordFormat = nextFmt;
        ctx.invoke("save_word_content_format", { fmt: nextFmt }).catch(() => {});
      }
      if (lastImportedDocPath) {
        try { await loadDocWithEnc(lastImportedDocPath); } catch (e) { ctx.toast(String(e)); }
      }
    };
    body.querySelector("#tm-import-doc").onclick = async () => {
      const fp = await ctx.invoke("pick_open_file", {
        title: "选择 TXT 或 Word 文档 (.txt / .docx / .doc)",
        extensions: ["txt", "docx", "doc"],
      });
      if (!fp) return;
      lastImportedDocPath = fp;
      try {
        await loadDocWithEnc(fp);
      } catch (e) {
        ctx.toast(String(e));
      }
    };

    const tabsEl = body.querySelector("#tm-sym-tabs");
    const chipWrap = body.querySelector("#tm-derived-chips");
    const symNote = body.querySelector("#tm-sym-note");
    let symSeq = 0;

    const renderSymbols = async () => {
      const seq = ++symSeq;
      tabsEl.innerHTML = "";
      allGroups.forEach(([gName], idx) => {
        const tb = document.createElement("button");
        tb.type = "button";
        tb.className = `sym-tab ${idx === activeGroupIdx ? "active" : ""}`;
        tb.textContent = gName;
        tb.onclick = () => {
          activeGroupIdx = idx;
          renderSymbols();
        };
        tabsEl.appendChild(tb);
      });

      const charsStr = allGroups[activeGroupIdx]?.[1] || "";
      const charArr = Array.from(charsStr);
      let support = charArr.map(() => true);
      try {
        support = await ctx.invoke("check_symbol_support", {
          fonts: pickedFonts,
          chars: charsStr,
        });
      } catch {}
      if (seq !== symSeq) return;

      chipWrap.innerHTML = "";
      let missingCount = 0;
      charArr.forEach((ch, i) => {
        const ok = support[i] !== false;
        if (!ok) missingCount++;
        const code = `U+${ch.codePointAt(0).toString(16).toUpperCase().padStart(4, "0")}`;
        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = `char-chip ${ok ? "" : "missing"}`;
        btn.textContent = ch;
        btn.title = ok ? code : `${code}（当前所选字体缺少该字形，写出时会跳过）`;
        btn.onclick = () => {
          const start = ta.selectionStart ?? ta.value.length;
          const end = ta.selectionEnd ?? ta.value.length;
          ta.value = ta.value.slice(0, start) + ch + ta.value.slice(end);
          ta.focus();
          ta.selectionStart = ta.selectionEnd = start + ch.length;
        };
        chipWrap.appendChild(btn);
      });
      symNote.textContent = missingCount === 0
        ? "当前分类全部符号均可写出"
        : `虚线置灰的 ${missingCount} 个符号在所选字体中缺字形`;
    };
    renderSymbols();

    addBtn(foot, "取消", "", close);
    addBtn(foot, existingEl?.id !== undefined ? "更新文字框" : "放入画布", "btn-primary", async () => {
      try {
        const textVal = ta.value;
        const snap = await ctx.invoke("excel_upsert_text", {
          req: {
            id: existingEl?.id !== undefined ? existingEl.id : null,
            name: body.querySelector("#tm-name").value.trim() || "文字框",
            text: textVal,
            xMm: numOr(body.querySelector("#tm-x").value, 15),
            yMm: numOr(body.querySelector("#tm-y").value, 15),
            widthMm: Math.max(5, numOr(body.querySelector("#tm-w").value, 120)),
            sizeMm: Math.max(0.1, numOr(body.querySelector("#tm-size").value, 8)),
            spaceMm: numOr(body.querySelector("#tm-space").value, 1),
            lineGapOffsetMm: numOr(body.querySelector("#tm-lgo").value, 1),
            rotationDeg: numOr(body.querySelector("#tm-rot").value, 0),
            fonts: pickedFonts,
            chances: pickedChances,
            autoGp: body.querySelector("#tm-autogp").checked,
            gpNum: Math.min(5, Math.max(1, intOr(body.querySelector("#tm-gpnum").value, 1))),
            firstLineAlign: curAlign,
            charset: body.querySelector("#tm-doc-enc").value || ctx.profile?.wordFormat?.charset || null,
          },
        });
        onSaved(snap);
        const warned = await checkAndWarnMissingChars(ctx, pickedFonts, textVal);
        if (!warned) close();
      } catch (e) {
        ctx.toast(String(e));
      }
    });
  }, { wide: true });
}

// ==================== 2. LaTeX 数学公式弹窗 ====================
export function openFormulaModal(ctx, existingEl, onSaved) {
  const raw = existingEl?.raw || {};
  // 片段模板：插入到光标处
  const snippets = [
    ["a⁄b 分式", "\\frac{a}{b}", "分式 \\frac{分子}{分母}"],
    ["√ 根号", "\\sqrt{x}", "平方根 \\sqrt{x}，n 次根 \\sqrt[n]{x}"],
    ["xⁿ 上标", "x^{2}", "上标 x^{2}"],
    ["x_i 下标", "x_{i}", "下标 x_{i}"],
    ["Σ 求和", "\\sum_{i=1}^{n} ", "求和 \\sum_{下限}^{上限}"],
    ["∫ 积分", "\\int_{a}^{b} f(x)\\,dx", "定积分 \\int_{a}^{b}"],
    ["lim 极限", "\\lim_{x\\to 0} ", "极限 \\lim_{x\\to 0}"],
    ["( ) 矩阵", "\\begin{pmatrix} a & b \\\\ c & d \\end{pmatrix}", "2×2 矩阵；& 分列，\\\\ 换行"],
    ["αβ 希腊", "\\alpha \\beta \\gamma \\theta \\pi", "希腊字母 \\alpha \\beta …"],
    ["≤ ≠ ±", "\\leq \\geq \\neq \\pm ", "比较与正负号 \\leq \\geq \\neq \\pm"],
  ];
  const presets = [
    ["求根公式", "x = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}"],
    ["二项式与数集", "(x+y)^n = \\sum_{k=0}^{n} \\binom{n}{k} x^{n-k} y^k, \\quad x \\in \\mathbb{R}"],
    ["极限与导数", "f'(x) \\xrightarrow[\\Delta x \\to 0]{\\text{limit}} \\frac{df}{dx}"],
    ["上下花括号", "\\underbrace{a_1 + a_2 + \\cdots + a_n}_{n\\text{ terms}} = S_n"],
    ["多行积分方程", "a^2 + b^2 = c^2 \\\\ \\int_0^{\\infty} e^{-x^2} dx = \\frac{\\sqrt{\\pi}}{2}"],
  ];

  openModal(existingEl ? "编辑数学公式" : "添加 LaTeX 数学公式", (body, foot, close) => {
    const defaultLatex = raw.latex !== undefined ? raw.latex : "x = \\frac{-b \\pm \\sqrt{b^2 - 4ac}}{2a}";
    body.innerHTML = `
      <div class="card">
        <div class="card-head"><span>常用模板（插入到光标处）</span></div>
        <div id="fm-snippets" style="display:grid;grid-template-columns:repeat(5,1fr);gap:6px;"></div>
      </div>
      <div class="field">
        <label>整条示例（替换输入框）</label>
        <div class="chip-grid" id="fm-presets" style="max-height:none;"></div>
      </div>
      <div class="field">
        <label>LaTeX 公式源码（多行公式请用 <code>\\\\</code> 分隔）</label>
        <textarea id="fm-latex" rows="3" style="font-family:var(--mono);">${escHtml(defaultLatex)}</textarea>
      </div>
      <div class="field-grid" style="grid-template-columns:repeat(5,1fr);">
        <div class="field"><label>元素名称</label><input id="fm-name" type="text" value="${escHtml(existingEl?.name || "公式")}" /></div>
        <div class="field"><label>字号 (mm)</label><input id="fm-size" type="number" step="0.5" value="${numOr(raw.sizeMm, 8)}" /></div>
        <div class="field"><label>旋转 (°)</label><input id="fm-rot" type="number" step="1" value="${numOr(existingEl?.rotationDeg, 0)}" /></div>
        <div class="field"><label>坐标 X (mm)</label><input id="fm-x" type="number" step="1" value="${numOr(existingEl?.xMm, 25)}" /></div>
        <div class="field"><label>坐标 Y (mm)</label><input id="fm-y" type="number" step="1" value="${numOr(existingEl?.yMm, 40)}" /></div>
      </div>
      <div class="card">
        <div class="card-head">
          <span>实时矢量轮廓预览</span>
          <span id="fm-dim" style="font-weight:400;font-size:11.5px;color:var(--muted);"></span>
        </div>
        <div id="fm-status" style="font-size:12px;color:var(--muted);margin:-2px 0 6px;"></div>
        <canvas id="fm-canvas" style="width:100%;height:150px;background:var(--paper);border-radius:8px;border:1px solid var(--line);display:block;"></canvas>
      </div>
    `;

    const ta = body.querySelector("#fm-latex");
    const szIn = body.querySelector("#fm-size");
    const cvs = body.querySelector("#fm-canvas");
    const dimEl = body.querySelector("#fm-dim");
    let fmSeq = 0;

    let okBtn = null;
    const statusEl = body.querySelector("#fm-status");
    // 有问题时「确定」不可点并说明原因：还没输入是灰色提示，字号或语法错是红色
    const setProblem = (problem, isError) => {
      statusEl.textContent = problem || "";
      statusEl.style.color = isError ? "var(--danger, #d33)" : "var(--muted)";
      if (okBtn) okBtn.disabled = !!problem;
    };
    const renderPreview = async () => {
      const seq = ++fmSeq;
      const text = ta.value.trim();
      const mm = Number(szIn.value);
      if (!text) {
        setProblem("输入 LaTeX 公式，或点上面的模板", false);
        dimEl.textContent = "";
        return;
      }
      if (!(mm > 0) || !Number.isFinite(mm)) {
        setProblem("字号要填大于 0 的数字（毫米）", true);
        return;
      }
      try {
        const res = await ctx.invoke("excel_preview_formula", {
          latex: ta.value,
          sizeMm: Math.max(1, numOr(szIn.value, 8)),
        });
        if (seq !== fmSeq) return;
        dimEl.textContent = `${res.widthMm.toFixed(1)} × ${res.heightMm.toFixed(1)} mm（${res.paths.length} 条轮廓）`;
        drawPolysOnCanvas(cvs, res.paths, res.widthMm, res.heightMm);
        setProblem("", false);
      } catch (e) {
        if (seq !== fmSeq) return;
        dimEl.textContent = "";
        setProblem(`公式语法有误（检查括号 { } 是否成对、命令是否拼错）：${String(e)}`, true);
      }
    };

    const sWrap = body.querySelector("#fm-snippets");
    snippets.forEach(([label, tex, tip]) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "btn btn-sm";
      b.textContent = label;
      b.title = tip;
      b.onmousedown = (e) => e.preventDefault(); // 不抢输入框焦点，保住光标位置
      b.onclick = () => {
        const st = ta.selectionStart ?? ta.value.length;
        const ed = ta.selectionEnd ?? st;
        ta.setRangeText(tex, st, ed, "end");
        ta.focus();
        renderPreview();
      };
      sWrap.appendChild(b);
    });

    const pWrap = body.querySelector("#fm-presets");
    presets.forEach(([label, tex]) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "btn btn-sm";
      b.textContent = label;
      b.onclick = () => { ta.value = tex; renderPreview(); };
      pWrap.appendChild(b);
    });

    ta.oninput = renderPreview;
    szIn.oninput = renderPreview;
    requestAnimationFrame(renderPreview);
    // Ctrl+Enter 确定
    body.addEventListener("keydown", (e) => {
      if (e.key === "Enter" && (e.ctrlKey || e.metaKey) && okBtn && !okBtn.disabled) {
        e.preventDefault();
        okBtn.click();
      }
    });

    addBtn(foot, "取消", "", close);
    okBtn = addBtn(foot, existingEl ? "更新公式" : "放入画布", "btn-primary", async () => {
      if (okBtn.disabled) return;
      try {
        const snap = await ctx.invoke("excel_upsert_formula", {
          id: existingEl ? existingEl.id : null,
          name: body.querySelector("#fm-name").value.trim() || "公式",
          latex: ta.value,
          sizeMm: Math.max(1, numOr(szIn.value, 8)),
          xMm: numOr(body.querySelector("#fm-x").value, 25),
          yMm: numOr(body.querySelector("#fm-y").value, 40),
          rotationDeg: numOr(body.querySelector("#fm-rot").value, 0),
        });
        onSaved(snap);
        close();
      } catch (e) {
        ctx.toast(String(e));
      }
    });
  });
}

// ==================== 3. 表格编辑 + 新建行列 + 底图识别 + 单格编辑 ====================
export async function runBatchExportForSheet(ctx, sheetElementId, redOnly = true) {
  const wbFp = await ctx.invoke("pick_open_file", {
    title: "选择含多工作表的 Excel 工作簿",
    extensions: ["xlsx", "xls"],
    purpose: "excel_batch",
  });
  if (!wbFp) return;
  let info;
  try {
    info = await ctx.invoke("excel_inspect_batch_workbook", {
      workbookPath: wbFp,
      sheetElementId,
      redOnly: !!redOnly,
    });
  } catch (e) {
    ctx.toast(String(e));
    return;
  }
  if (!info || info.matchingCount === 0) {
    ctx.toast(
      `工作簿共 ${info?.sheetCount ?? 0} 个工作表，未找到与当前表格行列数一致${redOnly ? "且含红字内容" : ""}的工作表`,
    );
    return;
  }
  const promptMsg = `工作簿共 ${info.sheetCount} 个工作表，其中 ${info.matchingCount} 个行列匹配可导出。\n请输入输出文件名前缀（将保存为 <前缀>_<序号>.gcode）：`;
  const customPrefix = window.prompt(promptMsg, info.defaultPrefix || "batch");
  if (customPrefix === null) return;
  const prefix = customPrefix.trim() || info.defaultPrefix || "batch";
  const outDir = await ctx.invoke("pick_directory", {
    title: "选择批量导出 G-code 输出目录",
    purpose: "excel_batch_out",
  });
  if (!outDir) return;
  try {
    const res = await ctx.invoke("excel_batch_export_sheets", {
      workbookPath: wbFp,
      outputDir: outDir,
      sheetElementId,
      redOnly: !!redOnly,
      prefix,
    });
    const skipped = res.skippedSheets?.length ? `（跳过 ${res.skippedSheets.length} 个不匹配/空工作表）` : "";
    ctx.toast(`批量导出完成：共生成 ${res.writtenFiles.length} 个 G-code${skipped}`);
  } catch (e) {
    ctx.toast(String(e));
  }
}

export function openSheetModal(ctx, existingEl, onSaved) {
  const isEditing = existingEl?.id !== undefined && existingEl?.id !== null;
  const raw = existingEl?.raw || {};
  const pi = raw.pageInfo || {};
  let gridData = Array.isArray(raw.allData) ? raw.allData.map((r) => [...r])
    : Array.isArray(raw.data) ? raw.data.map((r) => [...r])
    : [["姓名", "科目", "成绩"], ["张三", "数学", "98"], ["李四", "物理", "95"]];
  let colWidths = Array.isArray(raw.cellWidth) ? [...raw.cellWidth] : (gridData[0] || [""]).map(() => 95);
  let rowHeights = Array.isArray(raw.allRowHeights) && raw.allRowHeights.length === gridData.length
    ? [...raw.allRowHeights]
    : Array.isArray(raw.cellHeight) && raw.cellHeight.length === gridData.length
      ? [...raw.cellHeight]
      : gridData.map(() => 38);
  let merges = Array.isArray(raw.allCellRange)
    ? [...raw.allCellRange]
    : Array.isArray(raw.cellRange) ? [...raw.cellRange] : [];
  let loadedFilePath = "";

  const dlgFonts = ctx.profile?.fontsDialog?.fontsName;
  const dlgChances = ctx.profile?.fontsDialog?.chance;
  const defFonts = Array.isArray(dlgFonts) && dlgFonts.length ? [...dlgFonts] : (ctx.fonts[0] ? [ctx.fonts[0]] : []);
  let pickedFonts = Array.isArray(pi.fontPath) && pi.fontPath.length ? [...pi.fontPath] : defFonts;
  let pickedChances = Array.isArray(pi.fontChance) && pi.fontChance.length === pickedFonts.length
    ? pi.fontChance.map((c) => Math.max(0, intOr(c, 20)))
    : (Array.isArray(dlgChances) && dlgChances.length === pickedFonts.length ? dlgChances.map((c) => Math.max(0, intOr(c, 20))) : pickedFonts.map(() => 20));

  ensureFontCatalog(ctx.invoke).then(() => {});

  openModal(isEditing ? "编辑表格与批量导出" : "新建空白表格 / 导入文档 / 识别底图", (body, foot, close) => {
    body.innerHTML = `
      <div class="card">
        <div class="card-head">
          <span>新建空表 / 导入文档 / 识别页面底图</span>
          <div style="display:flex;gap:6px;flex-wrap:wrap;">
            <button class="btn btn-sm btn-primary" id="sh-btn-import" type="button">${icon("folderOpen", 13)} 选择 Excel / Word</button>
            <button class="btn btn-sm btn-tonal" id="sh-btn-recognize" type="button" title="自动识别当前页面背景图中的表格线与合并格">识别底图表格</button>
            <button class="btn btn-sm btn-tonal" id="sh-btn-xlsx" type="button" title="把下面表格的内容（红字、蓝框）导出成 .xlsx">${icon("download", 13)} 导出Excel</button>
            ${isEditing ? '<button class="btn btn-sm btn-tonal" id="sh-btn-batch" type="button">多表批量导出 G-code</button>' : ""}
          </div>
        </div>
        <div class="field-row" style="flex-wrap:wrap;gap:8px;">
          <div style="display:inline-flex;align-items:center;gap:4px;">
            <label>空白表行数</label>
            <input id="sh-init-rows" type="number" min="1" max="512" value="${gridData.length}" style="width:58px;" />
            <span>× 列数</span>
            <input id="sh-init-cols" type="number" min="1" max="256" value="${Math.max(1, colWidths.length)}" style="width:56px;" />
            <button class="btn btn-xs" id="sh-btn-blank" type="button">生成空表</button>
          </div>
          <label><input type="checkbox" id="sh-red-only" ${raw.redOnly !== false ? "checked" : ""} /> 仅提取红字</label>
          <span style="display:inline-flex;align-items:center;gap:4px;" title="添加 / 更新表格时，每个格子的每段开头缩进几个制表符（含手动输入的内容）">
            <label><input type="checkbox" id="sh-autogp" /> 自动段落</label>
            <label>缩进</label>
            <input id="sh-gpnum" type="number" min="1" max="5" value="1" style="width:46px;" />
          </span>
          <div style="display:flex;align-items:center;gap:5px;margin-left:auto;">
            <label>工作表</label>
            <select id="sh-sheet-sel" style="width:136px;"><option value="0">默认表</option></select>
          </div>
        </div>
      </div>

      <div class="field-grid" style="grid-template-columns:repeat(6,1fr);">
        <div class="field"><label>坐标 X (mm)</label><input id="sh-x" type="number" step="0.5" value="${Math.round(numOr(existingEl?.xMm, 18) * 10) / 10}" /></div>
        <div class="field"><label>坐标 Y (mm)</label><input id="sh-y" type="number" step="0.5" value="${Math.round(numOr(existingEl?.yMm, 22) * 10) / 10}" /></div>
        <div class="field"><label>字号 (mm)</label><input id="sh-size" type="number" step="0.5" value="${numOr(pi.lineGap, 5.5)}" /></div>
        <div class="field"><label>字距 (mm)</label><input id="sh-space" type="number" step="0.2" value="${numOr(pi.space, 1.0)}" /></div>
        <div class="field"><label>行距微调</label><input id="sh-lgo" type="number" step="0.5" value="${numOr(pi.lineGapOffset, 1.0)}" /></div>
        <div class="field"><label>格内旋转 (°)</label><input id="sh-crot" type="number" step="1" value="${numOr(pi.rotation, 0)}" /></div>
      </div>

      <div class="field-grid" style="grid-template-columns:1fr 1.2fr 1.2fr 2fr;">
        <div class="field"><label>格内对齐</label>
          <select id="sh-align">
            <option value="Center" ${(pi.contentAlign || "Center") === "Center" ? "selected" : ""}>居中</option>
            <option value="Left" ${pi.contentAlign === "Left" ? "selected" : ""}>左对齐</option>
            <option value="Right" ${pi.contentAlign === "Right" ? "selected" : ""}>右对齐</option>
          </select>
        </div>
        <div class="field"><label>水平偏移范围 (mm)</label>
          <div class="field-row"><input id="sh-ox0" type="number" step="0.5" value="${numOr(pi.alignOffsetX, 0)}" /><input id="sh-ox1" type="number" step="0.5" value="${numOr(pi.alignOffsetXMax, 0)}" /></div>
        </div>
        <div class="field"><label>垂直偏移范围 (mm)</label>
          <div class="field-row"><input id="sh-oy0" type="number" step="0.5" value="${numOr(pi.alignOffsetY, 0)}" /><input id="sh-oy1" type="number" step="0.5" value="${numOr(pi.alignOffsetYMax, 0)}" /></div>
        </div>
        <div class="field"><label>书写字体组合（支持多字体权重）</label>
          <div class="font-picker-summary" id="sh-font-summary"></div>
        </div>
      </div>

      <div class="field-row" style="flex-wrap:wrap;">
        <label><input type="checkbox" id="sh-border" ${raw.outputBorder === true ? "checked" : ""}/> 同时输出表格边框刀路</label>
        <div style="display:flex;align-items:center;gap:5px;flex-wrap:wrap;">
          <label>每页行数(0=不分页)</label>
          <input id="sh-pln" type="number" min="0" value="${intOr(raw.pageLineNum, 0)}" style="width:58px;" />
          <button class="btn btn-xs" id="sh-pg-prev" type="button" title="上一页">‹</button>
          <input id="sh-pidx" type="number" min="1" value="${intOr(raw.pageIndex, 0) + 1}" style="width:48px;text-align:center;" title="当前页码（1 起）" />
          <span id="sh-pg-total" style="font-size:11.5px;color:var(--muted);">/ 1 页</span>
          <button class="btn btn-xs" id="sh-pg-next" type="button" title="下一页">›</button>
        </div>
        <div style="display:flex;gap:4px;">
          <button class="btn btn-xs" id="sh-add-row" type="button">+ 行</button>
          <button class="btn btn-xs" id="sh-del-row" type="button">− 行</button>
          <button class="btn btn-xs" id="sh-add-col" type="button">+ 列</button>
          <button class="btn btn-xs" id="sh-del-col" type="button">− 列</button>
        </div>
      </div>

      <div style="max-height:220px;overflow:auto;border:1px solid var(--line);border-radius:9px;" id="sh-table-wrap"></div>
    `;

    const fontSumEl = body.querySelector("#sh-font-summary");
    const renderFontSum = () => {
      fontSumEl.innerHTML = `
        <div class="font-picker-tags">
          ${pickedFonts.map((fn, i) => `<span class="font-tag">${escHtml(fontDisplayName(fn))}${pickedFonts.length > 1 ? ` ×${pickedChances[i] ?? 20}` : ""}</span>`).join("")}
        </div>
        <span style="font-size:11px;color:var(--accent-text);font-weight:600;flex-shrink:0;">选字体 ▸</span>
      `;
    };
    renderFontSum();
    fontSumEl.onclick = () => {
      const draftEl = {
        id: isEditing ? existingEl.id : undefined,
        name: existingEl?.name || "表格",
        xMm: numOr(body.querySelector("#sh-x").value, 18),
        yMm: numOr(body.querySelector("#sh-y").value, 22),
        rotationDeg: numOr(existingEl?.rotationDeg, 0),
        raw: {
          ...raw,
          allData: gridData,
          cellWidth: colWidths,
          allRowHeights: rowHeights,
          allCellRange: merges,
          outputBorder: body.querySelector("#sh-border").checked,
          pageLineNum: Math.max(0, intOr(body.querySelector("#sh-pln").value, 0)),
          pageIndex: Math.max(0, intOr(body.querySelector("#sh-pidx").value, 0)),
          redOnly: body.querySelector("#sh-red-only").checked,
          pageInfo: {
            ...pi,
            lineGap: numOr(body.querySelector("#sh-size").value, 5.5),
            space: numOr(body.querySelector("#sh-space").value, 1.0),
            lineGapOffset: numOr(body.querySelector("#sh-lgo").value, 1.0),
            rotation: numOr(body.querySelector("#sh-crot").value, 0),
            contentAlign: body.querySelector("#sh-align").value,
            alignOffsetX: numOr(body.querySelector("#sh-ox0").value, 0),
            alignOffsetXMax: numOr(body.querySelector("#sh-ox1").value, 0),
            alignOffsetY: numOr(body.querySelector("#sh-oy0").value, 0),
            alignOffsetYMax: numOr(body.querySelector("#sh-oy1").value, 0),
            fontPath: pickedFonts,
            fontChance: pickedChances,
          },
        },
      };
      openFontCatalogModal(
        ctx,
        pickedFonts,
        pickedChances,
        (nf, nc) => {
          draftEl.raw.pageInfo.fontPath = nf;
          draftEl.raw.pageInfo.fontChance = nc;
          openSheetModal(ctx, draftEl, onSaved);
        },
        false,
        () => openSheetModal(ctx, draftEl, onSaved),
      );
    };

    const tableWrap = body.querySelector("#sh-table-wrap");
    const ensureDenseSheetMetrics = () => {
      const cols = Math.max(1, colWidths.length, ...gridData.map((r) => r.length));
      colWidths = Array.from({ length: cols }, (_, c) => Math.max(8, numOr(colWidths[c], 90)));
      rowHeights = Array.from({ length: Math.max(1, gridData.length) }, (_, r) => Math.max(8, numOr(rowHeights[r], 36)));
      return cols;
    };
    const getSheetPageMeta = () => {
      const pln = Math.max(0, intOr(body.querySelector("#sh-pln")?.value, 0));
      const totalRows = Math.max(1, gridData.length);
      const totalPages = pln > 0 ? Math.max(1, Math.ceil(totalRows / pln)) : 1;
      const pidxEl = body.querySelector("#sh-pidx");
      let curPage1 = Math.max(1, Math.min(totalPages, intOr(pidxEl?.value, 1)));
      if (pidxEl) {
        pidxEl.max = String(totalPages);
        pidxEl.value = String(curPage1);
      }
      const lbl = body.querySelector("#sh-pg-total");
      if (lbl) lbl.textContent = `/ ${totalPages} 页`;
      const prevB = body.querySelector("#sh-pg-prev");
      const nextB = body.querySelector("#sh-pg-next");
      if (prevB) prevB.disabled = pln <= 0 || curPage1 <= 1;
      if (nextB) nextB.disabled = pln <= 0 || curPage1 >= totalPages;
      const startRow = pln > 0 ? (curPage1 - 1) * pln : 0;
      const endRow = pln > 0 ? Math.min(gridData.length, startRow + pln) : gridData.length;
      return { pln, totalPages, curPage0: curPage1 - 1, startRow, endRow };
    };
    const renderGrid = () => {
      const cols = ensureDenseSheetMetrics();
      const { startRow, endRow } = getSheetPageMeta();
      let html = '<table class="sheet-edit-table"><thead><tr><th style="width:74px;">行 / 高px</th>';
      for (let c = 0; c < cols; c++) {
        html += `<th>C${c + 1} <input type="number" class="sh-cw" data-c="${c}" value="${Math.round(numOr(colWidths[c], 90))}" style="width:50px;font-size:11px;padding:2px 4px;" title="列宽px"/></th>`;
      }
      html += "</tr></thead><tbody>";
      for (let r = startRow; r < endRow; r++) {
        const row = gridData[r];
        const rhVal = Math.round(numOr(rowHeights[r], 34));
        html += `<tr><td style="text-align:center;color:var(--muted);font-size:11px;white-space:nowrap;">${r + 1} <input type="number" class="sh-rh" data-r="${r}" min="0" value="${rhVal}" style="width:46px;font-size:11px;padding:1px 3px;" title="第 ${r + 1} 行高 (px，0=自动)"/></td>`;
        for (let c = 0; c < cols; c++) {
          const val = escHtml(row[c] ?? "");
          html += `<td><input type="text" class="sh-cell" data-r="${r}" data-c="${c}" value="${val}" /></td>`;
        }
        html += "</tr>";
      }
      html += "</tbody></table>";
      tableWrap.innerHTML = html;

      tableWrap.querySelectorAll(".sh-cell").forEach((inp) => {
        inp.oninput = () => {
          const r = +inp.dataset.r;
          const c = +inp.dataset.c;
          while (gridData[r].length <= c) gridData[r].push(null);
          gridData[r][c] = inp.value === "" ? null : inp.value;
        };
      });
      tableWrap.querySelectorAll(".sh-cw").forEach((inp) => {
        inp.oninput = () => { colWidths[+inp.dataset.c] = Math.max(8, numOr(inp.value, 80)); };
      });
      tableWrap.querySelectorAll(".sh-rh").forEach((inp) => {
        inp.oninput = () => {
          const v = numOr(inp.value, 0);
          rowHeights[+inp.dataset.r] = v <= 0 ? 0 : Math.max(8, v);
        };
      });
    };
    body.querySelector("#sh-pln").onchange = renderGrid;
    body.querySelector("#sh-pidx").onchange = renderGrid;
    body.querySelector("#sh-pg-prev").onclick = () => {
      const el = body.querySelector("#sh-pidx");
      el.value = String(Math.max(1, intOr(el.value, 1) - 1));
      renderGrid();
    };
    body.querySelector("#sh-pg-next").onclick = () => {
      const el = body.querySelector("#sh-pidx");
      el.value = String(intOr(el.value, 1) + 1);
      renderGrid();
    };
    renderGrid();

    body.querySelector("#sh-btn-blank").onclick = () => {
      const nr = Math.max(1, Math.min(512, intOr(body.querySelector("#sh-init-rows").value, 3)));
      const nc = Math.max(1, Math.min(256, intOr(body.querySelector("#sh-init-cols").value, 3)));
      gridData = Array.from({ length: nr }, () => Array(nc).fill(null));
      colWidths = Array(nc).fill(90);
      rowHeights = Array(nr).fill(36);
      merges = [];
      renderGrid();
      ctx.toast(`已生成 ${nr} 行 × ${nc} 列空白表格`);
    };

    body.querySelector("#sh-btn-recognize").onclick = async () => {
      try {
        const det = await ctx.invoke("excel_recognize_sheet_from_bg");
        const nextData = Array.from({ length: det.rows }, (_, r) =>
          Array.from({ length: det.cols }, (__, c) => gridData[r]?.[c] ?? null)
        );
        gridData = nextData;
        colWidths = det.colWidthsPx;
        rowHeights = det.rowHeightsPx;
        merges = det.merges || [];
        body.querySelector("#sh-x").value = String(Math.round(det.xMm * 10) / 10);
        body.querySelector("#sh-y").value = String(Math.round(det.yMm * 10) / 10);
        body.querySelector("#sh-init-rows").value = String(det.rows);
        body.querySelector("#sh-init-cols").value = String(det.cols);
        renderGrid();
        ctx.toast(`已识别底图表格：${det.rows} 行 × ${det.cols} 列（含 ${merges.length} 处合并格）`);
      } catch (e) {
        ctx.toast(String(e));
      }
    };

    const pruneMerges = () => {
      const maxR = Math.max(0, gridData.length - 1);
      const maxC = Math.max(0, Math.max(1, colWidths.length, ...gridData.map((r) => r.length)) - 1);
      merges = merges
        .map((m) => ({
          firstRow: Math.max(0, intOr(m.firstRow, 0)),
          lastRow: Math.min(maxR, intOr(m.lastRow, 0)),
          firstCol: Math.max(0, intOr(m.firstCol, 0)),
          lastCol: Math.min(maxC, intOr(m.lastCol, 0)),
        }))
        .filter((m) => m.firstRow <= m.lastRow && m.firstCol <= m.lastCol && (m.lastRow > m.firstRow || m.lastCol > m.firstCol));
    };

    body.querySelector("#sh-add-row").onclick = () => {
      const cols = Math.max(1, colWidths.length, ...gridData.map((r) => r.length));
      gridData.push(Array(cols).fill(null));
      rowHeights.push(36);
      renderGrid();
    };
    body.querySelector("#sh-del-row").onclick = () => {
      if (gridData.length > 1) {
        gridData.pop();
        rowHeights.pop();
        pruneMerges();
        renderGrid();
      }
    };
    body.querySelector("#sh-add-col").onclick = () => {
      const cols = Math.max(1, colWidths.length, ...gridData.map((r) => r.length));
      gridData.forEach((r) => {
        while (r.length < cols) r.push(null);
        r.push(null);
      });
      while (colWidths.length < cols) colWidths.push(90);
      colWidths.push(90);
      renderGrid();
    };
    body.querySelector("#sh-del-col").onclick = () => {
      const cols = Math.max(1, colWidths.length, ...gridData.map((r) => r.length));
      if (cols > 1) {
        const nextCols = cols - 1;
        gridData.forEach((r) => {
          if (r.length > nextCols) r.length = nextCols;
        });
        if (colWidths.length > nextCols) colWidths.length = nextCols;
        pruneMerges();
        renderGrid();
      }
    };

    const loadSheetAt = async (path, idx) => {
      try {
        const res = await ctx.invoke("excel_parse_table_file", {
          path,
          sheetIndex: idx,
          redOnly: body.querySelector("#sh-red-only").checked,
          // 自动段落改在「添加 / 更新」时统一处理（含手动输入的格子），导入时不再预先缩进
          autoGp: false,
          gpNum: 0,
        });
        gridData = res.data;
        colWidths = res.colWidthsPx;
        rowHeights = res.rowHeightsPx;
        merges = res.merges;
        body.querySelector("#sh-init-rows").value = String(gridData.length);
        body.querySelector("#sh-init-cols").value = String(colWidths.length);
        const sel = body.querySelector("#sh-sheet-sel");
        sel.innerHTML = res.sheetNames
          .map((n, i) => `<option value="${i}" ${i === res.selectedIndex ? "selected" : ""}>${escHtml(n)}</option>`)
          .join("");
        renderGrid();
      } catch (e) {
        ctx.toast(String(e));
      }
    };

    body.querySelector("#sh-btn-import").onclick = async () => {
      const fp = await ctx.invoke("pick_open_file", {
        title: "选择 Excel 或 Word 表格文件",
        extensions: ["xlsx", "xls", "docx"],
      });
      if (!fp) return;
      loadedFilePath = fp;
      await loadSheetAt(fp, 0);
    };

    const reloadCurrentIfLoaded = () => {
      if (loadedFilePath) {
        loadSheetAt(loadedFilePath, intOr(body.querySelector("#sh-sheet-sel").value, 0));
      }
    };
    body.querySelector("#sh-sheet-sel").onchange = reloadCurrentIfLoaded;
    body.querySelector("#sh-red-only").onchange = reloadCurrentIfLoaded;

    body.querySelector("#sh-btn-xlsx").onclick = async () => {
      const fp = await ctx.invoke("pick_save_file", {
        title: "导出Excel",
        defaultName: "export.xlsx",
        extension: "xlsx",
      });
      if (!fp) return;
      ensureDenseSheetMetrics();
      pruneMerges();
      try {
        const saved = await ctx.invoke("excel_export_xlsx", {
          req: { path: fp, allData: gridData, merges, colWidthsPx: colWidths, rowHeightsPx: rowHeights },
        });
        ctx.toast(`导出成功！${saved}`);
      } catch (e) {
        ctx.toast(String(e));
      }
    };

    const batchBtn = body.querySelector("#sh-btn-batch");
    if (batchBtn && isEditing) {
      batchBtn.onclick = async () => {
        const redOnly = body.querySelector("#sh-red-only").checked;
        await runBatchExportForSheet(ctx, existingEl.id, redOnly);
      };
    }

    const saveSheet = async (formatAll) => {
      try {
        ensureDenseSheetMetrics();
        pruneMerges();
        const pgMeta = getSheetPageMeta();
        const snap = await ctx.invoke("excel_upsert_sheet", {
          req: {
            id: isEditing ? existingEl.id : null,
            name: existingEl?.name || "表格",
            xMm: numOr(body.querySelector("#sh-x").value, 18),
            yMm: numOr(body.querySelector("#sh-y").value, 22),
            rotationDeg: numOr(existingEl?.rotationDeg, 0),
            colWidthsPx: colWidths,
            rowHeightsPx: rowHeights,
            allData: gridData,
            merges,
            outputBorder: body.querySelector("#sh-border").checked,
            autoGp: body.querySelector("#sh-autogp").checked,
            gpNum: Math.min(5, Math.max(1, intOr(body.querySelector("#sh-gpnum").value, 1))),
            pageLineNum: pgMeta.pln,
            pageIndex: pgMeta.curPage0,
            fontSizeMm: Math.max(0.1, numOr(body.querySelector("#sh-size").value, 5.5)),
            spaceMm: numOr(body.querySelector("#sh-space").value, 1.0),
            lineGapOffsetMm: numOr(body.querySelector("#sh-lgo").value, 1.0),
            cellRotationDeg: numOr(body.querySelector("#sh-crot").value, 0),
            alignOffsetX: numOr(body.querySelector("#sh-ox0").value, 0),
            alignOffsetXMax: numOr(body.querySelector("#sh-ox1").value, 0),
            alignOffsetY: numOr(body.querySelector("#sh-oy0").value, 0),
            alignOffsetYMax: numOr(body.querySelector("#sh-oy1").value, 0),
            contentAlign: body.querySelector("#sh-align").value,
            fonts: pickedFonts,
            chances: pickedChances,
            redOnly: body.querySelector("#sh-red-only").checked,
            formatAll,
          },
        });
        onSaved(snap);
        const allCellStr = gridData.flat().filter(Boolean).join("\n");
        const warned = await checkAndWarnMissingChars(ctx, pickedFonts, allCellStr);
        if (!warned) close();
      } catch (e) {
        ctx.toast(String(e));
      }
    };

    addBtn(foot, "取消", "", close);
    if (isEditing) {
      const fmtBtn = addBtn(foot, "格式化更新", "", () => {
        if (!window.confirm("把所有格子统一成当前的整表格式？单独设置过格式的格子也会被覆盖。")) return;
        saveSheet(true);
      });
      fmtBtn.title = "所有格子统一成上面的整表格式（单独设置过格式的格子也会被覆盖）";
    }
    const mainBtn = addBtn(foot, isEditing ? "更新表格" : "放入画布", "btn-primary", () => saveSheet(false));
    if (isEditing) mainBtn.title = "更新内容与整表格式；单独设置过格式的格子保留原格式";
  }, { wide: true });
}

// 「编辑当前格」：单独设置某一格文字与格式，并可选仅将格式同步到当前列/当前行
export function openSheetCellModal(ctx, sheetEl, row, col, onSaved, draftOverride = null) {
  const raw = sheetEl?.raw || {};
  const basePi = raw.pageInfo || {};
  // 注意 标准 infos 下标是 [col][row]（列主序），而 data 下标是 [row][col]（行主序）
  const cellPi = draftOverride?.cellPi || raw.infos?.[col]?.[row] || basePi;
  const initText = draftOverride?.text !== undefined ? draftOverride.text : (raw.data?.[row]?.[col] ?? "");
  let pickedFonts = Array.isArray(cellPi.fontPath) && cellPi.fontPath.length
    ? [...cellPi.fontPath]
    : (Array.isArray(basePi.fontPath) && basePi.fontPath.length ? [...basePi.fontPath] : (ctx.fonts[0] ? [ctx.fonts[0]] : []));
  let pickedChances = Array.isArray(cellPi.fontChance) && cellPi.fontChance.length === pickedFonts.length
    ? cellPi.fontChance.map((c) => Math.max(0, intOr(c, 20)))
    : pickedFonts.map(() => 20);
  const pln = Math.max(0, intOr(raw.pageLineNum, 0));
  const pidx = Math.max(0, intOr(raw.pageIndex, 0));
  const rowTitle = pln > 0 && pidx > 0
    ? `当前页第 ${row + 1} 行 / 总第 ${pidx * pln + row + 1} 行`
    : `第 ${row + 1} 行`;

  openModal(`编辑当前单元格 (${rowTitle}，第 ${col + 1} 列)`, (body, foot, close) => {
    body.innerHTML = `
      <div class="field">
        <div class="field-row">
          <label>单元格文字内容（支持多行换行）</label>
          <div style="display:flex;gap:6px;">
            <button class="btn btn-xs" id="sc-clear" type="button">清除</button>
            <button class="btn btn-xs" id="sc-paste" type="button">粘贴</button>
          </div>
        </div>
        <textarea id="sc-text" rows="4">${escHtml(initText)}</textarea>
      </div>
      <div class="field-grid" style="grid-template-columns:repeat(5,1fr);">
        <div class="field"><label>字号 (mm)</label><input id="sc-size" type="number" step="0.5" value="${numOr(cellPi.lineGap, numOr(basePi.lineGap, 5.5))}" /></div>
        <div class="field"><label>字距 (mm)</label><input id="sc-space" type="number" step="0.2" value="${numOr(cellPi.space, numOr(basePi.space, 1.0))}" /></div>
        <div class="field"><label>行距微调</label><input id="sc-lgo" type="number" step="0.5" value="${numOr(cellPi.lineGapOffset, numOr(basePi.lineGapOffset, 1.0))}" /></div>
        <div class="field"><label>格内旋转 (°)</label><input id="sc-rot" type="number" step="1" value="${numOr(cellPi.rotation, 0)}" /></div>
        <div class="field"><label>格内对齐</label>
          <select id="sc-align">
            <option value="Center" ${(cellPi.contentAlign || "Center") === "Center" ? "selected" : ""}>居中</option>
            <option value="Left" ${cellPi.contentAlign === "Left" ? "selected" : ""}>左对齐</option>
            <option value="Right" ${cellPi.contentAlign === "Right" ? "selected" : ""}>右对齐</option>
          </select>
        </div>
      </div>
      <div class="field-grid">
        <div class="field"><label>水平偏移范围 (mm)</label>
          <div class="field-row"><input id="sc-ox0" type="number" step="0.5" value="${numOr(cellPi.alignOffsetX, 0)}" /><input id="sc-ox1" type="number" step="0.5" value="${numOr(cellPi.alignOffsetXMax, 0)}" /></div>
        </div>
        <div class="field"><label>垂直偏移范围 (mm)</label>
          <div class="field-row"><input id="sc-oy0" type="number" step="0.5" value="${numOr(cellPi.alignOffsetY, 0)}" /><input id="sc-oy1" type="number" step="0.5" value="${numOr(cellPi.alignOffsetYMax, 0)}" /></div>
        </div>
      </div>
      <div class="field">
        <label>此单元格手写字体组合</label>
        <div class="font-picker-summary" id="sc-fonts"></div>
      </div>
      <div class="field-row" style="gap:18px;justify-content:flex-start;">
        <label style="cursor:pointer;"><input type="checkbox" id="sc-col" ${draftOverride?.applyCol ? "checked" : ""}/> 将格式应用到当前列（不覆盖其他格文字）</label>
        <label style="cursor:pointer;"><input type="checkbox" id="sc-row" ${draftOverride?.applyRow ? "checked" : ""}/> 将格式应用到当前行（不覆盖其他格文字）</label>
      </div>
    `;

    const ta = body.querySelector("#sc-text");
    body.querySelector("#sc-clear").onclick = () => { ta.value = ""; ta.focus(); };
    body.querySelector("#sc-paste").onclick = async () => {
      try {
        const clip = await navigator.clipboard.readText();
        if (clip) ta.value += clip;
      } catch {
        ctx.toast("无法读取剪贴板，请使用 Ctrl+V");
      }
    };

    const fBox = body.querySelector("#sc-fonts");
    fBox.innerHTML = `
      <div class="font-picker-tags">
        ${pickedFonts.map((fn, i) => `<span class="font-tag">${escHtml(fontDisplayName(fn))}${pickedFonts.length > 1 ? ` ×${pickedChances[i] ?? 20}` : ""}</span>`).join("")}
      </div>
      <span style="font-size:11px;color:var(--accent-text);font-weight:600;">更换 ▸</span>
    `;
    fBox.onclick = () => {
      const collectDraft = (nf, nc) => ({
        text: ta.value,
        applyCol: body.querySelector("#sc-col").checked,
        applyRow: body.querySelector("#sc-row").checked,
        cellPi: {
          lineGap: numOr(body.querySelector("#sc-size").value, 5.5),
          space: numOr(body.querySelector("#sc-space").value, 1.0),
          lineGapOffset: numOr(body.querySelector("#sc-lgo").value, 1.0),
          rotation: numOr(body.querySelector("#sc-rot").value, 0),
          contentAlign: body.querySelector("#sc-align").value,
          alignOffsetX: numOr(body.querySelector("#sc-ox0").value, 0),
          alignOffsetXMax: numOr(body.querySelector("#sc-ox1").value, 0),
          alignOffsetY: numOr(body.querySelector("#sc-oy0").value, 0),
          alignOffsetYMax: numOr(body.querySelector("#sc-oy1").value, 0),
          fontPath: nf,
          fontChance: nc,
        },
      });
      openFontCatalogModal(
        ctx,
        pickedFonts,
        pickedChances,
        (nf, nc) => openSheetCellModal(ctx, sheetEl, row, col, onSaved, collectDraft(nf, nc)),
        false,
        () => openSheetCellModal(ctx, sheetEl, row, col, onSaved, collectDraft(pickedFonts, pickedChances)),
      );
    };

    addBtn(foot, "取消", "", close);
    addBtn(foot, "保存单元格", "btn-primary", async () => {
      try {
        const textVal = ta.value;
        const snap = await ctx.invoke("excel_update_sheet_cell", {
          req: {
            id: sheetEl.id,
            col,
            row,
            text: textVal,
            fontSizeMm: Math.max(1.5, numOr(body.querySelector("#sc-size").value, 5.5)),
            spaceMm: numOr(body.querySelector("#sc-space").value, 1.0),
            lineGapOffsetMm: numOr(body.querySelector("#sc-lgo").value, 1.0),
            rotationDeg: numOr(body.querySelector("#sc-rot").value, 0),
            contentAlign: body.querySelector("#sc-align").value,
            alignOffsetX: numOr(body.querySelector("#sc-ox0").value, 0),
            alignOffsetXMax: numOr(body.querySelector("#sc-ox1").value, 0),
            alignOffsetY: numOr(body.querySelector("#sc-oy0").value, 0),
            alignOffsetYMax: numOr(body.querySelector("#sc-oy1").value, 0),
            fonts: pickedFonts,
            chances: pickedChances,
            applyToCol: body.querySelector("#sc-col").checked,
            applyToRow: body.querySelector("#sc-row").checked,
          },
        });
        onSaved(snap);
        const warned = await checkAndWarnMissingChars(ctx, pickedFonts, textVal);
        if (!warned) close();
      } catch (e) {
        ctx.toast(String(e));
      }
    });
  });
}

// ==================== 4. 多工具交互式矢量图形画板 ====================
export function openVectorModal(ctx, existingEl, onSaved) {
  const raw = existingEl?.raw || {};
  let svgPolys = Array.isArray(raw.polys) && raw.polys.length > 0 && (!Array.isArray(raw.pts) || raw.pts.length === 0)
    ? raw.polys.map((seg) => seg.map((p) => [...p]))
    : null;
  let pts = svgPolys
    ? []
    : (Array.isArray(raw.pts) && raw.pts.length >= 2 ? raw.pts.map((p) => [...p]) : [[0, 0], [60, 0], [60, 35], [0, 35]]);
  let drawTool = "poly"; // poly | free | rect | ellipse | line

  openModal(existingEl ? "编辑矢量画板图形" : "新建矢量画板图形", (body, foot, close, onClean) => {
    body.innerHTML = `
      <div class="field-row" style="flex-wrap:wrap;gap:8px;">
        <div class="seg-mini" id="vec-tools">
          <button class="seg-mini-btn active" data-tool="poly" type="button">折线点绘</button>
          <button class="seg-mini-btn" data-tool="free" type="button">自由手绘</button>
          <button class="seg-mini-btn" data-tool="rect" type="button">拖拽矩形</button>
          <button class="seg-mini-btn" data-tool="ellipse" type="button">拖拽椭圆</button>
          <button class="seg-mini-btn" data-tool="line" type="button">拖拽直线</button>
        </div>
        <div style="display:flex;gap:5px;flex-wrap:wrap;">
          <button class="btn btn-xs" data-preset="tri" type="button">正三角</button>
          <button class="btn btn-xs" data-preset="star" type="button">五角星</button>
          <button class="btn btn-xs" id="vec-undo-pt" type="button">退回一点</button>
          <button class="btn btn-xs" id="vec-clear" type="button">清空重绘</button>
        </div>
        <label><input type="checkbox" id="vec-closed" ${raw.closed === true || (!existingEl && !svgPolys) ? "checked" : ""}/> 闭合首尾</label>
      </div>
      <div id="vec-hint" style="font-size:11.5px;color:var(--muted);"></div>
      <canvas id="vec-pad" width="780" height="230" style="width:100%;height:230px;background:var(--paper);border:1px solid var(--line);border-radius:9px;cursor:crosshair;display:block;"></canvas>
      <div class="field-grid" style="grid-template-columns:repeat(4,1fr);">
        <div class="field"><label>元素名称</label><input id="vec-name" type="text" value="${escHtml(existingEl?.name || (svgPolys ? "SVG图形" : "画板图形"))}" /></div>
        <div class="field"><label>坐标 X (mm)</label><input id="vec-x" type="number" value="${numOr(existingEl?.xMm, 25)}" /></div>
        <div class="field"><label>坐标 Y (mm)</label><input id="vec-y" type="number" value="${numOr(existingEl?.yMm, 30)}" /></div>
        <div class="field"><label>线宽 (mm)</label><input id="vec-lw" type="number" step="0.1" value="${numOr(raw.lineWidth, 0.4)}" /></div>
      </div>
    `;

    const cvs = body.querySelector("#vec-pad");
    const closedChk = body.querySelector("#vec-closed");
    const hintEl = body.querySelector("#vec-hint");
    const scale = 3.2;
    const ox = 24, oy = 18;
    let dragStart = null;

    const toMm = (e) => {
      const r = cvs.getBoundingClientRect();
      const mx = Math.max(0, Math.round((((e.clientX - r.left) * (cvs.width / r.width) - ox) / scale) * 2) / 2);
      const my = Math.max(0, Math.round((((e.clientY - r.top) * (cvs.height / r.height) - oy) / scale) * 2) / 2);
      return [mx, my];
    };

    const draw = () => {
      const c = cvs.getContext("2d");
      c.clearRect(0, 0, cvs.width, cvs.height);
      c.strokeStyle = "rgba(120,140,170,0.18)";
      c.lineWidth = 1;
      c.beginPath();
      for (let x = ox; x < cvs.width; x += 10 * scale) { c.moveTo(x, 0); c.lineTo(x, cvs.height); }
      for (let y = oy; y < cvs.height; y += 10 * scale) { c.moveTo(0, y); c.lineTo(cvs.width, y); }
      c.stroke();

      const accent = getComputedStyle(document.documentElement).getPropertyValue("--accent").trim() || "#2b59c3";

      if (svgPolys && svgPolys.length > 0) {
        hintEl.textContent = `已载入多子路径图形（共 ${svgPolys.length} 条子路径）；可直接保存或点「清空重绘」开启交互式绘制。`;
        let maxX = 1, maxY = 1;
        for (const seg of svgPolys) {
          for (const [px, py] of seg) {
            if (px > maxX) maxX = px;
            if (py > maxY) maxY = py;
          }
        }
        const fit = Math.min((cvs.width - 48) / maxX, (cvs.height - 36) / maxY);
        c.strokeStyle = accent;
        c.lineWidth = 1.6;
        c.beginPath();
        for (const seg of svgPolys) {
          if (seg.length < 2) continue;
          c.moveTo(ox + seg[0][0] * fit, oy + seg[0][1] * fit);
          for (let i = 1; i < seg.length; i++) c.lineTo(ox + seg[i][0] * fit, oy + seg[i][1] * fit);
        }
        c.stroke();
        return;
      }

      const hints = {
        poly: "折线点绘：在网格画板上依次单击添加顶点（每格 10mm）",
        free: "自由手绘：按住鼠标左键在画板上自由书写或勾勒线条",
        rect: "拖拽矩形：按住左键拖拽拉出任意尺寸矩形",
        ellipse: "拖拽椭圆：按住左键拖拽拉出椭圆或正圆",
        line: "拖拽直线：按住左键从起点拖向终点生成直线段",
      };
      hintEl.textContent = hints[drawTool] || "";

      if (pts.length > 0) {
        c.strokeStyle = accent;
        c.lineWidth = 2;
        c.lineCap = "round";
        c.lineJoin = "round";
        c.beginPath();
        c.moveTo(ox + pts[0][0] * scale, oy + pts[0][1] * scale);
        for (let i = 1; i < pts.length; i++) c.lineTo(ox + pts[i][0] * scale, oy + pts[i][1] * scale);
        if (closedChk.checked && pts.length >= 3) c.closePath();
        c.stroke();

        if (pts.length <= 24) {
          pts.forEach(([px, py]) => {
            c.fillStyle = "#ffffff";
            c.beginPath();
            c.arc(ox + px * scale, oy + py * scale, 3.8, 0, Math.PI * 2);
            c.fill();
            c.stroke();
          });
        }
      }
    };

    body.querySelectorAll("#vec-tools .seg-mini-btn").forEach((b) => {
      b.onclick = () => {
        drawTool = b.dataset.tool;
        body.querySelectorAll("#vec-tools .seg-mini-btn").forEach((x) => x.classList.toggle("active", x === b));
        draw();
      };
    });

    let drawnShape = raw.shape || "polyline";
    cvs.onmousedown = (e) => {
      if (e.button !== 0) return;
      svgPolys = null;
      const [mx, my] = toMm(e);
      if (drawTool === "poly") {
        drawnShape = "polyline";
        pts.push([mx, my]);
        draw();
        return;
      }
      dragStart = [mx, my];
      if (drawTool === "free") {
        drawnShape = "polyline";
        pts = [[mx, my]];
        closedChk.checked = false;
      } else {
        drawnShape = drawTool;
      }
      draw();
    };

    cvs.onmousemove = (e) => {
      if (!dragStart) return;
      const [mx, my] = toMm(e);
      const [sx, sy] = dragStart;
      if (drawTool === "free") {
        const last = pts[pts.length - 1];
        if (!last || Math.hypot(mx - last[0], my - last[1]) >= 0.8) {
          pts.push([mx, my]);
        }
      } else if (drawTool === "rect") {
        pts = [[sx, sy], [mx, sy], [mx, my], [sx, my]];
        closedChk.checked = true;
      } else if (drawTool === "line") {
        pts = [[sx, sy], [mx, my]];
        closedChk.checked = false;
      } else if (drawTool === "ellipse") {
        const cx = (sx + mx) * 0.5;
        const cy = (sy + my) * 0.5;
        const rx = Math.max(1, Math.abs(mx - sx) * 0.5);
        const ry = Math.max(1, Math.abs(my - sy) * 0.5);
        pts = [];
        for (let i = 0; i < 48; i++) {
          const a = (i / 48) * Math.PI * 2;
          pts.push([cx + rx * Math.cos(a), cy + ry * Math.sin(a)]);
        }
        closedChk.checked = true;
      }
      draw();
    };

    const onUp = () => { dragStart = null; };
    window.addEventListener("mouseup", onUp);
    onClean(() => window.removeEventListener("mouseup", onUp));

    closedChk.onchange = draw;
    body.querySelector("#vec-undo-pt").onclick = () => {
      if (!svgPolys && pts.length > 0) {
        pts.pop();
        draw();
      }
    };
    body.querySelector("#vec-clear").onclick = () => {
      svgPolys = null;
      pts = [];
      draw();
    };

    body.querySelectorAll("[data-preset]").forEach((b) => {
      b.onclick = () => {
        svgPolys = null;
        const p = b.dataset.preset;
        if (p === "tri") {
          pts = [[30, 2], [58, 50], [2, 50]];
          closedChk.checked = true;
        } else if (p === "star") {
          pts = [];
          for (let i = 0; i < 10; i++) {
            const r = i % 2 === 0 ? 26 : 11;
            const a = -Math.PI / 2 + (i * Math.PI) / 5;
            pts.push([30 + r * Math.cos(a), 28 + r * Math.sin(a)]);
          }
          closedChk.checked = true;
        }
        draw();
      };
    });
    draw();

    addBtn(foot, "取消", "", close);
    addBtn(foot, existingEl ? "更新图形" : "放入画布", "btn-primary", async () => {
      if (!svgPolys && pts.length < 2) {
        ctx.toast("请至少绘制 2 个顶点");
        return;
      }
      let normPts = [];
      let normPolys = [];
      let shape = raw.shape || "polyline";
      if (svgPolys) {
        normPolys = svgPolys;
        shape = raw.shape || "svg";
      } else {
        const minX = Math.min(...pts.map((p) => p[0]));
        const minY = Math.min(...pts.map((p) => p[1]));
        normPts = pts.map(([x, y]) => [x - minX, y - minY]);
        shape = drawnShape || "polyline";
      }
      try {
        const snap = await ctx.invoke("excel_upsert_vector", {
          id: existingEl ? existingEl.id : null,
          name: body.querySelector("#vec-name").value.trim() || "画板图形",
          shape,
          closed: svgPolys ? !!raw.closed : closedChk.checked,
          lineWidth: Math.max(0.1, numOr(body.querySelector("#vec-lw").value, 0.4)),
          pts: normPts,
          polys: normPolys,
          xMm: numOr(body.querySelector("#vec-x").value, 25),
          yMm: numOr(body.querySelector("#vec-y").value, 30),
          rotationDeg: numOr(existingEl?.rotationDeg, 0),
        });
        onSaved(snap);
        close();
      } catch (e) {
        ctx.toast(String(e));
      }
    });
  });
}

// ==================== 5. 流程图可视化编辑器 ====================
// 几何与算法照 / `flow.FlowEditor` 翻译（单位一律 mm）：
// 正交路由 + 手工拐点、三种自动布局（分层 / 环形 / 力导向）、整图快照撤销重做、SVG / PNG 导出。

const FL_PX_PER_MM = 3.0; // 画布基准像素/毫米
const FL_SNAP_MM = 1; // 吸附步长
const FL_PAGE_W = 210; // 自动布局所用纸张
const FL_PAGE_H = 297;
const FL_TEXT_MM = 4.0; // 框内字号 / 行距 / 基线偏移
const FL_LINE_MM = 4.7;
const FL_ASCENT_MM = 3.5;
const FL_PAD_MM = 1.5;
const FL_STROKE_MM = 0.3;
const FL_INK = "#26282b"; // 导出固定按白纸深墨（标准 Diagram.ink(false)）
const FL_FONT_FAMILY = "Microsoft YaHei,SimHei,sans-serif";
const FL_UNDO_MAX = 50;
const FL_CANVAS_PAD = 16; // 画布四周留白（像素）
const FL_RULER = 26; // 顶 / 左毫米标尺的宽度

const flIsH = (side) => side === "E" || side === "W";

/* * 固定英文小数点、最多两位、去尾零。 */
function flFmt(v) {
  let s = (Number.isFinite(v) ? v : 0).toFixed(2);
  if (s.indexOf(".") >= 0) s = s.replace(/0+$/, "").replace(/\.$/, "");
  return s === "-0" ? "0" : s;
}

/* * 边锚点：N/E/S/W 的边中点；认不出的边按 W 算。 */
function flAnchor(n, side) {
  const cx = n.x + n.w / 2;
  const cy = n.y + n.h / 2;
  if (side === "N") return [cx, n.y];
  if (side === "S") return [cx, n.y + n.h];
  if (side === "E") return [n.x + n.w, cy];
  return [n.x, cy];
}

/* * 两端都横/都竖时过中线，否则一个拐角；背对背横向时绕两框外侧。 */
function flRouteAuto(a, sa, b, sb) {
  const p = flAnchor(a, sa);
  const q = flAnchor(b, sb);
  if (sa === "E" && sb === "W" && p[0] >= q[0]) {
    const right = Math.max(a.x + a.w, b.x + b.w) + 3;
    const left = Math.min(a.x, b.x) - 3;
    const top = Math.min(a.y, b.y) - 3;
    return [p, [right, p[1]], [right, top], [left, top], [left, q[1]], q];
  }
  if (sa === "W" && sb === "E" && p[0] <= q[0]) {
    const left = Math.min(a.x, b.x) - 3;
    const right = Math.max(a.x + a.w, b.x + b.w) + 3;
    const top = Math.min(a.y, b.y) - 3;
    return [p, [left, p[1]], [left, top], [right, top], [right, q[1]], q];
  }
  const pts = [p];
  if (flIsH(sa) && flIsH(sb)) {
    const mx = (p[0] + q[0]) / 2;
    pts.push([mx, p[1]], [mx, q[1]]);
  } else if (!flIsH(sa) && !flIsH(sb)) {
    const my = (p[1] + q[1]) / 2;
    pts.push([p[0], my], [q[0], my]);
  } else if (flIsH(sa)) {
    pts.push([q[0], p[1]]);
  } else {
    pts.push([p[0], q[1]]);
  }
  pts.push(q);
  return pts;
}

/* * 有手工拐点时拿它们当中间点，两端仍按锚点走。 */
function flRoute(l, a, b) {
  const auto = flRouteAuto(a, l.fromSide, b, l.toSide);
  if (!Array.isArray(l.bends) || !l.bends.length || auto.length < 2) return auto;
  return [auto[0], ...l.bends.map((p) => [p[0], p[1]]), auto[auto.length - 1]];
}

/** 自动路由的中间拐点（第一次手工加拐点时拿它当底，线不会突然跳）。 */
function flAutoBends(l, a, b) {
  return flRouteAuto(a, l.fromSide, b, l.toSide).slice(1, -1).map((p) => [p[0], p[1]]);
}

/** 点到线段距离（mm），连线命中测试用。 */
function flDistToSeg(px, py, a, b) {
  const vx = b[0] - a[0];
  const vy = b[1] - a[1];
  const len2 = vx * vx + vy * vy;
  let t = len2 < 1e-9 ? 0 : ((px - a[0]) * vx + (py - a[1]) * vy) / len2;
  t = Math.max(0, Math.min(1, t));
  return Math.hypot(px - (a[0] + t * vx), py - (a[1] + t * vy));
}

/* * 箭头三角（指向 q，长 2.6mm、半宽 1.1mm）；两点重合返回 null。 */
function flArrowHead(p, q) {
  let dx = q[0] - p[0];
  let dy = q[1] - p[1];
  const len = Math.hypot(dx, dy);
  if (len < 1e-6) return null;
  dx /= len;
  dy /= len;
  const s = 2.6;
  const w = 1.1;
  return [
    [q[0], q[1]],
    [q[0] - dx * s - dy * w, q[1] - dy * s + dx * w],
    [q[0] - dx * s + dy * w, q[1] - dy * s - dx * w],
  ];
}

const flPolyD = (pts, close) =>
  pts.map((p, i) => `${i ? "L" : "M"}${flFmt(p[0])} ${flFmt(p[1])}`).join(" ") + (close ? " Z" : "");

/* * 节点外形（SVG path 数据，画布 Path2D 与 SVG 导出共用一份几何）。双格表头 = 外框 + 中间细条。 */
function flShapePaths(n) {
  const { x, y, w, h } = n;
  const rect = (rx, ry, rw, rh) => flPolyD([[rx, ry], [rx + rw, ry], [rx + rw, ry + rh], [rx, ry + rh]], true);
  if (n.shape === "header") return [rect(x, y, w, h), rect(x + w / 2 - 0.1, y, 0.2, h)];
  if (n.shape === "rect") return [rect(x, y, w, h)];
  if (n.shape === "ellipse") {
    const rx = w / 2;
    const ry = h / 2;
    return [
      `M${flFmt(x)} ${flFmt(y + ry)} A${flFmt(rx)} ${flFmt(ry)} 0 0 1 ${flFmt(x + w)} ${flFmt(y + ry)} ` +
        `A${flFmt(rx)} ${flFmt(ry)} 0 0 1 ${flFmt(x)} ${flFmt(y + ry)} Z`,
    ];
  }
  if (n.shape === "diamond") {
    return [flPolyD([[x + w / 2, y], [x + w, y + h / 2], [x + w / 2, y + h], [x, y + h / 2]], true)];
  }
  // 圆角框：标准 RoundRectangle2D(arcw = arch = 3) → 圆角半径 1.5mm
  const r = Math.max(0, Math.min(1.5, w / 2, h / 2));
  const f = flFmt;
  return [
    `M${f(x + r)} ${f(y)} L${f(x + w - r)} ${f(y)} A${f(r)} ${f(r)} 0 0 1 ${f(x + w)} ${f(y + r)} ` +
      `L${f(x + w)} ${f(y + h - r)} A${f(r)} ${f(r)} 0 0 1 ${f(x + w - r)} ${f(y + h)} ` +
      `L${f(x + r)} ${f(y + h)} A${f(r)} ${f(r)} 0 0 1 ${f(x)} ${f(y + h - r)} ` +
      `L${f(x)} ${f(y + r)} A${f(r)} ${f(r)} 0 0 1 ${f(x + r)} ${f(y)} Z`,
  ];
}

/* * 每行基线 y（mm）：整块在框内垂直居中。 */
function flBaselines(y, h, count) {
  const top = y + (h - count * FL_LINE_MM) / 2 + FL_ASCENT_MM;
  return Array.from({ length: count }, (_, i) => top + i * FL_LINE_MM);
}

const flTextX = (x, w, align) => (align === 0 ? x + FL_PAD_MM : align === 2 ? x + w - FL_PAD_MM : x + w / 2);
const flLines = (text) => (text ? String(text).split("\n") : []);

/* * 标签整条写成 `$...$` 就按公式排，返回 LaTeX 与字号（框高 × 0.45，至少 3mm）。 */
function flNodeFormula(text, h) {
  const t = String(text || "");
  if (t.length < 3 || t[0] !== "$" || t[t.length - 1] !== "$") return null;
  let size = h * 0.45;
  if (!(size >= 3) || !Number.isFinite(size)) size = 3;
  return { latex: t.slice(1, -1), size };
}

const flFormulaKey = (f) => `${f.latex}\u0001${f.size}`;

/** 导出前把图里所有 `$...$` 公式轮廓先向后端要好（失败的记 null，按普通文字画）。 */
async function flLoadFormulas(invoke, diag) {
  const map = new Map();
  const want = [];
  for (const n of diag.nodes) {
    want.push(flNodeFormula(n.text, n.h));
    if (n.shape === "header") want.push(flNodeFormula(n.right, n.h));
  }
  for (const f of want) {
    if (!f || map.has(flFormulaKey(f))) continue;
    try {
      const res = await invoke("excel_preview_formula", { latex: f.latex, sizeMm: f.size });
      map.set(flFormulaKey(f), res && Array.isArray(res.paths) && res.paths.length ? res : null);
    } catch {
      map.set(flFormulaKey(f), null);
    }
  }
  return map;
}

/* * 公式在这个框里的轮廓折线（mm，绝对坐标）：水平按 align、竖直居中；不是公式或没轮廓返回 null。 */
function flFormulaSegs(text, bx, by, bw, bh, align, fmap) {
  const f = flNodeFormula(text, bh);
  const res = f ? fmap.get(flFormulaKey(f)) : null;
  if (!res) return null;
  const fw = Number(res.widthMm) || 0;
  const fh = Number(res.heightMm) || 0;
  const tx = align === 0 ? bx + FL_PAD_MM : align === 2 ? bx + bw - FL_PAD_MM - fw : bx + bw / 2 - fw / 2;
  const ty = by + bh / 2 - fh / 2;
  return res.paths.filter((p) => p.length >= 2).map((p) => p.map(([px, py]) => [px + tx, py + ty]));
}

/* * 连线标签的落点：折线中间那段的中点。 */
function flLabelAt(pts) {
  const mid = Math.floor(pts.length / 2);
  const p0 = pts[Math.max(0, mid - 1)];
  const p1 = pts[mid];
  return [(p0[0] + p1[0]) / 2, (p0[1] + p1[1]) / 2];
}

/* * 整图外接（mm）：最小 210×297、按内容 +10 取整。 */
function flBounds(diag) {
  let w = FL_PAGE_W;
  let h = FL_PAGE_H;
  const byId = new Map(diag.nodes.map((n) => [n.id, n]));
  for (const n of diag.nodes) {
    w = Math.max(w, n.x + n.w + 10);
    h = Math.max(h, n.y + n.h + 10);
  }
  for (const l of diag.links) {
    const a = byId.get(l.from);
    const b = byId.get(l.to);
    if (!a || !b) continue;
    for (const p of flRoute(l, a, b)) {
      w = Math.max(w, p[0] + 10);
      h = Math.max(h, p[1] + 10);
    }
  }
  return [Math.ceil(w), Math.ceil(h)];
}

/* * 清洗流程图对象：坏节点、重复 id、悬空连线、坏拐点都丢掉。 */
function flNormalize(src) {
  const d = src && typeof src === "object" ? src : {};
  const ids = new Set();
  const num = (v, def) => (typeof v === "number" && Number.isFinite(v) ? v : def);
  const nodes = [];
  for (const n of Array.isArray(d.nodes) ? d.nodes : []) {
    if (!n || typeof n.id !== "string" || !n.id || ids.has(n.id)) continue;
    if (!(typeof n.x === "number" && Number.isFinite(n.x)) || !(typeof n.y === "number" && Number.isFinite(n.y))) continue;
    ids.add(n.id);
    const w = num(n.w, 40);
    const h = num(n.h, 14);
    nodes.push({
      id: n.id,
      shape: typeof n.shape === "string" ? n.shape : "round",
      x: n.x,
      y: n.y,
      w: w > 0 ? w : 40,
      h: h > 0 ? h : 14,
      text: typeof n.text === "string" ? n.text : "",
      right: typeof n.right === "string" ? n.right : "",
      align: Number.isInteger(n.align) ? n.align : 1,
    });
  }
  const links = [];
  for (const l of Array.isArray(d.links) ? d.links : []) {
    if (!l || !ids.has(l.from) || !ids.has(l.to)) continue;
    links.push({
      from: l.from,
      to: l.to,
      fromSide: typeof l.fromSide === "string" ? l.fromSide : "S",
      toSide: typeof l.toSide === "string" ? l.toSide : "N",
      label: typeof l.label === "string" ? l.label : "",
      bends: (Array.isArray(l.bends) ? l.bends : [])
        .filter((p) => Array.isArray(p) && p.length >= 2 && Number.isFinite(p[0]) && Number.isFinite(p[1]))
        .map((p) => [p[0], p[1]]),
    });
  }
  return { nodes, links };
}

// ---------- 自动布局 ----------

/** 分层：按连线方向排名（最长路径，有环也只松弛 |V| 轮），同层一行、层内按当前 x 排，整行水平居中到纸上。 */
function flLayoutLayered(diag, snap) {
  const rank = new Map(diag.nodes.map((n) => [n.id, 0]));
  for (let it = 0; it < diag.nodes.length; it++) {
    let changed = false;
    for (const l of diag.links) {
      const a = rank.get(l.from);
      const b = rank.get(l.to);
      if (a === undefined || b === undefined) continue;
      if (b < a + 1) {
        rank.set(l.to, a + 1);
        changed = true;
      }
    }
    if (!changed) break;
  }
  const layers = new Map();
  for (const n of diag.nodes) {
    const r = rank.get(n.id);
    if (!layers.has(r)) layers.set(r, []);
    layers.get(r).push(n);
  }
  const keys = [...layers.keys()].sort((a, b) => a - b);
  const margin = 15;
  const gapX = 14;
  const gapY = 18;
  let y = margin;
  for (const k of keys) {
    const row = layers.get(k).sort((p, q) => p.x - q.x); // 稳定排序，
    let total = gapX * (row.length - 1);
    let maxH = 0;
    for (const n of row) {
      total += n.w;
      maxH = Math.max(maxH, n.h);
    }
    let x = Math.max(margin, (FL_PAGE_W - total) / 2);
    for (const n of row) {
      n.x = snap(x);
      n.y = snap(y);
      x += n.w + gapX;
    }
    y += maxH + gapY;
  }
  return `分层自动布局（${keys.length} 层`;
}

/** 环形：所有块从正上方起顺时针均匀排一圈，半径按「每块都放得下」反解；不吸附网格（吸了就不圆了）。 */
function flLayoutCircular(diag) {
  const n = diag.nodes.length;
  const cx = FL_PAGE_W / 2;
  const cy = FL_PAGE_H / 2;
  if (n === 1) {
    const only = diag.nodes[0];
    only.x = cx - only.w / 2;
    only.y = cy - only.h / 2;
    return "环形布局（1 个块，摆纸中间";
  }
  let need = 0;
  let maxSize = 0;
  for (const m of diag.nodes) {
    need += Math.hypot(m.w, m.h) + 14;
    maxSize = Math.max(maxSize, Math.max(m.w, m.h));
  }
  const r = Math.max(maxSize, need / (2 * Math.PI));
  diag.nodes.forEach((nd, i) => {
    const a = -Math.PI / 2 + (2 * Math.PI * i) / n;
    nd.x = cx + r * Math.cos(a) - nd.w / 2;
    nd.y = cy + r * Math.sin(a) - nd.h / 2;
  });
  return `环形布局（半径 ${Math.round(r)}mm`;
}

/**
 * 力导向（Fruchterman-Reingold 简化版）：连线当弹簧拉近、所有块互相排斥。
 * 没有随机数：以当前坐标为起点、120 轮、温度每轮 ×0.97，同一份图跑两次结果相同；两块重合时按下标差给确定方向。
 * 收口：整块居中到纸上，比纸大就按坐标等比缩回（块本身不缩），不吸附网格。
 */
function flLayoutForce(diag) {
  const nodes = diag.nodes;
  const n = nodes.length;
  const px = new Array(n);
  const py = new Array(n);
  const k = Math.sqrt((FL_PAGE_W * FL_PAGE_H) / Math.max(1, n));
  for (let i = 0; i < n; i++) {
    px[i] = nodes[i].x + nodes[i].w / 2;
    py[i] = nodes[i].y + nodes[i].h / 2;
  }
  const index = new Map();
  nodes.forEach((nd, i) => {
    if (!index.has(nd.id)) index.set(nd.id, i);
  });
  const dx = new Array(n);
  const dy = new Array(n);
  let temp = k * 0.4;
  const iters = 120;
  for (let it = 0; it < iters; it++) {
    dx.fill(0);
    dy.fill(0);
    for (let i = 0; i < n; i++) {
      for (let j = i + 1; j < n; j++) {
        let vx = px[i] - px[j];
        let vy = py[i] - py[j];
        let dd = Math.hypot(vx, vy);
        if (dd < 1e-6) {
          vx = (i - j) * 1e-3;
          vy = 1e-3;
          dd = Math.hypot(vx, vy);
        }
        const f = (k * k) / dd; // 斥力
        dx[i] += (vx / dd) * f;
        dy[i] += (vy / dd) * f;
        dx[j] -= (vx / dd) * f;
        dy[j] -= (vy / dd) * f;
      }
    }
    for (const l of diag.links) {
      // 连线 = 引力
      const i = index.has(l.from) ? index.get(l.from) : -1;
      const j = index.has(l.to) ? index.get(l.to) : -1;
      if (i < 0 || j < 0 || i === j) continue;
      const vx = px[i] - px[j];
      const vy = py[i] - py[j];
      const dd = Math.max(1e-6, Math.hypot(vx, vy));
      const f = (dd * dd) / k;
      dx[i] -= (vx / dd) * f;
      dy[i] -= (vy / dd) * f;
      dx[j] += (vx / dd) * f;
      dy[j] += (vy / dd) * f;
    }
    for (let i = 0; i < n; i++) {
      const d2 = Math.hypot(dx[i], dy[i]);
      const step = Math.min(d2, temp);
      if (d2 > 1e-9) {
        px[i] += (dx[i] / d2) * step;
        py[i] += (dy[i] / d2) * step;
      }
    }
    temp *= 0.97;
  }
  let x0 = Infinity;
  let y0 = Infinity;
  let x1 = -Infinity;
  let y1 = -Infinity;
  for (let i = 0; i < n; i++) {
    x0 = Math.min(x0, px[i] - nodes[i].w / 2);
    y0 = Math.min(y0, py[i] - nodes[i].h / 2);
    x1 = Math.max(x1, px[i] + nodes[i].w / 2);
    y1 = Math.max(y1, py[i] + nodes[i].h / 2);
  }
  const margin = 12;
  const sc = Math.min(1, Math.min((FL_PAGE_W - 2 * margin) / Math.max(1, x1 - x0), (FL_PAGE_H - 2 * margin) / Math.max(1, y1 - y0)));
  const ccx = (x0 + x1) / 2;
  const ccy = (y0 + y1) / 2;
  for (let i = 0; i < n; i++) {
    nodes[i].x = FL_PAGE_W / 2 + (px[i] - ccx) * sc - nodes[i].w / 2;
    nodes[i].y = FL_PAGE_H / 2 + (py[i] - ccy) * sc - nodes[i].h / 2;
  }
  return `力导向布局（${iters} 轮迭代、无随机数`;
}

// ---------- 导出 ----------

/** 整张图 → SVG 文本（白底深墨，单位 mm）。`$...$` 公式用后端轮廓按奇偶规则填充；连线标签写在中段上方。 */
function flToSvg(diag, fmap) {
  const [bw, bh] = flBounds(diag);
  const byId = new Map(diag.nodes.map((n) => [n.id, n]));
  const out = [];
  out.push('<?xml version="1.0" encoding="UTF-8"?>\n');
  out.push(`<svg xmlns="http://www.w3.org/2000/svg" width="${flFmt(bw)}mm" height="${flFmt(bh)}mm" viewBox="0 0 ${flFmt(bw)} ${flFmt(bh)}">\n`);
  out.push('<rect width="100%" height="100%" fill="#ffffff"/>\n');
  out.push(`<g fill="none" stroke="${FL_INK}" stroke-width="${FL_STROKE_MM}" stroke-linecap="round">\n`);
  const labels = [];
  for (const l of diag.links) {
    const a = byId.get(l.from);
    const b = byId.get(l.to);
    if (!a || !b) continue;
    const pts = flRoute(l, a, b);
    out.push(`<path d="${flPolyD(pts, false)}"/>\n`);
    const head = flArrowHead(pts[pts.length - 2], pts[pts.length - 1]);
    if (head) out.push(`<path d="${flPolyD(head, true)}" fill="${FL_INK}"/>\n`);
    if (String(l.label || "").trim()) labels.push([flLabelAt(pts), l.label]);
  }
  out.push("</g>\n");

  const text = (bx, by, bw2, bh2, body, align) => {
    const segs = flFormulaSegs(body, bx, by, bw2, bh2, align, fmap);
    if (segs) {
      const d = segs.map((s) => flPolyD(s, true)).join(" ");
      out.push(`<path d="${d}" fill="${FL_INK}" fill-rule="evenodd" stroke="${FL_INK}" stroke-width="0.2"/>\n`);
      return;
    }
    const lines = flLines(body);
    if (!lines.length) return;
    const bl = flBaselines(by, bh2, lines.length);
    const anchor = align === 0 ? "start" : align === 2 ? "end" : "middle";
    const tx = flTextX(bx, bw2, align);
    lines.forEach((ln, i) => {
      out.push(
        `<text x="${flFmt(tx)}" y="${flFmt(bl[i])}" font-size="${flFmt(FL_TEXT_MM)}" font-family="${FL_FONT_FAMILY}" ` +
          `text-anchor="${anchor}" fill="${FL_INK}">${escHtml(ln)}</text>\n`,
      );
    });
  };
  for (const n of diag.nodes) {
    for (const d of flShapePaths(n)) {
      out.push(`<path d="${d}" fill="#ffffff" stroke="${FL_INK}" stroke-width="${FL_STROKE_MM}"/>\n`);
    }
    if (n.shape === "header") {
      text(n.x, n.y, n.w / 2, n.h, n.text, n.align);
      text(n.x + n.w / 2, n.y, n.w / 2, n.h, n.right, n.align);
    } else {
      text(n.x, n.y, n.w, n.h, n.text, n.align);
    }
  }
  for (const [[mx, my], lbl] of labels) {
    out.push(
      `<text x="${flFmt(mx)}" y="${flFmt(my - 1)}" font-size="3.2" font-family="${FL_FONT_FAMILY}" ` +
        `text-anchor="middle" fill="${FL_INK}">${escHtml(lbl)}</text>\n`,
    );
  }
  out.push("</svg>\n");
  return out.join("");
}

/* * 整张图画到 2D 上下文。PNG 导出用。 */
function flPaint(c, diag, ppm, fmap, ink, paper) {
  const byId = new Map(diag.nodes.map((n) => [n.id, n]));
  c.save();
  c.setTransform(ppm, 0, 0, ppm, 0, 0);
  c.lineCap = "round";
  c.lineJoin = "round";
  c.lineWidth = FL_STROKE_MM;
  c.strokeStyle = ink;
  c.fillStyle = ink;
  const labels = [];
  for (const l of diag.links) {
    const a = byId.get(l.from);
    const b = byId.get(l.to);
    if (!a || !b) continue;
    const pts = flRoute(l, a, b);
    c.stroke(new Path2D(flPolyD(pts, false)));
    const head = flArrowHead(pts[pts.length - 2], pts[pts.length - 1]);
    if (head) c.fill(new Path2D(flPolyD(head, true)));
    if (String(l.label || "").trim()) labels.push([flLabelAt(pts), l.label]);
  }
  const texts = [];
  for (const n of diag.nodes) {
    for (const d of flShapePaths(n)) {
      const p = new Path2D(d);
      c.fillStyle = paper;
      c.fill(p);
      c.strokeStyle = ink;
      c.stroke(p);
    }
    const one = (bx, by, bw, bh, body) => {
      const segs = flFormulaSegs(body, bx, by, bw, bh, n.align, fmap);
      if (segs) {
        c.fillStyle = ink;
        c.fill(new Path2D(segs.map((s) => flPolyD(s, true)).join(" ")), "evenodd");
      } else {
        texts.push([bx, by, bw, bh, body, n.align]);
      }
    };
    if (n.shape === "header") {
      one(n.x, n.y, n.w / 2, n.h, n.text);
      one(n.x + n.w / 2, n.y, n.w / 2, n.h, n.right);
    } else {
      one(n.x, n.y, n.w, n.h, n.text);
    }
    // 文字要压在本节点外框之上、下一个节点之下，所以每个节点画完就落字
    c.setTransform(1, 0, 0, 1, 0, 0);
    c.fillStyle = ink;
    c.textBaseline = "alphabetic";
    c.font = `${Math.max(7, Math.round(FL_TEXT_MM * ppm))}px ${FL_FONT_FAMILY}`;
    for (const [bx, by, bw, bh, body, align] of texts.splice(0)) {
      const lines = flLines(body);
      const bl = flBaselines(by, bh, lines.length);
      c.textAlign = align === 0 ? "left" : align === 2 ? "right" : "center";
      lines.forEach((ln, i) => c.fillText(ln, flTextX(bx, bw, align) * ppm, bl[i] * ppm));
    }
    c.setTransform(ppm, 0, 0, ppm, 0, 0);
  }
  c.setTransform(1, 0, 0, 1, 0, 0);
  c.fillStyle = ink;
  c.textAlign = "center";
  c.font = `${Math.max(7, Math.round(3.2 * ppm))}px ${FL_FONT_FAMILY}`;
  for (const [[mx, my], lbl] of labels) c.fillText(lbl, mx * ppm, (my - 1) * ppm);
  c.restore();
}

export function openFlowModal(ctx, existingEl, onSaved) {
  const raw = existingEl?.raw || {};
  let diag = {
    nodes: [
      { id: "n1", shape: "round", x: 10, y: 8, w: 38, h: 14, text: "开始", right: "", align: 1 },
      { id: "n2", shape: "diamond", x: 11, y: 34, w: 36, h: 18, text: "条件判断", right: "", align: 1 },
      { id: "n3", shape: "rect", x: 72, y: 36, w: 38, h: 14, text: "执行处理", right: "", align: 1 },
    ],
    links: [
      { from: "n1", to: "n2", fromSide: "S", toSide: "N", label: "", bends: [] },
      { from: "n2", to: "n3", fromSide: "E", toSide: "W", label: "是", bends: [] },
    ],
  };
  try { if (raw.diagram) diag = JSON.parse(raw.diagram); } catch {}
  diag = flNormalize(diag);
  let selNodeId = diag.nodes[0]?.id || null;
  let selLinkIdx = -1;
  const initWriteText = existingEl ? raw.writeText === true : true;

  openModal(existingEl ? "编辑流程图" : "新建自动连线流程图", (body, foot, close, onClean) => {
    const menuItemStyle = "display:block;width:100%;text-align:left;margin:2px 0;";
    body.innerHTML = `
      <div class="field-row" style="flex-wrap:wrap;">
        <div style="display:flex;gap:5px;flex-wrap:wrap;align-items:center;">
          <button class="btn btn-sm btn-primary" id="fl-tool-select" type="button" title="选择、移动节点与拖 8 角手柄缩放">选择</button>
          <button class="btn btn-sm" id="fl-tool-connect" type="button" title="连线模式：依次点击起点节点和终点节点自动连线（Esc 退出）">连线模式</button>
          <button class="btn btn-sm" data-addshape="round" type="button">+ 圆角框</button>
          <button class="btn btn-sm" data-addshape="rect" type="button">+ 矩形</button>
          <button class="btn btn-sm" data-addshape="diamond" type="button">+ 菱形</button>
          <button class="btn btn-sm" data-addshape="ellipse" type="button">+ 椭圆</button>
          <button class="btn btn-sm" data-addshape="header" type="button">+ 双格表头</button>
          <span style="position:relative;display:inline-block;">
            <button class="btn btn-sm btn-tonal" id="fl-layout-btn" type="button" title="重排所有块：分层（按连线方向）/ 环形（均匀一圈）/ 力导向（连线当弹簧）—— 三种都能 Ctrl+Z 回">自动布局 ${icon("chevronDown", 12)}</button>
            <span id="fl-layout-menu" style="display:none;position:absolute;left:0;top:calc(100% + 4px);z-index:30;min-width:180px;padding:4px;background:var(--panel);border:1px solid var(--line);border-radius:var(--radius-sm);box-shadow:var(--shadow-md);">
              <button class="btn btn-sm" data-layout="layered" type="button" style="${menuItemStyle}">分层（按连线方向）</button>
              <button class="btn btn-sm" data-layout="circular" type="button" style="${menuItemStyle}">环形（均匀一圈）</button>
              <button class="btn btn-sm" data-layout="force" type="button" style="${menuItemStyle}">力导向（连线当弹簧）</button>
            </span>
          </span>
        </div>
        <div style="display:flex;align-items:center;gap:6px;flex-wrap:wrap;">
          <button class="btn btn-sm" id="fl-undo" type="button" title="撤销（Ctrl+Z）">${icon("undo", 13)} 撤销</button>
          <button class="btn btn-sm" id="fl-redo" type="button" title="重做（Ctrl+Y）">${icon("redo", 13)} 重做</button>
          <button class="btn btn-sm btn-danger" id="fl-del-node" type="button" title="删除选中的节点或连线（Delete）">${icon("trash", 13)} 删除选中</button>
        </div>
      </div>
      <div class="field-row" style="flex-wrap:wrap;">
        <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap;">
          <label><input type="checkbox" id="fl-grid" checked /> 网格</label>
          <label><input type="checkbox" id="fl-snap" checked /> 吸附</label>
          <label title="画布顶部和左侧的毫米标尺（每 10mm 一格，50mm 标数字）"><input type="checkbox" id="fl-rulers" checked /> 标尺</label>
          <button class="btn btn-sm" id="fl-zoom-out" type="button" title="缩小（也可 Ctrl+滚轮）">${icon("zoomOut", 13)} 缩小</button>
          <span id="fl-zoom-text" style="min-width:42px;text-align:center;font-variant-numeric:tabular-nums;">100%</span>
          <button class="btn btn-sm" id="fl-zoom-in" type="button" title="放大（也可 Ctrl+滚轮）">${icon("zoomIn", 13)} 放大</button>
          <label><input type="checkbox" id="fl-writetext" ${initWriteText ? "checked" : ""}/> 输出框内手写字与公式刀路</label>
        </div>
        <div style="display:flex;align-items:center;gap:5px;flex-wrap:wrap;">
          <button class="btn btn-sm" id="fl-export-svg" type="button">${icon("download", 13)} 导出 SVG</button>
          <button class="btn btn-sm" id="fl-export-png" type="button">${icon("image", 13)} 导出 PNG</button>
          <button class="btn btn-sm" id="fl-save" type="button" title="把流程图存成 JSON（与 Java 版互通）">${icon("download", 13)} 保存</button>
          <button class="btn btn-sm" id="fl-open" type="button" title="打开流程图 JSON（可 Ctrl+Z 回到打开前）">${icon("folderOpen", 13)} 打开</button>
        </div>
      </div>
      <div id="fl-wrap" style="position:relative;overflow:auto;height:300px;background:var(--paper);border:1px solid var(--line);border-radius:9px;">
        <canvas id="fl-canvas" tabindex="0" style="display:block;outline:none;cursor:default;"></canvas>
      </div>
      <div class="status-note" id="fl-status" style="margin:6px 0 2px;">双击方块改文字 · Delete 删除 · Ctrl+Z 撤销 / Ctrl+Y 重做 · Ctrl+滚轮缩放 · 点中连线后拖方块拐点（双击连线加拐点、Alt+点拐点删）</div>
      <div class="field-grid" style="grid-template-columns:repeat(5,1fr);">
        <div class="field"><label>节点文字 (支持 $公式$)</label><input id="fl-ntext" type="text" /></div>
        <div class="field"><label>双格右栏文字</label><input id="fl-nright" type="text" placeholder="仅双格表头有效" /></div>
        <div class="field"><label>节点宽 (mm)</label><input id="fl-nw" type="number" value="38" /></div>
        <div class="field"><label>节点高 (mm)</label><input id="fl-nh" type="number" value="14" /></div>
        <div class="field"><label>整体缩放</label><input id="fl-scale" type="number" step="0.1" value="${numOr(raw.scale, 1.0)}" /></div>
      </div>
      <div class="card">
        <div class="card-head"><span>正交箭头连线</span></div>
        <div class="field-row" style="flex-wrap:wrap;">
          <select id="fl-from" style="flex:1;min-width:110px;"></select>
          <select id="fl-fside" style="width:72px;"><option value="S">下(S)</option><option value="E">右(E)</option><option value="N">上(N)</option><option value="W">左(W)</option></select>
          <span>→</span>
          <select id="fl-to" style="flex:1;min-width:110px;"></select>
          <select id="fl-tside" style="width:72px;"><option value="N">上(N)</option><option value="W">左(W)</option><option value="S">下(S)</option><option value="E">右(E)</option></select>
          <input id="fl-llabel" type="text" placeholder="连线标签(如:是)" style="width:108px;" />
          <button class="btn btn-sm btn-primary" id="fl-add-link" type="button">添加连线</button>
          <button class="btn btn-sm" id="fl-clear-links" type="button">清空连线</button>
        </div>
      </div>
    `;

    const $ = (sel) => body.querySelector(sel);
    const cvs = $("#fl-canvas");
    const wrap = $("#fl-wrap");
    const wtChk = $("#fl-writetext");
    const statusEl = $("#fl-status");
    let rulersOn = true;
    // 纸面原点离画布左上角的像素：开标尺时让出标尺宽度（标准 origin() 至少留 RULER + 12）
    let PAD = FL_CANVAS_PAD + FL_RULER;
    let previewPaths = [];
    let canvasFormulaMap = new Map();
    let toolMode = "select"; // "select" | "connect"
    let connectFromId = null;
    let zoom = 1;
    let gridOn = true;
    let snapOn = true;
    let guides = []; // 对齐提示线：[0, x] 竖线 / [1, y] 横线
    let closed = false;
    onClean(() => { closed = true; });

    const setToolMode = (m) => {
      toolMode = m;
      connectFromId = null;
      $("#fl-tool-select")?.classList.toggle("btn-primary", m === "select");
      $("#fl-tool-connect")?.classList.toggle("btn-primary", m === "connect");
      cvs.style.cursor = m === "connect" ? "crosshair" : "default";
      if (m === "connect") report("连线模式：请先点击起点节点，再点击终点节点（Esc 返回选择模式）");
      draw();
    };
    $("#fl-tool-select").onclick = () => setToolMode("select");
    $("#fl-tool-connect").onclick = () => setToolMode(toolMode === "connect" ? "select" : "connect");

    const ppm = () => FL_PX_PER_MM * zoom;
    const snap = (v) => (snapOn ? Math.round(v / FL_SNAP_MM) * FL_SNAP_MM : v);
    const nodeById = (id) => diag.nodes.find((n) => n.id === id) || null;
    const report = (msg) => { statusEl.textContent = msg; };

    // ---------- 撤销 / 重做：整图 JSON 快照 ----------
    const past = [];
    const future = [];
    let editKey = null; // 表单连续输入同一字段只压一次栈
    const snapshot = () => JSON.stringify(diag);
    const push = (snap0) => {
      past.push(snap0 ?? snapshot());
      if (past.length > FL_UNDO_MAX) past.shift();
      future.length = 0;
      editKey = null;
    };
    const beginEdit = (key) => {
      if (editKey !== key) {
        push();
        editKey = key;
      }
    };
    const nextId = () => {
      // 接着最大的 nN 编号发新 id，避免撞名
      let k = 0;
      for (const n of diag.nodes) {
        const m = /^n(\d+)$/.exec(n.id);
        if (m) k = Math.max(k, parseInt(m[1], 10));
      }
      let id;
      do { id = "n" + (++k); } while (nodeById(id));
      return id;
    };

    // ---------- 后端刀路预览（拖动时请求合并：进行中只记脏，回来再补一次） ----------
    let inFlight = false;
    let dirty = false;
    const refreshPreview = async () => {
      draw();
      if (inFlight) { dirty = true; return; }
      inFlight = true;
      try {
        do {
          dirty = false;
          try {
            const res = await ctx.invoke("excel_preview_flow", { diagramJson: JSON.stringify(diag), writeText: wtChk.checked });
            previewPaths = Array.isArray(res?.paths) ? res.paths : [];
          } catch {
            previewPaths = [];
          }
        } while (dirty && !closed);
      } finally {
        inFlight = false;
      }
      if (!wtChk.checked && !closed) {
        try {
          canvasFormulaMap = await flLoadFormulas(ctx, diag);
        } catch {}
      }
      if (!closed) draw();
    };

    const syncControls = () => {
      const opts = diag.nodes
        .map((n) => `<option value="${escHtml(n.id)}">${escHtml(n.id)} (${escHtml(n.text || n.shape)})</option>`)
        .join("");
      const fromSel = $("#fl-from");
      const toSel = $("#fl-to");
      const keepFrom = fromSel.value;
      const keepTo = toSel.value;
      fromSel.innerHTML = opts;
      toSel.innerHTML = opts;
      if (nodeById(keepFrom)) fromSel.value = keepFrom;
      if (nodeById(keepTo)) toSel.value = keepTo;
      const cur = nodeById(selNodeId);
      $("#fl-ntext").value = cur?.text || "";
      $("#fl-nright").value = cur?.right || "";
      $("#fl-nright").disabled = cur?.shape !== "header";
      $("#fl-nw").value = cur ? cur.w : 38;
      $("#fl-nh").value = cur ? cur.h : 14;
    };

    // ---------- 绘制：网格 + 后端刀路 + 本地文字/箭头 + 选中高亮与拐点手柄 ----------
    const canvasExtent = () => {
      // 画布至少 210mm 宽、100mm 高，内容（含连线拐点）往外再留 20mm
      let w = FL_PAGE_W;
      let h = 100;
      const [bw, bh] = flBounds(diag);
      for (const n of diag.nodes) {
        w = Math.max(w, n.x + n.w + 20);
        h = Math.max(h, n.y + n.h + 20);
      }
      if (bw > FL_PAGE_W) w = Math.max(w, bw + 10);
      if (bh > FL_PAGE_H) h = Math.max(h, bh + 10);
      return [w, h];
    };
    const draw = () => {
      if (closed) return;
      const p = ppm();
      const [ew, eh] = canvasExtent();
      const cssW = Math.ceil(ew * p + PAD * 2);
      const cssH = Math.ceil(eh * p + PAD * 2);
      const dpr = window.devicePixelRatio || 1;
      if (cvs.width !== Math.round(cssW * dpr) || cvs.height !== Math.round(cssH * dpr)) {
        cvs.width = Math.round(cssW * dpr);
        cvs.height = Math.round(cssH * dpr);
        cvs.style.width = `${cssW}px`;
        cvs.style.height = `${cssH}px`;
      }
      const c = cvs.getContext("2d");
      c.setTransform(dpr, 0, 0, dpr, 0, 0);
      c.clearRect(0, 0, cssW, cssH);
      const css = getComputedStyle(document.documentElement);
      const ink = css.getPropertyValue("--ink").trim() || "#1b2028";
      const accent = css.getPropertyValue("--accent").trim() || "#2b59c3";
      const lineCol = css.getPropertyValue("--line").trim() || "#e2e4e8";
      const muted = css.getPropertyValue("--muted").trim() || "#7a8088";
      // 纸面颜色跟随主题；导出仍按白纸
      const paperCol = css.getPropertyValue("--paper").trim() || "#ffffff";
      const X = (mm) => PAD + mm * p;
      const Y = (mm) => PAD + mm * p;

      if (gridOn) {
        c.strokeStyle = lineCol;
        c.lineWidth = 1;
        c.beginPath();
        for (let x = 0; x <= ew; x += 10) { c.moveTo(Math.round(X(x)) + 0.5, PAD); c.lineTo(Math.round(X(x)) + 0.5, Y(eh)); }
        for (let y = 0; y <= eh; y += 10) { c.moveTo(PAD, Math.round(Y(y)) + 0.5); c.lineTo(X(ew), Math.round(Y(y)) + 0.5); }
        c.stroke();
      }

      c.strokeStyle = ink;
      c.lineWidth = 1.35;
      c.lineCap = "round";
      c.lineJoin = "round";
      c.beginPath();
      for (const poly of previewPaths) {
        if (!Array.isArray(poly) || poly.length < 2) continue;
        c.moveTo(X(poly[0][0]), Y(poly[0][1]));
        for (let i = 1; i < poly.length; i++) c.lineTo(X(poly[i][0]), Y(poly[i][1]));
      }
      c.stroke();

      // 不输出手写字时，后端刀路里没有文字和箭头：本地补画示意
      if (!wtChk.checked) {
        c.fillStyle = ink;
        c.font = `${Math.max(8, Math.round(FL_TEXT_MM * p))}px 'Microsoft YaHei UI', sans-serif`;
        c.textBaseline = "alphabetic";
        const put = (bx, by, bw, bh, txt, align) => {
          const segs = flFormulaSegs(txt, bx, by, bw, bh, align, canvasFormulaMap);
          if (segs && segs.length) {
            c.save();
            c.beginPath();
            for (const s of segs) {
              if (!s.length) continue;
              c.moveTo(X(s[0][0]), Y(s[0][1]));
              for (let k = 1; k < s.length; k++) c.lineTo(X(s[k][0]), Y(s[k][1]));
              c.closePath();
            }
            c.fill("evenodd");
            c.strokeStyle = ink;
            c.lineWidth = Math.max(0.5, 0.2 * p);
            c.stroke();
            c.restore();
            return;
          }
          const lines = flLines(txt);
          const bl = flBaselines(by, bh, lines.length);
          c.textAlign = align === 0 ? "left" : align === 2 ? "right" : "center";
          lines.forEach((ln, i) => c.fillText(ln, X(flTextX(bx, bw, align)), Y(bl[i])));
        };
        for (const n of diag.nodes) {
          if (n.shape === "header") {
            put(n.x, n.y, n.w / 2, n.h, n.text, n.align);
            put(n.x + n.w / 2, n.y, n.w / 2, n.h, n.right, n.align);
          } else {
            put(n.x, n.y, n.w, n.h, n.text || n.id, n.align);
          }
        }
        c.font = `${Math.max(8, Math.round(3.2 * p))}px 'Microsoft YaHei UI', sans-serif`;
        c.textAlign = "center";
        for (const l of diag.links) {
          const a = nodeById(l.from);
          const b = nodeById(l.to);
          if (!a || !b) continue;
          const pts = flRoute(l, a, b);
          const head = flArrowHead(pts[pts.length - 2], pts[pts.length - 1]);
          if (head) {
            c.beginPath();
            c.moveTo(X(head[0][0]), Y(head[0][1]));
            c.lineTo(X(head[1][0]), Y(head[1][1]));
            c.lineTo(X(head[2][0]), Y(head[2][1]));
            c.closePath();
            c.fill();
          }
          if (String(l.label || "").trim()) {
            const [mx, my] = flLabelAt(pts);
            c.fillStyle = muted;
            c.fillText(l.label, X(mx), Y(my - 1));
            c.fillStyle = ink;
          }
        }
      }

      if (guides.length) {
        c.strokeStyle = "#e06292";
        c.lineWidth = 1;
        c.setLineDash([4, 4]);
        c.beginPath();
        for (const [axis, v] of guides) {
          if (axis === 0) { c.moveTo(X(v), PAD); c.lineTo(X(v), Y(eh)); } else { c.moveTo(PAD, Y(v)); c.lineTo(X(ew), Y(v)); }
        }
        c.stroke();
        c.setLineDash([]);
      }

      const nodeHandles = (n) => [
        ["nw", n.x, n.y], ["n", n.x + n.w / 2, n.y], ["ne", n.x + n.w, n.y],
        ["e", n.x + n.w, n.y + n.h / 2], ["se", n.x + n.w, n.y + n.h],
        ["s", n.x + n.w / 2, n.y + n.h], ["sw", n.x, n.y + n.h], ["w", n.x, n.y + n.h / 2],
      ];
      const sel = nodeById(selNodeId);
      if (sel) {
        c.strokeStyle = accent;
        c.lineWidth = 1.4;
        c.setLineDash([4, 3]);
        c.strokeRect(X(sel.x) - 2, Y(sel.y) - 2, sel.w * p + 4, sel.h * p + 4);
        c.setLineDash([]);
        // 8 个边角缩放手柄
        c.fillStyle = paperCol;
        c.strokeStyle = accent;
        c.lineWidth = 1.3;
        for (const [, hx, hy] of nodeHandles(sel)) {
          c.fillRect(X(hx) - 3.5, Y(hy) - 3.5, 7, 7);
          c.strokeRect(X(hx) - 3.5, Y(hy) - 3.5, 7, 7);
        }
      }
      if (connectFromId) {
        const cf = nodeById(connectFromId);
        if (cf) {
          c.strokeStyle = "#10b981";
          c.lineWidth = 2;
          c.strokeRect(X(cf.x) - 3, Y(cf.y) - 3, cf.w * p + 6, cf.h * p + 6);
        }
      }
      const l = diag.links[selLinkIdx];
      if (l) {
        const a = nodeById(l.from);
        const b = nodeById(l.to);
        if (a && b) {
          const pts = flRoute(l, a, b);
          c.strokeStyle = accent;
          c.lineWidth = 2.4;
          c.beginPath();
          c.moveTo(X(pts[0][0]), Y(pts[0][1]));
          for (let i = 1; i < pts.length; i++) c.lineTo(X(pts[i][0]), Y(pts[i][1]));
          c.stroke();
          // 拐点手柄（拖它改折线；Alt+点删）
          c.lineWidth = 1;
          for (const bp of bendsOf(l)) {
            const bx = Math.round(X(bp[0]));
            const by = Math.round(Y(bp[1]));
            c.fillStyle = paperCol;
            c.fillRect(bx - 4, by - 4, 8, 8);
            c.strokeStyle = accent;
            c.strokeRect(bx - 3.5, by - 3.5, 7, 7);
          }
        }
      }

      // 顶 / 左毫米标尺
      if (rulersOn) {
        const R = FL_RULER;
        c.fillStyle = css.getPropertyValue("--panel-subtle").trim() || "#f8f9fb";
        c.fillRect(0, 0, cssW, R);
        c.fillRect(0, 0, R, cssH);
        c.strokeStyle = lineCol;
        c.lineWidth = 1;
        c.beginPath();
        c.moveTo(R, R - 0.5); c.lineTo(cssW, R - 0.5);
        c.moveTo(R - 0.5, R); c.lineTo(R - 0.5, cssH);
        c.stroke();
        c.strokeStyle = muted;
        c.fillStyle = muted;
        c.font = "10px 'Microsoft YaHei UI', sans-serif";
        c.textBaseline = "alphabetic";
        c.textAlign = "left";
        c.beginPath();
        for (let mm = 0; mm <= ew; mm += 10) {
          const x = Math.round(X(mm)) + 0.5;
          const big = mm % 50 === 0;
          c.moveTo(x, R - (big ? 10 : 5));
          c.lineTo(x, R);
          if (big) c.fillText(String(mm), x + 2, R - 12);
        }
        for (let mm = 0; mm <= eh; mm += 10) {
          const y = Math.round(Y(mm)) + 0.5;
          const big = mm % 50 === 0;
          c.moveTo(R - (big ? 10 : 5), y);
          c.lineTo(R, y);
          if (big) c.fillText(String(mm), 2, y + 11);
        }
        c.stroke();
        // 两条标尺交汇的左上角
        c.fillStyle = css.getPropertyValue("--panel-subtle").trim() || "#f8f9fb";
        c.fillRect(0, 0, R - 1, R - 1);
      }
    };

    // ---------- 命中测试与拐点 ----------
    const mmAt = (e) => {
      const r = cvs.getBoundingClientRect();
      return [(e.clientX - r.left - PAD) / ppm(), (e.clientY - r.top - PAD) / ppm()];
    };
    const hitNode = (mx, my) => {
      for (let i = diag.nodes.length - 1; i >= 0; i--) {
        const n = diag.nodes[i];
        if (mx >= n.x && mx <= n.x + n.w && my >= n.y && my <= n.y + n.h) return n;
      }
      return null;
    };
    const hitLink = (mx, my) => {
      const tol = Math.max(0.8, 4 / ppm()); // 标准 0.8mm；缩小时至少留 4 像素好点中
      for (let i = 0; i < diag.links.length; i++) {
        const l = diag.links[i];
        const a = nodeById(l.from);
        const b = nodeById(l.to);
        if (!a || !b) continue;
        const pts = flRoute(l, a, b);
        for (let k = 0; k + 1 < pts.length; k++) {
          if (flDistToSeg(mx, my, pts[k], pts[k + 1]) < tol) return i;
        }
      }
      return -1;
    };
    /** 连线当前拐点：还没手工调过就拿自动路由的中间点当候选（拖了才落成手工拐点）。 */
    function bendsOf(l) {
      const a = nodeById(l.from);
      const b = nodeById(l.to);
      if (!a || !b) return [];
      return l.bends.length ? l.bends : flAutoBends(l, a, b);
    }
    /** 只认选中那条连线的拐点（它们才画出来）；返回下标，没命中 -1。 */
    const hitBend = (mx, my) => {
      const l = diag.links[selLinkIdx];
      if (!l) return -1;
      const bs = bendsOf(l);
      let best = -1;
      let bd = 5 / ppm();
      bs.forEach((bp, i) => {
        const d = Math.hypot(mx - bp[0], my - bp[1]);
        if (d <= bd) { bd = d; best = i; }
      });
      return best;
    };
    /** 双击连线：在最近那段上加一个拐点。 */
    const addBendAt = (mm) => {
      const li = hitLink(mm[0], mm[1]);
      if (li < 0) return false;
      const l = diag.links[li];
      const auto = bendsOf(l).map((p) => [p[0], p[1]]);
      push();
      l.bends = auto; // 先把自动路由的拐点落成手工的，位置不会跳
      const pts = flRoute(l, nodeById(l.from), nodeById(l.to));
      let bestSeg = 0;
      let bestD = Infinity;
      for (let k = 0; k + 1 < pts.length; k++) {
        const d = flDistToSeg(mm[0], mm[1], pts[k], pts[k + 1]);
        if (d < bestD) { bestD = d; bestSeg = k; }
      }
      l.bends.splice(Math.max(0, Math.min(l.bends.length, bestSeg)), 0, [snap(mm[0]), snap(mm[1])]);
      selLinkIdx = li;
      selNodeId = null;
      report(`连线加了拐点（现在 ${l.bends.length} 个；拖它可改位置，Alt+点可删）`);
      syncControls();
      refreshPreview();
      return true;
    };
    const removeBend = (li, bi) => {
      const l = diag.links[li];
      if (!l) return;
      const auto = bendsOf(l);
      if (bi < 0 || bi >= auto.length) return;
      push();
      if (!l.bends.length) l.bends = auto.map((p) => [p[0], p[1]]);
      l.bends.splice(Math.min(bi, l.bends.length - 1), 1);
      report(`删了拐点（剩 ${l.bends.length} 个）`);
      refreshPreview();
    };

    // ---------- 拖动：节点（吸附 + 1.5mm 对齐提示）、拐点 ----------
    let drag = null; // { kind: "node" | "bend", ... , pressJson }
    const alignAxis = (n, o, axis) => {
      const pos = axis === 0 ? "x" : "y";
      const size = axis === 0 ? "w" : "h";
      const mine = [n[pos], n[pos] + n[size] / 2, n[pos] + n[size]];
      const other = [o[pos], o[pos] + o[size] / 2, o[pos] + o[size]];
      for (const a of mine) {
        for (const b of other) {
          if (Math.abs(a - b) <= 1.5) {
            n[pos] += b - a;
            guides.push([axis, b]);
            return;
          }
        }
      }
    };

    const hitResizeHandle = (n, x, y) => {
      if (!n) return null;
      const tol = Math.max(1.8, 7 / ppm());
      const handles = [
        ["nw", n.x, n.y], ["n", n.x + n.w / 2, n.y], ["ne", n.x + n.w, n.y],
        ["e", n.x + n.w, n.y + n.h / 2], ["se", n.x + n.w, n.y + n.h],
        ["s", n.x + n.w / 2, n.y + n.h], ["sw", n.x, n.y + n.h], ["w", n.x, n.y + n.h / 2],
      ];
      for (const [dir, hx, hy] of handles) {
        if (Math.abs(x - hx) <= tol && Math.abs(y - hy) <= tol) return dir;
      }
      return null;
    };
    const autoLinkSides = (a, b) => {
      const dx = (b.x + b.w / 2) - (a.x + a.w / 2);
      const dy = (b.y + b.h / 2) - (a.y + a.h / 2);
      if (Math.abs(dx) > Math.abs(dy)) {
        return dx >= 0 ? ["E", "W"] : ["W", "E"];
      }
      return dy >= 0 ? ["S", "N"] : ["N", "S"];
    };

    cvs.addEventListener("mousedown", (e) => {
      if (e.button !== 0) return;
      cvs.focus({ preventScroll: true });
      closeEditor(true);
      const mm = mmAt(e);
      if (toolMode === "connect") {
        const hit = hitNode(mm[0], mm[1]);
        if (!hit) {
          connectFromId = null;
          report("连线模式：未点中节点，已取消起点");
          draw();
          return;
        }
        if (!connectFromId) {
          connectFromId = hit.id;
          selNodeId = hit.id;
          report(`连线起点已选：${hit.id}，请点击终点节点`);
          draw();
          return;
        }
        if (connectFromId !== hit.id) {
          const fromNode = nodeById(connectFromId);
          if (fromNode) {
            const [fs, ts] = autoLinkSides(fromNode, hit);
            push();
            diag.links.push({ from: fromNode.id, to: hit.id, fromSide: fs, toSide: ts, label: "", bends: [] });
            selLinkIdx = diag.links.length - 1;
            selNodeId = null;
            report(`已连接 ${fromNode.id} (${fs}) → ${hit.id} (${ts})`);
            connectFromId = null;
            syncControls();
            refreshPreview();
            return;
          }
        }
        connectFromId = null;
        draw();
        return;
      }
      const curSelNode = nodeById(selNodeId);
      const rh = hitResizeHandle(curSelNode, mm[0], mm[1]);
      if (rh && curSelNode) {
        drag = {
          kind: "resize",
          dir: rh,
          node: curSelNode,
          px: mm[0],
          py: mm[1],
          x0: curSelNode.x,
          y0: curSelNode.y,
          w0: curSelNode.w,
          h0: curSelNode.h,
          pressJson: snapshot(),
        };
        return;
      }
      const n = hitNode(mm[0], mm[1]);
      if (n) {
        selNodeId = n.id;
        selLinkIdx = -1;
        drag = { kind: "node", node: n, px: mm[0], py: mm[1], x0: n.x, y0: n.y, pressJson: snapshot() }; // 真拖起来才压栈
        syncControls();
        draw();
        return;
      }
      // 拐点排在「选中连线」前面 —— 拐点就在线上，不然永远点不着
      const bi = hitBend(mm[0], mm[1]);
      if (bi >= 0 && e.altKey) {
        removeBend(selLinkIdx, bi);
        return;
      }
      if (bi >= 0) {
        drag = { kind: "bend", li: selLinkIdx, bi, px: mm[0], py: mm[1], pressJson: snapshot() };
        return;
      }
      selLinkIdx = hitLink(mm[0], mm[1]);
      selNodeId = null;
      const l = diag.links[selLinkIdx];
      if (l) report(`已选中连线 ${l.from} → ${l.to}（Delete 删除 · 双击连线加拐点 · 拖方块拐点改走向 · Alt+点拐点删）`);
      syncControls();
      draw();
    });

    const onWinMove = (e) => {
      if (!drag) return;
      const mm = mmAt(e);
      if (drag.pressJson && Math.abs(mm[0] - drag.px) * ppm() < 2 && Math.abs(mm[1] - drag.py) * ppm() < 2) return; // 手抖不算拖
      if (drag.kind === "resize") {
        const n = drag.node;
        if (!diag.nodes.includes(n)) { drag = null; return; }
        if (drag.pressJson) { push(drag.pressJson); drag.pressJson = null; }
        const dx = mm[0] - drag.px;
        const dy = mm[1] - drag.py;
        let nx = drag.x0, ny = drag.y0, nw = drag.w0, nh = drag.h0;
        if (drag.dir.includes("e")) nw = Math.max(10, snap(drag.w0 + dx));
        if (drag.dir.includes("s")) nh = Math.max(8, snap(drag.h0 + dy));
        if (drag.dir.includes("w")) {
          const right = drag.x0 + drag.w0;
          nx = Math.max(0, Math.min(right - 10, snap(drag.x0 + dx)));
          nw = right - nx;
        }
        if (drag.dir.includes("n")) {
          const bot = drag.y0 + drag.h0;
          ny = Math.max(0, Math.min(bot - 8, snap(drag.y0 + dy)));
          nh = bot - ny;
        }
        n.x = nx; n.y = ny; n.w = nw; n.h = nh;
        syncControls();
        report(`尺寸 ${Math.round(nw)} × ${Math.round(nh)} mm`);
        refreshPreview();
        return;
      }
      if (drag.kind === "bend") {
        const l = diag.links[drag.li];
        if (!l) return;
        if (drag.pressJson) { push(drag.pressJson); drag.pressJson = null; }
        if (!l.bends.length) l.bends = bendsOf(l).map((p) => [p[0], p[1]]); // 第一次拖：自动拐点落成手工拐点
        if (drag.bi < 0 || drag.bi >= l.bends.length) return;
        l.bends[drag.bi] = [snap(mm[0]), snap(mm[1])];
        report(`拐点 ${drag.bi + 1}/${l.bends.length} X:${Math.round(mm[0])} Y:${Math.round(mm[1])} mm`);
        refreshPreview();
        return;
      }
      const n = drag.node;
      if (!diag.nodes.includes(n)) { drag = null; return; }
      if (drag.pressJson) {
        push(drag.pressJson); // 真拖起来才压栈，单击/双击不进撤销历史
        drag.pressJson = null;
      }
      n.x = Math.max(0, snap(drag.x0 + (mm[0] - drag.px)));
      n.y = Math.max(0, snap(drag.y0 + (mm[1] - drag.py)));
      guides = [];
      for (const o of diag.nodes) {
        if (o === n) continue;
        alignAxis(n, o, 0);
        alignAxis(n, o, 1);
      }
      report(`X:${Math.round(n.x)} Y:${Math.round(n.y)} mm`);
      refreshPreview();
    };
    const onWinUp = () => {
      if (!drag) return;
      drag = null;
      if (guides.length) { guides = []; draw(); }
    };
    window.addEventListener("mousemove", onWinMove);
    window.addEventListener("mouseup", onWinUp);
    onClean(() => {
      window.removeEventListener("mousemove", onWinMove);
      window.removeEventListener("mouseup", onWinUp);
    });

    // ---------- 双击：方块上直接改文字；连线上加拐点 ----------
    let editor = null; // { node, areas: [textarea...] }
    function closeEditor(commit) {
      if (!editor) return;
      const ed = editor;
      editor = null;
      const vals = ed.areas.map((t) => t.value);
      ed.areas.forEach((t) => t.remove());
      if (!commit || !diag.nodes.includes(ed.node)) return;
      const n = ed.node;
      const header = n.shape === "header";
      if (vals[0] === n.text && (!header || vals[1] === n.right)) return;
      push();
      n.text = vals[0];
      if (header) n.right = vals[1];
      report("已改文字");
      syncControls();
      refreshPreview();
    }
    const editText = (n) => {
      closeEditor(true);
      const p = ppm();
      const header = n.shape === "header";
      const parts = header ? [[n.x, n.w / 2, n.text, "左格文字"], [n.x + n.w / 2, n.w / 2, n.right, "右格文字"]] : [[n.x, n.w, n.text, "框内文字"]];
      const areas = parts.map(([x, w, val, tip]) => {
        const t = document.createElement("textarea");
        t.value = val || "";
        t.title = `${tip}（回车换行，Ctrl+回车确定，Esc 取消）`;
        t.style.cssText =
          `position:absolute;z-index:5;left:${PAD + x * p}px;top:${PAD + n.y * p}px;` +
          `width:${Math.max(64, w * p)}px;height:${Math.max(40, n.h * p)}px;resize:none;box-sizing:border-box;` +
          "font:13px 'Microsoft YaHei UI',sans-serif;padding:3px 5px;border:1.5px solid var(--accent);border-radius:4px;" +
          "background:var(--panel);color:var(--text);box-shadow:var(--shadow-sm);";
        t.addEventListener("keydown", (e) => {
          e.stopPropagation(); // 别让 Esc 关掉整个弹窗、别让 Delete/Ctrl+Z 落到画布
          if (e.isComposing) return;
          if (e.key === "Escape") { e.preventDefault(); closeEditor(false); }
          else if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) { e.preventDefault(); closeEditor(true); }
        });
        t.addEventListener("blur", () => {
          setTimeout(() => {
            if (editor && !editor.areas.includes(document.activeElement)) closeEditor(true);
          }, 0);
        });
        wrap.appendChild(t);
        return t;
      });
      editor = { node: n, areas };
      areas[0].focus();
      areas[0].select();
      report(header ? "改左右两格文字：回车换行，Ctrl+回车确定，Esc 取消" : "改框内文字：回车换行，Ctrl+回车确定，Esc 取消");
    };
    onClean(() => closeEditor(false));
    cvs.addEventListener("dblclick", (e) => {
      const mm = mmAt(e);
      const n = hitNode(mm[0], mm[1]);
      if (n) {
        selNodeId = n.id;
        selLinkIdx = -1;
        syncControls();
        draw();
        editText(n);
        return;
      }
      addBendAt(mm);
    });

    // ---------- 删除 / 撤销 / 重做 ----------
    const restore = (json) => {
      closeEditor(false);
      try { diag = flNormalize(JSON.parse(json)); } catch { diag = { nodes: [], links: [] }; }
      if (!nodeById(selNodeId)) selNodeId = null;
      selLinkIdx = -1;
      guides = [];
      drag = null;
      syncControls();
      refreshPreview();
    };
    const undo = () => {
      closeEditor(true);
      if (!past.length) { report("没有可撤销的操作"); ctx.toast("没有可撤销的操作"); return; }
      future.push(snapshot());
      editKey = null;
      restore(past.pop());
      report(`已撤销（可撤销 ${past.length} 步）`);
    };
    const redo = () => {
      closeEditor(true);
      if (!future.length) { report("没有可重做的操作"); ctx.toast("没有可重做的操作"); return; }
      past.push(snapshot());
      editKey = null;
      restore(future.pop());
      report("已重做");
    };
    const deleteSelection = () => {
      closeEditor(false);
      if (diag.links[selLinkIdx]) {
        push();
        diag.links.splice(selLinkIdx, 1);
        selLinkIdx = -1;
        report("已删除连线");
      } else if (nodeById(selNodeId)) {
        push();
        const id = selNodeId;
        diag.nodes = diag.nodes.filter((n) => n.id !== id);
        diag.links = diag.links.filter((l) => l.from !== id && l.to !== id);
        selNodeId = null;
        report("已删除节点（连同它的连线）");
      } else {
        report("先点选一个节点或一条连线");
        return;
      }
      syncControls();
      refreshPreview();
    };
    $("#fl-undo").onclick = undo;
    $("#fl-redo").onclick = redo;
    $("#fl-del-node").onclick = deleteSelection;

    const onKey = (e) => {
      if (e.isComposing || closed) return;
      const t = e.target;
      if (t && (["INPUT", "TEXTAREA", "SELECT"].includes(t.tagName) || t.isContentEditable)) return; // 输入框里交给原生编辑
      const mod = e.ctrlKey || e.metaKey;
      const key = e.key.toLowerCase();
      if (mod && key === "z" && !e.shiftKey) { e.preventDefault(); undo(); }
      else if (mod && (key === "y" || (key === "z" && e.shiftKey))) { e.preventDefault(); redo(); }
      else if (!mod && e.key === "Delete") { e.preventDefault(); deleteSelection(); }
      else if (!mod && e.key === "Escape" && toolMode === "connect") {
        e.preventDefault();
        e.stopPropagation();
        setToolMode("select");
        report("已退出连线模式，返回选择模式");
      }
    };
    window.addEventListener("keydown", onKey);
    onClean(() => window.removeEventListener("keydown", onKey));

    // ---------- 自动布局菜单 ----------
    const layoutMenu = $("#fl-layout-menu");
    $("#fl-layout-btn").onclick = (e) => {
      e.stopPropagation();
      layoutMenu.style.display = layoutMenu.style.display === "none" ? "block" : "none";
    };
    const onDocDown = (e) => {
      if (layoutMenu.style.display !== "none" && !layoutMenu.contains(e.target) && !$("#fl-layout-btn").contains(e.target)) {
        layoutMenu.style.display = "none";
      }
    };
    document.addEventListener("mousedown", onDocDown, true);
    onClean(() => document.removeEventListener("mousedown", onDocDown, true));
    layoutMenu.querySelectorAll("[data-layout]").forEach((b) => {
      b.onclick = () => {
        layoutMenu.style.display = "none";
        closeEditor(true);
        if (!diag.nodes.length) { report("画布是空的，先加几个块"); return; }
        push();
        const mode = b.dataset.layout;
        const what = mode === "circular" ? flLayoutCircular(diag) : mode === "force" ? flLayoutForce(diag) : flLayoutLayered(diag, snap);
        guides = [];
        report(`已${what}，${diag.nodes.length} 个块；Ctrl+Z 可回）`);
        syncControls();
        refreshPreview();
      };
    });

    // ---------- 网格 / 吸附 / 缩放 ----------
    $("#fl-grid").onchange = (e) => { gridOn = e.target.checked; draw(); };
    $("#fl-snap").onchange = (e) => { snapOn = e.target.checked; };
    $("#fl-rulers").onchange = (e) => {
      // 开关标尺会挪动纸面原点：滚动位置跟着补偿，画面内容不跳
      const shift = (e.target.checked ? FL_RULER : -FL_RULER);
      rulersOn = e.target.checked;
      PAD = FL_CANVAS_PAD + (rulersOn ? FL_RULER : 0);
      if (editor) closeEditor(true);
      draw();
      wrap.scrollLeft = Math.max(0, wrap.scrollLeft + shift);
      wrap.scrollTop = Math.max(0, wrap.scrollTop + shift);
    };
    const setZoom = (z, anchorClient) => {
      const old = ppm();
      const r = wrap.getBoundingClientRect();
      const ax = anchorClient ? anchorClient[0] - r.left : wrap.clientWidth / 2;
      const ay = anchorClient ? anchorClient[1] - r.top : wrap.clientHeight / 2;
      const mmx = (wrap.scrollLeft + ax - PAD) / old;
      const mmy = (wrap.scrollTop + ay - PAD) / old;
      zoom = Math.max(0.5, Math.min(3, z));
      $("#fl-zoom-text").textContent = `${Math.round(zoom * 100)}%`;
      draw();
      // 缩放后让锚点下的那一毫米留在原处
      wrap.scrollLeft = Math.max(0, PAD + mmx * ppm() - ax);
      wrap.scrollTop = Math.max(0, PAD + mmy * ppm() - ay);
      if (editor) closeEditor(true);
    };
    $("#fl-zoom-out").onclick = () => setZoom(zoom / 1.25);
    $("#fl-zoom-in").onclick = () => setZoom(zoom * 1.25);
    wrap.addEventListener(
      "wheel",
      (e) => {
        if (!(e.ctrlKey || e.metaKey)) return; // 普通滚轮照常滚动画布
        e.preventDefault();
        setZoom(zoom * (e.deltaY < 0 ? 1.1 : 1 / 1.1), [e.clientX, e.clientY]);
      },
      { passive: false },
    );

    // ---------- 导出 SVG / PNG、保存 / 打开 JSON ----------
    $("#fl-export-svg").onclick = async () => {
      closeEditor(true);
      try {
        const fmap = await flLoadFormulas(ctx.invoke, diag);
        const path = await ctx.invoke("flow_save_file", { kind: "svg", content: flToSvg(diag, fmap) });
        if (path) { report(`已导出 SVG：${path}`); ctx.toast(`已导出 SVG：${path}`); }
      } catch (e) {
        ctx.toast(`导出 SVG 失败：${e}`);
      }
    };
    $("#fl-export-png").onclick = async () => {
      closeEditor(true);
      try {
        const fmap = await flLoadFormulas(ctx.invoke, diag);
        const p = ppm(); // toImage(PX_PER_MM * zoom)
        const [bw, bh] = flBounds(diag);
        const out = document.createElement("canvas");
        out.width = Math.max(1, Math.round(bw * p));
        out.height = Math.max(1, Math.round(bh * p));
        const c = out.getContext("2d");
        c.fillStyle = "#ffffff";
        c.fillRect(0, 0, out.width, out.height);
        flPaint(c, diag, p, fmap, FL_INK, "#ffffff");
        const path = await ctx.invoke("flow_save_file", { kind: "png", content: out.toDataURL("image/png") });
        if (path) { report(`已导出 PNG：${path}`); ctx.toast(`已导出 PNG：${path}`); }
      } catch (e) {
        ctx.toast(`导出 PNG 失败：${e}`);
      }
    };
    $("#fl-save").onclick = async () => {
      closeEditor(true);
      try {
        const path = await ctx.invoke("flow_save_file", { kind: "json", content: JSON.stringify(diag) });
        if (path) { report(`已保存：${path}`); ctx.toast(`已保存：${path}`); }
      } catch (e) {
        ctx.toast(`保存失败：${e}`);
      }
    };
    $("#fl-open").onclick = async () => {
      closeEditor(true);
      try {
        const res = await ctx.invoke("flow_open_file");
        if (!res || closed) return;
        push();
        selNodeId = null;
        restore(res.diagramJson);
        selNodeId = diag.nodes[0]?.id || null;
        syncControls();
        draw();
        report(`已打开：${res.path}（节点 ${res.nodeCount}）`);
        ctx.toast(`已打开：${res.path}`);
      } catch (e) {
        ctx.toast(`打开失败：${e}`);
      }
    };

    // ---------- 加形状 / 表单编辑 / 连线 ----------
    wtChk.onchange = refreshPreview;
    body.querySelectorAll("[data-addshape]").forEach((b) => {
      b.onclick = () => {
        closeEditor(true);
        push();
        const id = nextId();
        const sh = b.dataset.addshape;
        const offsetStep = (diag.nodes.length % 6) * 8;
        diag.nodes.push({
          id,
          shape: sh,
          x: 20 + offsetStep,
          y: 20 + offsetStep,
          w: sh === "header" ? 56 : 38,
          h: sh === "diamond" ? 18 : 14,
          text: sh === "header" ? "左栏" : "新节点",
          right: sh === "header" ? "右栏" : "",
          align: 1,
        });
        selNodeId = id;
        selLinkIdx = -1;
        report(`已加节点 ${id}，双击可改文字`);
        syncControls();
        refreshPreview();
      };
    });
    const bindField = (sel, apply) => {
      const el = $(sel);
      el.oninput = (e) => {
        const cur = nodeById(selNodeId);
        if (!cur) return;
        beginEdit(sel);
        apply(cur, e.target.value);
        refreshPreview();
      };
      el.addEventListener("blur", () => { if (editKey === sel) editKey = null; });
    };
    bindField("#fl-ntext", (cur, v) => { cur.text = v; });
    bindField("#fl-nright", (cur, v) => { cur.right = v; });
    bindField("#fl-nw", (cur, v) => { cur.w = Math.max(10, numOr(v, 38)); });
    bindField("#fl-nh", (cur, v) => { cur.h = Math.max(8, numOr(v, 14)); });
    $("#fl-add-link").onclick = () => {
      const f = $("#fl-from").value;
      const t = $("#fl-to").value;
      const lbl = $("#fl-llabel").value.trim();
      if (f && t && f !== t) {
        push();
        diag.links.push({ from: f, to: t, fromSide: $("#fl-fside").value, toSide: $("#fl-tside").value, label: lbl, bends: [] });
        $("#fl-llabel").value = "";
        selLinkIdx = diag.links.length - 1;
        selNodeId = null;
        report(`已连线 ${f} → ${t}`);
        refreshPreview();
      }
    };
    $("#fl-clear-links").onclick = () => {
      if (!diag.links.length) return;
      push();
      diag.links = [];
      selLinkIdx = -1;
      report("已清空连线（Ctrl+Z 可回）");
      refreshPreview();
    };

    syncControls();
    refreshPreview();

    addBtn(foot, "取消", "", close);
    addBtn(foot, existingEl ? "更新流程图" : "放入画布", "btn-primary", async () => {
      closeEditor(true);
      try {
        const snapRes = await ctx.invoke("excel_upsert_flow", {
          id: existingEl ? existingEl.id : null,
          name: existingEl?.name || "流程图",
          diagramJson: JSON.stringify(diag),
          scale: Math.max(0.1, numOr($("#fl-scale").value, 1.0)),
          xMm: numOr(existingEl?.xMm, 20),
          yMm: numOr(existingEl?.yMm, 25),
          rotationDeg: numOr(existingEl?.rotationDeg, 0),
          writeText: wtChk.checked,
        });
        onSaved(snapRes);
        close();
      } catch (e) {
        ctx.toast(String(e));
      }
    });
  }, { wide: true });
}

// ==================== 6. PDF 页面与分辨率选择器 ====================
export function openPdfModal(ctx, mediaInfo, onSelected, renderCmd = "inspect_pdf_file") {
  openModal("PDF 文档设置（选页与渲染精度）", (body, foot, close) => {
    let curInfo = mediaInfo;
    const getPageCount = (inf) => Math.max(1, intOr(inf.pdfPageCount ?? inf.pageCount, 1));
    const getPageIdx = (inf) => Math.max(0, intOr(inf.pdfPageIndex ?? inf.pageIndex, 0));
    const getDpi = (inf) => Math.round(numOr(inf.pdfDpi ?? inf.dpi, 200));

    body.innerHTML = `
      <div class="field-row">
        <div style="display:flex;align-items:center;gap:8px;">
          <label>选择页码</label>
          <select id="pdf-page-sel" style="width:146px;"></select>
        </div>
        <div style="display:flex;align-items:center;gap:8px;">
          <label>分辨率 (DPI)</label>
          <input id="pdf-dpi" type="number" min="72" max="2400" step="24" value="${getDpi(curInfo)}" style="width:86px;" />
          <button class="btn btn-sm" id="pdf-rerender" type="button">重新渲染</button>
        </div>
      </div>
      <div style="display:flex;justify-content:center;background:var(--stage);padding:12px;border-radius:10px;border:1px solid var(--line);">
        <img id="pdf-preview-img" src="${escHtml(curInfo.previewDataUrl)}" style="max-height:360px;max-width:100%;object-fit:contain;border-radius:4px;box-shadow:var(--shadow-sm);" />
      </div>
    `;

    const sel = body.querySelector("#pdf-page-sel");
    const dpiIn = body.querySelector("#pdf-dpi");
    const total = getPageCount(curInfo);
    const curIdx = getPageIdx(curInfo);
    for (let i = 0; i < total; i++) {
      const opt = document.createElement("option");
      opt.value = String(i);
      opt.textContent = `第 ${i + 1} / ${total} 页`;
      if (i === curIdx) opt.selected = true;
      sel.appendChild(opt);
    }

    // 预览切页统一使用只读 `inspect_pdf_file`，绝不提前覆写 `inner.media`，点取消时原图完好无损
    const previewCmd = renderCmd === "load_media_for_image_tab" ? "inspect_pdf_file" : renderCmd;
    let pdfSeq = 0;
    const doRender = async () => {
      const seq = ++pdfSeq;
      const targetPage = Math.max(0, intOr(sel.value, 0));
      const targetDpi = Math.min(2400, Math.max(72, numOr(dpiIn.value, 200)));
      try {
        const info = await ctx.invoke(previewCmd, {
          path: curInfo.path,
          pdfPage: targetPage,
          pdfDpi: targetDpi,
        });
        if (seq !== pdfSeq) return;
        curInfo = { ...info, pdfPageIndex: targetPage, pdfDpi: targetDpi };
        body.querySelector("#pdf-preview-img").src = curInfo.previewDataUrl;
      } catch (e) {
        if (seq !== pdfSeq) return;
        ctx.toast(String(e));
      }
    };
    sel.onchange = doRender;
    dpiIn.onchange = doRender;
    body.querySelector("#pdf-rerender").onclick = doRender;

    addBtn(foot, "取消", "", close);
    addBtn(foot, "使用此页", "btn-primary", async () => {
      const targetPage = Math.max(0, intOr(sel.value, 0));
      const targetDpi = Math.min(2400, Math.max(72, numOr(dpiIn.value, 200)));
      // 若用户修改了页码/DPI 未重渲染，或图像页签需要正式写入 `inner.media`，在此用最终参数提交
      try {
        let finalInfo = curInfo;
        if (renderCmd === "load_media_for_image_tab") {
          finalInfo = await ctx.invoke("load_media_for_image_tab", {
            path: curInfo.path,
            pdfPage: targetPage,
            pdfDpi: targetDpi,
          });
        } else if (getPageIdx(curInfo) !== targetPage || getDpi(curInfo) !== Math.round(targetDpi)) {
          finalInfo = await ctx.invoke(previewCmd, {
            path: curInfo.path,
            pdfPage: targetPage,
            pdfDpi: targetDpi,
          });
        }
        onSelected({
          ...finalInfo,
          pdfPageIndex: targetPage,
          pdfDpi: targetDpi,
        });
        close();
      } catch (e) {
        ctx.toast(String(e));
      }
    });
  });
}

// ==================== 7. 机器切换与新建弹窗 ====================
export function openMachineModal(ctx, onChanged) {
  openModal("写字机档案管理", (body, foot, close) => {
    const curName = ctx.profile.machine.name || "默认Grbl机器";
    body.innerHTML = `
      <div class="field">
        <label>选择已有机器配置档案</label>
        <div style="display:flex;gap:8px;">
          <select id="mm-existing" style="flex:1;">
            ${ctx.machines.map((m) => `<option value="${escHtml(m.name)}" ${m.name === curName ? "selected" : ""}>${escHtml(m.name)} (${escHtml(m.type || "Grbl")})</option>`).join("")}
          </select>
          <button class="btn" id="mm-delete" type="button" title="删除所选机器及其全部配置文件">删除</button>
        </div>
      </div>
      <div class="card">
        <div class="card-head"><span>或新建机器档案</span></div>
        <div class="field-grid">
          <div class="field"><label>新机器名称</label><input id="mm-new-name" type="text" placeholder="如：桌面 A4 写字机" /></div>
          <div class="field"><label>运动控制固件协议</label>
            <select id="mm-new-kind">
              <option value="Grbl">Grbl (舵机 / Z步进 / 激光)</option>
              <option value="Marlin">Marlin</option>
              <option value="K_AT">K_AT (自动换纸机)</option>
              <option value="Ebb">EBB (EiBotBoard)</option>
            </select>
          </div>
        </div>
      </div>
    `;
    const applySwitch = async (persist) => {
      const newName = body.querySelector("#mm-new-name").value.trim();
      const targetName = newName || body.querySelector("#mm-existing").value;
      const kind = newName ? body.querySelector("#mm-new-kind").value : null;
      try {
        const [machines, profile] = await ctx.invoke("switch_or_create_machine", {
          name: targetName,
          kind,
          persistToDisk: persist,
          create: !!newName,
        });
        onChanged(machines, profile);
        close();
      } catch (e) {
        ctx.toast(String(e));
      }
    };
    body.querySelector("#mm-delete").onclick = async () => {
      const sel = body.querySelector("#mm-existing");
      const name = sel.value;
      if (!name) return;
      const isCur = name === curName;
      const msg = `确定删除机器「${name}」吗？\n它的坐标系、固件、字体等全部配置文件会一起删除，无法恢复。`
        + (isCur ? "\n这是当前使用的机器，删除后会切换到列表里的第一台。" : "");
      if (!window.confirm(msg)) return;
      try {
        const [machines, profile] = await ctx.invoke("delete_machine", { name });
        onChanged(machines, profile);
        close();
        ctx.toast(`已删除机器「${name}」`);
      } catch (e) {
        ctx.toast(String(e));
      }
    };
    addBtn(foot, "取消", "", close);
    addBtn(foot, "仅本次会话切换", "", () => applySwitch(false));
    addBtn(foot, "切换并设为默认", "btn-primary", () => applySwitch(true));
  });
}

/**
 * 启动时的「选择机器」窗口（`default.properties` 未指定固定机型时弹出）。
 * 选好机器点「确定选择」才进入程序；可在这里添加 / 删除机器。点 × 等同退出程序，Esc 与点遮罩不关。
 * 返回的 Promise 在选定机器后 resolve。
 */
export function openStartupMachinePicker(ctx, onChanged) {
  return new Promise((resolve) => {
    openModal("选择机器", (body, foot, close) => {
      let machines = ctx.machines.slice();
      let curName = ctx.profile.machine.name || "默认Grbl机器";
      body.innerHTML = `
        <div class="card">
          <div class="card-head"><span>机器选择</span></div>
          <div class="field">
            <select id="sm-list" style="width:100%;"></select>
          </div>
          <div style="display:flex;gap:8px;justify-content:flex-end;">
            <button class="btn" id="sm-add-toggle" type="button">添加</button>
            <button class="btn" id="sm-delete" type="button" title="删除所选机器及其全部配置文件">删除</button>
          </div>
        </div>
        <div class="card hidden" id="sm-add-card">
          <div class="card-head"><span>添加机器</span></div>
          <div class="field-grid">
            <div class="field"><label>名称</label><input id="sm-new-name" type="text" /></div>
            <div class="field"><label>类型</label>
              <select id="sm-new-kind">
                <option value="Ebb">Ebb</option>
                <option value="Grbl" selected>Grbl（最常用的机器）</option>
                <option value="Marlin">Marlin（3D打印机主板）</option>
                <option value="K_AT">自动换纸写字机（勿动）</option>
              </select>
            </div>
          </div>
          <div style="display:flex;justify-content:flex-end;">
            <button class="btn" id="sm-add-ok" type="button">确定添加</button>
          </div>
        </div>
      `;
      const list = body.querySelector("#sm-list");
      const addCard = body.querySelector("#sm-add-card");
      const nameInput = body.querySelector("#sm-new-name");
      const fill = (selName) => {
        list.innerHTML = machines
          .map((m) => `<option value="${escHtml(m.name)}" ${m.name === selName ? "selected" : ""}>${escHtml(m.name)} (${escHtml(m.type || "Grbl")})</option>`)
          .join("");
      };
      fill(curName);
      const applied = (ms, profile) => {
        machines = ms.slice();
        curName = profile.machine.name || curName;
        onChanged(ms, profile);
      };

      body.querySelector("#sm-add-toggle").onclick = () => {
        addCard.classList.toggle("hidden");
        if (!addCard.classList.contains("hidden")) nameInput.focus();
      };
      body.querySelector("#sm-add-ok").onclick = async () => {
        const name = nameInput.value.trim();
        if (!name) { ctx.toast("请为你的机器取个名字"); return; }
        if (machines.some((m) => m.name === name)) { ctx.toast("此机器名字已存在！"); return; }
        try {
          const [ms, profile] = await ctx.invoke("switch_or_create_machine", {
            name,
            kind: body.querySelector("#sm-new-kind").value,
            persistToDisk: true,
            create: true,
          });
          applied(ms, profile);
          fill(name);
          nameInput.value = "";
          addCard.classList.add("hidden");
        } catch (e) { ctx.toast(String(e)); }
      };
      nameInput.addEventListener("keydown", (e) => {
        if (e.key === "Enter" && !e.isComposing) body.querySelector("#sm-add-ok").click();
      });
      body.querySelector("#sm-delete").onclick = async () => {
        const name = list.value;
        if (!name) return;
        if (!window.confirm(`确定删除机器「${name}」吗？
它的坐标系、固件、字体等全部配置文件会一起删除，无法恢复。`)) return;
        try {
          const [ms, profile] = await ctx.invoke("delete_machine", { name });
          applied(ms, profile);
          fill(curName);
          ctx.toast(`已删除机器「${name}」`);
        } catch (e) { ctx.toast(String(e)); }
      };

      // × = 退出程序；不退出则窗口留着继续选
      document.getElementById("modal-close").onclick = () => { ctx.invoke("request_exit").catch(() => {}); };

      addBtn(foot, "确定选择", "btn-primary", async () => {
        const name = list.value;
        if (!name) { ctx.toast("请选择机器，或者添加一个机器。"); return; }
        try {
          const [ms, profile] = await ctx.invoke("switch_or_create_machine", {
            name,
            kind: null,
            persistToDisk: true,
            create: false,
          });
          applied(ms, profile);
          close();
          resolve(profile);
        } catch (e) { ctx.toast(String(e)); }
      });
    }, { noEscape: true });
  });
}

// ==================== 8. 一体化五标签偏好设置弹窗 ====================
export function openSettingsModal(ctx, initialSection, onUpdated) {
  const p = JSON.parse(JSON.stringify(ctx.profile));
  let curSec = initialSection || "axes";
  // 取自 default.properties 的 max_pen_value / max_pen_speed
  const EBB_MAX_PEN_VAL = ctx.ebbMaxPenValue > 0 ? ctx.ebbMaxPenValue : 30000;
  const EBB_MAX_PEN_SPD = ctx.ebbMaxPenSpeed > 0 ? ctx.ebbMaxPenSpeed : 32767;

  openModal("工作室与机器参数设置", (body, foot, close) => {
    body.innerHTML = `
      <div class="seg-control" id="pref-tabs">
        <button class="seg-btn" data-sec="axes" type="button">坐标系与原点</button>
        <button class="seg-btn" data-sec="fontset" type="button">手写与变形</button>
        <button class="seg-btn" data-sec="firmware" type="button">固件与笔控</button>
        <button class="seg-btn" data-sec="macros" type="button">起止宏</button>
        <button class="seg-btn" data-sec="appprefs" type="button">软件与显示</button>
      </div>
      <div id="pref-pane" style="display:flex;flex-direction:column;gap:10px;padding-top:4px;"></div>
    `;

    const pane = body.querySelector("#pref-pane");
    const mKind = p.machine.type || "Grbl";
    const isKat = mKind === "K_AT";
    const bachinLocked = !!ctx.grblLockedBachin;
    if (bachinLocked && mKind === "Grbl") {
      p.grbl.type = "Servo_bachin";
    }

    const collectCurrentSection = () => {
      if (!pane.children.length) return;
      if (curSec === "axes" && pane.querySelector("#st-pos")) {
        p.axes.pos = pane.querySelector("#st-pos").value;
        p.axes.revxy = pane.querySelector("#st-revxy").checked;
        p.axes.xAxeRev = pane.querySelector("#st-xrev").checked;
        p.axes.yAxeRev = pane.querySelector("#st-yrev").checked;
      } else if (curSec === "fontset" && pane.querySelector("#fs-chars")) {
        p.fontsSet.chars = pane.querySelector("#fs-chars").value;
        p.fontsSet.widthAdd = numOr(pane.querySelector("#fs-wadd").value, 0);
        p.fontsSet.spaceWidthAdd = numOr(pane.querySelector("#fs-spadd").value, 0);
        p.fontsSet.tabWidthAdd = numOr(pane.querySelector("#fs-tabadd").value, 0);
        p.fontsSet.baseLine = numOr(pane.querySelector("#fs-base").value, 1);
        p.fontsSet.randomFirstPos = numOr(pane.querySelector("#fs-rfp").value, 0);
        p.fontsSet.randomY = numOr(pane.querySelector("#fs-ry").value, 0);
        p.fontsSet.randomFontSize = [numOr(pane.querySelector("#fs-sz0").value, 1), numOr(pane.querySelector("#fs-sz1").value, 1)];
        p.fontsSet.randomSpace = [numOr(pane.querySelector("#fs-sp0").value, 1), numOr(pane.querySelector("#fs-sp1").value, 1)];
        p.fontsSet.randomRotate = [numOr(pane.querySelector("#fs-rt0").value, 0), numOr(pane.querySelector("#fs-rt1").value, 0)];
        p.fontsSet.randomXScale = [numOr(pane.querySelector("#fs-xs0").value, 1), numOr(pane.querySelector("#fs-xs1").value, 1)];
        p.fontsSet.randomYScale = [numOr(pane.querySelector("#fs-ys0").value, 1), numOr(pane.querySelector("#fs-ys1").value, 1)];
        p.fontsSet.simple = Math.max(0, numOr(pane.querySelector("#fs-simp").value, 0));
      } else if (curSec === "firmware" && pane.querySelector("#fw-ox")) {
        if (isKat) {
          const dq = pane.querySelector("#fw-kat-quality")?.value || "High";
          p.settings.drawQuality = dq;
          if (dq === "High") { p.settings.feedRate = 1500; p.settings.jogSpeed = 2000; }
          else if (dq === "Medium") { p.settings.feedRate = 2000; p.settings.jogSpeed = 3000; }
          else { p.settings.feedRate = 3000; p.settings.jogSpeed = 4000; }
        } else {
          p.settings.feedRate = Math.max(60, intOr(pane.querySelector("#fw-feed").value, 1500));
          p.settings.jogSpeed = Math.max(60, intOr(pane.querySelector("#fw-jog").value, 2500));
          p.settings.toolOnDelay = Math.max(0, numOr(pane.querySelector("#fw-ond").value, 0));
          p.settings.toolOffDelay = Math.max(0, numOr(pane.querySelector("#fw-offd").value, 0));
          p.settings.autoSetZero = pane.querySelector("#fw-autozero").checked;
          p.controller.autoSleep = pane.querySelector("#fw-autosleep").checked;
          p.settings.singleStep = pane.querySelector("#fw-singlestep").checked;
        }
        p.settings.offsetX = numOr(pane.querySelector("#fw-ox").value, 0);
        p.settings.offsetY = numOr(pane.querySelector("#fw-oy").value, 0);
        p.settings.rotate = numOr(pane.querySelector("#fw-rot").value, 0);
        p.settings.nearDst = Math.max(0, numOr(pane.querySelector("#fw-near").value, 0.3));

        if (mKind === "Marlin") {
          const ms = p.marlin;
          ms.type = pane.querySelector("#fw-m-type").value;
          ms.fanSpeed = intOr(pane.querySelector("#fw-m-fan").value, 255);
          ms.penUpPos = intOr(pane.querySelector("#fw-m-pup").value, 50);
          ms.penDownPos = intOr(pane.querySelector("#fw-m-pdn").value, 0);
          ms.penUpMM = numOr(pane.querySelector("#fw-m-upmm").value, 0);
          ms.penDownMM = numOr(pane.querySelector("#fw-m-dnmm").value, 2);
          ms.zSpeed = Math.max(60, intOr(pane.querySelector("#fw-m-zspd").value, 2000));
        } else if (mKind === "K_AT") {
          // K_AT 自动换纸机抬落笔参数由固件固定控制，不改写 p.kat
        } else if (mKind === "Ebb") {
          p.ebb.mmToSteps = Math.max(1, numOr(pane.querySelector("#fw-e-steps").value, 100));
          p.ebb.penUpPos = Math.round((numOr(pane.querySelector("#fw-e-pup-sl").value, 40) / 100) * EBB_MAX_PEN_VAL);
          p.ebb.penDownPos = Math.round((numOr(pane.querySelector("#fw-e-pdn-sl").value, 60) / 100) * EBB_MAX_PEN_VAL);
          p.ebb.penUpSpeed = Math.max(1, Math.round((numOr(pane.querySelector("#fw-e-upspd-sl").value, 2) / 100) * EBB_MAX_PEN_SPD));
          p.ebb.penDownSpeed = Math.max(1, Math.round((numOr(pane.querySelector("#fw-e-dnspd-sl").value, 2) / 100) * EBB_MAX_PEN_SPD));
        } else {
          p.grbl.type = bachinLocked ? "Servo_bachin" : pane.querySelector("#fw-grbl-type").value;
          p.grbl.laserS = intOr(pane.querySelector("#fw-lasers").value, 1000);
          p.grbl.penUpPos = intOr(pane.querySelector("#fw-pup").value, 50);
          p.grbl.penDownPos = intOr(pane.querySelector("#fw-pdn").value, 0);
          p.grbl.zOn = numOr(pane.querySelector("#fw-zon").value, 2);
          p.grbl.zOff = numOr(pane.querySelector("#fw-zoff").value, 0);
          p.grbl.zSpeed = Math.max(60, intOr(pane.querySelector("#fw-zspd").value, 2000));
          p.grbl.ecoServo = pane.querySelector("#fw-eco").checked;
        }
      } else if (curSec === "macros" && pane.querySelector("#mc-start")) {
        const normMacroLines = (rawVal) =>
          String(rawVal || "")
            .replace(/\r\n/g, "\n")
            .split("\n")
            .map((s) => s.trim())
            .filter(Boolean)
            .join(";");
        p.advanced.startGcode = normMacroLines(pane.querySelector("#mc-start").value);
        p.advanced.endGcode = normMacroLines(pane.querySelector("#mc-end").value);
        p.advanced.macro1 = pane.querySelector("#mc-1").value;
        p.advanced.macro2 = pane.querySelector("#mc-2").value;
        p.advanced.macro3 = pane.querySelector("#mc-3").value;
      } else if (curSec === "appprefs" && pane.querySelector("#ap-maximg")) {
        p.settings.maxImageSize = Math.max(512, intOr(pane.querySelector("#ap-maximg").value, 4000));
        p.settings.useSysDpi = pane.querySelector("#ap-sysdpi").checked;
        if (p.settings.useSysDpi) {
          p.settings.dpi = Math.max(72, Math.round(96 * (window.devicePixelRatio || 1)));
        } else {
          p.settings.dpi = Math.max(72, intOr(pane.querySelector("#ap-dpi").value, 96));
        }
        p.settings.sheetAutoAlignScale = Math.max(10, intOr(pane.querySelector("#ap-alignscale").value, 60));
        p.settings.alertFileComplete = pane.querySelector("#ap-alertdone").checked;
      }
    };

    const renderSection = (sec) => {
      curSec = sec;
      body.querySelectorAll("#pref-tabs .seg-btn").forEach((b) => b.classList.toggle("active", b.dataset.sec === sec));
      if (sec === "axes") {
        pane.innerHTML = `
          <div class="card">
            <div class="field"><label>坐标原点所在纸张角落</label>
              <select id="st-pos">
                <option value="LeftUp" ${p.axes.pos === "LeftUp" ? "selected" : ""}>左上角 (LeftUp)</option>
                <option value="RightUp" ${p.axes.pos === "RightUp" ? "selected" : ""}>右上角 (RightUp)</option>
                <option value="LeftDown" ${p.axes.pos === "LeftDown" ? "selected" : ""}>左下角 (LeftDown)</option>
                <option value="RightDown" ${p.axes.pos === "RightDown" ? "selected" : ""}>右下角 (RightDown)</option>
              </select>
            </div>
            <div class="field-row"><label><input type="checkbox" id="st-revxy" ${p.axes.revxy ? "checked" : ""}/> X / Y 轴互换 (revxy)</label></div>
            <div class="field-row"><label><input type="checkbox" id="st-xrev" ${p.axes.xAxeRev ? "checked" : ""}/> X 轴反向 (xAxeRev)</label></div>
            <div class="field-row"><label><input type="checkbox" id="st-yrev" ${p.axes.yAxeRev ? "checked" : ""}/> Y 轴反向 (yAxeRev)</label></div>
          </div>
        `;
      } else if (sec === "fontset") {
        const fs = p.fontsSet;
        const pair = (arr, def) => (Array.isArray(arr) && arr.length >= 2 ? arr : [def, def]);
        const rSize = pair(fs.randomFontSize, 1.0);
        const rSp = pair(fs.randomSpace, 1.0);
        const rRot = pair(fs.randomRotate, 0.0);
        const rXs = pair(fs.randomXScale, 1.0);
        const rYs = pair(fs.randomYScale, 1.0);
        pane.innerHTML = `
          <div class="field-grid" style="grid-template-columns:repeat(3,1fr);">
            <div class="field"><label>标点加宽字符集</label><input id="fs-chars" type="text" value="${escHtml(fs.chars ?? "，,.。")}" /></div>
            <div class="field"><label>标点额外加宽 (mm)</label><input id="fs-wadd" type="number" step="0.1" value="${numOr(fs.widthAdd, 0)}" /></div>
            <div class="field"><label>空格额外加宽 (mm)</label><input id="fs-spadd" type="number" step="0.1" value="${numOr(fs.spaceWidthAdd, 0)}" /></div>
            <div class="field"><label>制表符增量 (mm)</label><input id="fs-tabadd" type="number" step="0.5" value="${numOr(fs.tabWidthAdd, 0)}" /></div>
            <div class="field"><label>基线系数</label><input id="fs-base" type="number" step="0.05" value="${numOr(fs.baseLine, 1)}" /></div>
            <div class="field"><label>字形简化阈值</label><input id="fs-simp" type="number" step="0.05" value="${numOr(fs.simple, 0)}" /></div>
            <div class="field"><label>行首随机偏移 (mm)</label><input id="fs-rfp" type="number" step="0.2" value="${numOr(fs.randomFirstPos, 0)}" /></div>
            <div class="field"><label>上下基线随机抖动</label><input id="fs-ry" type="number" step="0.05" value="${numOr(fs.randomY, 0)}" /></div>
          </div>
          <div class="card">
            <div class="card-head">
              <span>手写字体自然变形参数</span>
              <div style="display:flex;gap:6px;">
                <button class="btn btn-xs btn-tonal" id="fs-btn-rec" type="button">推荐设置</button>
                <button class="btn btn-xs" id="fs-btn-reset" type="button">重置</button>
              </div>
            </div>
            <div class="field-grid">
              <div class="field"><label>字号随机范围 (min ~ max)</label>
                <div class="field-row"><input id="fs-sz0" type="number" step="0.05" value="${numOr(rSize[0], 1)}" /><input id="fs-sz1" type="number" step="0.05" value="${numOr(rSize[1], 1)}" /></div>
              </div>
              <div class="field"><label>字距随机范围 (min ~ max)</label>
                <div class="field-row"><input id="fs-sp0" type="number" step="0.05" value="${numOr(rSp[0], 1)}" /><input id="fs-sp1" type="number" step="0.05" value="${numOr(rSp[1], 1)}" /></div>
              </div>
              <div class="field"><label>单字旋转角范围 (°)</label>
                <div class="field-row"><input id="fs-rt0" type="number" step="0.5" value="${numOr(rRot[0], 0)}" /><input id="fs-rt1" type="number" step="0.5" value="${numOr(rRot[1], 0)}" /></div>
              </div>
              <div class="field"><label>横向缩放范围</label>
                <div class="field-row"><input id="fs-xs0" type="number" step="0.05" value="${numOr(rXs[0], 1)}" /><input id="fs-xs1" type="number" step="0.05" value="${numOr(rXs[1], 1)}" /></div>
              </div>
              <div class="field"><label>纵向缩放范围</label>
                <div class="field-row"><input id="fs-ys0" type="number" step="0.05" value="${numOr(rYs[0], 1)}" /><input id="fs-ys1" type="number" step="0.05" value="${numOr(rYs[1], 1)}" /></div>
              </div>
            </div>
          </div>
        `;
        const fillDeform = (sz, sp, rt, xs, ys) => {
          pane.querySelector("#fs-sz0").value = sz[0]; pane.querySelector("#fs-sz1").value = sz[1];
          pane.querySelector("#fs-sp0").value = sp[0]; pane.querySelector("#fs-sp1").value = sp[1];
          pane.querySelector("#fs-rt0").value = rt[0]; pane.querySelector("#fs-rt1").value = rt[1];
          pane.querySelector("#fs-xs0").value = xs[0]; pane.querySelector("#fs-xs1").value = xs[1];
          pane.querySelector("#fs-ys0").value = ys[0]; pane.querySelector("#fs-ys1").value = ys[1];
        };
        pane.querySelector("#fs-btn-rec").onclick = () => fillDeform([0.95, 1.0], [0.95, 1.0], [-5, 5], [0.95, 1.0], [0.95, 1.0]);
        pane.querySelector("#fs-btn-reset").onclick = () => fillDeform([1.0, 1.0], [1.0, 1.0], [0, 0], [1.0, 1.0], [1.0, 1.0]);
      } else if (sec === "firmware") {
        let protoCard = "";
        if (mKind === "K_AT") {
          protoCard = `
            <div class="card">
              <div class="card-head"><span>K_AT 自动换纸机笔控说明</span></div>
              <div class="status-note">K_AT 自动换纸机由固件自动管理抬笔/落笔与换纸动作，仅需配置上方书写质量、全局偏移与旋转参数。</div>
            </div>
          `;
        } else if (mKind === "Marlin") {
          const ms = p.marlin;
          protoCard = `
            <div class="card">
              <div class="card-head"><span>Marlin 笔控机构参数</span></div>
              <div class="field-grid">
                <div class="field"><label>笔控机构类型</label>
                  <select id="fw-m-type">
                    <option value="Servo" ${(ms.type || "Servo") === "Servo" ? "selected" : ""}>舵机 (M280)</option>
                    <option value="Stepper" ${ms.type === "Stepper" ? "selected" : ""}>Z 轴步进</option>
                    <option value="EStepper" ${ms.type === "EStepper" ? "selected" : ""}>E 挤出轴步进</option>
                    <option value="Fan" ${ms.type === "Fan" ? "selected" : ""}>风扇 PWM (M106/M107)</option>
                  </select>
                </div>
                <div class="field" data-mvis="Fan"><label>风扇功率 (fanSpeed)</label><input id="fw-m-fan" type="number" value="${intOr(ms.fanSpeed, 255)}" /></div>
                <div class="field" data-mvis="Servo"><label>舵机抬笔脉宽</label><input id="fw-m-pup" type="number" value="${intOr(ms.penUpPos, 50)}" /></div>
                <div class="field" data-mvis="Servo"><label>舵机落笔脉宽</label><input id="fw-m-pdn" type="number" value="${intOr(ms.penDownPos, 0)}" /></div>
                <div class="field" data-mvis="Stepper,EStepper"><label>步进抬笔行程 (mm)</label><input id="fw-m-upmm" type="number" step="0.5" value="${numOr(ms.penUpMM, 0)}" /></div>
                <div class="field" data-mvis="Stepper,EStepper"><label>步进落笔行程 (mm)</label><input id="fw-m-dnmm" type="number" step="0.5" value="${numOr(ms.penDownMM, 2)}" /></div>
                <div class="field" data-mvis="Stepper,EStepper"><label>升降速度 (mm/min)</label><input id="fw-m-zspd" type="number" value="${intOr(ms.zSpeed, 2000)}" /></div>
              </div>
            </div>
          `;
        } else if (mKind === "Ebb") {
          const eb = p.ebb;
          const pupSl = Math.min(100, Math.max(0, Math.round((numOr(eb.penUpPos, 12000) / EBB_MAX_PEN_VAL) * 100)));
          const pdnSl = Math.min(100, Math.max(0, Math.round((numOr(eb.penDownPos, 18000) / EBB_MAX_PEN_VAL) * 100)));
          const upspdSl = Math.min(100, Math.max(0, Math.round((numOr(eb.penUpSpeed, 750) / EBB_MAX_PEN_SPD) * 100)));
          const dnspdSl = Math.min(100, Math.max(0, Math.round((numOr(eb.penDownSpeed, 750) / EBB_MAX_PEN_SPD) * 100)));
          protoCard = `
            <div class="card">
              <div class="card-head">
                <span>EBB (EiBotBoard) 笔控与步进参数 (0 ~ 100 滑块)</span>
                <button class="btn btn-xs" id="fw-e-default" type="button">默认</button>
              </div>
              <div class="field-grid">
                <div class="field"><label>每毫米步数 (mmToSteps)</label><input id="fw-e-steps" type="number" step="1" value="${numOr(eb.mmToSteps, 100)}" /></div>
                <div class="field"><label>抬笔高度 (<span id="lbl-e-pup">${pupSl}</span>)</label><input id="fw-e-pup-sl" type="range" min="0" max="100" value="${pupSl}" /></div>
                <div class="field"><label>落笔高度 (<span id="lbl-e-pdn">${pdnSl}</span>)</label><input id="fw-e-pdn-sl" type="range" min="0" max="100" value="${pdnSl}" /></div>
                <div class="field"><label>抬笔速度 (<span id="lbl-e-upspd">${upspdSl}</span>)</label><input id="fw-e-upspd-sl" type="range" min="0" max="100" value="${upspdSl}" /></div>
                <div class="field"><label>落笔速度 (<span id="lbl-e-dnspd">${dnspdSl}</span>)</label><input id="fw-e-dnspd-sl" type="range" min="0" max="100" value="${dnspdSl}" /></div>
              </div>
            </div>
          `;
        } else {
          const gType = bachinLocked ? "Servo_bachin" : (p.grbl.type || "Servo");
          protoCard = `
            <div class="card">
              <div class="card-head">
                <span>Grbl 笔控机构参数</span>
                ${bachinLocked ? '<span style="font-size:11px;color:var(--warn);">已由固件 $83 锁定为 Bachin 舵机</span>' : ""}
              </div>
              <div class="field-grid">
                <div class="field"><label>Grbl 机构类型</label>
                  <select id="fw-grbl-type" ${bachinLocked ? "disabled" : ""}>
                    <option value="Servo" ${gType === "Servo" ? "selected" : ""}>舵机笔控 (M3 S)</option>
                    <option value="Stepper" ${gType === "Stepper" ? "selected" : ""}>Z 轴步进笔控</option>
                    <option value="Laser" ${gType === "Laser" ? "selected" : ""}>激光雕刻模式</option>
                    <option value="Servo_bachin" ${gType === "Servo_bachin" ? "selected" : ""}>舵机笔控 2 (Bachin)</option>
                  </select>
                </div>
                <div class="field" data-gvis="Laser"><label>激光功率 S</label><input id="fw-lasers" type="number" value="${intOr(p.grbl.laserS, 1000)}" /></div>
                <div class="field" data-gvis="Servo,Servo_bachin"><label>舵机抬笔位置</label><input id="fw-pup" type="number" value="${intOr(p.grbl.penUpPos, 50)}" /></div>
                <div class="field" data-gvis="Servo,Servo_bachin"><label>舵机落笔位置</label><input id="fw-pdn" type="number" value="${intOr(p.grbl.penDownPos, 0)}" /></div>
                <div class="field" data-gvis="Stepper"><label>步进落笔 Z (zOn)</label><input id="fw-zon" type="number" step="0.5" value="${numOr(p.grbl.zOn, 2)}" /></div>
                <div class="field" data-gvis="Stepper"><label>步进抬笔 Z (zOff)</label><input id="fw-zoff" type="number" step="0.5" value="${numOr(p.grbl.zOff, 0)}" /></div>
                <div class="field" data-gvis="Stepper"><label>Z 轴速度 (mm/min)</label><input id="fw-zspd" type="number" value="${intOr(p.grbl.zSpeed, 2000)}" /></div>
                <div class="field-row" data-gvis="Servo" style="padding-top:18px;">
                  <label><input type="checkbox" id="fw-eco" ${p.grbl.ecoServo ? "checked" : ""}/> 节能舵机模式</label>
                </div>
              </div>
            </div>
          `;
        }
        const curDq = p.settings.drawQuality || "High";
        pane.innerHTML = `
          <div class="field-grid" style="grid-template-columns:repeat(4,1fr);">
            ${isKat ? `
              <div class="field" style="grid-column:span 2;"><label>K_AT 自动换纸书写质量</label>
                <select id="fw-kat-quality">
                  <option value="High" ${curDq === "High" ? "selected" : ""}>高质量 (进给 1500 / 空移 2000)</option>
                  <option value="Medium" ${curDq === "Medium" ? "selected" : ""}>标准 (进给 2000 / 空移 3000)</option>
                  <option value="Low" ${curDq === "Low" ? "selected" : ""}>快速 (进给 3000 / 空移 4000)</option>
                </select>
              </div>
            ` : `
              <div class="field"><label>书写进给速度 F</label><input id="fw-feed" type="number" value="${intOr(p.settings.feedRate, 1500)}" /></div>
              <div class="field"><label>空移点动速度</label><input id="fw-jog" type="number" value="${intOr(p.settings.jogSpeed, 2500)}" /></div>
              <div class="field"><label>落笔延时 (秒)</label><input id="fw-ond" type="number" step="0.05" value="${numOr(p.settings.toolOnDelay, 0)}" /></div>
              <div class="field"><label>抬笔延时 (秒)</label><input id="fw-offd" type="number" step="0.05" value="${numOr(p.settings.toolOffDelay, 0)}" /></div>
            `}
            <div class="field"><label>全局偏移 X (mm)</label><input id="fw-ox" type="number" step="0.5" value="${numOr(p.settings.offsetX, 0)}" /></div>
            <div class="field"><label>全局偏移 Y (mm)</label><input id="fw-oy" type="number" step="0.5" value="${numOr(p.settings.offsetY, 0)}" /></div>
            <div class="field"><label>全局旋转 (°)</label><input id="fw-rot" type="number" step="1" value="${numOr(p.settings.rotate, 0)}" /></div>
            <div class="field"><label>接笔合并 nearDst</label><input id="fw-near" type="number" step="0.05" value="${numOr(p.settings.nearDst, 0.3)}" /></div>
          </div>
          ${isKat ? "" : `
            <div class="field-row" style="flex-wrap:wrap;gap:14px;">
              <label><input type="checkbox" id="fw-autozero" ${p.settings.autoSetZero ? "checked" : ""}/> 开始书写前自动以当前位置为零点</label>
              <label><input type="checkbox" id="fw-autosleep" ${p.controller.autoSleep ? "checked" : ""}/> 书写完成后自动释放电机</label>
              <label><input type="checkbox" id="fw-singlestep" ${p.settings.singleStep ? "checked" : ""}/> 逐行应答单步流控</label>
            </div>
          `}
          ${protoCard}
        `;
        if (mKind === "Ebb") {
          const bindEbb = (slId, lblId) => {
            const sl = pane.querySelector(slId);
            const lb = pane.querySelector(lblId);
            if (sl && lb) sl.oninput = () => { lb.textContent = sl.value; };
          };
          bindEbb("#fw-e-pup-sl", "#lbl-e-pup");
          bindEbb("#fw-e-pdn-sl", "#lbl-e-pdn");
          bindEbb("#fw-e-upspd-sl", "#lbl-e-upspd");
          bindEbb("#fw-e-dnspd-sl", "#lbl-e-dnspd");
          pane.querySelector("#fw-e-default").onclick = () => {
            const defUp = String(Math.min(100, Math.max(0, Math.round((12000 / EBB_MAX_PEN_VAL) * 100))));
            const defDn = String(Math.min(100, Math.max(0, Math.round((18000 / EBB_MAX_PEN_VAL) * 100))));
            const defUpSpd = String(Math.min(100, Math.max(0, Math.round((750 / EBB_MAX_PEN_SPD) * 100))));
            const defDnSpd = String(Math.min(100, Math.max(0, Math.round((750 / EBB_MAX_PEN_SPD) * 100))));
            pane.querySelector("#fw-e-steps").value = "100";
            pane.querySelector("#fw-e-pup-sl").value = defUp; pane.querySelector("#lbl-e-pup").textContent = defUp;
            pane.querySelector("#fw-e-pdn-sl").value = defDn; pane.querySelector("#lbl-e-pdn").textContent = defDn;
            pane.querySelector("#fw-e-upspd-sl").value = defUpSpd; pane.querySelector("#lbl-e-upspd").textContent = defUpSpd;
            pane.querySelector("#fw-e-dnspd-sl").value = defDnSpd; pane.querySelector("#lbl-e-dnspd").textContent = defDnSpd;
          };
        } else if (mKind === "Marlin") {
          const syncMarlinVis = () => {
            const mt = pane.querySelector("#fw-m-type").value;
            pane.querySelectorAll("[data-mvis]").forEach((el) => {
              const allowed = el.dataset.mvis.split(",");
              el.style.display = allowed.includes(mt) ? "" : "none";
            });
          };
          pane.querySelector("#fw-m-type").onchange = syncMarlinVis;
          syncMarlinVis();
        } else if (mKind === "Grbl") {
          const syncGrblVis = () => {
            const gt = pane.querySelector("#fw-grbl-type").value;
            pane.querySelectorAll("[data-gvis]").forEach((el) => {
              const allowed = el.dataset.gvis.split(",");
              el.style.display = allowed.includes(gt) ? "" : "none";
            });
          };
          pane.querySelector("#fw-grbl-type").onchange = syncGrblVis;
          syncGrblVis();
        }
      } else if (sec === "macros") {
        const startDisp = String(p.advanced.startGcode || "").replace(/;/g, "\n");
        const endDisp = String(p.advanced.endGcode || "").replace(/;/g, "\n");
        pane.innerHTML = `
          <div class="field"><label>自定义起始 G-code (startGcode，每行一条或分号分隔)</label><textarea id="mc-start" rows="3" style="font-family:var(--mono);">${escHtml(startDisp)}</textarea></div>
          <div class="field"><label>自定义结束 G-code (endGcode，每行一条或分号分隔)</label><textarea id="mc-end" rows="3" style="font-family:var(--mono);">${escHtml(endDisp)}</textarea></div>
          <div class="field-grid">
            <div class="field"><label>快捷宏 1</label><input id="mc-1" type="text" style="font-family:var(--mono);" value="${escHtml(p.advanced.macro1 || "")}" /></div>
            <div class="field"><label>快捷宏 2</label><input id="mc-2" type="text" style="font-family:var(--mono);" value="${escHtml(p.advanced.macro2 || "")}" /></div>
          </div>
          <div class="field"><label>快捷宏 3</label><input id="mc-3" type="text" style="font-family:var(--mono);" value="${escHtml(p.advanced.macro3 || "")}" /></div>
        `;
      } else {
        const sysDpi = Math.max(72, Math.round(96 * (window.devicePixelRatio || 1)));
        const useSys = !!p.settings.useSysDpi;
        pane.innerHTML = `
          <div class="card">
            <div class="field-grid">
              <div class="field"><label>最大加载图像边长 (px)</label><input id="ap-maximg" type="number" min="512" max="16000" step="256" value="${intOr(p.settings.maxImageSize, 4000)}" /></div>
              <div class="field"><label>底图表格识别形态核比例 (sheetAutoAlignScale)</label><input id="ap-alignscale" type="number" min="10" max="200" value="${intOr(p.settings.sheetAutoAlignScale, 60)}" /></div>
              <div class="field">
                <label>换算分辨率 (DPI)</label>
                <input id="ap-dpi" type="number" min="72" max="600" value="${useSys ? sysDpi : intOr(p.settings.dpi, 96)}" ${useSys ? "disabled" : ""} />
              </div>
              <div class="field-row" style="padding-top:18px;">
                <label style="cursor:pointer;"><input type="checkbox" id="ap-sysdpi" ${useSys ? "checked" : ""}/> 自动使用系统屏幕 DPI (${sysDpi})</label>
              </div>
            </div>
            <div class="field-row">
              <label style="cursor:pointer;"><input type="checkbox" id="ap-alertdone" ${p.settings.alertFileComplete !== false ? "checked" : ""}/> 书写任务完成后弹出完成提示框</label>
            </div>
          </div>
        `;
        pane.querySelector("#ap-sysdpi").onchange = (e) => {
          const dpiIn = pane.querySelector("#ap-dpi");
          dpiIn.disabled = e.target.checked;
          if (e.target.checked) {
            dpiIn.value = String(sysDpi);
          } else if (dpiIn.value === String(sysDpi)) {
            dpiIn.value = "298";
          }
        };
      }
    };

    // 任何一项解析失败就提示「保存失败，请检查输入格式」并不保存（不静默换成默认值）
    const paneInputsValid = () => {
      const bad = Array.from(pane.querySelectorAll('input[type="number"]')).find((el) => {
        if (el.disabled || el.offsetParent === null) return false;
        return el.validity?.badInput || el.value.trim() === "" || !Number.isFinite(Number(el.value));
      });
      if (bad) {
        bad.focus();
        return "有数字框为空或格式无效";
      }
      if (curSec === "fontset" && pane.querySelector("#fs-sz0")) {
        const pairs = [
          ["#fs-sz0", "#fs-sz1", "字号随机范围"],
          ["#fs-sp0", "#fs-sp1", "字距随机范围"],
          ["#fs-rt0", "#fs-rt1", "单字旋转角范围"],
          ["#fs-xs0", "#fs-xs1", "横向缩放范围"],
          ["#fs-ys0", "#fs-ys1", "纵向缩放范围"],
        ];
        for (const [aSel, bSel, label] of pairs) {
          const aEl = pane.querySelector(aSel);
          const bEl = pane.querySelector(bSel);
          if (aEl && bEl && Number(aEl.value) > Number(bEl.value)) {
            aEl.focus();
            return `${label}的下限不能大于上限`;
          }
        }
      }
      return null;
    };

    body.querySelectorAll("#pref-tabs .seg-btn").forEach((b) => {
      b.onclick = () => {
        const err = paneInputsValid();
        if (err) {
          ctx.toast(`请先改正输入格式：${err}`);
          return;
        }
        collectCurrentSection();
        renderSection(b.dataset.sec);
      };
    });
    renderSection(curSec);

    const applySave = async (persist) => {
      const err = paneInputsValid();
      if (err) {
        ctx.toast(`保存失败：${err}`);
        return;
      }
      collectCurrentSection();
      try {
        const saved = await ctx.invoke("save_profile_config", { profile: p, persistToDisk: persist });
        onUpdated(saved);
        close();
      } catch (e) {
        ctx.toast(String(e));
      }
    };

    addBtn(foot, "取消", "", close);
    addBtn(foot, "仅本次会话生效", "", () => applySave(false));
    addBtn(foot, "保存至配置文件", "btn-primary", () => applySave(true));
  });
}

// ==================== 9. 快捷键与手势指南 ====================
export function openShortcutsModal() {
  openModal("快捷键与画布手势指南", (body, foot, close) => {
    const items = [
      ["Ctrl + 鼠标滚轮 / 触控板捏合", "以鼠标指针为锚点阻尼无级缩放"],
      ["空格 + 左键拖拽 / 鼠标中键拖拽", "抓手平移画布视野"],
      ["拖拽元素 (按住 Alt 键)", "实时移动元素（按住 Alt 临时关闭磁吸对齐）"],
      ["旋转手柄拖拽 (按住 Shift 键)", "自由旋转元素（按住 Shift 按 15° 整角吸附）"],
      ["方向键 ↑ ↓ ← → (配合 Shift)", "选中表格页元素时：每次微调 0.5mm（按住 Shift 每次移动 5mm）"],
      ["方向键 ↑ ↓ ← →", "连着机器、未选中元素且不在书写时：按「手动控制」的步距点动 X/Y"],
      ["Ctrl + Z / Ctrl + Y", "撤销 / 重做自由排版操作"],
      ["Ctrl + C / Ctrl + V / Ctrl + D", "复制 / 粘贴 / 快速克隆选中元素"],
      ["Delete / Backspace", "删除选中元素"],
      ["P 键", "开启或退出虚拟笔尖走刀仿真预览"],
      ["[ 键 / ] 键", "丝滑收起或展开左侧参数栏 / 右侧设备栏"],
    ];
    body.innerHTML = `
      <div class="field-grid" style="gap:8px 14px;">
        ${items.map(([k, desc]) => `
          <div class="card" style="padding:8px 10px;gap:3px;">
            <div style="font-family:var(--mono);font-size:11.5px;font-weight:700;color:var(--accent-text);">${escHtml(k)}</div>
            <div style="font-size:12px;color:var(--muted);">${escHtml(desc)}</div>
          </div>
        `).join("")}
      </div>
    `;
    addBtn(foot, "知道了", "btn-primary", close);
  });
}

// ==================== SD 卡文件 ====================
export function openSdModal(ctx, pageInfo = {}) {
  let dir = "";
  let selected = null; // 选中的文件完整路径
  let lastSig = "";
  const pageCount = Math.max(1, intOr(pageInfo.pageCount, 1));
  const activePage = Math.max(0, intOr(pageInfo.activePage, 0));
  const fmtSize = (n) => (n >= 1048576 ? `${(n / 1048576).toFixed(1)} MB` : n >= 1024 ? `${(n / 1024).toFixed(1)} KB` : `${n} B`);

  openModal("SD卡文件", (body, foot, close, onClean) => {
    body.innerHTML = `
      <div class="field-row" style="flex-wrap:wrap;gap:6px;justify-content:flex-start;">
        <button class="btn btn-sm" id="sd-init" type="button">初始化SD卡</button>
        <button class="btn btn-sm btn-tonal" id="sd-refresh" type="button">${icon("refresh", 13)} 读取SD卡</button>
        <button class="btn btn-sm" id="sd-print" type="button">${icon("play", 13)} 打印选中文件</button>
        <button class="btn btn-sm" id="sd-delete" type="button">${icon("trash", 13)} 删除文件</button>
      </div>
      <div class="sd-path" id="sd-path"></div>
      <div class="sd-list" id="sd-list" role="listbox" aria-label="SD 卡文件"></div>
      <div class="card">
        <div class="card-head"><span>保存到SD卡</span><span style="font-size:11px;color:var(--muted);">关闭窗口不会中断后台保存</span></div>
        <div class="field-row" style="flex-wrap:wrap;gap:8px;align-items:center;justify-content:flex-start;">
          <label for="sd-name">文件名（不能为中文）</label>
          <input id="sd-name" type="text" value="page" maxlength="40" style="width:140px;" />
          <span style="color:var(--muted);font-size:12px;">.gco</span>
          <button class="btn btn-sm btn-primary" id="sd-save" type="button">保存当前页（第 ${activePage + 1} 页）</button>
          <button class="btn btn-sm btn-tonal" id="sd-save-all" type="button">保存全部页面（${pageCount} 页）</button>
          <button class="btn btn-sm" id="sd-cancel" type="button" style="margin-left:auto;">取消保存</button>
        </div>
        <div class="progress-track" style="margin-top:8px;"><div class="progress-fill" id="sd-bar"></div></div>
        <div id="sd-msg" style="font-size:12px;color:var(--muted);margin-top:5px;">无信息</div>
      </div>
    `;
    const listEl = body.querySelector("#sd-list");
    const pathEl = body.querySelector("#sd-path");
    const barEl = body.querySelector("#sd-bar");
    const msgEl = body.querySelector("#sd-msg");
    const opBtns = ["#sd-init", "#sd-refresh", "#sd-print", "#sd-delete", "#sd-save", "#sd-save-all"].map((q) => body.querySelector(q));
    const cancelBtn = body.querySelector("#sd-cancel");

    const render = (snap) => {
      opBtns.forEach((b) => { b.disabled = snap.uploading || !snap.connected; });
      cancelBtn.disabled = !snap.uploading;
      barEl.style.width = `${snap.uploading ? snap.uploadPct : 0}%`;
      msgEl.textContent = snap.uploadText || "无信息";
      pathEl.textContent = `SD 卡 /${dir}${dir ? "/" : ""}　共 ${snap.fileCount} 个文件`;

      if (!snap.connected) {
        listEl.innerHTML = `<div class="sd-empty">尚未连接写字机。请先在右侧连接 Marlin 写字机（或选择 MOCK 模拟演练端口），再点「读取SD卡」。</div>`;
        return;
      }
      if (!snap.entries) {
        dir = "";
        selected = null;
        return;
      }
      if (selected && !snap.entries.some((e) => !e.isDir && e.path === selected)) selected = null;
      const rows = [];
      if (dir) rows.push(`<div class="sd-item" data-up="1" role="option"><span class="sd-ico">${icon("chevronLeft", 14)}</span><span class="sd-name">上一级</span><span></span></div>`);
      for (const e of snap.entries) {
        const sel = !e.isDir && e.path === selected ? " selected" : "";
        rows.push(
          `<div class="sd-item${sel}" role="option" aria-selected="${sel ? "true" : "false"}" data-dir="${e.isDir ? "1" : ""}" data-path="${escHtml(e.path)}" data-name="${escHtml(e.name)}">` +
          `<span class="sd-ico">${icon(e.isDir ? "folderOpen" : "layers", 14)}</span>` +
          `<span class="sd-name">${escHtml(e.name)}</span>` +
          `<span class="sd-size">${e.isDir ? "" : fmtSize(e.size)}</span></div>`,
        );
      }
      if (!snap.entries.length && !dir) rows.push(`<div class="sd-empty">没有文件。点「读取SD卡」从写字机读取文件列表。</div>`);
      listEl.innerHTML = rows.join("");
      listEl.querySelectorAll(".sd-item").forEach((row) => {
        row.onclick = () => {
          if (row.dataset.up || row.dataset.dir) return;
          selected = row.dataset.path;
          listEl.querySelectorAll(".sd-item").forEach((r) => {
            const on = r === row;
            r.classList.toggle("selected", on);
            r.setAttribute("aria-selected", on ? "true" : "false");
          });
        };
        row.ondblclick = () => {
          if (row.dataset.up) {
            dir = dir.includes("/") ? dir.slice(0, dir.lastIndexOf("/")) : "";
          } else if (row.dataset.dir) {
            dir = dir ? `${dir}/${row.dataset.name}` : row.dataset.name;
          } else {
            return;
          }
          selected = null;
          poll(true);
        };
      });
    };

    let polling = false;
    const poll = async (force = false) => {
      if (polling) return;
      polling = true;
      try {
        const snap = await ctx.invoke("sd_state", { dir });
        const sig = JSON.stringify(snap) + dir + selected;
        if (force || sig !== lastSig) {
          lastSig = sig;
          render(snap);
        }
      } catch (e) {
        msgEl.textContent = String(e);
      } finally {
        polling = false;
      }
    };
    const timer = setInterval(poll, 400);
    onClean(() => clearInterval(timer));

    const act = async (action) => {
      try {
        const snap = await ctx.invoke("sd_action", { action, dir });
        render(snap);
      } catch (e) {
        ctx.toast(String(e));
      }
    };
    body.querySelector("#sd-refresh").onclick = () => { dir = ""; selected = null; act({ cmd: "refresh" }); };
    body.querySelector("#sd-init").onclick = () => act({ cmd: "init" });
    body.querySelector("#sd-print").onclick = () => {
      if (!selected) { ctx.toast("请先选择文件"); return; }
      act({ cmd: "print", path: selected });
      ctx.toast("开始打印！请留意写字机液晶屏上的显示。");
    };
    body.querySelector("#sd-delete").onclick = () => {
      if (!selected) { ctx.toast("请先选择文件"); return; }
      if (!window.confirm(`从 SD 卡删除 ${selected}？删除后无法恢复。`)) return;
      act({ cmd: "delete", path: selected });
    };
    cancelBtn.onclick = () => act({ cmd: "cancelUpload" });
    const upload = async (allPages) => {
      try {
        const snap = await ctx.invoke("sd_upload", {
          name: body.querySelector("#sd-name").value,
          allPages,
          activePage,
        });
        dir = "";
        render(snap);
      } catch (e) {
        ctx.toast(String(e));
      }
    };
    body.querySelector("#sd-save").onclick = () => upload(false);
    body.querySelector("#sd-save-all").onclick = () => upload(true);

    addBtn(foot, "关闭", "", close);
    // 标准 打开对话框就读一次 SD 卡（M20）；未连接时只显示提示
    (async () => {
      try {
        const snap = await ctx.invoke("sd_state", { dir });
        if (snap.connected && !snap.uploading) await act({ cmd: "refresh" });
        else render(snap);
      } catch (e) {
        msgEl.textContent = String(e);
      }
    })();
  }, { wide: true });
}

// ==================== 读写机器固件参数 ====================
export function openFwParamsModal(ctx, kind) {
  const isGrbl = kind === "Grbl";
  const AXES = ["X", "Y", "Z", "E"];
  const GROUPS = [
    ["电机步数每毫米", "步/mm", "M92"],
    ["最大速度", "mm/s", "M203"],
    ["加速度", "mm/s²", "M201"],
  ];
  let lastDataSig = "";
  let machineVals = isGrbl ? [] : null; // 最近一次从机器读到的值
  let wasWriting = false;

  openModal(isGrbl ? "Grbl固件参数（$$）" : "Marlin机器参数（EEPROM）", (body, foot, close, onClean) => {
    body.innerHTML = `
      <div class="fw-status" id="fw-status">正在获取状态…</div>
      ${isGrbl ? `
        <div class="field-row" style="justify-content:flex-start;gap:8px;margin-bottom:8px;">
          <input id="fw-filter" type="text" placeholder="筛选：参数号或名称" style="width:200px;" />
          <span style="font-size:12px;color:var(--muted);">改过的值高亮显示，点「应用」只写入改动的项</span>
        </div>
        <div class="fw-table-wrap"><table class="sheet-edit-table fw-table">
          <thead><tr><th style="width:56px;">参数</th><th style="width:110px;">值</th><th style="width:180px;">名称</th><th style="width:90px;">单位</th><th>说明</th></tr></thead>
          <tbody id="fw-tbody"></tbody>
        </table></div>
      ` : `
        <div id="fw-marlin-hint" class="fw-hint"></div>
        <div class="field-grid" style="grid-template-columns:1fr;">
          ${GROUPS.map(([title, unit, code], g) => `
            <div class="card">
              <div class="card-head"><span>${title}（${unit}）</span><span style="font-size:11px;color:var(--muted);">${code}</span></div>
              <div class="field-grid" style="grid-template-columns:repeat(4,1fr);">
                ${AXES.map((a, i) => `<div class="field"><label>${a} 轴</label><input class="fw-m" data-g="${g}" data-i="${i}" type="number" step="any" /></div>`).join("")}
              </div>
            </div>`).join("")}
        </div>
      `}
    `;
    const statusEl = body.querySelector("#fw-status");
    const fmt = (v) => (Number.isFinite(v) ? String(Math.round(v * 10000) / 10000) : "");
    const markDirty = (inp, machineVal) => {
      const v = Number(inp.value);
      inp.classList.toggle("fw-dirty", inp.value.trim() !== "" && Number.isFinite(v) && Math.abs(v - machineVal) > 1e-6);
      inp.classList.toggle("fw-bad", inp.value.trim() === "" || !Number.isFinite(v));
    };

    const applyFilter = () => {
      if (!isGrbl) return;
      const q = body.querySelector("#fw-filter").value.trim().toLowerCase();
      body.querySelectorAll("#fw-tbody tr").forEach((tr) => {
        tr.style.display = !q || tr.dataset.key.includes(q) ? "" : "none";
      });
    };

    const renderData = (snap) => {
      if (isGrbl) {
        machineVals = snap.grbl;
        const tb = body.querySelector("#fw-tbody");
        if (!snap.grbl.length) {
          tb.innerHTML = `<tr><td colspan="5" class="sd-empty">${snap.connected ? "还没有读到参数，点「读取」从写字机读取 $$。" : "没有连接机器，无法获取参数！请先连接 Grbl 写字机（或选择 MOCK 模拟演练端口）。"}</td></tr>`;
          return;
        }
        tb.innerHTML = snap.grbl.map((p) => `
          <tr data-key="${escHtml(`$${p.id} ${p.name} ${p.unit}`.toLowerCase())}">
            <td style="text-align:center;font-variant-numeric:tabular-nums;">$${p.id}</td>
            <td><input type="text" inputmode="decimal" class="fw-g" data-id="${p.id}" value="${escHtml(fmt(p.value))}" /></td>
            <td style="padding:4px 6px;">${escHtml(p.name)}</td>
            <td style="padding:4px 6px;color:var(--muted);">${escHtml(p.unit)}</td>
            <td style="padding:4px 6px;color:var(--muted);font-size:11px;" title="${escHtml(p.description)}">${escHtml(p.description)}</td>
          </tr>`).join("");
        tb.querySelectorAll(".fw-g").forEach((inp) => {
          const mv = snap.grbl.find((p) => p.id === +inp.dataset.id).value;
          inp.oninput = () => markDirty(inp, mv);
        });
        applyFilter();
      } else {
        machineVals = snap.marlin;
        body.querySelector("#fw-marlin-hint").textContent = snap.marlinRev > 0
          ? "以下为从写字机 EEPROM 读回的值；改动后点「保存到机器」写入（M92/M203/M201 + M500）。"
          : (snap.connected ? "正在从写字机读取（M501）…以下暂为机器档案里的值。" : "没有连接机器，无法获取参数！以下为机器档案里的值，仅供参考。");
        body.querySelectorAll(".fw-m").forEach((inp) => {
          const mv = snap.marlin ? snap.marlin[+inp.dataset.g][+inp.dataset.i] : 0;
          inp.value = fmt(mv);
          inp.classList.remove("fw-dirty", "fw-bad");
          inp.oninput = () => markDirty(inp, mv);
        });
      }
    };

    const btns = {};
    const renderStatus = (snap) => {
      const busy = snap.reading || snap.writing;
      statusEl.textContent = !snap.connected
        ? "未连接写字机"
        : snap.writing ? "正在写入参数…" : snap.reading ? "正在读取参数…" : `已连接（${snap.dialect}）`;
      statusEl.classList.toggle("ok", snap.connected && !busy);
      Object.entries(btns).forEach(([k, b]) => {
        b.disabled = k === "export" ? !(isGrbl && snap.grbl.length) : k === "import" ? !isGrbl : (!snap.connected || busy);
      });
    };

    let polling = false;
    const poll = async (forceData = false) => {
      if (polling) return;
      polling = true;
      try {
        const snap = await ctx.invoke("fw_state");
        const dataSig = JSON.stringify(isGrbl ? snap.grbl : [snap.marlin, snap.marlinRev]) + snap.connected;
        if ((forceData || dataSig !== lastDataSig) && !snap.reading) {
          lastDataSig = dataSig;
          renderData(snap);
        }
        renderStatus(snap);
        // 写完自动回读，表格显示机器确认后的值
        if (wasWriting && !snap.writing && snap.connected) {
          wasWriting = false;
          await ctx.invoke("fw_action", { action: { cmd: "read" } }).catch(() => {});
          ctx.toast("参数已写入，已重新读取");
        }
      } catch (e) {
        statusEl.textContent = String(e);
      } finally {
        polling = false;
      }
    };
    const timer = setInterval(poll, 400);
    onClean(() => clearInterval(timer));

    const act = async (action) => {
      try {
        const r = await ctx.invoke("fw_action", { action });
        if (action.cmd.startsWith("write")) {
          if (r.written === 0) ctx.toast("没有改动，无需写入");
          else { wasWriting = true; ctx.toast(`正在写入 ${r.written} 行参数…`); }
        }
        renderStatus(r.state);
      } catch (e) {
        ctx.toast(String(e));
      }
    };

    const collectGrbl = () => {
      const vals = [];
      for (const inp of body.querySelectorAll(".fw-g")) {
        const v = Number(inp.value);
        if (inp.value.trim() === "" || !Number.isFinite(v)) {
          throw new Error(`$${inp.dataset.id} 的值不是数字`);
        }
        vals.push([+inp.dataset.id, v]);
      }
      return vals;
    };
    const collectMarlin = () => {
      const params = [[0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0]];
      for (const inp of body.querySelectorAll(".fw-m")) {
        const v = Number(inp.value);
        if (inp.value.trim() === "" || !Number.isFinite(v)) {
          throw new Error(`${GROUPS[+inp.dataset.g][0]} ${AXES[+inp.dataset.i]} 轴的值不是数字`);
        }
        params[+inp.dataset.g][+inp.dataset.i] = v;
      }
      return params;
    };

    if (isGrbl) {
      body.querySelector("#fw-filter").oninput = applyFilter;
      btns.import = addBtn(foot, "导入参数", "", async () => {
        const fp = await ctx.invoke("pick_open_file", { title: "导入参数", extensions: ["properties"] });
        if (!fp) return;
        try {
          const pairs = await ctx.invoke("fw_import_grbl", { path: fp });
          let hit = 0;
          for (const [id, v] of pairs) {
            const inp = body.querySelector(`.fw-g[data-id="${id}"]`);
            if (inp) { inp.value = fmt(v); inp.oninput?.(); hit++; }
          }
          ctx.toast(`导入完成：填入 ${hit} 项（共 ${pairs.length} 项），点「应用」写入机器`);
        } catch (e) {
          ctx.toast(String(e));
        }
      });
      btns.export = addBtn(foot, "导出参数", "", async () => {
        const fp = await ctx.invoke("pick_save_file", { title: "导出参数", defaultName: "export_grbl_settings.properties", extension: "properties" });
        if (!fp) return;
        try {
          const saved = await ctx.invoke("fw_export_grbl", { path: fp, values: machineVals.map((p) => [p.id, p.value]) });
          ctx.toast(`导出完成：${saved}`);
        } catch (e) {
          ctx.toast(String(e));
        }
      });
      btns.read = addBtn(foot, `${icon("refresh", 13)} 读取`, "", () => act({ cmd: "read" }));
      btns.apply = addBtn(foot, "应用", "btn-primary", () => {
        try { act({ cmd: "writeGrbl", values: collectGrbl() }); } catch (e) { ctx.toast(e.message); }
      });
    } else {
      btns.read = addBtn(foot, `${icon("refresh", 13)} 读取设置`, "", () => act({ cmd: "read" }));
      btns.reset = addBtn(foot, "恢复出厂设置", "", () => {
        if (!window.confirm("把写字机固件参数恢复为出厂值并存入 EEPROM（M502 + M500）？当前机器里的步数、速度、加速度会被覆盖。")) return;
        act({ cmd: "factoryReset" });
      });
      btns.apply = addBtn(foot, "保存到机器", "btn-primary", () => {
        try { act({ cmd: "writeMarlin", params: collectMarlin() }); } catch (e) { ctx.toast(e.message); }
      });
    }
    addBtn(foot, "关闭", "", close);

    // 标准 打开对话框就读一次（Grbl $$ / Marlin M501）
    (async () => {
      try {
        const snap = await ctx.invoke("fw_state");
        if (snap.connected && !snap.reading && !snap.writing) await act({ cmd: "read" });
        await poll(true);
      } catch (e) {
        statusEl.textContent = String(e);
      }
    })();
  }, { wide: true });
}

// ==================== 10. 完整 PageInfo 构造辅助 ====================
export function makeFullPageInfo(overrides = {}) {
  return {
    name: "默认",
    pageWidth: 210,
    pageHeight: 297,
    leftGap: 25,
    rightGap: 25,
    topGap: 25,
    bottomGap: 25,
    lineGap: 0,
    lineNum: 28,
    fontSize: 100,
    baseLine: 0,
    isDefault: false,
    fontPath: null,
    fontChance: null,
    space: 1.0,
    lineGapOffset: 0,
    contentAlign: "Center",
    alignOffsetX: 0,
    alignOffsetY: 0,
    alignOffsetXMax: 0,
    alignOffsetYMax: 0,
    rotation: 0,
    ...overrides,
  };
}

// ==================== 11. 文字页纸张新建 / 编辑弹窗 ====================
export function openWordPaperModal(ctx, basePaper, onUpdated, draftOverride = null) {
  const src = draftOverride || basePaper || makeFullPageInfo({ name: "自定义纸张", pageWidth: 210, pageHeight: 297, leftGap: 25, rightGap: 25, topGap: 25, bottomGap: 25, lineNum: 26, space: 1.0 });
  const initName = src.isDefault ? `${src.name || "纸张"}_自定义` : (src.name || "自定义纸张");
  let pickedFonts = Array.isArray(src.fontPath) && src.fontPath.length ? [...src.fontPath] : (ctx.fonts[0] ? [ctx.fonts[0]] : []);
  let pickedChances = Array.isArray(src.fontChance) && src.fontChance.length === pickedFonts.length
    ? src.fontChance.map((c) => Math.max(0, intOr(c, 20)))
    : pickedFonts.map(() => 20);

  openModal("新建 / 编辑文字页纸张规格", (body, foot, close) => {
    body.innerHTML = `
      <div class="field-grid" style="grid-template-columns:repeat(3,1fr);">
        <div class="field" style="grid-column:span 3;"><label>纸张名称</label><input id="wpm-name" type="text" value="${escHtml(initName)}" /></div>
        <div class="field"><label>纸宽 (mm)</label><input id="wpm-w" type="number" step="0.5" value="${numOr(src.pageWidth, 210)}" /></div>
        <div class="field"><label>纸高 (mm)</label><input id="wpm-h" type="number" step="0.5" value="${numOr(src.pageHeight, 297)}" /></div>
        <div class="field"><label>每页行数</label><input id="wpm-ln" type="number" min="1" max="500" value="${intOr(src.lineNum, 26)}" /></div>
        <div class="field"><label>左边距 (mm)</label><input id="wpm-lg" type="number" step="0.5" value="${numOr(src.leftGap, 25)}" /></div>
        <div class="field"><label>右边距 (mm)</label><input id="wpm-rg" type="number" step="0.5" value="${numOr(src.rightGap, 25)}" /></div>
        <div class="field"><label>上边距 (mm)</label><input id="wpm-tg" type="number" step="0.5" value="${numOr(src.topGap, 25)}" /></div>
        <div class="field"><label>下边距 (mm)</label><input id="wpm-bg" type="number" step="0.5" value="${numOr(src.bottomGap, 25)}" /></div>
      </div>
      <div class="field">
        <label>此纸张关联的手写字体组合</label>
        <div class="font-picker-summary" id="wpm-fonts"></div>
      </div>
    `;
    const fBox = body.querySelector("#wpm-fonts");
    fBox.innerHTML = `
      <div class="font-picker-tags">
        ${pickedFonts.map((fn, i) => `<span class="font-tag">${escHtml(fontDisplayName(fn))}${pickedFonts.length > 1 ? ` ×${pickedChances[i] ?? 20}` : ""}</span>`).join("")}
      </div>
      <span style="font-size:11px;color:var(--accent-text);font-weight:600;">选择 ▸</span>
    `;
    fBox.onclick = () => {
      const snapDraft = (nf, nc) => makeFullPageInfo({
        name: body.querySelector("#wpm-name").value.trim() || "自定义纸张",
        pageWidth: numOr(body.querySelector("#wpm-w").value, 210),
        pageHeight: numOr(body.querySelector("#wpm-h").value, 297),
        leftGap: numOr(body.querySelector("#wpm-lg").value, 25),
        rightGap: numOr(body.querySelector("#wpm-rg").value, 25),
        topGap: numOr(body.querySelector("#wpm-tg").value, 25),
        bottomGap: numOr(body.querySelector("#wpm-bg").value, 25),
        lineNum: Math.max(1, intOr(body.querySelector("#wpm-ln").value, 26)),
        space: numOr(src.space, 1.0),
        fontSize: 100,
        isDefault: false,
        fontPath: nf,
        fontChance: nc,
      });
      openFontCatalogModal(
        ctx,
        pickedFonts,
        pickedChances,
        (nf, nc) => openWordPaperModal(ctx, basePaper, onUpdated, snapDraft(nf, nc)),
        false,
        () => openWordPaperModal(ctx, basePaper, onUpdated, snapDraft(pickedFonts, pickedChances)),
      );
    };

    addBtn(foot, "取消", "", close);
    addBtn(foot, "保存纸张预设", "btn-primary", async () => {
      const name = body.querySelector("#wpm-name").value.trim();
      const pw = Number(body.querySelector("#wpm-w").value);
      const ph = Number(body.querySelector("#wpm-h").value);
      const lg = Number(body.querySelector("#wpm-lg").value);
      const rg = Number(body.querySelector("#wpm-rg").value);
      const tg = Number(body.querySelector("#wpm-tg").value);
      const bg = Number(body.querySelector("#wpm-bg").value);
      const ln = Number(body.querySelector("#wpm-ln").value);
      if (!name) { ctx.toast("请输入纸张名称"); return; }
      if (!Number.isFinite(pw) || pw < 20 || !Number.isFinite(ph) || ph < 20) {
        ctx.toast("纸张宽高必须为不小于 20 mm 的有效数字");
        return;
      }
      if (![lg, rg, tg, bg].every((v) => Number.isFinite(v) && v >= 0)) {
        ctx.toast("上下左右边距不能为负数或空值");
        return;
      }
      if (lg + rg >= pw || tg + bg >= ph) {
        ctx.toast("页边距之和不能大于或等于纸张尺寸");
        return;
      }
      if (!Number.isInteger(ln) || ln < 1 || ln > 500) {
        ctx.toast("每页行数须为 1 ~ 500 之间的整数");
        return;
      }
      const paper = makeFullPageInfo({
        name,
        pageWidth: pw,
        pageHeight: ph,
        leftGap: lg,
        rightGap: rg,
        topGap: tg,
        bottomGap: bg,
        lineNum: ln,
        space: numOr(src.space, 1.0),
        fontSize: 100,
        isDefault: false,
        fontPath: pickedFonts,
        fontChance: pickedChances,
      });
      // 同名纸张已存在时先问是否替换
      const exists = (ctx.wordPapers || []).some((p) => p.name === paper.name);
      if (exists && !window.confirm(`已存在此名称「${paper.name}」，是否替换？`)) return;
      try {
        const list = await ctx.invoke("word_manage_paper", { op: { op: "upsert", paper } });
        onUpdated(list, paper);
        close();
      } catch (e) {
        ctx.toast(String(e));
      }
    });
  });
}

// ==================== 12. 文字页「插入文字」弹窗 ====================
export function openWordInsertModal(ctx, activeFonts, onInsert) {
  const wf = ctx.profile?.wordFormat || { autoGp: true, gpNum: 1, firstLineAlign: "LEFT" };
  let curAlign = wf.firstLineAlign || "LEFT";

  openModal("插入文字段落（支持自动分段与首行对齐）", (body, foot, close) => {
    body.innerHTML = `
      <div class="field-grid">
        <div class="field">
          <label>首行对齐方式</label>
          <div class="seg-control" id="wi-align-seg">
            <button class="seg-btn ${curAlign === "LEFT" ? "active" : ""}" data-al="LEFT" type="button">左对齐</button>
            <button class="seg-btn ${curAlign === "CENTER" ? "active" : ""}" data-al="CENTER" type="button">居中</button>
            <button class="seg-btn ${curAlign === "RIGHT" ? "active" : ""}" data-al="RIGHT" type="button">右对齐</button>
            <button class="seg-btn ${curAlign === "TAB" ? "active" : ""}" data-al="TAB" type="button">制表缩进</button>
          </div>
        </div>
        <div class="field">
          <label>自动段落处理</label>
          <div class="field-row" style="height:31px;">
            <label style="display:inline-flex;align-items:center;gap:6px;cursor:pointer;">
              <input type="checkbox" id="wi-autogp" ${wf.autoGp !== false ? "checked" : ""}/> 自动去除段首空白并缩进
            </label>
            <input id="wi-gpnum" type="number" min="1" max="5" value="${intOr(wf.gpNum, 1)}" style="width:54px;" />
            <span style="font-size:11px;color:var(--muted);">格</span>
          </div>
        </div>
      </div>
      <div class="field">
        <div class="field-row">
          <label>待插入正文</label>
          <div style="display:flex;gap:6px;align-items:center;">
            <button class="btn btn-xs" id="wi-clear" type="button">清除</button>
            <button class="btn btn-xs" id="wi-paste" type="button">粘贴</button>
            <select id="wi-enc" style="width:88px;padding:3px 5px;font-size:11px;" title="导入 .txt 时的编码，记在「编辑内容」格式里（同 Java WordContentFormat.charset）"><option value="">自动编码</option><option value="UTF-8" ${wf.charset === "UTF-8" ? "selected" : ""}>UTF-8</option><option value="GBK" ${wf.charset === "GBK" ? "selected" : ""}>GBK</option></select>
            <button class="btn btn-xs btn-tonal" id="wi-import" type="button">${icon("folderOpen", 12)} 导入 TXT/Word</button>
          </div>
        </div>
        <textarea id="wi-text" rows="8" placeholder="在此输入或粘贴多段文字，确认后将插入当前画布光标处..."></textarea>
      </div>
    `;
    const ta = body.querySelector("#wi-text");
    const encSel = body.querySelector("#wi-enc");
    let lastImportedPath = "";
    body.querySelectorAll("#wi-align-seg .seg-btn").forEach((b) => {
      b.onclick = () => {
        curAlign = b.dataset.al;
        body.querySelectorAll("#wi-align-seg .seg-btn").forEach((x) => x.classList.toggle("active", x === b));
      };
    });
    body.querySelector("#wi-clear").onclick = () => { ta.value = ""; lastImportedPath = ""; ta.focus(); };
    body.querySelector("#wi-paste").onclick = async () => {
      try {
        const clip = await navigator.clipboard.readText();
        if (clip !== undefined && clip !== null) ta.value = clip;
      } catch {
        ctx.toast("无法读取剪贴板，请按 Ctrl+V");
      }
    };
    const reloadImported = async (fp) => {
      try {
        const txt = await ctx.invoke("import_document_text", { path: fp, encoding: encSel.value || null });
        ta.value = txt;
        ctx.toast(`已提取 ${txt.length} 个字符`);
      } catch (e) { ctx.toast(String(e)); }
    };
    body.querySelector("#wi-import").onclick = async () => {
      const fp = await ctx.invoke("pick_open_file", { title: "导入 TXT / Word 文档", extensions: ["txt", "docx", "doc"], purpose: "doc_text" });
      if (!fp) return;
      lastImportedPath = fp;
      await reloadImported(fp);
    };
    encSel.onchange = async () => {
      if (lastImportedPath && lastImportedPath.toLowerCase().endsWith(".txt")) {
        await reloadImported(lastImportedPath);
      }
    };

    addBtn(foot, "取消", "", close);
    addBtn(foot, "插入到光标处", "btn-primary", async () => {
      const textVal = ta.value;
      if (!textVal) {
        ctx.toast("请输入要插入的文字");
        return;
      }
      const fmt = {
        // 选了具体编码就记下；选「自动编码」时保留原来记的编码
        charset: encSel.value || wf.charset || "GBK",
        autoGp: body.querySelector("#wi-autogp").checked,
        gpNum: Math.min(5, Math.max(1, intOr(body.querySelector("#wi-gpnum").value, 1))),
        firstLineAlign: curAlign,
      };
      try {
        await ctx.invoke("save_word_content_format", { fmt });
        if (ctx.profile) ctx.profile.wordFormat = fmt;
        await onInsert(textVal, fmt);
        const warned = await checkAndWarnMissingChars(ctx, activeFonts, textVal);
        if (!warned) close();
      } catch (e) {
        ctx.toast(String(e));
      }
    });
  }, { wide: true });
}

// ==================== 13. 笔记页 / 格子页「编辑内容」弹窗（含自动段落、首行对齐、清除与粘贴） ====================
export function openContentEditorModal(ctx, title, initText, fmtState, activeFonts, onApply) {
  let curAlign = fmtState.firstLineAlign || "LEFT";
  const initCharset = ctx.profile?.wordFormat?.charset || fmtState.charset || "";
  openModal(title || "编辑正文内容", (body, foot, close) => {
    body.innerHTML = `
      <div class="field-grid">
        <div class="field">
          <label>首行对齐方式</label>
          <div class="seg-control" id="ce-align-seg">
            <button class="seg-btn ${curAlign === "LEFT" ? "active" : ""}" data-al="LEFT" type="button">左对齐</button>
            <button class="seg-btn ${curAlign === "CENTER" ? "active" : ""}" data-al="CENTER" type="button">居中</button>
            <button class="seg-btn ${curAlign === "RIGHT" ? "active" : ""}" data-al="RIGHT" type="button">右对齐</button>
            <button class="seg-btn ${curAlign === "TAB" ? "active" : ""}" data-al="TAB" type="button">制表缩进</button>
          </div>
        </div>
        <div class="field">
          <label>自动段落处理</label>
          <div class="field-row" style="height:31px;">
            <label style="display:inline-flex;align-items:center;gap:6px;cursor:pointer;">
              <input type="checkbox" id="ce-autogp" ${fmtState.autoGp !== false ? "checked" : ""}/> 自动段落缩进
            </label>
            <input id="ce-gpnum" type="number" min="1" max="5" value="${intOr(fmtState.gpNum, 1)}" style="width:54px;" />
            <span style="font-size:11px;color:var(--muted);">格</span>
          </div>
        </div>
      </div>
      <div class="field">
        <div class="field-row">
          <label>正文内容</label>
          <div style="display:flex;gap:6px;align-items:center;">
            <button class="btn btn-xs" id="ce-clear" type="button">清除</button>
            <button class="btn btn-xs" id="ce-paste" type="button">粘贴</button>
            <select id="ce-enc" style="width:88px;padding:3px 5px;font-size:11px;" title="切换编码后将自动重载最近导入的 .txt 文件"><option value="">自动编码</option><option value="UTF-8" ${initCharset === "UTF-8" ? "selected" : ""}>UTF-8</option><option value="GBK" ${initCharset === "GBK" ? "selected" : ""}>GBK</option></select>
            <button class="btn btn-xs btn-tonal" id="ce-import" type="button">${icon("folderOpen", 12)} 导入 TXT/Word</button>
          </div>
        </div>
        <textarea id="ce-text" rows="10">${escHtml(initText || "")}</textarea>
      </div>
    `;
    const ta = body.querySelector("#ce-text");
    const encSel = body.querySelector("#ce-enc");
    let lastImportedPath = "";
    body.querySelectorAll("#ce-align-seg .seg-btn").forEach((b) => {
      b.onclick = () => {
        curAlign = b.dataset.al;
        body.querySelectorAll("#ce-align-seg .seg-btn").forEach((x) => x.classList.toggle("active", x === b));
      };
    });
    body.querySelector("#ce-clear").onclick = () => { ta.value = ""; lastImportedPath = ""; ta.focus(); };
    body.querySelector("#ce-paste").onclick = async () => {
      try {
        const clip = await navigator.clipboard.readText();
        if (clip !== undefined && clip !== null) ta.value = clip;
      } catch {
        ctx.toast("无法读取剪贴板，请使用 Ctrl+V");
      }
    };
    const reloadImported = async (fp) => {
      try {
        const txt = await ctx.invoke("import_document_text", { path: fp, encoding: encSel.value || null });
        ta.value = txt;
        ctx.toast(`已提取 ${txt.length} 个字符`);
      } catch (e) { ctx.toast(String(e)); }
    };
    body.querySelector("#ce-import").onclick = async () => {
      const fp = await ctx.invoke("pick_open_file", { title: "导入 TXT / Word 文档", extensions: ["txt", "docx", "doc"], purpose: "doc_text" });
      if (!fp) return;
      lastImportedPath = fp;
      await reloadImported(fp);
    };
    encSel.onchange = async () => {
      if (lastImportedPath && lastImportedPath.toLowerCase().endsWith(".txt")) {
        await reloadImported(lastImportedPath);
      }
    };

    addBtn(foot, "取消", "", close);
    addBtn(foot, "确定并排版", "btn-primary", async () => {
      const nextText = ta.value;
      const fmt = {
        charset: encSel.value || ctx.profile?.wordFormat?.charset || fmtState.charset || "GBK",
        autoGp: body.querySelector("#ce-autogp").checked,
        gpNum: Math.min(5, Math.max(1, intOr(body.querySelector("#ce-gpnum").value, 1))),
        firstLineAlign: curAlign,
      };
      try {
        await ctx.invoke("save_word_content_format", { fmt });
        if (ctx.profile) ctx.profile.wordFormat = fmt;
      } catch {}
      onApply(nextText, fmt);
      const warned = await checkAndWarnMissingChars(ctx, activeFonts, nextText);
      if (!warned) close();
    });
  }, { wide: true });
}

// ==================== 14. 格子页画布右键逐行「编辑格式」弹窗 ====================
export function openGridLineModal(ctx, rowInPage, lineInfo, cols, currentOffset, onApply) {
  openModal(`编辑稿纸第 ${rowInPage + 1} 行格式`, (body, foot, close) => {
    const charCount = lineInfo?.charCount ?? 0;
    let mode = "center";
    body.innerHTML = `
      <div style="font-size:12px;color:var(--muted);margin-bottom:4px;">该行共有 <strong>${charCount}</strong> 个字（每行总格数 ${cols} 格）。</div>
      <div class="field">
        <label>本行对齐方式</label>
        <div class="seg-control" id="gl-mode-seg">
          <button class="seg-btn" data-m="left" type="button">左对齐（指定缩进）</button>
          <button class="seg-btn active" data-m="center" type="button">本行居中</button>
          <button class="seg-btn" data-m="right" type="button">右对齐（指定留空）</button>
        </div>
      </div>
      <div class="field" id="gl-indent-wrap" style="display:none;">
        <label id="gl-indent-lbl">左对齐起写缩进格数 (0 ~ ${Math.max(0, cols - 1)})</label>
        <input id="gl-indent" type="number" min="0" max="${Math.max(0, cols - 1)}" value="${Math.max(0, intOr(currentOffset, 0))}" />
      </div>
    `;
    const indWrap = body.querySelector("#gl-indent-wrap");
    const indLbl = body.querySelector("#gl-indent-lbl");
    const indIn = body.querySelector("#gl-indent");
    body.querySelectorAll("#gl-mode-seg .seg-btn").forEach((b) => {
      b.onclick = () => {
        mode = b.dataset.m;
        body.querySelectorAll("#gl-mode-seg .seg-btn").forEach((x) => x.classList.toggle("active", x === b));
        if (mode === "left") {
          indWrap.style.display = "";
          indLbl.textContent = `左对齐起写缩进格数 (0 ~ ${Math.max(0, cols - 1)})`;
          indIn.value = String(Math.max(0, intOr(currentOffset, 0)));
        } else if (mode === "right") {
          indWrap.style.display = "";
          indLbl.textContent = `右对齐右侧留空格数 (0 ~ ${Math.max(0, cols - 1)})`;
          indIn.value = String(Math.max(0, cols - charCount - intOr(currentOffset, 0)));
        } else {
          indWrap.style.display = "none";
        }
      };
    });
    addBtn(foot, "取消", "", close);
    addBtn(foot, "应用行格式", "btn-primary", () => {
      const indent = Math.max(0, Math.min(cols - 1, intOr(indIn.value, 0)));
      let nextOffset = 0;
      if (mode === "center") {
        nextOffset = Math.max(0, Math.floor((cols - charCount) / 2));
      } else if (mode === "right") {
        nextOffset = Math.max(0, cols - charCount - indent);
      } else {
        nextOffset = indent;
      }
      onApply(nextOffset);
      close();
    });
  });
}

// ==================== 15. 「文件 → 导出……」多页/多份重随机导出弹窗 ====================
export function openExportModal(ctx, pageState) {
  const activePage = Math.max(0, intOr(pageState.activePage, 0));
  const pageCount = Math.max(1, intOr(pageState.pageCount, 1));
  const initDir = ctx.profile?.exportSet?.savePath || "";

  openModal("导出刀路或图片（支持页码范围与多份重随机手写）", (body, foot, close, onClean) => {
    let pollTimer = null;
    onClean(() => clearInterval(pollTimer));

    body.innerHTML = `
      <div class="field-grid">
        <div class="field"><label>导出文件格式</label>
          <select id="exm-fmt">
            <option value="gcode">G-code 机器书写刀路 (.gcode)</option>
            <option value="jpg">白底手写预览图片 (.jpg)</option>
          </select>
        </div>
        <div class="field"><label>导出份数 (1 ~ 100，多份每份重新随机字迹)</label>
          <input id="exm-copies" type="number" min="1" max="100" value="1" />
        </div>
      </div>
      <div class="field-grid">
        <div class="field"><label>页码选择（当前共 ${pageCount} 页）</label>
          <select id="exm-pmode">
            <option value="current" selected>仅当前页（第 ${activePage + 1} 页）</option>
            <option value="all">全部页面（1 ~ ${pageCount}）</option>
            <option value="custom">自定义页码范围</option>
          </select>
        </div>
        <div class="field"><label>自定义范围（如 1~5、8、11-13）</label>
          <input id="exm-range" type="text" placeholder="例如：1~5、8" disabled />
        </div>
      </div>
      <div class="field-grid" style="grid-template-columns:1fr 2fr;">
        <div class="field"><label>文件名（不含扩展名）</label>
          <input id="exm-name" type="text" value="未命名" />
        </div>
        <div class="field"><label>保存文件夹路径</label>
          <div class="field-row">
            <input id="exm-dir" type="text" value="${escHtml(initDir)}" placeholder="点击右侧浏览选择导出目录..." />
            <button class="btn btn-sm" id="exm-pick-dir" type="button">浏览…</button>
          </div>
        </div>
      </div>
      <div class="card" style="padding:9px 11px;">
        <div style="font-size:11.5px;color:var(--muted);margin-bottom:6px;" id="exm-status">多页或多份导出时，将自动按 <code>&lt;文件名&gt;&lt;份号&gt;/&lt;文件名&gt;&lt;页码&gt;</code> 建立子目录归档。</div>
        <div class="progress-track"><div class="progress-fill" id="exm-bar"></div></div>
      </div>
    `;

    const pmodeEl = body.querySelector("#exm-pmode");
    const rangeEl = body.querySelector("#exm-range");
    pmodeEl.onchange = () => { rangeEl.disabled = pmodeEl.value !== "custom"; };
    body.querySelector("#exm-pick-dir").onclick = async () => {
      const dir = await ctx.invoke("pick_directory", { title: "选择导出保存目录" });
      if (dir) body.querySelector("#exm-dir").value = dir;
    };

    const statusEl = body.querySelector("#exm-status");
    const barEl = body.querySelector("#exm-bar");
    const cancelBtn = addBtn(foot, "取消导出", "", async () => {
      await ctx.invoke("cancel_export").catch(() => {});
    });
    cancelBtn.disabled = true;
    addBtn(foot, "关闭", "", close);
    const startBtn = addBtn(foot, "开始导出", "btn-primary", async () => {
      const saveDir = body.querySelector("#exm-dir").value.trim();
      const fileName = body.querySelector("#exm-name").value.trim();
      if (!saveDir) { ctx.toast("请先选择保存目录"); return; }
      if (!fileName) { ctx.toast("请输入保存文件名"); return; }
      // 校验保存位置为绝对路径且份数在有效范围内
      if (!/^([a-zA-Z]:[\\/]|[\\/]{2}|\/)/.test(saveDir)) { ctx.toast("保存位置要填完整绝对路径，或点「选择」挑目录"); return; }
      const copiesRaw = Number(body.querySelector("#exm-copies").value);
      if (!Number.isInteger(copiesRaw) || copiesRaw < 1 || copiesRaw > 100) { ctx.toast("请输入合理的份数，过大或者过小（1–100）"); return; }
      startBtn.disabled = true;
      cancelBtn.disabled = false;
      barEl.style.width = "5%";
      statusEl.textContent = "正在生成并写出文件…";

      pollTimer = setInterval(async () => {
        try {
          const pg = await ctx.invoke("get_export_progress");
          const pct = pg.total > 0 ? Math.round((pg.done / pg.total) * 100) : 0;
          barEl.style.width = `${pct}%`;
          if (pg.statusText) statusEl.textContent = pg.statusText;
        } catch {}
      }, 150);

      try {
        const res = await ctx.invoke("export_document", {
          req: {
            format: body.querySelector("#exm-fmt").value,
            pageMode: pmodeEl.value,
            rangeSpec: rangeEl.value.trim(),
            activePage,
            saveDir,
            fileName,
            copies: copiesRaw,
          },
        });
        clearInterval(pollTimer);
        if (ctx.profile?.exportSet) ctx.profile.exportSet.savePath = saveDir;
        barEl.style.width = "100%";
        statusEl.textContent = res.statusText;
        ctx.toast(res.statusText);
      } catch (e) {
        clearInterval(pollTimer);
        statusEl.textContent = String(e);
        ctx.toast(String(e));
      } finally {
        startBtn.disabled = false;
        cancelBtn.disabled = true;
      }
    });
  }, { wide: true });
}

// ==================== 16. 独立黑底「实时路径查看器」弹窗 ====================
export function openPathViewerModal(ctx, getLiveState) {
  openModal("实时路径查看器（机器刀路与实时进度监控）", (body, foot, close, onClean) => {
    body.innerHTML = `
      <div class="field-row">
        <div class="path-viewer-legend">
          <span><i class="pv-dot" style="background:#555555;"></i>空移 (G0)</span>
          <span><i class="pv-dot" style="background:#ffffff;"></i>直线书写 (G1)</span>
          <span><i class="pv-dot" style="background:#00ffff;"></i>圆弧插补 (G2/G3)</span>
          <span><i class="pv-dot" style="background:#21ff00;"></i>已应答完成</span>
        </div>
        <div style="display:flex;gap:6px;align-items:center;">
          <span id="pv-stat" style="font-family:var(--mono);font-size:11.5px;color:var(--muted);"></span>
          <button class="btn btn-xs" id="pv-refresh" type="button">刷新预览</button>
          <button class="btn btn-xs" id="pv-fit" type="button">居中适应</button>
        </div>
      </div>
      <div class="path-viewer-stage">
        <canvas id="pv-canvas"></canvas>
      </div>
    `;

    const cvs = body.querySelector("#pv-canvas");
    const statEl = body.querySelector("#pv-stat");
    let zoom = 1.0;
    let panX = 30;
    let panY = 20;
    let fittedOnce = false;
    let drag = null;
    let traceData = { pageWidthMm: 210, pageHeightMm: 297, maxXMm: 0, maxYMm: 0, nodeCount: 0, isPreview: false, segs: [], ackedLine: 0 };

    const fit = () => {
      const rect = cvs.parentElement.getBoundingClientRect();
      const pw = Math.max(10, traceData.pageWidthMm || 210);
      const ph = Math.max(10, traceData.pageHeightMm || 297);
      zoom = Math.min((rect.width - 48) / pw, (rect.height - 40) / ph);
      panX = (rect.width - pw * zoom) * 0.5;
      panY = (rect.height - ph * zoom) * 0.5;
    };

    const draw = () => {
      const rect = cvs.parentElement.getBoundingClientRect();
      const dpr = window.devicePixelRatio || 1;
      if (cvs.width !== Math.round(rect.width * dpr) || cvs.height !== Math.round(rect.height * dpr)) {
        cvs.width = Math.round(rect.width * dpr);
        cvs.height = Math.round(rect.height * dpr);
      }
      if (!fittedOnce && rect.width > 50) {
        fittedOnce = true;
        fit();
      }
      const c = cvs.getContext("2d");
      c.save();
      c.scale(dpr, dpr);
      c.fillStyle = "#000000";
      c.fillRect(0, 0, rect.width, rect.height);

      // 纸张暗框
      c.strokeStyle = "#1f2937";
      c.lineWidth = 1;
      c.strokeRect(panX, panY, (traceData.pageWidthMm || 210) * zoom, (traceData.pageHeightMm || 297) * zoom);

      const segs = traceData.segs || [];
      const ack = traceData.ackedLine || 0;
      const maxX = Number(traceData.maxXMm || 0).toFixed(1);
      const maxY = Number(traceData.maxYMm || 0).toFixed(1);
      const nodes = intOr(traceData.nodeCount, segs.length);
      if (segs.length) {
        const prefix = traceData.isPreview ? "离线预览" : `已确认行 ${ack}`;
        statEl.textContent = `${prefix} · 最大X：${maxX}mm · 最大Y：${maxY}mm · 节点：${nodes}`;
      } else {
        statEl.textContent = "等待开始书写任务（或点击「刷新预览」载入当前页刀路）";
      }

      // G0 空移 (#323232)
      c.strokeStyle = "#323232";
      c.lineWidth = 0.9;
      c.beginPath();
      for (const s of segs) {
        if (!s.isTravel) continue;
        c.moveTo(panX + s.x0 * zoom, panY + s.y0 * zoom);
        c.lineTo(panX + s.x1 * zoom, panY + s.y1 * zoom);
      }
      c.stroke();

      // 未完成 G1 (#ffffff)
      c.strokeStyle = "#ffffff";
      c.lineWidth = 1.25;
      c.beginPath();
      for (const s of segs) {
        if (s.isTravel || s.isArc || s.lineNo <= ack) continue;
        c.moveTo(panX + s.x0 * zoom, panY + s.y0 * zoom);
        c.lineTo(panX + s.x1 * zoom, panY + s.y1 * zoom);
      }
      c.stroke();

      // 未完成 G2/G3 圆弧 (#00ffff)
      c.strokeStyle = "#00ffff";
      c.lineWidth = 1.35;
      c.beginPath();
      for (const s of segs) {
        if (s.isTravel || !s.isArc || s.lineNo <= ack) continue;
        c.moveTo(panX + s.x0 * zoom, panY + s.y0 * zoom);
        c.lineTo(panX + s.x1 * zoom, panY + s.y1 * zoom);
      }
      c.stroke();

      // 已完成书写轨迹 (#21ff00)
      c.strokeStyle = "#21ff00";
      c.lineWidth = 1.5;
      c.beginPath();
      for (const s of segs) {
        if (s.isTravel || s.lineNo > ack) continue;
        c.moveTo(panX + s.x0 * zoom, panY + s.y0 * zoom);
        c.lineTo(panX + s.x1 * zoom, panY + s.y1 * zoom);
      }
      c.stroke();
      c.restore();
    };

    cvs.onwheel = (e) => {
      e.preventDefault();
      const r = cvs.getBoundingClientRect();
      const sx = e.clientX - r.left;
      const sy = e.clientY - r.top;
      const mx = (sx - panX) / zoom;
      const my = (sy - panY) / zoom;
      zoom = Math.min(40, Math.max(0.2, zoom * Math.exp(-e.deltaY * 0.0018)));
      panX = sx - mx * zoom;
      panY = sy - my * zoom;
      draw();
    };
    cvs.onmousedown = (e) => { drag = { x: e.clientX, y: e.clientY, px: panX, py: panY }; };
    const onMove = (e) => {
      if (!drag) return;
      panX = drag.px + (e.clientX - drag.x);
      panY = drag.py + (e.clientY - drag.y);
      draw();
    };
    const onUp = () => { drag = null; };
    window.addEventListener("mousemove", onMove);
    window.addEventListener("mouseup", onUp);
    onClean(() => {
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("mouseup", onUp);
    });

    body.querySelector("#pv-fit").onclick = () => { fit(); draw(); };
    const fetchTrace = async (forceFit = false) => {
      try {
        const live = getLiveState ? getLiveState() : null;
        if (live && live.segs && live.segs.length) {
          traceData = live;
        } else {
          const previewPage = typeof ctx.getActivePage === "function" ? ctx.getActivePage() : 0;
          const tr = await ctx.invoke("get_active_stream_trace", { previewPage });
          traceData = { ...tr, ackedLine: live?.ackedLine || 0 };
        }
        if (forceFit) fit();
        draw();
      } catch {}
    };
    body.querySelector("#pv-refresh").onclick = () => fetchTrace(true);
    fetchTrace(false);
    const timer = setInterval(() => fetchTrace(false), 350);
    onClean(() => clearInterval(timer));

    addBtn(foot, "关闭", "btn-primary", close);
  }, { wide: true });
}

// ==================== 17. 步进/伺服参数计算工具 ====================
export function openStepperCalcModal(ctx) {
  openModal("步进 / 伺服参数计算工具（同步带 / 丝杆螺杆）", (body, foot, close) => {
    let mode = "belt";
    let driveKind = "stepper";
    body.innerHTML = `
      <div class="field-grid">
        <div class="field">
          <label>传动机构</label>
          <div class="seg-control" id="sc-tabs">
            <button class="seg-btn active" data-m="belt" type="button">同步带（皮带轮）</button>
            <button class="seg-btn" data-m="screw" type="button">丝杆（螺杆）</button>
          </div>
        </div>
        <div class="field">
          <label>电机驱动类型</label>
          <div class="seg-control" id="sc-drive-tabs">
            <button class="seg-btn active" data-d="stepper" type="button">驱动类型 1：步进电机</button>
            <button class="seg-btn" data-d="servo" type="button">驱动类型 2：伺服电机</button>
          </div>
        </div>
      </div>
      <div class="field-grid" id="sc-stepper-fields">
        <div class="field">
          <label>步进电机步距角 (°，可手填)</label>
          <input id="sc-angle" type="number" step="0.01" min="0.01" list="sc-angle-list" value="1.8" />
          <datalist id="sc-angle-list">
            <option value="1.8"></option>
            <option value="0.9"></option>
            <option value="0.72"></option>
            <option value="7.5"></option>
          </datalist>
        </div>
        <div class="field">
          <label>驱动器细分倍数 (1 ~ 256，可手填)</label>
          <input id="sc-micro" type="number" step="1" min="1" list="sc-micro-list" value="16" />
          <datalist id="sc-micro-list">
            <option value="1"></option>
            <option value="2"></option>
            <option value="4"></option>
            <option value="8"></option>
            <option value="16"></option>
            <option value="32"></option>
            <option value="64"></option>
            <option value="128"></option>
            <option value="256"></option>
          </datalist>
        </div>
      </div>
      <div class="field-grid" id="sc-servo-fields" style="display:none;grid-template-columns:repeat(3,1fr);">
        <div class="field">
          <label>编码器脉冲数/圈 (可手填)</label>
          <input id="sc-servo-ppr" type="number" step="100" min="1" list="sc-ppr-list" value="10000" />
          <datalist id="sc-ppr-list">
            <option value="7200"></option>
            <option value="10000"></option>
          </datalist>
        </div>
        <div class="field"><label>电子齿轮分子</label><input id="sc-gear-num" type="number" step="1" min="1" value="1" /></div>
        <div class="field"><label>电子齿轮分母</label><input id="sc-gear-den" type="number" step="1" min="1" value="1" /></div>
      </div>
      <div class="field-grid" id="sc-belt-fields">
        <div class="field"><label>皮带齿距 (mm，常见 GT2=2.0)</label><input id="sc-bpitch" type="number" step="0.1" value="2.0" /></div>
        <div class="field"><label>同步轮齿数 (常见 20 齿 / 16 齿)</label><input id="sc-bteeth" type="number" min="1" value="20" /></div>
      </div>
      <div class="field-grid" id="sc-screw-fields" style="display:none;">
        <div class="field"><label>丝杆导程 / 螺距 (mm/圈，常见 T8=8.0)</label><input id="sc-spitch" type="number" step="0.5" value="8.0" /></div>
        <div class="field"><label>减速传动比（电机轮齿数 ÷ 丝杆轮齿数）</label><input id="sc-sratio" type="number" step="0.1" value="1.0" /></div>
      </div>
      <div class="stat-grid">
        <div class="stat-box">
          <div class="k">每毫米步数 (Grbl $100/$101 · Marlin M92 · EBB)</div>
          <div class="v" id="sc-res-spmm" style="font-size:18px;color:var(--accent-text);">80.000 步/mm</div>
        </div>
        <div class="stat-box">
          <div class="k">单步脉冲位移分辨率</div>
          <div class="v" id="sc-res-mmps" style="font-size:18px;">0.01250 mm/步</div>
        </div>
      </div>
    `;
    let curStepsPerMm = 80;
    const calc = () => {
      let revSteps;
      if (driveKind === "servo") {
        const ppr = Math.max(1, numOr(body.querySelector("#sc-servo-ppr").value, 10000));
        const gNum = Math.max(0.0001, numOr(body.querySelector("#sc-gear-num").value, 1));
        const gDen = Math.max(0.0001, numOr(body.querySelector("#sc-gear-den").value, 1));
        revSteps = ppr / (gNum / gDen);
      } else {
        const angle = Math.max(0.01, numOr(body.querySelector("#sc-angle").value, 1.8));
        const micro = Math.max(1, numOr(body.querySelector("#sc-micro").value, 16));
        revSteps = (360 / angle) * micro;
      }
      if (mode === "belt") {
        const mmPerRev = Math.max(0.01, numOr(body.querySelector("#sc-bpitch").value, 2) * numOr(body.querySelector("#sc-bteeth").value, 20));
        curStepsPerMm = revSteps / mmPerRev;
      } else {
        const lead = Math.max(0.01, numOr(body.querySelector("#sc-spitch").value, 8));
        const ratio = Math.max(0.01, numOr(body.querySelector("#sc-sratio").value, 1));
        curStepsPerMm = (revSteps * ratio) / lead;
      }
      body.querySelector("#sc-res-spmm").textContent = `${curStepsPerMm.toFixed(3)} 步/mm`;
      body.querySelector("#sc-res-mmps").textContent = `${(1 / curStepsPerMm).toFixed(5)} mm/步`;
    };
    body.querySelectorAll("#sc-tabs .seg-btn").forEach((b) => {
      b.onclick = () => {
        mode = b.dataset.m;
        body.querySelectorAll("#sc-tabs .seg-btn").forEach((x) => x.classList.toggle("active", x === b));
        body.querySelector("#sc-belt-fields").style.display = mode === "belt" ? "" : "none";
        body.querySelector("#sc-screw-fields").style.display = mode === "screw" ? "" : "none";
        calc();
      };
    });
    body.querySelectorAll("#sc-drive-tabs .seg-btn").forEach((b) => {
      b.onclick = () => {
        driveKind = b.dataset.d;
        body.querySelectorAll("#sc-drive-tabs .seg-btn").forEach((x) => x.classList.toggle("active", x === b));
        body.querySelector("#sc-stepper-fields").style.display = driveKind === "stepper" ? "" : "none";
        body.querySelector("#sc-servo-fields").style.display = driveKind === "servo" ? "" : "none";
        calc();
      };
    });
    body.querySelectorAll("select, input").forEach((el) => { el.oninput = calc; el.onchange = calc; });
    calc();

    addBtn(foot, "复制步数/毫米", "btn-tonal", async () => {
      try {
        await navigator.clipboard.writeText(curStepsPerMm.toFixed(3));
        ctx?.toast?.(`已复制 ${curStepsPerMm.toFixed(3)}`);
      } catch {}
    });
    addBtn(foot, "关闭", "btn-primary", close);
  });
}

// ==================== 18. 三合一字体格式转换工具 (`shptool` / `gfonttool` / `oldtool`) ====================
export function openFontConvertModal(ctx, initialTool = "shptool") {
  let curTool = ["shptool", "gfonttool", "oldtool"].includes(initialTool) ? initialTool : "shptool";
  openModal("字体格式转换工具（AutoCAD SHP 互转 & 旧版字体升级）", (body, foot, close) => {
    body.innerHTML = `
      <div class="seg-control" id="ft-tabs">
        <button class="seg-btn ${curTool === "shptool" ? "active" : ""}" data-t="shptool" type="button">SHP 转 GFont (shptool)</button>
        <button class="seg-btn ${curTool === "gfonttool" ? "active" : ""}" data-t="gfonttool" type="button">GFont 转 SHP (gfonttool)</button>
        <button class="seg-btn ${curTool === "oldtool" ? "active" : ""}" data-t="oldtool" type="button">旧版 v0 字体升级 (oldtool)</button>
      </div>
      <div id="ft-pane" style="display:flex;flex-direction:column;gap:10px;padding-top:4px;"></div>
    `;
    const pane = body.querySelector("#ft-pane");
    const renderPane = () => {
      body.querySelectorAll("#ft-tabs .seg-btn").forEach((b) => b.classList.toggle("active", b.dataset.t === curTool));
      if (curTool === "shptool") {
        pane.innerHTML = `
          <div class="field">
            <label>选择 AutoCAD 形文件 (.shp，支持普通形文件与 BIGFONT 大字体)</label>
            <div class="field-row">
              <input id="ft-shp-in" type="text" placeholder="请选择 .shp 源文件..." />
              <button class="btn btn-sm" id="ft-shp-pick" type="button">选择 SHP</button>
            </div>
          </div>
          <div class="status-note" id="ft-shp-meta">选择 .shp 文件后将自动解析字体头与字符块数量。</div>
          <div class="field-grid" style="grid-template-columns:repeat(3,1fr);">
            <div class="field"><label>生成字体名称</label><input id="ft-shp-name" type="text" placeholder="如：工程仿宋" /></div>
            <div class="field"><label>作者标识</label><input id="ft-shp-author" type="text" value="CAD" /></div>
            <div class="field">
              <label>基线位置 (0 ~ 100，默认 30)</label>
              <div class="field-row">
                <input id="ft-shp-base" type="number" min="0" max="100" value="30" />
                <button class="btn btn-xs" id="ft-shp-base-def" type="button">默认</button>
              </div>
            </div>
          </div>
          <div class="field"><label>字体简介</label><input id="ft-shp-desc" type="text" value="由 AutoCAD SHP 转换生成" /></div>
          <div class="field-row" style="justify-content:flex-end;">
            <button class="btn btn-primary" id="ft-shp-run" type="button">转换为 .gfont</button>
          </div>
        `;
        pane.querySelector("#ft-shp-base-def").onclick = () => { pane.querySelector("#ft-shp-base").value = "30"; };
        pane.querySelector("#ft-shp-pick").onclick = async () => {
          const fp = await ctx.invoke("pick_open_file", { title: "选择 AutoCAD .shp 字体文件", extensions: ["shp"], purpose: "font_shp" });
          if (!fp) return;
          pane.querySelector("#ft-shp-in").value = fp;
          try {
            const meta = await ctx.invoke("font_tool_inspect_shp", { path: fp });
            pane.querySelector("#ft-shp-name").value = meta.defaultName || fp.split(/[\\/]/).pop().replace(/\.shp$/i, "");
            pane.querySelector("#ft-shp-author").value = meta.defaultAuthor || "CAD";
            pane.querySelector("#ft-shp-meta").textContent = `识别成功：${meta.isBigfont ? "BIGFONT 中文大字体" : "标准 ASCII/Unicode 形文件"} · 共 ${meta.blockCount} 个定义块（度量 ${meta.widthMetric}×${meta.heightMetric}）`;
          } catch (e) {
            pane.querySelector("#ft-shp-meta").textContent = String(e);
          }
        };
        pane.querySelector("#ft-shp-run").onclick = async () => {
          const shpPath = pane.querySelector("#ft-shp-in").value.trim();
          if (!shpPath) { ctx.toast("请先选择 .shp 文件"); return; }
          const outFp = await ctx.invoke("pick_save_file", {
            title: "保存转换后的 .gfont 字体",
            defaultName: `${pane.querySelector("#ft-shp-name").value.trim() || "cad_font"}.gfont`,
            extension: "gfont",
            purpose: "font_gfont",
          });
          if (!outFp) return;
          try {
            const res = await ctx.invoke("font_tool_shp_to_gfont", {
              req: {
                shpPath,
                outputPath: outFp,
                fontName: pane.querySelector("#ft-shp-name").value.trim(),
                author: pane.querySelector("#ft-shp-author").value.trim(),
                description: pane.querySelector("#ft-shp-desc").value.trim(),
                baselineSlider: Math.min(100, Math.max(0, intOr(pane.querySelector("#ft-shp-base").value, 30))),
              },
            });
            const missNote = res.missingCount > 0 ? `（缺失 ${res.missingCount} 个常用字，已写出 缺失的字.txt）` : "";
            ctx.toast(`转换完成：共导出 ${res.glyphCount} 个字形${missNote} → ${res.outputPath}`);
          } catch (e) { ctx.toast(String(e)); }
        };
      } else if (curTool === "gfonttool") {
        pane.innerHTML = `
          <div class="field">
            <label>选择源手写字库 (.gfont)</label>
            <div class="field-row">
              <input id="ft-gf-in" type="text" placeholder="请选择 .gfont 文件..." />
              <button class="btn btn-sm" id="ft-gf-pick" type="button">选择 GFont</button>
            </div>
          </div>
          <div class="field-grid">
            <div class="field"><label>目标 CAD 字模高度 (10 ~ 250，默认 96)</label><input id="ft-gf-size" type="number" min="10" max="250" value="96" /></div>
            <div class="field">
              <label>基线位置 (0 ~ 100，默认 30)</label>
              <div class="field-row">
                <input id="ft-gf-base" type="number" min="0" max="100" value="30" />
                <button class="btn btn-xs" id="ft-gf-base-def" type="button">默认</button>
              </div>
            </div>
          </div>
          <div class="field-row" style="justify-content:flex-end;">
            <button class="btn btn-primary" id="ft-gf-run" type="button">导出为 AutoCAD BIGFONT (.shp)</button>
          </div>
        `;
        pane.querySelector("#ft-gf-base-def").onclick = () => { pane.querySelector("#ft-gf-base").value = "30"; };
        pane.querySelector("#ft-gf-pick").onclick = async () => {
          const fp = await ctx.invoke("pick_open_file", { title: "选择 .gfont 字体", extensions: ["gfont"], purpose: "font_gfont" });
          if (fp) pane.querySelector("#ft-gf-in").value = fp;
        };
        pane.querySelector("#ft-gf-run").onclick = async () => {
          const gfontPath = pane.querySelector("#ft-gf-in").value.trim();
          if (!gfontPath) { ctx.toast("请先选择 .gfont 文件"); return; }
          const outFp = await ctx.invoke("pick_save_file", {
            title: "保存 AutoCAD .shp 形文件",
            defaultName: gfontPath.split(/[\\/]/).pop().replace(/\.gfont$/i, ".shp"),
            extension: "shp",
            purpose: "font_shp",
          });
          if (!outFp) return;
          try {
            const res = await ctx.invoke("font_tool_gfont_to_shp", {
              req: {
                gfontPath,
                outputPath: outFp,
                targetSize: intOr(pane.querySelector("#ft-gf-size").value, 96),
                baselineSlider: Math.min(100, Math.max(0, intOr(pane.querySelector("#ft-gf-base").value, 30))),
              },
            });
            const skipNote = res.skippedCount > 0 ? `（跳过 ${res.skippedCount} 个非 GBK 字符）` : "";
            ctx.toast(`导出成功：共写出 ${res.exportedCount} 个字符${skipNote} → ${res.outputPath}`);
          } catch (e) { ctx.toast(String(e)); }
        };
      } else {
        pane.innerHTML = `
          <div class="status-note">提示：Rust 版内核已支持直接透明读取旧版 v0 明文字库，您也可以在此将旧版字库升级保存为现代标准 <code>.gfont</code>（默认无加密 v4，配置运行时密钥后输出加密 v5）。</div>
          <div class="field">
            <label>选择旧版 v0 字体文件</label>
            <div class="field-row">
              <input id="ft-old-in" type="text" placeholder="选择旧版字体文件..." />
              <button class="btn btn-sm" id="ft-old-pick" type="button">浏览…</button>
            </div>
          </div>
          <div class="field-row" style="justify-content:flex-end;">
            <button class="btn btn-primary" id="ft-old-run" type="button">升级另存为 .gfont</button>
          </div>
        `;
        pane.querySelector("#ft-old-pick").onclick = async () => {
          const fp = await ctx.invoke("pick_open_file", { title: "选择旧版字体文件", extensions: ["gfont"] });
          if (fp) pane.querySelector("#ft-old-in").value = fp;
        };
        pane.querySelector("#ft-old-run").onclick = async () => {
          const inputPath = pane.querySelector("#ft-old-in").value.trim();
          if (!inputPath) { ctx.toast("请先选择旧版字体文件"); return; }
          const outFp = await ctx.invoke("pick_save_file", {
            title: "保存升级后的 .gfont 字体",
            defaultName: inputPath.split(/[\\/]/).pop().replace(/\.gfont$/i, "_upgraded.gfont"),
            extension: "gfont",
          });
          if (!outFp) return;
          try {
            const saved = await ctx.invoke("font_tool_upgrade_old", { inputPath, outputPath: outFp });
            ctx.toast(`旧版字体升级完成：${saved}`);
          } catch (e) { ctx.toast(String(e)); }
        };
      }
    };
    body.querySelectorAll("#ft-tabs .seg-btn").forEach((b) => {
      b.onclick = () => { curTool = b.dataset.t; renderPane(); };
    });
    renderPane();

    addBtn(foot, "关闭", "", close);
  }, { wide: true });
}
