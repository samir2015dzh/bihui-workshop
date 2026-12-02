import { WorkshopCanvas } from "./canvas.js";
import { icon } from "./icons.js";
import {
  checkAndWarnMissingChars,
  ensureFontCatalog,
  escHtml,
  fontDisplayName,
  intOr,
  makeFullPageInfo,
  numOr,
  openContentEditorModal,
  openExportModal,
  openFlowModal,
  openFontCatalogModal,
  openFontConvertModal,
  openFormulaModal,
  openFwParamsModal,
  openGridLineModal,
  openMachineModal,
  openStartupMachinePicker,
  openModal,
  openPathViewerModal,
  openPdfModal,
  openSdModal,
  openSettingsModal,
  openSheetCellModal,
  openSheetModal,
  openShortcutsModal,
  openStepperCalcModal,
  openTextModal,
  openVectorModal,
  openWordInsertModal,
  openWordPaperModal,
  runBatchExportForSheet,
} from "./modals.js";

const invoke = (cmd, args = {}) => window.__TAURI__.core.invoke(cmd, args);

// 未捕获的前端异常写进错误日志 logs\error-yyyy-MM-dd.log（发布版没有开发者工具可看）
const reportFrontendError = (msg) => {
  try { invoke("log_frontend_error", { message: String(msg) }).catch(() => {}); } catch {}
};
window.addEventListener("error", (e) => {
  reportFrontendError(`${e.message || "未知错误"} @ ${e.filename || "?"}:${e.lineno || 0}:${e.colno || 0}\n${e.error?.stack || ""}`);
});
window.addEventListener("unhandledrejection", (e) => {
  const r = e.reason;
  reportFrontendError(`未处理的 Promise 拒绝：${r?.stack || r?.message || String(r)}`);
});

const GROUPS = ["排版", "图像", "矢量"];

const MODES = [
  { id: 0, key: "note", short: "笔记", title: "笔记多页排版", desc: "按行距与边距自动折行切页", group: 0, ico: "modeNote" },
  { id: 1, key: "word", short: "文字", title: "文字富段落排版", desc: "支持段落缩进、对齐与 .word 文档", group: 0, ico: "modeWord" },
  { id: 2, key: "excel", short: "画布", title: "自由混排画布", desc: "多元素混排、磁吸对齐与套打填表", group: 0, ico: "modeExcel" },
  { id: 3, key: "grid", short: "方格", title: "稿纸方格排版", desc: "原稿纸对格书写与标点避头尾", group: 0, ico: "modeGrid" },
  { id: 4, key: "squiggle", short: "波浪", title: "波浪线灰度画", desc: "按明暗调制正弦振幅一笔成画", group: 1, ico: "modeSquiggle" },
  { id: 5, key: "thinning", short: "单线", title: "中心线骨架细化", desc: "提取线稿单笔中心骨架路径", group: 1, ico: "modeThinning" },
  { id: 6, key: "edge", short: "轮廓", title: "边缘轮廓描边", desc: "提取明暗边界生成闭合轮廓线", group: 1, ico: "modeEdge" },
  { id: 7, key: "lines", short: "扫描", title: "实心平行线填充", desc: "横向或竖向蛇形扫描填充暗部", group: 1, ico: "modeLines" },
  { id: 8, key: "dot", short: "点阵", title: "灰度抖动点阵", desc: "拜耳 / 误差扩散 / 随机点阵雕刻", group: 1, ico: "modeDot" },
  { id: 9, key: "sketch", short: "素描", title: "四向交叉素描", desc: "0° / 45° / 90° / 135° 多层排线素描", group: 1, ico: "modeSketch" },
  { id: 10, key: "svg", short: "SVG", title: "SVG 矢量图纸", desc: "解析矢量曲线与文字转轮廓", group: 2, ico: "modeSvg" },
  { id: 11, key: "dxf", short: "CAD", title: "CAD 工程图 (.dxf)", desc: "自动识别单位并展开块与样条曲线", group: 2, ico: "modeDxf" },
];

const KIND_LABELS = {
  text: "文字",
  sheet: "表格",
  formula: "公式",
  vector: "图形",
  flow: "流程",
};

function apiTabToFrontendMode(apiIdx) {
  if (apiIdx === 8) return 10;
  if (apiIdx === 9) return 11;
  if (apiIdx === 10) return 8;
  if (apiIdx === 11) return 9;
  return Math.max(0, Math.min(11, apiIdx));
}

const state = {
  activeMode: 2,
  fonts: [],
  derivedChars: [],
  machines: [],
  profile: null,
  wordPapers: [],
  wordSelectedPaper: "",
  excelSnap: null,
  currentTemplatePath: "",
  clipboardElement: null,
  activePage: 0,
  pageCount: 1,
  mediaInfo: null,
  svgPath: "",
  dxfPath: "",
  extGcodeName: "",
  // 底栏「旋转90°/180°」累计的输出角度：笔记 0、文字 1、格子 3、SVG 10、CAD 11（表格页存在快照里，图像页签直接旋转源图）
  outAngles: {},
  lastApiRevision: 0,
  lastAutosavedRevision: 0,
  renderedInspectorId: undefined,
  grblLockedBachin: false,
  autoShutdownAfterWrite: false,
  paperChangePromptOpen: false,
  queueCheckedIds: new Set(),
  lastQueueSig: "",
  liveStreamTrace: { runId: 0, pageWidthMm: 210, pageHeightMm: 297, segs: [], ackedLine: 0 },
  noteSelectedTpl: "默认",
  gridSelectedTpl: "默认",
  lastGridLineInfos: [],

  wordUi: {
    initialized: false,
    cursor: 0,
    selStart: 0,
    selEnd: 0,
    pageGeom: null,
    selStyle: null,
    plainText: "",
    currentDocPath: "",
  },

  noteParams: {
    pageWidthMm: 210, pageHeightMm: 297, leftGapMm: 31.8, rightGapMm: 31.8, topGapMm: 25.4, bottomGapMm: 25.4,
    lineNum: 30, fontSizePct: 95, spaceMm: 1.0, autoGp: true, gpNum: 1, firstLineAlign: "LEFT", showGuides: true,
    fonts: [], chances: [20],
    text: "笔记多页自动排版示例\n系统按照纸张尺寸、四周边距与每页行数自动折行切页，并完整支持多字体混排、派生音标字符与随机手写抖动。",
  },
  wordParams: {
    pageWidthMm: 209, pageHeightMm: 296, leftGapMm: 31.8, rightGapMm: 31.8, topGapMm: 25.4, bottomGapMm: 25.4,
    lineNum: 26, charSpaceMm: 1.0, textSizePct: 100, align: "Left", speType: 0, speValueMm: 0, leftIndentMm: 0, rightIndentMm: 0,
    fonts: [], chances: [20],
    text: "文字页富段落排版\n支持直接点击画布定位光标、拖选修改局部字体与字号，支持左中右与分散对齐、自然段缩进，并兼容 .word 文档读写。",
  },
  gridParams: {
    widthMm: 157, heightMm: 215, rowGapMm: 2.9, colGapMm: 0.0, cols: 20, rows: 20, fontSizePct: 100,
    autoGp: true, gpNum: 1, firstLineAlign: "LEFT", showGuides: true,
    fonts: [], chances: [20],
    customLineOffsets: {},
    customStartOffsets: {},
    text: "静夜思\n床前明月光，疑是地上霜。\n举头望明月，低头思故乡。",
  },
  imgScale: 1.0,
  squiggleOpts: { linesPerMm: 2, sliderYmult: 30, sliderXstep: 95, sliderSmooth: 50, sliderMaxBrightness: 100, sliderMinBrightness: 0, dpi: 96 },
  thinningOpts: { sliderSmooth: 5, sliderOptimize: 1, sliderThreshold: 30 },
  edgeOpts: { thinFirst: false, sliderThreshold: 50, sliderNoise: 0, simplifySlider: 0 },
  linesOpts: { sliderToolsize: 3, scaleThreshold: 60, vertical: false, dpi: 96 },
  dotOpts: { method: "OrderedBayer", linesPerMm: 4, filterSlider: 1, dwellSec: 0.2, dpi: 96, scale: 1.0, internalScale: 1.0 },
  sketchOpts: { linesPerMm: 2, layers: 4, maxGray: 200, dpi: 96 },
  svgOpts: { simplifySlider: 0, scale: 1.0, encoding: "Auto" },
  dxfOpts: { simplifySlider: 0, scale: 1.0, encoding: "Auto" },
  lastStats: null,
};

const DEFAULT_IMAGE_OPTS = {
  squiggle: { linesPerMm: 2, sliderYmult: 30, sliderXstep: 95, sliderSmooth: 50, sliderMaxBrightness: 100, sliderMinBrightness: 0, dpi: 96 },
  thinning: { sliderSmooth: 5, sliderOptimize: 1, sliderThreshold: 30 },
  edge: { thinFirst: false, sliderThreshold: 50, sliderNoise: 0, simplifySlider: 0 },
  lines: { sliderToolsize: 3, scaleThreshold: 60, vertical: false, dpi: 96 },
  dot: { method: "OrderedBayer", linesPerMm: 4, filterSlider: 1, dwellSec: 0.2, dpi: 96, scale: 1.0, internalScale: 1.0 },
  sketch: { linesPerMm: 2, layers: 4, maxGray: 200, dpi: 96 },
};

let toastTimer = null;
function toast(msg) {
  const el = document.getElementById("toast");
  el.textContent = msg;
  el.classList.add("show");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove("show"), 3000);
}

function setDocTitle(name) {
  const clean = String(name || "未命名画布").trim() || "未命名画布";
  const el = document.getElementById("doc-title");
  if (el) el.textContent = clean;
  try {
    const winTitle = clean === "未命名画布" ? "笔绘工坊" : `${clean} - 笔绘工坊`;
    window.__TAURI__?.window?.getCurrentWindow?.()?.setTitle?.(winTitle)?.catch?.(() => {});
  } catch {}
}

function updateStatusHints(mode) {
  const el = document.getElementById("status-hints");
  if (!el) return;
  if (mode === 2) {
    el.textContent = "单击选中 / 双击编辑 / 拖拽表格行列分隔柄改宽高 / 磁吸对齐(按住 Alt 关闭) / 方向键微调 / Ctrl+滚轮缩放 / P 走刀模拟";
  } else if (mode === 1) {
    el.textContent = "单击定位光标 / 拖拽框选修改局部字体字号 / 直接键入中英文 / 右键复制粘贴 / Ctrl+滚轮缩放 / P 走刀模拟";
  } else if (mode === 3) {
    el.textContent = "右侧方格稿纸预览 / 画布右键逐行设置对齐与缩进 / 点「刷新」重新随机手写笔迹 / Ctrl+滚轮缩放 / P 走刀模拟";
  } else if (mode === 0) {
    el.textContent = "左侧配置信纸边距与多字体混排 / 点「刷新」重新随机手写笔迹 / Ctrl+滚轮缩放 / P 走刀模拟";
  } else if (mode >= 4 && mode <= 9) {
    el.textContent = "支持 PNG/JPG/BMP/GIF/WebP/PDF / 调节阈值与密度实时生成刀路 / 底栏可旋转 90°/180° / Ctrl+滚轮缩放 / P 走刀模拟";
  } else {
    el.textContent = "打开 SVG 或 CAD DXF 矢量图纸 / 调节曲线简化、缩放与文本编码 / Ctrl+滚轮缩放 / P 走刀模拟";
  }
}

function fmtSec(sec) {
  const s = Math.max(0, Math.round(sec || 0));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  return `${String(h).padStart(2, "0")}:${String(m).padStart(2, "0")}:${String(r).padStart(2, "0")}`;
}

/** 切换 / 新建 / 删除机器后，把新的机器列表与档案同步到界面。 */
async function applyMachineChange(machines, profile) {
  state.machines = machines;
  state.profile = profile;
  stageCanvas.axes = profile.axes;
  syncControllerControls(profile);
  document.getElementById("dev-machine-label").textContent = profile.machine.name || "写字机";
  document.getElementById("status-info").textContent = `字体库 ${state.fonts.length} 款   机型 ${profile.machine.name || "默认"}`;
  try {
    const hb = await invoke("get_telemetry");
    if (typeof hb?.apiRevision === "number") state.lastApiRevision = hb.apiRevision;
  } catch {}
  await refreshActiveMode();
}

function modalCtx() {
  return {
    invoke,
    toast,
    fonts: state.fonts,
    derivedChars: state.derivedChars,
    machines: state.machines,
    profile: state.profile,
    wordPapers: state.wordPapers,
    ebbMaxPenValue: state.ebbMaxPenValue,
    ebbMaxPenSpeed: state.ebbMaxPenSpeed,
    grblLockedBachin: state.grblLockedBachin,
    getActivePage: () => state.activePage,
    onFontsReloaded: (nextFonts) => {
      state.fonts = nextFonts || [];
      const avail = new Set(state.fonts);
      const prunePair = (fArr, cArr) => {
        if (!Array.isArray(fArr) || !fArr.length) return [fArr || [], cArr || []];
        const nf = [];
        const nc = [];
        fArr.forEach((fn, idx) => {
          if (avail.has(fn)) {
            nf.push(fn);
            nc.push(Math.max(0, intOr(cArr?.[idx], 20)));
          }
        });
        if (!nf.length && state.fonts[0]) {
          nf.push(state.fonts[0]);
          nc.push(20);
        }
        return [nf, nc];
      };
      for (const pObj of [state.noteParams, state.wordParams, state.gridParams]) {
        if (pObj && Array.isArray(pObj.fonts) && pObj.fonts.length) {
          const [nf, nc] = prunePair(pObj.fonts, pObj.chances);
          pObj.fonts = nf;
          pObj.chances = nc;
        }
      }
      if (state.profile?.fontsDialog?.fontsName) {
        const [nf, nc] = prunePair(state.profile.fontsDialog.fontsName, state.profile.fontsDialog.chance);
        state.profile.fontsDialog.fontsName = nf;
        state.profile.fontsDialog.chance = nc;
      }
      document.getElementById("status-info").textContent = `字体库 ${state.fonts.length} 款   机型 ${state.profile?.machine?.name || "默认"}`;
      renderSidePanel(false);
      refreshActiveMode();
    },
  };
}

const tabSaveTimers = {};
function scheduleSaveTabState(tabKey, dataObj) {
  clearTimeout(tabSaveTimers[tabKey]);
  tabSaveTimers[tabKey] = setTimeout(() => {
    invoke("save_tab_state", { tab: tabKey, data: dataObj }).catch(() => {});
  }, 420);
}

/* * 图像页签参数存档：波浪 / 描边 / 实心线按标准的文件名与键名写，Rust 独有参数另存，保证 标准 也能读。 */
function saveImageTabState(key, o) {
  if (key === "squiggle") {
    scheduleSaveTabState("squiggle", {
      sliderYmult: o.sliderYmult,
      sliderXStep: o.sliderXstep,
      sliderSmooth: o.sliderSmooth,
      sliderMaxBrightness: o.sliderMaxBrightness,
      sliderMinBrightness: o.sliderMinBrightness,
      spinnerLinesPreMM: o.linesPerMm,
    });
  } else if (key === "edge") {
    scheduleSaveTabState("edge", { sliderThreshold: o.sliderThreshold, sliderNoise: o.sliderNoise });
    scheduleSaveTabState("edgeExtra", { thinFirst: o.thinFirst, simplifySlider: o.simplifySlider });
  } else if (key === "lines") {
    scheduleSaveTabState("line", {
      scaleThreshold: o.scaleThreshold,
      radioBtnHori: !o.vertical,
      radioBtnVer: !!o.vertical,
      sliderToolsize: o.sliderToolsize,
    });
  } else {
    scheduleSaveTabState(key, o);
  }
}

function applySavedTabStates(tabStates) {
  if (!tabStates || typeof tabStates !== "object") return;
  const assignKnown = (dst, src, skipKeys = []) => {
    if (!src || typeof src !== "object") return;
    for (const [k, v] of Object.entries(src)) {
      if (skipKeys.includes(k) || v === undefined || v === null) continue;
      if (k in dst) dst[k] = v;
    }
  };
  assignKnown(state.noteParams, tabStates.note, ["text"]);
  assignKnown(state.wordParams, tabStates.word, ["text"]);
  assignKnown(state.gridParams, tabStates.grid, ["text", "customLineOffsets"]);
  // 波浪 / 描边 / 实心线的存档和 标准 共用同一文件、用 标准 控件字段名作键
  const renamed = (src, map) => {
    if (!src || typeof src !== "object") return src;
    const out = {};
    for (const [k, v] of Object.entries(src)) out[map[k] || k] = v;
    return out;
  };
  assignKnown(state.squiggleOpts, renamed(tabStates.squiggle, { sliderXStep: "sliderXstep", spinnerLinesPreMM: "linesPerMm" }));
  assignKnown(state.thinningOpts, tabStates.thinning);
  assignKnown(state.edgeOpts, tabStates.edge);
  assignKnown(state.edgeOpts, tabStates.edgeExtra);
  if (tabStates.line && typeof tabStates.line === "object") {
    assignKnown(state.linesOpts, tabStates.line);
    if (typeof tabStates.line.radioBtnVer === "boolean") state.linesOpts.vertical = tabStates.line.radioBtnVer;
  } else {
    assignKnown(state.linesOpts, tabStates.lines); // 旧版 Rust 存的 lines.json
  }
  assignKnown(state.dotOpts, tabStates.dot);
  assignKnown(state.sketchOpts, tabStates.sketch);
  // SVG 与 CAD 分开读写
  const svgSaved = tabStates.svg
    ? renamed(tabStates.svg, { sliderSimplify: "simplifySlider", comboBoxEncoder: "encoding" })
    : tabStates.vector;
  const dxfSaved = tabStates.dxf || tabStates.vector;
  assignKnown(state.svgOpts, svgSaved);
  assignKnown(state.dxfOpts, dxfSaved);
  if (typeof tabStates.imageCommon?.imgScale === "number") {
    state.imgScale = tabStates.imageCommon.imgScale;
  }
}

let stageCanvas;
let textDebounceTimer = null;
let textDirty = false;

function scheduleTextRefresh() {
  textDirty = true;
  clearTimeout(textDebounceTimer);
  textDebounceTimer = setTimeout(() => {
    flushPendingRender();
  }, 240);
}

async function flushPendingRender() {
  clearTimeout(textDebounceTimer);
  textDebounceTimer = null;
  if (textDirty) {
    textDirty = false;
    await refreshActiveMode();
  }
}

function bindImeTextarea(ta, onTextChange) {
  let composing = false;
  ta.addEventListener("compositionstart", () => { composing = true; });
  ta.addEventListener("compositionend", (e) => {
    composing = false;
    onTextChange(e.target.value);
    scheduleTextRefresh();
  });
  ta.addEventListener("input", (e) => {
    onTextChange(e.target.value);
    if (!composing) scheduleTextRefresh();
  });
}

function effectiveFonts(picked) {
  if (Array.isArray(picked) && picked.length > 0) return picked;
  const dlg = state.profile?.fontsDialog?.fontsName;
  if (Array.isArray(dlg) && dlg.length > 0) return dlg;
  return state.fonts[0] ? [state.fonts[0]] : [];
}

function effectiveChances(fonts, chances) {
  if (Array.isArray(chances) && chances.length === fonts.length) {
    return chances.map((c) => Math.max(0, intOr(c, 20)));
  }
  const dlgC = state.profile?.fontsDialog?.chance;
  if (Array.isArray(dlgC) && dlgC.length === fonts.length) {
    return dlgC.map((c) => Math.max(0, intOr(c, 20)));
  }
  return fonts.map(() => 20);
}

function renderFontPickerCard(container, paramsObj, singleOnly = false) {
  const curFonts = effectiveFonts(paramsObj.fonts);
  const curChances = effectiveChances(curFonts, paramsObj.chances);
  container.innerHTML = `
    <div class="font-picker-tags">
      ${curFonts.length
        ? curFonts.map((f, i) => `<span class="font-tag">${escHtml(fontDisplayName(f))}${curFonts.length > 1 ? ` ×${curChances[i]}` : ""}</span>`).join("")
        : '<span style="font-size:11.5px;color:var(--muted);">未检测到手写字库</span>'}
    </div>
    <span style="font-size:11px;font-weight:600;color:var(--accent-text);flex-shrink:0;">选择真迹 ▸</span>
  `;
  container.onclick = () => {
    openFontCatalogModal(modalCtx(), curFonts, curChances, (nextFonts, nextChances) => {
      paramsObj.fonts = nextFonts;
      paramsObj.chances = nextChances;
      renderFontPickerCard(container, paramsObj, singleOnly);
      refreshActiveMode();
    }, singleOnly);
  };
}

function bindDocImportButton(btnEl, encSelEl, onLoaded) {
  let lastImportedPath = "";
  const loadPath = async (fp) => {
    try {
      const encoding = encSelEl?.value || null;
      const text = await invoke("import_document_text", { path: fp, encoding });
      if (!text.trim()) {
        toast("所选文档内未提取到正文文字");
        return;
      }
      onLoaded(text, fp);
      toast(`已导入文档正文（${text.length} 字）`);
    } catch (e) {
      toast(String(e));
    }
  };
  btnEl.onclick = async () => {
    const fp = await invoke("pick_open_file", {
      title: "导入 TXT 或 Word 文档正文 (.txt / .docx / .doc)",
      extensions: ["txt", "docx", "doc"],
      purpose: "doc_text",
    });
    if (!fp) return;
    lastImportedPath = fp;
    await loadPath(fp);
  };
  if (encSelEl) {
    encSelEl.onchange = async () => {
      if (lastImportedPath && lastImportedPath.toLowerCase().endsWith(".txt")) {
        await loadPath(lastImportedPath);
      }
    };
  }
}

function applyStats(stats, pageCount = 1) {
  state.lastStats = stats || null;
  state.pageCount = Math.max(1, pageCount);
  state.activePage = Math.min(state.activePage, state.pageCount - 1);
  document.getElementById("st-paths").textContent = `${stats.pathCount} / ${stats.pointCount}`;
  document.getElementById("st-len").textContent = `${stats.drawLengthMm.toFixed(1)} mm`;
  const bbox = Array.isArray(stats.bboxMm) && stats.bboxMm.length >= 4 ? stats.bboxMm : [0, 0, 0, 0];
  let maxX = Math.max(Math.abs(bbox[0] || 0), Math.abs(bbox[2] || 0));
  let maxY = Math.max(Math.abs(bbox[1] || 0), Math.abs(bbox[3] || 0));
  if (state.profile?.axes?.revxy) [maxX, maxY] = [maxY, maxX];
  const bboxEl = document.getElementById("st-bbox");
  if (bboxEl) bboxEl.textContent = `${maxX.toFixed(1)} × ${maxY.toFixed(1)} mm`;
  document.getElementById("dock-eta").textContent = `预计用时 ${fmtSec(stats.estSeconds)}`;
  const clearExtBtn = document.getElementById("btn-clear-ext-gcode");
  if (clearExtBtn) clearExtBtn.disabled = !state.extGcodeName;

  const pager = document.getElementById("vb-pager");
  const sep = document.getElementById("vb-page-sep");
  const pgIn = document.getElementById("vb-page-input");
  const pgTxt = document.getElementById("vb-page-text");
  if (state.pageCount > 1) {
    pager.style.display = "inline-flex";
    sep.style.display = "inline-block";
    if (pgIn && document.activeElement !== pgIn) {
      pgIn.value = String(state.activePage + 1);
      pgIn.max = String(state.pageCount);
    }
    if (pgTxt) pgTxt.textContent = `/ ${state.pageCount}`;
  } else {
    pager.style.display = "none";
    sep.style.display = "none";
  }
}

function syncToolbarState() {
  const snap = state.excelSnap;
  const sel = stageCanvas?.selectedElement();
  document.getElementById("tb-undo").disabled = !snap?.canUndo;
  document.getElementById("tb-redo").disabled = !snap?.canRedo;
  document.getElementById("tb-paste").disabled = !state.clipboardElement;
  document.getElementById("tb-edit").disabled = !sel || !!sel.locked;
  document.getElementById("tb-copy").disabled = !sel;
  document.getElementById("tb-cut").disabled = !sel || !!sel.locked;
  document.getElementById("tb-dup").disabled = !sel;
  document.getElementById("tb-front").disabled = !sel;
  document.getElementById("tb-back").disabled = !sel;
  document.getElementById("tb-lock").disabled = !sel;
  document.getElementById("tb-del").disabled = !sel || !!sel.locked;

  const lockBtn = document.getElementById("tb-lock");
  if (lockBtn) {
    lockBtn.innerHTML = `${icon(sel?.locked ? "unlock" : "lock", 14)}<span>${sel?.locked ? "解锁" : "锁定"}</span>`;
    lockBtn.classList.toggle("active", !!sel?.locked);
  }
}

// 拖拽过程中无损更新左侧检查器坐标输入框，绝不打断焦点或闪烁重建 DOM
function syncInspectorValuesInPlace(el) {
  if (!el || state.activeMode !== 2) return;
  const setVal = (id, v) => {
    const inp = document.getElementById(id);
    if (inp && document.activeElement !== inp) inp.value = v;
  };
  setVal("ins-x", el.xMm.toFixed(1));
  setVal("ins-y", el.yMm.toFixed(1));
  setVal("ins-w", el.wMm.toFixed(1));
  setVal("ins-h", el.hMm.toFixed(1));
  setVal("ins-rot", el.rotationDeg.toFixed(1));
  setVal("ins-name", el.name);
}

let refreshModeSeq = 0;

function applyExcelSnapshotToUi(snap, reRenderSide = true) {
  if (state.activeMode !== 2) {
    state.activeMode = 2;
    buildModeRail();
    reRenderSide = true;
  }
  state.excelSnap = snap;
  state.extGcodeName = "";
  document.getElementById("ext-gcode-banner").classList.remove("visible");
  document.getElementById("excel-floating-bar").classList.remove("hidden");
  markRotationActive(snap.angleDeg || 0);
  state.lastApiRevision = snap.revision ?? state.lastApiRevision;
  stageCanvas.setExcelSnapshot(snap);
  applyStats(snap.stats, 1);
  syncToolbarState();
  if (reRenderSide && state.activeMode === 2) {
    renderSidePanel(false);
  }
}

function buildWordPageInfoObj() {
  const p = state.wordParams;
  const fonts = effectiveFonts(p.fonts);
  const chances = effectiveChances(fonts, p.chances);
  return makeFullPageInfo({
    name: state.wordSelectedPaper || "自定义纸张",
    pageWidth: Math.max(30, numOr(p.pageWidthMm, 209)),
    pageHeight: Math.max(30, numOr(p.pageHeightMm, 296)),
    leftGap: Math.max(0, numOr(p.leftGapMm, 31.8)),
    rightGap: Math.max(0, numOr(p.rightGapMm, 31.8)),
    topGap: Math.max(0, numOr(p.topGapMm, 25.4)),
    bottomGap: Math.max(0, numOr(p.bottomGapMm, 25.4)),
    lineNum: Math.max(1, intOr(p.lineNum, 26)),
    // pageInfo.space 保持默认基准 1.0，避免与逐字 charSpaceMm 双倍叠加
    space: 1.0,
    fontSize: 100,
    fontPath: fonts,
    fontChance: chances,
  });
}

function syncWordSideControlsInPlace(selStyle, pageGeom = null) {
  if (pageGeom) {
    Object.assign(state.wordParams, {
      pageWidthMm: Math.round(numOr(pageGeom.pageWMm, state.wordParams.pageWidthMm) * 100) / 100,
      pageHeightMm: Math.round(numOr(pageGeom.pageHMm, state.wordParams.pageHeightMm) * 100) / 100,
      leftGapMm: Math.round(numOr(pageGeom.leftGapMm, state.wordParams.leftGapMm) * 100) / 100,
      rightGapMm: Math.round(numOr(pageGeom.rightGapMm, state.wordParams.rightGapMm) * 100) / 100,
      topGapMm: Math.round(numOr(pageGeom.topGapMm, state.wordParams.topGapMm) * 100) / 100,
      bottomGapMm: Math.round(numOr(pageGeom.bottomGapMm, state.wordParams.bottomGapMm) * 100) / 100,
      lineNum: Math.max(1, intOr(pageGeom.lineNum, state.wordParams.lineNum)),
    });
    if (state.activeMode === 1) {
      document.querySelectorAll("[data-wp]").forEach((inp) => {
        const k = inp.dataset.wp;
        if (k && k in state.wordParams && document.activeElement !== inp) {
          inp.value = String(state.wordParams[k]);
        }
      });
    }
  }
  if (!selStyle || state.activeMode !== 1) return;
  const setIfIdle = (id, v) => {
    const el = document.getElementById(id);
    if (el && document.activeElement !== el) el.value = v;
  };
  if (selStyle.fontName) setIfIdle("wp-sel-font", selStyle.fontName);
  setIfIdle("wp-sel-size", Math.round(numOr(selStyle.textSizePct, 100)));
  setIfIdle("wp-sel-space", Math.round(numOr(selStyle.charSpaceMm, 1.0) * 100) / 100);
  document.querySelectorAll("#wp-align-seg .seg-btn").forEach((b) => {
    b.classList.toggle("active", b.dataset.al === selStyle.align);
  });
  if (selStyle.indent) {
    const st = intOr(selStyle.indent.speType, 0);
    setIfIdle("wp-spetype", String(st));
    setIfIdle("wp-speval", numOr(selStyle.indent.speValue, 0));
    const speValEl = document.getElementById("wp-speval");
    if (speValEl) speValEl.disabled = st === 0;
    setIfIdle("wp-lind", numOr(selStyle.indent.leftValue, 0));
    setIfIdle("wp-rind", numOr(selStyle.indent.rightValue, 0));
  }
}

async function applyWordAction(action) {
  const resp = await invoke("word_apply_action", { action });
  state.wordUi.initialized = true;
  state.wordUi.cursor = resp.cursor;
  state.wordUi.selStart = resp.selStart;
  state.wordUi.selEnd = resp.selEnd;
  state.wordUi.pageGeom = resp.pageGeom || null;
  state.wordUi.selStyle = resp.selectionStyle || null;
  state.wordUi.plainText = resp.plainText || "";
  state.activePage = resp.activePage;
  state.wordParams.text = resp.plainText || "";
  stageCanvas.setWordDocState(resp, resp.activePage);
  applyStats(resp.preview.stats, resp.preview.pageCount);
  syncWordSideControlsInPlace(resp.selectionStyle, resp.pageGeom);
  return resp;
}

async function refreshActiveMode(reroll = false) {
  const seq = ++refreshModeSeq;
  const m = state.activeMode;
  state.extGcodeName = "";
  document.getElementById("ext-gcode-banner").classList.remove("visible");
  const clearExtBtn = document.getElementById("btn-clear-ext-gcode");
  if (clearExtBtn) clearExtBtn.disabled = true;
  document.getElementById("excel-floating-bar").classList.toggle("hidden", m !== 2);
  document.getElementById("btn-pdf-page").style.display = (m >= 4 && m <= 9 && state.mediaInfo?.isPdf) ? "inline-flex" : "none";
  updateStatusHints(m);
  if (m !== 2) {
    if (stageCanvas.simActive && stageCanvas.mode !== m) {
      stageCanvas.stopSimulation();
    }
    // 笔记/文字/格子页：预览折线是未旋转的纸面坐标，画布按输出角度旋转显示；其余页签的旋转已在数据里
    const viewAngle = PAGE_ROTATE_MODES.includes(m) ? (state.outAngles[m] || 0) : 0;
    stageCanvas.setFlipAngle(viewAngle);
    markRotationActive(state.outAngles[m] || 0);
  }

  const activeObj = MODES.find((x) => x.id === m);
  if (activeObj) {
    document.getElementById("doc-sub").textContent = activeObj.title;
  }

  try {
    if (m === 2) {
      const snap = await invoke("get_excel_canvas");
      if (seq !== refreshModeSeq) return;
      applyExcelSnapshotToUi(snap, true);
    } else if (m === 0) {
      const p = state.noteParams;
      const fonts = effectiveFonts(p.fonts);
      const chances = effectiveChances(fonts, p.chances);
      const resp = await invoke("render_note_tab", {
        req: { ...p, fonts, chances, activePage: state.activePage, reroll: !!reroll },
      });
      if (seq !== refreshModeSeq) return;
      stageCanvas.setPreviewPages(m, resp, state.activePage);
      applyStats(resp.stats, resp.pageCount);
    } else if (m === 1) {
      if (!state.wordUi.initialized) {
        const p = state.wordParams;
        const fonts = effectiveFonts(p.fonts);
        const chances = effectiveChances(fonts, p.chances);
        await invoke("render_word_tab", {
          req: { ...p, fonts, chances, activePage: state.activePage, reroll: !!reroll },
        });
      }
      const resp = await invoke("word_apply_action", {
        action: reroll && state.wordUi.initialized
          ? {
              op: "rerollRandom",
              activePage: state.activePage,
              cursor: state.wordUi.cursor,
              selStart: state.wordUi.selStart,
              selEnd: state.wordUi.selEnd,
            }
          : {
              op: "selectOrMove",
              activePage: state.activePage,
              cursor: state.wordUi.cursor,
              selStart: state.wordUi.selStart,
              selEnd: state.wordUi.selEnd,
            },
      });
      if (seq !== refreshModeSeq) return;
      state.wordUi.initialized = true;
      state.wordUi.cursor = resp.cursor;
      state.wordUi.selStart = resp.selStart;
      state.wordUi.selEnd = resp.selEnd;
      state.wordUi.pageGeom = resp.pageGeom || null;
      state.wordUi.selStyle = resp.selectionStyle || null;
      state.wordUi.plainText = resp.plainText || "";
      state.activePage = resp.activePage;
      stageCanvas.setWordDocState(resp, resp.activePage);
      applyStats(resp.preview.stats, resp.preview.pageCount);
      syncWordSideControlsInPlace(resp.selectionStyle, resp.pageGeom);
    } else if (m === 3) {
      const p = state.gridParams;
      const fonts = effectiveFonts(p.fonts);
      const chances = effectiveChances(fonts, p.chances);
      stageCanvas.setGridSpec(p.cols, p.rows, p.rowGapMm, p.colGapMm);
      const resp = await invoke("render_grid_tab", {
        req: {
          ...p,
          fonts,
          chances,
          activePage: state.activePage,
          customLineOffsets: p.customLineOffsets || {},
          customStartOffsets: p.customStartOffsets || {},
          reroll: !!reroll,
        },
      });
      if (seq !== refreshModeSeq) return;
      state.lastGridLineInfos = resp.gridLineInfos || [];
      stageCanvas.setPreviewPages(m, resp, state.activePage);
      applyStats(resp.stats, resp.pageCount);
    } else if (m >= 4 && m <= 9) {
      if (!state.mediaInfo) {
        const rev = await invoke("activate_empty_mode", { frontendMode: m });
        if (seq !== refreshModeSeq) return;
        if (typeof rev === "number") state.lastApiRevision = rev;
        stageCanvas.setPreviewPages(m, { pageWidthMm: 210, pageHeightMm: 297, pageCount: 1, pagesPolylinesMm: [[]], guidePolylinesMm: [] }, 0);
        applyStats({ pathCount: 0, pointCount: 0, drawLengthMm: 0, estSeconds: 0 }, 1);
        return;
      }
      const modeMap = {
        4: { mode: "squiggle", ...state.squiggleOpts },
        5: { mode: "thinning", ...state.thinningOpts },
        6: { mode: "edge", ...state.edgeOpts },
        7: { mode: "lines", ...state.linesOpts },
        8: { mode: "dot", ...state.dotOpts },
        9: { mode: "sketch", ...state.sketchOpts },
      };
      const resp = await invoke("render_image_tab", { tabIndex: m, mode: modeMap[m], scale: state.imgScale });
      if (seq !== refreshModeSeq) return;
      stageCanvas.setPreviewPages(m, resp, 0);
      applyStats(resp.stats, 1);
    } else if (m === 10 || m === 11) {
      const kind = m === 11 ? "dxf" : "svg";
      const targetPath = m === 11 ? state.dxfPath : state.svgPath;
      const vopts = m === 11 ? state.dxfOpts : state.svgOpts;
      if (!targetPath) {
        const rev = await invoke("activate_empty_mode", { frontendMode: m });
        if (seq !== refreshModeSeq) return;
        if (typeof rev === "number") state.lastApiRevision = rev;
        stageCanvas.setPreviewPages(m, { pageWidthMm: 210, pageHeightMm: 297, pageCount: 1, pagesPolylinesMm: [[]], guidePolylinesMm: [] }, 0);
        applyStats({ pathCount: 0, pointCount: 0, drawLengthMm: 0, estSeconds: 0 }, 1);
        return;
      }
      const resp = await invoke("render_vector_file_tab", {
        kind,
        path: targetPath,
        simplifySlider: vopts.simplifySlider,
        scale: vopts.scale,
        encoding: vopts.encoding,
      });
      if (seq !== refreshModeSeq) return;
      stageCanvas.setPreviewPages(m, resp, 0);
      applyStats(resp.stats, 1);
    }
  } catch (e) {
    if (seq !== refreshModeSeq) return;
    toast(String(e));
  }
}

// 笔记、文字、格子页：后端按角度旋转输出路径，画布旋转显示未旋转的预览
const PAGE_ROTATE_MODES = [0, 1, 3];

function markRotationActive(angle) {
  const a = Math.round(angle || 0) % 360;
  document.getElementById("vb-rot90")?.classList.toggle("active", a === 90 || a === 270);
  document.getElementById("vb-rot180")?.classList.toggle("active", a === 180 || a === 270);
}

/**
 * 底栏「旋转90°」「旋转180°」：对应 标准 底栏同名按钮，旋转的是实际书写内容（G-code），不只是视图。
 * 表格页改纸张角度；笔记/文字/格子/SVG/CAD 记下输出角度后重排；图像页签直接旋转已载入的源图。
 */
async function rotateOutput(delta) {
  const m = state.activeMode;
  if (state.extGcodeName) {
    toast("外部 G-code 不能旋转，请在生成它的软件里旋转");
    return;
  }
  if (stageCanvas.simActive) stageCanvas.stopSimulation();
  try {
    if (m === 2) {
      const s = state.excelSnap;
      if (!s) return;
      const nextAng = ((s.angleDeg || 0) + delta) % 360;
      const snap = await invoke("excel_set_paper", { widthCm: s.widthCm, heightCm: s.heightCm, landscape: s.landscape, angleDeg: nextAng });
      applyExcelSnapshotToUi(snap, true);
      stageCanvas.fitToView(true);
      return;
    }
    if (m >= 4 && m <= 9) {
      if (!state.mediaInfo) {
        toast("请先打开图片或 PDF");
        return;
      }
      state.mediaInfo = await invoke("rotate_image_media", { angleDeg: delta });
      renderSidePanel(false);
      await refreshActiveMode();
      stageCanvas.fitToView(true);
      return;
    }
    if (PAGE_ROTATE_MODES.includes(m) || m === 10 || m === 11) {
      if ((m === 10 && !state.svgPath) || (m === 11 && !state.dxfPath)) {
        toast(m === 11 ? "请先打开 DXF 图纸" : "请先打开 SVG 文件");
        return;
      }
      state.outAngles[m] = await invoke("set_output_angle", { mode: m, angleDeg: (state.outAngles[m] || 0) + delta });
      await refreshActiveMode();
      stageCanvas.fitToView(true);
    }
  } catch (e) {
    toast(String(e));
  }
}

/* * 换了 SVG/CAD 文件后旋转归零。 */
async function resetVectorRotation(m) {
  if (!state.outAngles[m]) return;
  state.outAngles[m] = 0;
  try { await invoke("set_output_angle", { mode: m, angleDeg: 0 }); } catch {}
}

/* * 信纸模板（PageInfo）→ 笔记页参数。 */
function applyNoteTemplate(p, hit) {
  Object.assign(p, {
    pageWidthMm: hit.pageWidth,
    pageHeightMm: hit.pageHeight,
    leftGapMm: hit.leftGap,
    rightGapMm: hit.rightGap,
    topGapMm: hit.topGap,
    bottomGapMm: hit.bottomGap,
    lineNum: hit.lineNum,
    fontSizePct: hit.fontSize || 95,
    spaceMm: hit.space,
    fonts: Array.isArray(hit.fontPath) && hit.fontPath.length ? [...hit.fontPath] : p.fonts,
    chances: Array.isArray(hit.fontChance) && hit.fontChance.length ? [...hit.fontChance] : p.chances,
  });
}

/* * 格子模板 → 格子页参数。 */
function applyGridTemplate(p, hit) {
  Object.assign(p, {
    widthMm: hit.b,
    heightMm: hit.c,
    rowGapMm: hit.d,
    colGapMm: hit.e,
    cols: hit.f,
    rows: hit.g,
    fontSizePct: hit.h?.fontSize || 100,
    fonts: Array.isArray(hit.h?.fontPath) && hit.h.fontPath.length ? [...hit.h.fontPath] : p.fonts,
    chances: Array.isArray(hit.h?.fontChance) && hit.h.fontChance.length ? [...hit.h.fontChance] : p.chances,
  });
}

function syncRailActivePill() {
  const itemsWrap = document.getElementById("rail-items");
  const pill = document.getElementById("rail-active-pill");
  const activeBtn = itemsWrap?.querySelector(`.rail-btn[data-mode="${state.activeMode}"]`);
  if (!activeBtn || !pill) return;
  pill.style.transform = `translateY(${activeBtn.offsetTop}px)`;
  pill.style.height = `${activeBtn.offsetHeight}px`;
}

function buildModeRail() {
  const itemsWrap = document.getElementById("rail-items");
  itemsWrap.innerHTML = "";
  let prevGroup = -1;
  MODES.forEach((m) => {
    if (m.group !== prevGroup) {
      const lbl = document.createElement("div");
      lbl.className = "rail-group-lbl";
      lbl.textContent = GROUPS[m.group];
      itemsWrap.appendChild(lbl);
      prevGroup = m.group;
    }
    const btn = document.createElement("button");
    btn.type = "button";
    btn.dataset.mode = String(m.id);
    btn.className = `rail-btn ${m.id === state.activeMode ? "active" : ""}`;
    btn.title = `${m.title} — ${m.desc}`;
    btn.innerHTML = `${icon(m.ico, 19)}<span>${escHtml(m.short)}</span>`;
    btn.onclick = async () => {
      if (state.activeMode === m.id) {
        if (document.body.dataset.leftCollapsed === "true") togglePanel("left", false);
        return;
      }
      await flushPendingRender();
      state.activeMode = m.id;
      state.activePage = 0;
      document.getElementById("side-mode-title").textContent = m.title;
      document.getElementById("side-mode-desc").textContent = m.desc;
      itemsWrap.querySelectorAll(".rail-btn").forEach((b) => b.classList.toggle("active", Number(b.dataset.mode) === m.id));
      syncRailActivePill();
      renderSidePanel(true);
      refreshActiveMode();
    };
    itemsWrap.appendChild(btn);
  });

  const activeObj = MODES.find((x) => x.id === state.activeMode);
  if (activeObj) {
    document.getElementById("side-mode-title").textContent = activeObj.title;
    document.getElementById("side-mode-desc").textContent = activeObj.desc;
  }
  requestAnimationFrame(syncRailActivePill);
}

function matchPreset(w, h) {
  const near = (a, b) => Math.abs(a - b) < 0.15;
  if (near(w, 21) && near(h, 29.7)) return "21,29.7";
  if (near(w, 14.8) && near(h, 21)) return "14.8,21";
  if (near(w, 17.6) && near(h, 25)) return "17.6,25";
  if (near(w, 18.4) && near(h, 26)) return "18.4,26";
  if (near(w, 13.0) && near(h, 18.4)) return "13,18.4";
  return "custom";
}

function renderSidePanel(animateCards = false) {
  const box = document.getElementById("side-body");
  const m = state.activeMode;

  // 若用户在自由排版检查器输入框里正在键入同一个元素属性，仅做原位数值同步而不销毁输入框焦点
  if (m === 2 && !animateCards) {
    const sel = stageCanvas?.selectedElement();
    const focused = document.activeElement;
    if (sel && state.renderedInspectorId === sel.id && focused && box.contains(focused) && focused.tagName === "INPUT") {
      syncInspectorValuesInPlace(sel);
      return;
    }
  }

  if (animateCards) {
    box.classList.remove("mode-switching");
    void box.offsetWidth;
    box.classList.add("mode-switching");
  }

  if (m === 2) {
    const snap = state.excelSnap || { widthCm: 21, heightCm: 29.7, landscape: false, angleDeg: 0, elements: [] };
    const sel = stageCanvas?.selectedElement();
    state.renderedInspectorId = sel ? sel.id : null;
    const presetVal = matchPreset(snap.widthCm, snap.heightCm);
    const selPi = sel?.raw?.pageInfo || {};
    const elements = snap.elements || [];

    box.innerHTML = `
      <div class="card">
        <div class="card-head"><span>添加排版元素</span></div>
        <div class="add-grid">
          <button class="add-tile" id="add-text" type="button">
            <span class="tile-ico">${icon("addText", 16)}</span><span>文字框</span>
          </button>
          <button class="add-tile" id="add-sheet" type="button">
            <span class="tile-ico">${icon("addSheet", 16)}</span><span>表格导入</span>
          </button>
          <button class="add-tile" id="add-formula" type="button">
            <span class="tile-ico">${icon("addFormula", 16)}</span><span>数学公式</span>
          </button>
          <button class="add-tile" id="add-vec" type="button">
            <span class="tile-ico">${icon("addVector", 16)}</span><span>图形画板</span>
          </button>
          <button class="add-tile" id="add-svg" type="button">
            <span class="tile-ico">${icon("addSvg", 16)}</span><span>导入 SVG</span>
          </button>
          <button class="add-tile" id="add-flow" type="button">
            <span class="tile-ico">${icon("addFlow", 16)}</span><span>流程图</span>
          </button>
        </div>
      </div>

      <div class="card">
        <div class="card-head"><span>纸张规格与底图</span></div>
        <div class="field-grid">
          <div class="field"><label>纸张预设</label>
            <select id="ex-preset">
              <option value="21,29.7" ${presetVal === "21,29.7" ? "selected" : ""}>A4 (210×297)</option>
              <option value="14.8,21" ${presetVal === "14.8,21" ? "selected" : ""}>A5 (148×210)</option>
              <option value="17.6,25" ${presetVal === "17.6,25" ? "selected" : ""}>B5 (176×250)</option>
              <option value="18.4,26" ${presetVal === "18.4,26" ? "selected" : ""}>16开 (184×260)</option>
              <option value="13,18.4" ${presetVal === "13,18.4" ? "selected" : ""}>32开 (130×184)</option>
              <option value="custom" ${presetVal === "custom" ? "selected" : ""}>自定义尺寸</option>
            </select>
          </div>
          <div class="field"><label>纸张方向</label>
            <div class="seg-control" id="ex-ori-seg">
              <button class="seg-btn ${!snap.landscape ? "active" : ""}" data-land="0" type="button">竖向</button>
              <button class="seg-btn ${snap.landscape ? "active" : ""}" data-land="1" type="button">横向</button>
            </div>
          </div>
          <div class="field"><label>宽 (cm)</label><input id="ex-wcm" type="number" step="0.1" value="${numOr(snap.widthCm, 21)}" /></div>
          <div class="field"><label>高 (cm)</label><input id="ex-hcm" type="number" step="0.1" value="${numOr(snap.heightCm, 29.7)}" /></div>
        </div>
        <div class="field-row">
          <button class="btn btn-sm" id="ex-bg-btn" style="flex:1;" type="button">${icon("image", 13)} 导入底图 / PDF</button>
          <button class="btn btn-sm" id="ex-bg-clear" type="button" ${snap.bgImage ? "" : "disabled"} title="清除当前页面底图">清除底图</button>
          <input type="range" id="ex-bg-alpha" min="0" max="1" step="0.05" value="${stageCanvas.bgOpacity}" title="底图透明度 (0% ~ 100%)" style="width:76px;" />
        </div>
      </div>

      <div class="card" id="sel-inspector">
        <div class="card-head">
          <span>${sel ? `属性：${escHtml(sel.name)}` : "属性检查器"}</span>
          ${sel ? `<button class="btn btn-xs btn-primary" id="ins-edit" type="button" ${sel.locked ? "disabled title=\"已锁定元素需先解锁\"" : ""}>编辑内容</button>` : ""}
        </div>
        ${sel ? `
          <div id="ins-err" style="display:none;font-size:11px;color:var(--danger);line-height:1.4;"></div>
          <div class="field-grid">
            <div class="field"><label>坐标 X (mm)</label><input id="ins-x" type="number" step="0.5" value="${sel.xMm.toFixed(1)}" ${sel.locked ? "disabled" : ""} /></div>
            <div class="field"><label>坐标 Y (mm)</label><input id="ins-y" type="number" step="0.5" value="${sel.yMm.toFixed(1)}" ${sel.locked ? "disabled" : ""} /></div>
            <div class="field"><label>宽度 (mm)</label><input id="ins-w" type="number" step="0.5" value="${sel.wMm.toFixed(1)}" ${sel.locked ? "disabled" : ""} /></div>
            <div class="field"><label>高度 (mm)</label><input id="ins-h" type="number" step="0.5" value="${sel.hMm.toFixed(1)}" ${sel.locked ? "disabled" : ""} /></div>
            <div class="field"><label>旋转 (°)</label><input id="ins-rot" type="number" step="1" value="${sel.rotationDeg.toFixed(1)}" ${sel.locked ? "disabled" : ""} /></div>
            <div class="field"><label>图层名称</label><input id="ins-name" type="text" value="${escHtml(sel.name)}" ${sel.locked ? "disabled" : ""} /></div>
          </div>
          ${sel.kind === "text" ? `
            <div class="field-grid" style="grid-template-columns:repeat(3,1fr);">
              <div class="field"><label>字号 (mm)</label><input id="ins-tsize" type="number" min="0.1" step="0.5" value="${numOr(selPi.lineGap, 8)}" ${sel.locked ? "disabled" : ""} /></div>
              <div class="field"><label>字距 (mm)</label><input id="ins-tspace" type="number" step="0.2" value="${numOr(selPi.space, 1)}" ${sel.locked ? "disabled" : ""} /></div>
              <div class="field"><label>行距微调</label><input id="ins-tlgo" type="number" step="0.5" value="${numOr(selPi.lineGapOffset, 1)}" ${sel.locked ? "disabled" : ""} /></div>
            </div>
          ` : ""}
          ${sel.kind === "sheet" && intOr(sel.raw?.pageLineNum, 0) > 0 && Array.isArray(sel.raw?.allData) && sel.raw.allData.length > intOr(sel.raw.pageLineNum, 0) ? (() => {
            const pln = intOr(sel.raw.pageLineNum, 1);
            const totPages = Math.ceil(sel.raw.allData.length / pln);
            const curP = Math.min(Math.max(0, intOr(sel.raw.pageIndex, 0)), totPages - 1);
            return `
              <div class="field">
                <label>表格分页预览（总 ${sel.raw.allData.length} 行，每页 ${pln} 行）</label>
                <div class="field-row" style="justify-content:space-between;">
                  <button class="btn btn-xs" id="ins-sh-prev" type="button" ${curP <= 0 ? "disabled" : ""}>上一页</button>
                  <span style="font-size:11.5px;font-weight:600;">第 ${curP + 1} / ${totPages} 页</span>
                  <button class="btn btn-xs" id="ins-sh-next" type="button" ${curP + 1 >= totPages ? "disabled" : ""}>下一页</button>
                </div>
              </div>
            `;
          })() : ""}
          ${(sel.kind === "text" || sel.kind === "sheet") ? `
            <div class="field">
              <label>手写字体（点击直接切换此元素字体）</label>
              <div class="font-picker-summary" id="ins-fonts" style="${sel.locked ? "opacity:0.5;pointer-events:none;" : ""}"></div>
            </div>
          ` : ""}
        ` : `<div style="font-size:11.5px;color:var(--muted);line-height:1.55;">单击画布元素查看或精准修改毫米坐标与尺寸，双击元素直接打开编辑器。</div>`}
      </div>

      ${elements.length > 0 ? `
        <div class="card">
          <div class="card-head">
            <span class="card-title-group"><span class="card-ico">${icon("layers", 14)}</span><span>页面图层 (${elements.length})</span></span>
          </div>
          <div class="layer-list" id="ex-layer-list">
            ${[...elements].reverse().map((el) => `
              <div class="layer-item ${sel && sel.id === el.id ? "active" : ""}" data-lid="${el.id}">
                <span class="layer-meta">
                  <span class="layer-badge">${escHtml(KIND_LABELS[el.kind] || el.kind)}</span>
                  <span class="layer-name">${escHtml(el.name)}</span>
                </span>
                <span class="layer-dim">${el.locked ? "已锁" : `${Math.round(el.wMm)}×${Math.round(el.hMm)}`}</span>
              </div>
            `).join("")}
          </div>
        </div>
      ` : ""}
    `;

    const applyExcelSnap = (s) => applyExcelSnapshotToUi(s, true);
    box.querySelector("#add-text").onclick = () => openTextModal(modalCtx(), null, applyExcelSnap);
    box.querySelector("#add-sheet").onclick = () => openSheetModal(modalCtx(), null, applyExcelSnap);
    box.querySelector("#add-formula").onclick = () => openFormulaModal(modalCtx(), null, applyExcelSnap);
    box.querySelector("#add-vec").onclick = () => openVectorModal(modalCtx(), null, applyExcelSnap);
    box.querySelector("#add-flow").onclick = () => openFlowModal(modalCtx(), null, applyExcelSnap);
    box.querySelector("#add-svg").onclick = async () => {
      const fp = await invoke("pick_open_file", { title: "导入 SVG 到排版页", extensions: ["svg"], purpose: "excel_svg" });
      if (!fp) return;
      try {
        applyExcelSnap(await invoke("excel_import_svg_element", { path: fp }));
      } catch (e) { toast(String(e)); }
    };

    let curLandscape = !!snap.landscape;
    const updatePaper = async () => {
      const w = Math.max(3, numOr(box.querySelector("#ex-wcm").value, 21));
      const h = Math.max(3, numOr(box.querySelector("#ex-hcm").value, 29.7));
      try {
        applyExcelSnap(await invoke("excel_set_paper", { widthCm: w, heightCm: h, landscape: curLandscape, angleDeg: snap.angleDeg || 0 }));
      } catch (e) { toast(String(e)); }
    };
    box.querySelector("#ex-preset").onchange = (e) => {
      if (e.target.value !== "custom") {
        const [w, h] = e.target.value.split(",");
        box.querySelector("#ex-wcm").value = w;
        box.querySelector("#ex-hcm").value = h;
        updatePaper();
      }
    };
    box.querySelectorAll("#ex-ori-seg .seg-btn").forEach((b) => {
      b.onclick = () => {
        curLandscape = b.dataset.land === "1";
        updatePaper();
      };
    });
    box.querySelector("#ex-wcm").onchange = updatePaper;
    box.querySelector("#ex-hcm").onchange = updatePaper;
    box.querySelector("#ex-bg-btn").onclick = () => document.getElementById("menu-load-bg").click();
    box.querySelector("#ex-bg-clear").onclick = () => document.getElementById("menu-clear-bg").click();
    box.querySelector("#ex-bg-alpha").oninput = (e) => {
      stageCanvas.bgOpacity = numOr(e.target.value, 0.45);
      stageCanvas.requestRender();
    };
    box.querySelector("#ex-bg-alpha").onchange = (e) => {
      const alpha = Math.max(0, Math.min(1, numOr(e.target.value, 0.45)));
      stageCanvas.bgOpacity = alpha;
      invoke("excel_set_bg_alpha", { alpha })
        .then((rev) => { if (typeof rev === "number") state.lastApiRevision = rev; })
        .catch(() => {});
    };

    box.querySelectorAll(".layer-item").forEach((row) => {
      const id = intOr(row.dataset.lid, 0);
      row.onclick = () => stageCanvas.selectById(id);
      row.ondblclick = () => {
        stageCanvas.selectById(id);
        const target = stageCanvas.selectedElement();
        if (target) openEditorForElement(target);
      };
    });

    if (sel) {
      const insErrEl = box.querySelector("#ins-err");
      const showInsErr = (msg) => {
        if (insErrEl) {
          insErrEl.textContent = msg || "";
          insErrEl.style.display = msg ? "" : "none";
        }
        if (msg) toast(msg);
      };
      const readFinite = (inp, label, minVal = -Infinity, maxVal = Infinity) => {
        const rawStr = String(inp?.value ?? "").trim();
        const v = Number(rawStr);
        if (!rawStr || !Number.isFinite(v) || v < minVal || v > maxVal) {
          const rangeHint = Number.isFinite(minVal) ? `（最小 ${minVal}）` : "";
          showInsErr(`${label}输入格式无效${rangeHint}`);
          inp?.focus();
          return null;
        }
        showInsErr("");
        return v;
      };
      box.querySelector("#ins-edit").onclick = () => openEditorForElement(sel);
      const runTransform = async (op) => {
        try {
          applyExcelSnap(await invoke("excel_transform_box", { id: sel.id, op }));
        } catch (e) { toast(String(e)); }
      };
      box.querySelector("#ins-x").onchange = (e) => {
        const v = readFinite(e.target, "坐标 X");
        if (v !== null) runTransform({ op: "move", xMm: v, yMm: sel.yMm });
      };
      box.querySelector("#ins-y").onchange = (e) => {
        const v = readFinite(e.target, "坐标 Y");
        if (v !== null) runTransform({ op: "move", xMm: sel.xMm, yMm: v });
      };
      box.querySelector("#ins-w").onchange = (e) => {
        const v = readFinite(e.target, "宽度", 3);
        if (v !== null) runTransform({ op: "resize", newWMm: v, newHMm: sel.hMm, autoHeight: true });
      };
      box.querySelector("#ins-h").onchange = (e) => {
        const v = readFinite(e.target, "高度", 3);
        if (v !== null) runTransform({ op: "resize", newWMm: sel.wMm, newHMm: v, autoHeight: false });
      };
      box.querySelector("#ins-rot").onchange = (e) => {
        const nextDeg = readFinite(e.target, "旋转角度");
        if (nextDeg === null) return;
        const oldRad = ((sel.rotationDeg || 0) * Math.PI) / 180;
        const newRad = (nextDeg * Math.PI) / 180;
        const lx = sel.wMm * 0.5;
        const ly = sel.hMm * 0.5;
        const cx = sel.xMm + lx * Math.cos(oldRad) - ly * Math.sin(oldRad);
        const cy = sel.yMm + lx * Math.sin(oldRad) + ly * Math.cos(oldRad);
        const nx = Math.round((cx - (lx * Math.cos(newRad) - ly * Math.sin(newRad))) * 10) / 10;
        const ny = Math.round((cy - (lx * Math.sin(newRad) + ly * Math.cos(newRad))) * 10) / 10;
        runTransform({ op: "rotate", rotationDeg: nextDeg, xMm: nx, yMm: ny });
      };
      box.querySelector("#ins-name").onchange = (e) => runTransform({ op: "rename", name: e.target.value.trim() || sel.name });

      if (sel.kind === "text") {
        const quickUpdateTextMetrics = async () => {
          const sz = readFinite(box.querySelector("#ins-tsize"), "字号", 0.1);
          if (sz === null) return;
          const sp = readFinite(box.querySelector("#ins-tspace"), "字距");
          if (sp === null) return;
          const lgo = readFinite(box.querySelector("#ins-tlgo"), "行距微调");
          if (lgo === null) return;
          let fmt = { charset: "GBK", autoGp: true, gpNum: 1, firstLineAlign: "LEFT" };
          try { if (sel.raw.contentFormat) fmt = { ...fmt, ...JSON.parse(sel.raw.contentFormat) }; } catch {}
          const fonts = Array.isArray(selPi.fontPath) && selPi.fontPath.length ? selPi.fontPath : effectiveFonts([]);
          const chances = effectiveChances(fonts, selPi.fontChance);
          const keepWidthMm = Math.max(5, numOr(sel.raw?.maxWidthMm, sel.wMm));
          try {
            applyExcelSnap(await invoke("excel_upsert_text", {
              req: {
                id: sel.id,
                name: sel.name,
                text: sel.raw.text || "",
                xMm: sel.xMm,
                yMm: sel.yMm,
                widthMm: keepWidthMm,
                sizeMm: sz,
                spaceMm: sp,
                lineGapOffsetMm: lgo,
                rotationDeg: sel.rotationDeg,
                fonts,
                chances,
                autoGp: !!fmt.autoGp,
                gpNum: intOr(fmt.gpNum, 1),
                firstLineAlign: fmt.firstLineAlign || "LEFT",
                charset: fmt.charset || "GBK",
              },
            }));
          } catch (e) { toast(String(e)); }
        };
        box.querySelector("#ins-tsize").onchange = quickUpdateTextMetrics;
        box.querySelector("#ins-tspace").onchange = quickUpdateTextMetrics;
        box.querySelector("#ins-tlgo").onchange = quickUpdateTextMetrics;
      }

      if (sel.kind === "sheet") {
        const prevBtn = box.querySelector("#ins-sh-prev");
        const nextBtn = box.querySelector("#ins-sh-next");
        const curPageIdx = Math.max(0, intOr(sel.raw?.pageIndex, 0));
        if (prevBtn) prevBtn.onclick = () => runTransform({ op: "setSheetPage", pageIndex: Math.max(0, curPageIdx - 1) });
        if (nextBtn) nextBtn.onclick = () => runTransform({ op: "setSheetPage", pageIndex: curPageIdx + 1 });
      }

      if ((sel.kind === "text" || sel.kind === "sheet") && !sel.locked) {
        const insFontBox = box.querySelector("#ins-fonts");
        const curElFonts = Array.isArray(selPi.fontPath) && selPi.fontPath.length ? selPi.fontPath : effectiveFonts([]);
        const curElChances = Array.isArray(selPi.fontChance) && selPi.fontChance.length === curElFonts.length ? selPi.fontChance : effectiveChances(curElFonts, []);
        if (insFontBox) {
          insFontBox.innerHTML = `
            <div class="font-picker-tags">
              ${curElFonts.map((f, i) => `<span class="font-tag">${escHtml(fontDisplayName(f))}${curElFonts.length > 1 ? ` ×${curElChances[i] ?? 20}` : ""}</span>`).join("")}
            </div>
            <span style="font-size:11px;font-weight:600;color:var(--accent-text);flex-shrink:0;">换字体 ▸</span>
          `;
          insFontBox.onclick = () => {
            openFontCatalogModal(modalCtx(), curElFonts, curElChances, async (nf, nc) => {
              try {
                applyExcelSnap(await invoke("excel_set_element_fonts", { id: sel.id, fonts: nf, chances: nc }));
              } catch (e) { toast(String(e)); }
            });
          };
        }
      }
    }
    return;
  }

  state.renderedInspectorId = undefined;

  if (m === 0) {
    const p = state.noteParams;
    const noteTpls = Array.isArray(state.profile?.noteTemplates) && state.profile.noteTemplates.length
      ? state.profile.noteTemplates
      : [makeFullPageInfo({ name: "默认", pageWidth: 210, pageHeight: 297, leftGap: 31.8, rightGap: 31.8, topGap: 25.4, bottomGap: 25.4, lineNum: 30, fontSize: 95, space: 1.0 })];
    const persistNoteFmt = () => {
      const fmt = { charset: state.profile?.wordFormat?.charset || "GBK", autoGp: !!p.autoGp, gpNum: Math.min(5, Math.max(1, intOr(p.gpNum, 1))), firstLineAlign: p.firstLineAlign || "LEFT" };
      invoke("save_word_content_format", { fmt }).then(() => { if (state.profile) state.profile.wordFormat = fmt; }).catch(() => {});
      const { text: _t, ...rest } = p;
      scheduleSaveTabState("note", rest);
    };

    box.innerHTML = `
      <div class="card">
        <div class="card-head">
          <span>信纸模板与行距规格</span>
          <div style="display:flex;gap:4px;">
            <button class="btn btn-xs" id="np-tpl-save" type="button">保存模板</button>
            <button class="btn btn-xs" id="np-tpl-del" type="button" ${noteTpls.length <= 1 ? "disabled" : ""}>删除</button>
          </div>
        </div>
        <div class="field">
          <label>选择信纸模板</label>
          <select id="np-tpl-sel">
            ${noteTpls.map((t) => `<option value="${escHtml(t.name || "默认")}" ${(t.name || "默认") === state.noteSelectedTpl ? "selected" : ""}>${escHtml(t.name || "默认")} (${t.pageWidth}×${t.pageHeight}mm, ${t.lineNum}行)</option>`).join("")}
          </select>
        </div>
        <div class="field-grid">
          <div class="field"><label>纸宽 (mm)</label><input data-np="pageWidthMm" type="number" step="0.5" value="${p.pageWidthMm}" /></div>
          <div class="field"><label>纸高 (mm)</label><input data-np="pageHeightMm" type="number" step="0.5" value="${p.pageHeightMm}" /></div>
          <div class="field"><label>左边距 (mm)</label><input data-np="leftGapMm" type="number" step="0.5" value="${p.leftGapMm}" /></div>
          <div class="field"><label>右边距 (mm)</label><input data-np="rightGapMm" type="number" step="0.5" value="${p.rightGapMm}" /></div>
          <div class="field"><label>上边距 (mm)</label><input data-np="topGapMm" type="number" step="0.5" value="${p.topGapMm}" /></div>
          <div class="field"><label>下边距 (mm)</label><input data-np="bottomGapMm" type="number" step="0.5" value="${p.bottomGapMm}" /></div>
          <div class="field"><label>每页行数</label><input data-np="lineNum" type="number" value="${p.lineNum}" /></div>
          <div class="field"><label>字高占比 (%)</label><input data-np="fontSizePct" type="number" value="${p.fontSizePct}" /></div>
          <div class="field"><label>字间距 (mm)</label><input data-np="spaceMm" type="number" step="0.2" value="${p.spaceMm}" /></div>
          <div class="field"><label>段首缩进格</label><input data-np="gpNum" type="number" min="1" max="5" value="${p.gpNum}" /></div>
        </div>
        <div class="field">
          <label>首行对齐与自动段落</label>
          <div class="seg-control" id="np-align-seg">
            <button class="seg-btn ${(p.firstLineAlign || "LEFT") === "LEFT" ? "active" : ""}" data-al="LEFT" type="button">左对齐</button>
            <button class="seg-btn ${p.firstLineAlign === "CENTER" ? "active" : ""}" data-al="CENTER" type="button">居中</button>
            <button class="seg-btn ${p.firstLineAlign === "RIGHT" ? "active" : ""}" data-al="RIGHT" type="button">右对齐</button>
            <button class="seg-btn ${p.firstLineAlign === "TAB" ? "active" : ""}" data-al="TAB" type="button">制表</button>
          </div>
        </div>
        <div class="field-row" style="flex-wrap:wrap;gap:10px;">
          <label style="font-size:12px;display:inline-flex;align-items:center;gap:5px;cursor:pointer;">
            <input type="checkbox" id="np-autogp" ${p.autoGp !== false ? "checked" : ""}/> 自动段落
          </label>
          <label style="font-size:12px;display:inline-flex;align-items:center;gap:5px;cursor:pointer;">
            <input type="checkbox" id="np-guides" ${p.showGuides ? "checked" : ""}/> 显示横线格
          </label>
        </div>
        <div class="field">
          <label>手写字体（支持多字体权重混排）</label>
          <div class="font-picker-summary" id="np-fonts"></div>
        </div>
      </div>
      <div class="card">
        <div class="card-head">
          <span>笔记正文</span>
          <div style="display:flex;gap:4px;align-items:center;flex-wrap:wrap;">
            <button class="btn btn-xs" id="np-clear" type="button">清除</button>
            <button class="btn btn-xs" id="np-paste" type="button">粘贴</button>
            <button class="btn btn-xs btn-tonal" id="np-modal-edit" type="button">编辑内容</button>
          </div>
        </div>
        <div class="field-row">
          <select id="np-enc" style="width:74px;padding:3px 5px;font-size:11px;"><option value="">自动</option><option value="UTF-8">UTF-8</option><option value="GBK">GBK</option></select>
          <button class="btn btn-xs" id="np-import" type="button">导入 TXT/Word</button>
          <button class="btn btn-xs" id="np-chk-miss" style="margin-left:auto;" type="button">检查缺字</button>
        </div>
        <textarea id="np-text" rows="8">${escHtml(p.text)}</textarea>
      </div>
    `;
    box.querySelector("#np-tpl-sel").onchange = (e) => {
      const hit = noteTpls.find((t) => (t.name || "默认") === e.target.value);
      if (hit) {
        state.noteSelectedTpl = hit.name || "默认";
        applyNoteTemplate(p, hit);
        persistNoteFmt();
        renderSidePanel(false);
        refreshActiveMode();
      }
    };
    box.querySelector("#np-tpl-save").onclick = async () => {
      const nm = window.prompt("输入信纸模板名称：", state.noteSelectedTpl || "自定义信纸");
      if (!nm || !nm.trim()) return;
      try {
        const fonts = effectiveFonts(p.fonts);
        const chances = effectiveChances(fonts, p.chances);
        const template = makeFullPageInfo({
          name: nm.trim(),
          pageWidth: p.pageWidthMm,
          pageHeight: p.pageHeightMm,
          leftGap: p.leftGapMm,
          rightGap: p.rightGapMm,
          topGap: p.topGapMm,
          bottomGap: p.bottomGapMm,
          lineNum: intOr(p.lineNum, 30),
          fontSize: p.fontSizePct,
          space: p.spaceMm,
          fontPath: fonts,
          fontChance: chances,
        });
        const list = await invoke("note_manage_template", { op: { op: "upsert", template } });
        if (state.profile) state.profile.noteTemplates = list;
        state.noteSelectedTpl = nm.trim();
        renderSidePanel(false);
        toast(`已保存信纸模板：${nm.trim()}`);
      } catch (e) { toast(String(e)); }
    };
    box.querySelector("#np-tpl-del").onclick = async () => {
      if (!window.confirm(`确定删除信纸模板「${state.noteSelectedTpl}」吗？`)) return;
      try {
        const list = await invoke("note_manage_template", { op: { op: "delete", name: state.noteSelectedTpl } });
        if (state.profile) state.profile.noteTemplates = list;
        state.noteSelectedTpl = list[0]?.name || "默认";
        if (list[0]) applyNoteTemplate(p, list[0]);
        persistNoteFmt();
        renderSidePanel(false);
        refreshActiveMode();
        toast("已删除模板并切换至首项预设");
      } catch (e) { toast(String(e)); }
    };

    box.querySelectorAll("[data-np]").forEach((inp) => {
      inp.onchange = () => {
        p[inp.dataset.np] = numOr(inp.value, 0);
        persistNoteFmt();
        refreshActiveMode();
      };
    });
    box.querySelectorAll("#np-align-seg .seg-btn").forEach((b) => {
      b.onclick = () => {
        p.firstLineAlign = b.dataset.al;
        persistNoteFmt();
        renderSidePanel(false);
        refreshActiveMode();
      };
    });
    box.querySelector("#np-autogp").onchange = (e) => { p.autoGp = e.target.checked; persistNoteFmt(); refreshActiveMode(); };
    box.querySelector("#np-guides").onchange = (e) => { p.showGuides = e.target.checked; persistNoteFmt(); refreshActiveMode(); };
    renderFontPickerCard(box.querySelector("#np-fonts"), p);
    const ta = box.querySelector("#np-text");
    bindImeTextarea(ta, (val) => { p.text = val; });
    box.querySelector("#np-clear").onclick = () => { p.text = ""; ta.value = ""; refreshActiveMode(); };
    box.querySelector("#np-paste").onclick = async () => {
      try {
        const clip = await navigator.clipboard.readText();
        if (clip !== undefined && clip !== null) { p.text = clip; ta.value = p.text; refreshActiveMode(); }
      } catch { toast("无法读取剪贴板，请在文本框内按 Ctrl+V"); }
    };
    box.querySelector("#np-modal-edit").onclick = () => {
      openContentEditorModal(modalCtx(), "编辑笔记正文", p.text, p, effectiveFonts(p.fonts), (txt, fmt) => {
        p.text = txt;
        p.autoGp = fmt.autoGp;
        p.gpNum = fmt.gpNum;
        p.firstLineAlign = fmt.firstLineAlign;
        renderSidePanel(false);
        refreshActiveMode();
      });
    };
    box.querySelector("#np-chk-miss").onclick = async () => {
      const warned = await checkAndWarnMissingChars(modalCtx(), effectiveFonts(p.fonts), p.text);
      if (!warned) toast("当前所选字体包含正文全部字形，无缺字！");
    };
    bindDocImportButton(box.querySelector("#np-import"), box.querySelector("#np-enc"), (txt, fp) => {
      p.text = txt;
      ta.value = txt;
      state.activePage = 0;
      setDocTitle(fp.split(/[\\/]/).pop());
      refreshActiveMode();
      checkAndWarnMissingChars(modalCtx(), effectiveFonts(p.fonts), txt);
    });
    return;
  }

  if (m === 1) {
    const p = state.wordParams;
    const papers = state.wordPapers || [];
    const curPaperObj = papers.find((x) => x.name === state.wordSelectedPaper) || papers[0] || null;
    const selStyle = state.wordUi.selStyle || {
      fontName: effectiveFonts(p.fonts)[0] || "",
      textSizePct: p.textSizePct,
      charSpaceMm: p.charSpaceMm,
      align: p.align || "Left",
      indent: { speType: p.speType, speValue: p.speValueMm, leftValue: p.leftIndentMm, rightValue: p.rightIndentMm },
    };

    box.innerHTML = `
      <div class="card">
        <div class="card-head">
          <span>纸张预设与 .word 文档</span>
          <div style="display:flex;gap:4px;">
            <button class="btn btn-xs" id="wd-open" type="button">打开</button>
            <button class="btn btn-xs" id="wd-save" type="button">保存</button>
          </div>
        </div>
        <div class="field-row">
          <select id="wp-paper-sel" style="flex:1;">
            ${papers.map((pp) => `<option value="${escHtml(pp.name || "")}" ${pp.name === state.wordSelectedPaper ? "selected" : ""}>${escHtml(pp.name || "纸张")}${pp.isDefault ? "" : " (自定义)"}</option>`).join("")}
          </select>
          <button class="btn btn-xs" id="wp-paper-new" type="button">新建纸张</button>
          <button class="btn btn-xs" id="wp-paper-del" type="button" ${!curPaperObj || curPaperObj.isDefault ? "disabled" : ""} title="内置预设纸张不可删除">删除</button>
        </div>
        <div class="field-grid" style="grid-template-columns:repeat(3,1fr);">
          <div class="field"><label>纸宽 (mm)</label><input data-wp="pageWidthMm" type="number" step="0.5" value="${p.pageWidthMm}" /></div>
          <div class="field"><label>纸高 (mm)</label><input data-wp="pageHeightMm" type="number" step="0.5" value="${p.pageHeightMm}" /></div>
          <div class="field"><label>每页行数</label><input data-wp="lineNum" type="number" min="1" value="${p.lineNum}" /></div>
          <div class="field"><label>左边距 (mm)</label><input data-wp="leftGapMm" type="number" step="0.5" value="${p.leftGapMm}" /></div>
          <div class="field"><label>右边距 (mm)</label><input data-wp="rightGapMm" type="number" step="0.5" value="${p.rightGapMm}" /></div>
          <div class="field"><label>上边距 (mm)</label><input data-wp="topGapMm" type="number" step="0.5" value="${p.topGapMm}" /></div>
          <div class="field"><label>下边距 (mm)</label><input data-wp="bottomGapMm" type="number" step="0.5" value="${p.bottomGapMm}" /></div>
          <div class="field" style="grid-column:span 2;"><label>默认字体池（重排混排）</label><div class="font-picker-summary" id="wp-fonts"></div></div>
        </div>
      </div>

      <div class="card">
        <div class="card-head">
          <span>选区 / 光标字符与行格式</span>
          <button class="btn btn-xs btn-tonal" id="wp-reroll" type="button" title="整篇重新按权重随机选字与自然抖动">重摇笔迹</button>
        </div>
        <div class="field-grid" style="grid-template-columns:1.5fr 1fr 1fr;">
          <div class="field"><label>选区单字字体</label>
            <select id="wp-sel-font">
              ${state.fonts.map((f) => `<option value="${escHtml(f)}" ${f === selStyle.fontName ? "selected" : ""}>${escHtml(fontDisplayName(f))}</option>`).join("")}
            </select>
          </div>
          <div class="field"><label>大小 (%)</label><input id="wp-sel-size" type="number" min="5" max="500" list="wp-size-presets" title="可填任意值；常用预设：100/90/80/70/60/50/10" value="${Math.round(numOr(selStyle.textSizePct, 100))}" /><datalist id="wp-size-presets"><option value="100"></option><option value="90"></option><option value="80"></option><option value="70"></option><option value="60"></option><option value="50"></option><option value="10"></option></datalist></div>
          <div class="field"><label>字间隔 (mm)</label><input id="wp-sel-space" type="number" step="0.2" value="${Math.round(numOr(selStyle.charSpaceMm, 1.0) * 100) / 100}" /></div>
        </div>
        <div class="field">
          <label>所选行对齐方式</label>
          <div class="seg-control" id="wp-align-seg">
            <button class="seg-btn ${selStyle.align === "Left" ? "active" : ""}" data-al="Left" type="button">左对齐</button>
            <button class="seg-btn ${selStyle.align === "Center" ? "active" : ""}" data-al="Center" type="button">居中</button>
            <button class="seg-btn ${selStyle.align === "Right" ? "active" : ""}" data-al="Right" type="button">右对齐</button>
            <button class="seg-btn ${selStyle.align === "Disperse" ? "active" : ""}" data-al="Disperse" type="button">分散</button>
          </div>
        </div>
      </div>

      <div class="card">
        <div class="card-head">
          <span>自然段缩进（作用于光标/选区段落）</span>
          <button class="btn btn-xs btn-primary" id="wp-apply-indent" type="button">应用缩进</button>
        </div>
        <div class="field-grid">
          <div class="field"><label>文本之前 (mm)</label><input id="wp-lind" type="number" step="0.5" value="${numOr(selStyle.indent?.leftValue, p.leftIndentMm)}" /></div>
          <div class="field"><label>文本之后 (mm)</label><input id="wp-rind" type="number" step="0.5" value="${numOr(selStyle.indent?.rightValue, p.rightIndentMm)}" /></div>
          <div class="field"><label>特殊格式</label>
            <select id="wp-spetype">
              <option value="0" ${intOr(selStyle.indent?.speType, p.speType) === 0 ? "selected" : ""}>无缩进</option>
              <option value="1" ${intOr(selStyle.indent?.speType, p.speType) === 1 ? "selected" : ""}>首行缩进</option>
              <option value="2" ${intOr(selStyle.indent?.speType, p.speType) === 2 ? "selected" : ""}>悬挂缩进</option>
            </select>
          </div>
          <div class="field"><label>缩进值 (mm)</label><input id="wp-speval" type="number" step="0.5" value="${numOr(selStyle.indent?.speValue, p.speValueMm)}" ${intOr(selStyle.indent?.speType, p.speType) === 0 ? "disabled" : ""} /></div>
        </div>
      </div>

      <div class="card">
        <div class="card-head">
          <span>画布直接编辑与插入元素</span>
          <button class="btn btn-xs" id="wp-chk-miss" type="button">检查缺字</button>
        </div>
        <div class="insert-pill-grid">
          <button class="btn btn-xs btn-primary" id="wp-ins-text" type="button">插入文字</button>
          <button class="btn btn-xs" id="wp-ins-nl" type="button">换行符</button>
          <button class="btn btn-xs" id="wp-ins-pb" type="button">分页符</button>
          <button class="btn btn-xs" id="wp-ins-tab" type="button">制表符</button>
          <button class="btn btn-xs" id="wp-ins-sp" type="button">空格</button>
        </div>
        <div style="font-size:11px;color:var(--muted);line-height:1.5;">提示：在中央纸面上单击定位光标、拖拽框选局部文字，可直接用键盘/输入法打字、退格或右键复制粘贴。</div>
      </div>
    `;

    const persistWordTabParams = () => {
      const { text: _t, ...rest } = p;
      scheduleSaveTabState("word", rest);
    };

    const syncPaperToDoc = async (refreshFonts = false) => {
      persistWordTabParams();
      try {
        await applyWordAction({
          op: "syncPaper",
          pageInfo: buildWordPageInfoObj(),
          refreshFonts,
          activePage: state.activePage,
          cursor: state.wordUi.cursor,
          selStart: state.wordUi.selStart,
          selEnd: state.wordUi.selEnd,
        });
      } catch (e) { toast(String(e)); }
    };

    box.querySelector("#wp-paper-sel").onchange = async (e) => {
      const hit = papers.find((x) => x.name === e.target.value);
      if (!hit) return;
      state.wordSelectedPaper = hit.name || "";
      Object.assign(p, {
        pageWidthMm: hit.pageWidth,
        pageHeightMm: hit.pageHeight,
        leftGapMm: hit.leftGap,
        rightGapMm: hit.rightGap,
        topGapMm: hit.topGap,
        bottomGapMm: hit.bottomGap,
        lineNum: hit.lineNum || 26,
        fonts: Array.isArray(hit.fontPath) && hit.fontPath.length ? [...hit.fontPath] : p.fonts,
        chances: Array.isArray(hit.fontChance) && hit.fontChance.length ? [...hit.fontChance] : p.chances,
      });
      renderSidePanel(false);
      await syncPaperToDoc(Array.isArray(hit.fontPath) && hit.fontPath.length > 0);
      await checkAndWarnMissingChars(modalCtx(), effectiveFonts(p.fonts), state.wordUi.plainText || p.text);
    };

    box.querySelector("#wp-paper-new").onclick = () => {
      openWordPaperModal(modalCtx(), curPaperObj, async (nextPapers, savedPaper) => {
        state.wordPapers = nextPapers;
        state.wordSelectedPaper = savedPaper.name || "";
        Object.assign(p, {
          pageWidthMm: savedPaper.pageWidth,
          pageHeightMm: savedPaper.pageHeight,
          leftGapMm: savedPaper.leftGap,
          rightGapMm: savedPaper.rightGap,
          topGapMm: savedPaper.topGap,
          bottomGapMm: savedPaper.bottomGap,
          lineNum: savedPaper.lineNum,
          fonts: savedPaper.fontPath || p.fonts,
          chances: savedPaper.fontChance || p.chances,
        });
        renderSidePanel(false);
        await syncPaperToDoc(true);
        await checkAndWarnMissingChars(modalCtx(), effectiveFonts(p.fonts), state.wordUi.plainText || p.text);
        toast(`已保存纸张预设：${savedPaper.name}`);
      });
    };

    box.querySelector("#wp-paper-del").onclick = async () => {
      if (!curPaperObj || curPaperObj.isDefault) return;
      if (!window.confirm(`确定删除自定义纸张「${curPaperObj.name}」吗？`)) return;
      try {
        const nextPapers = await invoke("word_manage_paper", { op: { op: "delete", name: curPaperObj.name } });
        state.wordPapers = nextPapers;
        const first = nextPapers[0];
        state.wordSelectedPaper = first?.name || "";
        if (first) {
          Object.assign(p, {
            pageWidthMm: first.pageWidth,
            pageHeightMm: first.pageHeight,
            leftGapMm: first.leftGap,
            rightGapMm: first.rightGap,
            topGapMm: first.topGap,
            bottomGapMm: first.bottomGap,
            lineNum: first.lineNum || 26,
            fonts: Array.isArray(first.fontPath) && first.fontPath.length ? [...first.fontPath] : p.fonts,
            chances: Array.isArray(first.fontChance) && first.fontChance.length ? [...first.fontChance] : p.chances,
          });
        }
        renderSidePanel(false);
        await syncPaperToDoc(true);
        toast("已删除纸张预设并切换至首项纸张");
      } catch (e) { toast(String(e)); }
    };

    box.querySelectorAll("[data-wp]").forEach((inp) => {
      inp.onchange = () => {
        p[inp.dataset.wp] = numOr(inp.value, 0);
        syncPaperToDoc(false);
      };
    });

    const wpFontBox = box.querySelector("#wp-fonts");
    const curWFonts = effectiveFonts(p.fonts);
    const curWChances = effectiveChances(curWFonts, p.chances);
    wpFontBox.innerHTML = `
      <div class="font-picker-tags">
        ${curWFonts.map((f, i) => `<span class="font-tag">${escHtml(fontDisplayName(f))}${curWFonts.length > 1 ? ` ×${curWChances[i] ?? 20}` : ""}</span>`).join("")}
      </div>
      <span style="font-size:11px;font-weight:600;color:var(--accent-text);flex-shrink:0;">选择 ▸</span>
    `;
    wpFontBox.onclick = () => {
      openFontCatalogModal(modalCtx(), curWFonts, curWChances, (nf, nc) => {
        p.fonts = nf;
        p.chances = nc;
        renderSidePanel(false);
        syncPaperToDoc(true);
      });
    };

    box.querySelector("#wp-reroll").onclick = () => {
      applyWordAction({
        op: "rerollRandom",
        activePage: state.activePage,
        cursor: state.wordUi.cursor,
        selStart: state.wordUi.selStart,
        selEnd: state.wordUi.selEnd,
      }).catch((e) => toast(String(e)));
    };

    box.querySelector("#wp-sel-font").onchange = (e) => {
      const fn = e.target.value;
      // 无选区时切换单字字体下拉不改整篇字体池
      if (state.wordUi.selStart < state.wordUi.selEnd) {
        applyWordAction({ op: "setRangeFont", start: state.wordUi.selStart, end: state.wordUi.selEnd, cursor: state.wordUi.cursor, font: fn }).catch((err) => toast(String(err)));
      }
    };
    box.querySelector("#wp-sel-size").onchange = (e) => {
      const sz = Math.max(5, Math.min(500, numOr(e.target.value, 100)));
      p.textSizePct = sz;
      if (state.wordUi.selStart < state.wordUi.selEnd) {
        applyWordAction({ op: "setRangeSize", start: state.wordUi.selStart, end: state.wordUi.selEnd, cursor: state.wordUi.cursor, textSizePct: sz }).catch((err) => toast(String(err)));
      }
    };
    box.querySelector("#wp-sel-space").onchange = (e) => {
      const sp = numOr(e.target.value, 1.0);
      p.charSpaceMm = sp;
      if (state.wordUi.selStart < state.wordUi.selEnd) {
        applyWordAction({ op: "setRangeCharSpace", start: state.wordUi.selStart, end: state.wordUi.selEnd, cursor: state.wordUi.cursor, charSpaceMm: sp }).catch((err) => toast(String(err)));
      } else {
        persistWordTabParams();
      }
    };
    const speTypeEl = box.querySelector("#wp-spetype");
    const speValEl = box.querySelector("#wp-speval");
    if (speTypeEl && speValEl) {
      speTypeEl.onchange = () => {
        speValEl.disabled = intOr(speTypeEl.value, 0) === 0;
      };
    }
    box.querySelectorAll("#wp-align-seg .seg-btn").forEach((b) => {
      b.onclick = () => {
        const al = b.dataset.al;
        p.align = al;
        applyWordAction({ op: "setLineAlign", start: state.wordUi.selStart, end: state.wordUi.selEnd, cursor: state.wordUi.cursor, align: al }).catch((err) => toast(String(err)));
      };
    });

    box.querySelector("#wp-apply-indent").onclick = () => {
      const indent = {
        speType: intOr(box.querySelector("#wp-spetype").value, 0),
        speValue: numOr(box.querySelector("#wp-speval").value, 0),
        leftValue: numOr(box.querySelector("#wp-lind").value, 0),
        rightValue: numOr(box.querySelector("#wp-rind").value, 0),
      };
      p.speType = indent.speType;
      p.speValueMm = indent.speValue;
      p.leftIndentMm = indent.leftValue;
      p.rightIndentMm = indent.rightValue;
      applyWordAction({
        op: "setParagraphIndent",
        start: state.wordUi.selStart,
        end: state.wordUi.selEnd,
        cursor: state.wordUi.cursor,
        indent,
      }).catch((err) => toast(String(err)));
    };

    const insertLiteral = (ch) => {
      applyWordAction({
        op: "insertText",
        pos: state.wordUi.cursor,
        selStart: state.wordUi.selStart,
        selEnd: state.wordUi.selEnd,
        text: ch,
        charSpaceMm: numOr(p.charSpaceMm, 1.0),
        textSizePct: numOr(p.textSizePct, 100),
      }).catch((err) => toast(String(err)));
    };
    box.querySelector("#wp-ins-nl").onclick = () => insertLiteral("\n");
    box.querySelector("#wp-ins-pb").onclick = () => insertLiteral("\x0c");
    box.querySelector("#wp-ins-tab").onclick = () => insertLiteral("\t");
    box.querySelector("#wp-ins-sp").onclick = () => insertLiteral(" ");
    box.querySelector("#wp-ins-text").onclick = () => {
      openWordInsertModal(modalCtx(), effectiveFonts(p.fonts), async (txt, fmt) => {
        await applyWordAction({
          op: "insertFormatted",
          pos: state.wordUi.cursor,
          selStart: state.wordUi.selStart,
          selEnd: state.wordUi.selEnd,
          text: txt,
          fmt,
          charSpaceMm: numOr(p.charSpaceMm, 1.0),
          textSizePct: numOr(p.textSizePct, 100),
        });
      });
    };
    box.querySelector("#wp-chk-miss").onclick = async () => {
      const warned = await checkAndWarnMissingChars(modalCtx(), effectiveFonts(p.fonts), state.wordUi.plainText || p.text);
      if (!warned) toast("当前文字页全部字符字形齐全，无缺字！");
    };

    box.querySelector("#wd-open").onclick = async () => {
      const fp = await invoke("pick_open_file", { title: "打开 .word 文档", extensions: ["word", "json"], purpose: "word" });
      if (!fp) return;
      try {
        const w = await invoke("load_word_file", { path: fp });
        // 文档用到的字体不在字体目录里时提示（已自动换成其他字体）
        if (Array.isArray(w.missingFonts) && w.missingFonts.length) {
          window.alert(`缺少字体：${w.missingFonts.join("\n")}\n已用其他字体贴换`);
        }
        const loadedFonts = Array.isArray(w.fonts) && w.fonts.length
          ? [...w.fonts]
          : (w.fontName ? [w.fontName] : p.fonts);
        const loadedChances = Array.isArray(w.chances) && w.chances.length === loadedFonts.length
          ? [...w.chances]
          : loadedFonts.map(() => 20);
        Object.assign(p, {
          text: w.text,
          pageWidthMm: w.pageWidthMm,
          pageHeightMm: w.pageHeightMm,
          leftGapMm: w.leftGapMm,
          rightGapMm: w.rightGapMm,
          topGapMm: w.topGapMm,
          bottomGapMm: w.bottomGapMm,
          lineNum: w.lineNum,
          charSpaceMm: Math.round(numOr(w.charSpaceMm, 0.0) * 100) / 100,
          textSizePct: numOr(w.textSizePct, 100),
          speType: intOr(w.speType, 0),
          speValueMm: numOr(w.speValueMm, 0),
          leftIndentMm: numOr(w.leftIndentMm, 0),
          rightIndentMm: numOr(w.rightIndentMm, 0),
          align: w.align,
          fonts: loadedFonts,
          chances: loadedChances,
        });
        state.wordUi.initialized = true;
        state.wordUi.cursor = 0;
        state.wordUi.selStart = 0;
        state.wordUi.selEnd = 0;
        state.wordUi.currentDocPath = fp;
        state.activePage = 0;
        setDocTitle(fp.split(/[\\/]/).pop());
        renderSidePanel(false);
        await refreshActiveMode();
        await checkAndWarnMissingChars(modalCtx(), effectiveFonts(p.fonts), w.text || "");
      } catch (e) { toast(String(e)); }
    };
    box.querySelector("#wd-save").onclick = async () => {
      await flushPendingRender();
      const fp = await invoke("pick_save_file", { title: "保存 .word 文档", defaultName: "文档.word", extension: "word", purpose: "word" });
      if (!fp) return;
      try {
        const fonts = effectiveFonts(p.fonts);
        const chances = effectiveChances(fonts, p.chances);
        const fallbackReq = state.wordUi.initialized ? null : { ...p, fonts, chances, activePage: state.activePage };
        await invoke("save_word_file", { path: fp, req: fallbackReq });
        state.wordUi.currentDocPath = fp;
        setDocTitle(fp.split(/[\\/]/).pop());
        toast("已保存 .word 文档（含全部逐字与段落格式）");
      } catch (e) { toast(String(e)); }
    };
    return;
  }

  if (m === 3) {
    const p = state.gridParams;
    const gridTpls = Array.isArray(state.profile?.gridTemplates) && state.profile.gridTemplates.length
      ? state.profile.gridTemplates
      : [{ a: "默认", b: 157, c: 215, d: 2.9, e: 0, f: 20, g: 20, i: true }];
    const curGridTpl = gridTpls.find((t) => (t.a || "默认") === state.gridSelectedTpl) || gridTpls[0];
    const persistGridFmt = () => {
      const fmt = { charset: state.profile?.wordFormat?.charset || "GBK", autoGp: !!p.autoGp, gpNum: Math.min(5, Math.max(1, intOr(p.gpNum, 1))), firstLineAlign: p.firstLineAlign || "LEFT" };
      invoke("save_word_content_format", { fmt }).then(() => { if (state.profile) state.profile.wordFormat = fmt; }).catch(() => {});
      const { text: _t, customLineOffsets: _co, customStartOffsets: _cso, ...rest } = p;
      scheduleSaveTabState("grid", rest);
    };

    box.innerHTML = `
      <div class="card">
        <div class="card-head">
          <span>稿纸模板与方格规格</span>
          <div style="display:flex;gap:4px;">
            <button class="btn btn-xs" id="gp-tpl-save" type="button">保存模板</button>
            <button class="btn btn-xs" id="gp-tpl-del" type="button" ${curGridTpl?.i ? "disabled" : ""} title="内置默认稿纸模板不能删除">删除</button>
          </div>
        </div>
        <div class="field">
          <label>选择稿纸方格模板</label>
          <select id="gp-tpl-sel">
            ${gridTpls.map((t) => `<option value="${escHtml(t.a || "默认")}" ${(t.a || "默认") === state.gridSelectedTpl ? "selected" : ""}>${escHtml(t.a || "默认")} (${t.f}×${t.g}格, ${t.b}×${t.c}mm)${t.i ? " [内置]" : ""}</option>`).join("")}
          </select>
        </div>
        <div class="field-grid">
          <div class="field"><label>每行格数</label><input data-gp="cols" type="number" min="1" value="${p.cols}" /></div>
          <div class="field"><label>每页行数</label><input data-gp="rows" type="number" min="1" value="${p.rows}" /></div>
          <div class="field"><label>格区宽 (mm)</label><input data-gp="widthMm" type="number" step="0.5" value="${p.widthMm}" /></div>
          <div class="field"><label>格区高 (mm)</label><input data-gp="heightMm" type="number" step="0.5" value="${p.heightMm}" /></div>
          <div class="field"><label>行距 (mm)</label><input data-gp="rowGapMm" type="number" step="0.1" value="${p.rowGapMm}" /></div>
          <div class="field"><label>列距 (mm)</label><input data-gp="colGapMm" type="number" step="0.1" value="${p.colGapMm}" /></div>
          <div class="field"><label>字号占比 (%)</label><input data-gp="fontSizePct" type="number" value="${p.fontSizePct}" /></div>
          <div class="field"><label>段首空格</label><input data-gp="gpNum" type="number" min="1" max="5" value="${p.gpNum}" /></div>
        </div>
        <div class="field">
          <label>首行对齐与自动段落（画布右键可逐行设对齐/缩进）</label>
          <div class="seg-control" id="gp-align-seg">
            <button class="seg-btn ${(p.firstLineAlign || "LEFT") === "LEFT" ? "active" : ""}" data-al="LEFT" type="button">左对齐</button>
            <button class="seg-btn ${p.firstLineAlign === "CENTER" ? "active" : ""}" data-al="CENTER" type="button">居中</button>
            <button class="seg-btn ${p.firstLineAlign === "RIGHT" ? "active" : ""}" data-al="RIGHT" type="button">右对齐</button>
            <button class="seg-btn ${p.firstLineAlign === "TAB" ? "active" : ""}" data-al="TAB" type="button">制表</button>
          </div>
        </div>
        <div class="field-row" style="flex-wrap:wrap;gap:10px;">
          <label style="font-size:12px;display:inline-flex;align-items:center;gap:5px;cursor:pointer;">
            <input type="checkbox" id="gp-autogp" ${p.autoGp !== false ? "checked" : ""}/> 自动段落
          </label>
          <label style="font-size:12px;display:inline-flex;align-items:center;gap:5px;cursor:pointer;">
            <input type="checkbox" id="gp-guides" ${p.showGuides ? "checked" : ""}/> 显示方格线
          </label>
        </div>
        <div class="field">
          <label>手写字体（支持多字体权重混排）</label>
          <div class="font-picker-summary" id="gp-fonts"></div>
        </div>
      </div>
      <div class="card">
        <div class="card-head">
          <span>方格稿正文</span>
          <div style="display:flex;gap:4px;align-items:center;">
            <button class="btn btn-xs" id="gp-clear" type="button">清除</button>
            <button class="btn btn-xs" id="gp-paste" type="button">粘贴</button>
            <button class="btn btn-xs btn-tonal" id="gp-modal-edit" type="button">编辑内容</button>
          </div>
        </div>
        <div class="field-row">
          <select id="gp-enc" style="width:74px;padding:3px 5px;font-size:11px;"><option value="">自动</option><option value="UTF-8">UTF-8</option><option value="GBK">GBK</option></select>
          <button class="btn btn-xs" id="gp-import" type="button">导入 TXT/Word</button>
          <button class="btn btn-xs" id="gp-chk-miss" style="margin-left:auto;" type="button">检查缺字</button>
        </div>
        <textarea id="gp-text" rows="8">${escHtml(p.text)}</textarea>
      </div>
    `;
    box.querySelector("#gp-tpl-sel").onchange = (e) => {
      const hit = gridTpls.find((t) => (t.a || "默认") === e.target.value);
      if (!hit) return;
      state.gridSelectedTpl = hit.a || "默认";
      applyGridTemplate(p, hit);
      persistGridFmt();
      renderSidePanel(false);
      refreshActiveMode();
    };
    box.querySelector("#gp-tpl-save").onclick = async () => {
      const defName = curGridTpl?.i ? "20x20自定义稿纸" : (state.gridSelectedTpl || "自定义稿纸");
      const nm = window.prompt("输入稿纸方格模板名称：", defName);
      if (!nm || !nm.trim()) return;
      try {
        const fonts = effectiveFonts(p.fonts);
        const chances = effectiveChances(fonts, p.chances);
        const template = {
          a: nm.trim(),
          b: p.widthMm,
          c: p.heightMm,
          d: p.rowGapMm,
          e: p.colGapMm,
          f: intOr(p.cols, 20),
          g: intOr(p.rows, 20),
          h: makeFullPageInfo({ fontSize: p.fontSizePct, fontPath: fonts, fontChance: chances }),
          i: false,
        };
        const list = await invoke("grid_manage_template", { op: { op: "upsert", template } });
        if (state.profile) state.profile.gridTemplates = list;
        state.gridSelectedTpl = nm.trim();
        renderSidePanel(false);
        toast(`已保存稿纸模板：${nm.trim()}`);
      } catch (e) { toast(String(e)); }
    };
    box.querySelector("#gp-tpl-del").onclick = async () => {
      if (!curGridTpl || curGridTpl.i) return;
      if (!window.confirm(`确定删除稿纸模板「${curGridTpl.a}」吗？`)) return;
      try {
        const list = await invoke("grid_manage_template", { op: { op: "delete", name: curGridTpl.a } });
        if (state.profile) state.profile.gridTemplates = list;
        state.gridSelectedTpl = list[0]?.a || "默认";
        if (list[0]) applyGridTemplate(p, list[0]);
        p.customLineOffsets = {};
        p.customStartOffsets = {};
        persistGridFmt();
        renderSidePanel(false);
        refreshActiveMode();
        toast("已删除稿纸模板并切换至首项预设");
      } catch (e) { toast(String(e)); }
    };

    box.querySelectorAll("[data-gp]").forEach((inp) => {
      inp.onchange = () => {
        p[inp.dataset.gp] = numOr(inp.value, 0);
        p.customLineOffsets = {};
        p.customStartOffsets = {};
        persistGridFmt();
        refreshActiveMode();
      };
    });
    box.querySelectorAll("#gp-align-seg .seg-btn").forEach((b) => {
      b.onclick = () => {
        p.firstLineAlign = b.dataset.al;
        p.customLineOffsets = {};
        p.customStartOffsets = {};
        persistGridFmt();
        renderSidePanel(false);
        refreshActiveMode();
      };
    });
    box.querySelector("#gp-autogp").onchange = (e) => { p.autoGp = e.target.checked; p.customLineOffsets = {}; p.customStartOffsets = {}; persistGridFmt(); refreshActiveMode(); };
    box.querySelector("#gp-guides").onchange = (e) => { p.showGuides = e.target.checked; persistGridFmt(); refreshActiveMode(); };
    renderFontPickerCard(box.querySelector("#gp-fonts"), p);
    const ta = box.querySelector("#gp-text");
    bindImeTextarea(ta, (val) => { p.text = val; p.customLineOffsets = {}; p.customStartOffsets = {}; });
    box.querySelector("#gp-clear").onclick = () => { p.text = ""; ta.value = ""; p.customLineOffsets = {}; p.customStartOffsets = {}; refreshActiveMode(); };
    box.querySelector("#gp-paste").onclick = async () => {
      try {
        const clip = await navigator.clipboard.readText();
        if (clip !== undefined && clip !== null) { p.text = clip; ta.value = p.text; p.customLineOffsets = {}; p.customStartOffsets = {}; refreshActiveMode(); }
      } catch { toast("无法读取剪贴板，请按 Ctrl+V"); }
    };
    box.querySelector("#gp-modal-edit").onclick = () => {
      openContentEditorModal(modalCtx(), "编辑方格稿正文", p.text, p, effectiveFonts(p.fonts), (txt, fmt) => {
        p.text = txt;
        p.autoGp = fmt.autoGp;
        p.gpNum = fmt.gpNum;
        p.firstLineAlign = fmt.firstLineAlign;
        p.customLineOffsets = {};
        p.customStartOffsets = {};
        renderSidePanel(false);
        refreshActiveMode();
      });
    };
    box.querySelector("#gp-chk-miss").onclick = async () => {
      const warned = await checkAndWarnMissingChars(modalCtx(), effectiveFonts(p.fonts), p.text);
      if (!warned) toast("当前所选字体包含正文全部字形，无缺字！");
    };
    bindDocImportButton(box.querySelector("#gp-import"), box.querySelector("#gp-enc"), (txt, fp) => {
      p.text = txt;
      ta.value = txt;
      p.customLineOffsets = {};
      p.customStartOffsets = {};
      state.activePage = 0;
      setDocTitle(fp.split(/[\\/]/).pop());
      refreshActiveMode();
      checkAndWarnMissingChars(modalCtx(), effectiveFonts(p.fonts), txt);
    });
    return;
  }

  if (m >= 4 && m <= 9) {
    let specificHtml = "";
    const hasAutoThresh = m === 5 || m === 6 || m === 7;
    if (m === 4) {
      const o = state.squiggleOpts;
      specificHtml = `
        <div class="field"><label>每毫米行数 (<span data-lbl="linesPerMm">${o.linesPerMm}</span>)</label><input type="range" min="1" max="10" value="${o.linesPerMm}" data-so="linesPerMm"/></div>
        <div class="field"><label>弯曲振幅强度 (<span data-lbl="sliderYmult">${o.sliderYmult}</span>)</label><input type="range" min="0" max="100" value="${o.sliderYmult}" data-so="sliderYmult"/></div>
        <div class="field"><label>水平采样精度 (<span data-lbl="sliderXstep">${o.sliderXstep}</span>)</label><input type="range" min="0" max="100" value="${o.sliderXstep}" data-so="sliderXstep"/></div>
        <div class="field"><label>平滑滤波 (<span data-lbl="sliderSmooth">${o.sliderSmooth}</span>)</label><input type="range" min="0" max="100" value="${o.sliderSmooth}" data-so="sliderSmooth"/></div>
        <div class="field"><label>暗部起画下限 (<span data-lbl="sliderMinBrightness">${o.sliderMinBrightness}</span>)</label><input type="range" min="0" max="100" value="${o.sliderMinBrightness}" data-so="sliderMinBrightness"/></div>
        <div class="field"><label>高光截断上限 (<span data-lbl="sliderMaxBrightness">${o.sliderMaxBrightness}</span>)</label><input type="range" min="0" max="100" value="${o.sliderMaxBrightness}" data-so="sliderMaxBrightness"/></div>
      `;
    } else if (m === 5) {
      const o = state.thinningOpts;
      specificHtml = `
        <div class="field"><label>二值灰度阈值 (<span data-lbl="sliderThreshold">${o.sliderThreshold}</span>)</label><input type="range" min="0" max="100" value="${o.sliderThreshold}" data-tho="sliderThreshold"/></div>
        <div class="field"><label>平滑迭代次数 (<span data-lbl="sliderSmooth">${o.sliderSmooth}</span>)</label><input type="range" min="0" max="20" value="${o.sliderSmooth}" data-tho="sliderSmooth"/></div>
        <div class="field"><label>折线简化强度 (<span data-lbl="sliderOptimize">${o.sliderOptimize}</span>)</label><input type="range" min="0" max="1000" value="${o.sliderOptimize}" data-tho="sliderOptimize"/></div>
      `;
    } else if (m === 6) {
      const o = state.edgeOpts;
      specificHtml = `
        <label style="font-size:12px;display:inline-flex;align-items:center;gap:6px;cursor:pointer;"><input type="checkbox" id="eo-thin" ${o.thinFirst ? "checked" : ""}/> 先骨架细化再提取轮廓</label>
        <div class="field"><label>轮廓阈值 (<span data-lbl="sliderThreshold">${o.sliderThreshold}</span>)</label><input type="range" min="0" max="100" value="${o.sliderThreshold}" data-eo="sliderThreshold"/></div>
        <div class="field"><label>噪点过滤面积 (<span data-lbl="sliderNoise">${o.sliderNoise}</span>)</label><input type="range" min="0" max="10" value="${o.sliderNoise}" data-eo="sliderNoise"/></div>
        <div class="field"><label>多边形简化 (<span data-lbl="simplifySlider">${o.simplifySlider}</span>)</label><input type="range" min="0" max="100" value="${o.simplifySlider}" data-eo="simplifySlider"/></div>
      `;
    } else if (m === 7) {
      const o = state.linesOpts;
      specificHtml = `
        <div class="field"><label>每毫米扫描线数 (<span data-lbl="sliderToolsize">${o.sliderToolsize}</span>)</label><input type="range" min="1" max="10" value="${o.sliderToolsize}" data-lo="sliderToolsize"/></div>
        <div class="field"><label>实心灰度阈值 (<span data-lbl="scaleThreshold">${o.scaleThreshold}</span>)</label><input type="range" min="0" max="100" value="${o.scaleThreshold}" data-lo="scaleThreshold"/></div>
        <div class="field"><label>蛇形扫描方向</label>
          <div class="seg-control" id="lo-dir-seg">
            <button class="seg-btn ${!o.vertical ? "active" : ""}" data-vert="0" type="button">横向扫描</button>
            <button class="seg-btn ${o.vertical ? "active" : ""}" data-vert="1" type="button">竖向扫描</button>
          </div>
        </div>
      `;
    } else if (m === 8) {
      const o = state.dotOpts;
      specificHtml = `
        <div class="field"><label>抖动算法</label>
          <select id="do-method">
            <option value="OrderedBayer" ${o.method === "OrderedBayer" ? "selected" : ""}>8×8 拜耳有序抖动</option>
            <option value="ErrorDiffusion" ${o.method === "ErrorDiffusion" ? "selected" : ""}>双向蛇形误差扩散</option>
            <option value="RandomStipple" ${o.method === "RandomStipple" ? "selected" : ""}>高斯随机散点</option>
          </select>
        </div>
        <div class="field"><label>每毫米点行数 (<span data-lbl="linesPerMm">${o.linesPerMm}</span>)</label><input type="range" min="1" max="10" value="${o.linesPerMm}" data-do="linesPerMm"/></div>
        <div class="field"><label>高光过滤 (<span data-lbl="filterSlider">${o.filterSlider}</span>)</label><input type="range" min="0" max="100" value="${o.filterSlider}" data-do="filterSlider"/></div>
        <div class="field"><label>每点驻留时间 (秒)</label><input id="do-dwell" type="number" min="0" step="0.02" value="${o.dwellSec}"/></div>
      `;
    } else {
      const o = state.sketchOpts;
      specificHtml = `
        <div class="field"><label>每毫米排线密度 (<span data-lbl="linesPerMm">${o.linesPerMm}</span>)</label><input type="range" min="1" max="6" value="${o.linesPerMm}" data-sko="linesPerMm"/></div>
        <div class="field"><label>交叉排线层数 (<span data-lbl="layers">${o.layers}</span>)</label><input type="range" min="1" max="4" value="${o.layers}" data-sko="layers"/></div>
        <div class="field"><label>起画灰度上限 (<span data-lbl="maxGray">${o.maxGray}</span>)</label><input type="range" min="40" max="245" value="${o.maxGray}" data-sko="maxGray"/></div>
      `;
    }

    const mediaSummary = state.mediaInfo
      ? `已载入 ${state.mediaInfo.widthPx}×${state.mediaInfo.heightPx}px${state.mediaInfo.isPdf ? ` (PDF 第 ${state.mediaInfo.pdfPageIndex + 1}/${state.mediaInfo.pdfPageCount} 页 @ ${Math.round(state.mediaInfo.pdfDpi || 200)} DPI)` : ""}`
      : "支持 PNG / JPG / BMP / GIF / WebP / PDF";

    box.innerHTML = `
      <div class="card">
        <div class="card-head"><span>输入图像或 PDF</span></div>
        <button class="btn btn-primary" id="img-open-btn" type="button">${icon("image", 15)} 选择图片或 PDF 文件</button>
        <div class="status-note" style="word-break:break-all;">${escHtml(mediaSummary)}</div>
        <div class="field"><label>输出尺寸倍率</label><input id="img-scale" type="number" step="0.1" value="${state.imgScale}" /></div>
      </div>
      <div class="card">
        <div class="card-head">
          <span>刀路生成参数</span>
          <div style="display:flex;gap:4px;">
            ${hasAutoThresh ? '<button class="btn btn-xs btn-tonal" id="img-auto-thresh" type="button" title="按大津法 Otsu 自动测算最佳二值化阈值">自动阈值</button>' : ""}
            <button class="btn btn-xs" id="img-reset-defaults" type="button">重置为默认值</button>
          </div>
        </div>
        ${specificHtml}
      </div>
    `;

    const imgKeyByMode = { 4: "squiggle", 5: "thinning", 6: "edge", 7: "lines", 8: "dot", 9: "sketch" };
    const imgStateByMode = { 4: state.squiggleOpts, 5: state.thinningOpts, 6: state.edgeOpts, 7: state.linesOpts, 8: state.dotOpts, 9: state.sketchOpts };
    const persistCurImg = () => {
      saveImageTabState(imgKeyByMode[m], imgStateByMode[m]);
      scheduleSaveTabState("imageCommon", { imgScale: state.imgScale });
    };

    box.querySelector("#img-open-btn").onclick = async () => {
      const fp = await invoke("pick_open_file", {
        title: "选择图像或 PDF 文件",
        extensions: ["png", "jpg", "jpeg", "bmp", "gif", "webp", "pdf"],
        purpose: "image",
      });
      if (!fp) return;
      try {
        if (fp.toLowerCase().endsWith(".pdf")) {
          // 选页前仅走只读 inspect_pdf_file，用户点「取消」不会覆盖当前已加载图像
          const previewInfo = await invoke("inspect_pdf_file", { path: fp, pdfPage: 0, pdfDpi: 200 });
          openPdfModal(modalCtx(), previewInfo, (picked) => {
            state.mediaInfo = picked;
            setDocTitle(fp.split(/[\\/]/).pop());
            renderSidePanel(false);
            refreshActiveMode();
          }, "load_media_for_image_tab");
        } else {
          const info = await invoke("load_media_for_image_tab", { path: fp, pdfPage: 0, pdfDpi: 200 });
          state.mediaInfo = info;
          setDocTitle(fp.split(/[\\/]/).pop());
          renderSidePanel(false);
          refreshActiveMode();
        }
      } catch (e) { toast(String(e)); }
    };
    box.querySelector("#img-scale").onchange = (e) => {
      state.imgScale = Math.max(0.05, numOr(e.target.value, 1.0));
      persistCurImg();
      refreshActiveMode();
    };
    box.querySelector("#img-reset-defaults").onclick = () => {
      const k = imgKeyByMode[m];
      Object.assign(imgStateByMode[m], DEFAULT_IMAGE_OPTS[k]);
      // 只重置本页签参数，不动「输出尺寸倍率」
      persistCurImg();
      renderSidePanel(false);
      refreshActiveMode();
      toast("已恢复当前图像页签默认参数");
    };
    const autoBtn = box.querySelector("#img-auto-thresh");
    if (autoBtn) {
      autoBtn.onclick = async () => {
        try {
          const th = await invoke("image_auto_threshold");
          if (m === 5) state.thinningOpts.sliderThreshold = th;
          else if (m === 6) state.edgeOpts.sliderThreshold = th;
          else if (m === 7) state.linesOpts.scaleThreshold = th;
          persistCurImg();
          renderSidePanel(false);
          refreshActiveMode();
          toast(`自动测算最佳阈值：${th}`);
        } catch (e) { toast(String(e)); }
      };
    }

    const bindRange = (attr, target) => {
      box.querySelectorAll(`[${attr}]`).forEach((el) => {
        const k = el.getAttribute(attr);
        el.oninput = () => {
          const lbl = box.querySelector(`[data-lbl="${k}"]`);
          if (lbl) lbl.textContent = el.value;
        };
        el.onchange = () => {
          target[k] = intOr(el.value, 0);
          persistCurImg();
          refreshActiveMode();
        };
      });
    };
    bindRange("data-so", state.squiggleOpts);
    bindRange("data-tho", state.thinningOpts);
    bindRange("data-eo", state.edgeOpts);
    bindRange("data-lo", state.linesOpts);
    bindRange("data-do", state.dotOpts);
    bindRange("data-sko", state.sketchOpts);

    const eoThin = box.querySelector("#eo-thin");
    if (eoThin) eoThin.onchange = (e) => { state.edgeOpts.thinFirst = e.target.checked; persistCurImg(); refreshActiveMode(); };
    box.querySelectorAll("#lo-dir-seg .seg-btn").forEach((b) => {
      b.onclick = () => {
        state.linesOpts.vertical = b.dataset.vert === "1";
        persistCurImg();
        renderSidePanel(false);
        refreshActiveMode();
      };
    });
    const doMethod = box.querySelector("#do-method");
    if (doMethod) doMethod.onchange = (e) => { state.dotOpts.method = e.target.value; persistCurImg(); refreshActiveMode(); };
    const doDwell = box.querySelector("#do-dwell");
    if (doDwell) doDwell.onchange = (e) => { state.dotOpts.dwellSec = Math.max(0, numOr(e.target.value, 0.2)); persistCurImg(); refreshActiveMode(); };
    return;
  }

  // SVG / DXF 页签（独立配置存档：svg.json 与 dxf.json）
  const isDxf = m === 11;
  const curPath = isDxf ? state.dxfPath : state.svgPath;
  const vopts = isDxf ? state.dxfOpts : state.svgOpts;
  const saveVecOpts = () => {
    if (isDxf) {
      scheduleSaveTabState("dxf", vopts);
    } else {
      scheduleSaveTabState("svg", {
        sliderSimplify: vopts.simplifySlider,
        comboBoxEncoder: vopts.encoding,
        simplifySlider: vopts.simplifySlider,
        scale: vopts.scale,
        encoding: vopts.encoding,
      });
    }
  };
  const descText = curPath
    ? escHtml(curPath)
    : (isDxf ? "自动按 $INSUNITS 识别单位并展开块 / 样条与凸度圆弧" : "自动将文字转为系统字体轮廓并按固定步长展平曲线");
  box.innerHTML = `
    <div class="card">
      <div class="card-head"><span>${isDxf ? "CAD 图纸 (.dxf)" : "SVG 矢量文件 (.svg)"}</span></div>
      <button class="btn btn-primary" id="vf-open" type="button">${icon("folderOpen", 15)} 打开 ${isDxf ? "DXF" : "SVG"} 文件</button>
      <div class="status-note" style="word-break:break-all;">${descText}</div>
    </div>
    <div class="card">
      <div class="card-head"><span>矢量转换参数</span></div>
      <div class="field"><label>曲线简化强度 (<span id="vf-simp-lbl">${vopts.simplifySlider}</span>)</label>
        <input type="range" id="vf-simp" min="0" max="100" value="${vopts.simplifySlider}" />
      </div>
      <div class="field"><label>缩放倍率</label>
        <input type="number" id="vf-scale" step="0.1" value="${vopts.scale}" />
      </div>
      <div class="field"><label>文本编码</label>
        <select id="vf-enc">
          <option value="Auto" ${vopts.encoding === "Auto" ? "selected" : ""}>自动探测 (UTF-8 / GBK)</option>
          <option value="UTF-8" ${vopts.encoding === "UTF-8" ? "selected" : ""}>UTF-8</option>
          <option value="GBK" ${vopts.encoding === "GBK" ? "selected" : ""}>GBK</option>
        </select>
      </div>
    </div>
  `;
  box.querySelector("#vf-open").onclick = async () => {
    const fp = await invoke("pick_open_file", {
      title: isDxf ? "打开 CAD DXF 图纸" : "打开 SVG 矢量图",
      extensions: [isDxf ? "dxf" : "svg"],
      purpose: isDxf ? "dxf" : "svg",
    });
    if (!fp) return;
    if (isDxf) state.dxfPath = fp; else state.svgPath = fp;
    await resetVectorRotation(isDxf ? 11 : 10);
    setDocTitle(fp.split(/[\\/]/).pop());
    renderSidePanel(false);
    refreshActiveMode();
  };
  const vfSimp = box.querySelector("#vf-simp");
  vfSimp.oninput = () => { box.querySelector("#vf-simp-lbl").textContent = vfSimp.value; };
  vfSimp.onchange = () => { vopts.simplifySlider = intOr(vfSimp.value, 0); saveVecOpts(); refreshActiveMode(); };
  box.querySelector("#vf-scale").onchange = (e) => { vopts.scale = Math.max(0.05, numOr(e.target.value, 1.0)); saveVecOpts(); refreshActiveMode(); };
  box.querySelector("#vf-enc").onchange = (e) => { vopts.encoding = e.target.value; saveVecOpts(); refreshActiveMode(); };
}

function openEditorForElement(el) {
  if (!el) return;
  if (el.locked) {
    toast("该元素已锁定，请先右键解锁后再编辑");
    return;
  }
  const apply = (snap) => applyExcelSnapshotToUi(snap, true);
  if (el.kind === "text") openTextModal(modalCtx(), el, apply);
  else if (el.kind === "formula") openFormulaModal(modalCtx(), el, apply);
  else if (el.kind === "sheet") openSheetModal(modalCtx(), el, apply);
  else if (el.kind === "vector") openVectorModal(modalCtx(), el, apply);
  else if (el.kind === "flow") openFlowModal(modalCtx(), el, apply);
}

function getSavedTheme() {
  try {
    return JSON.parse(localStorage.getItem("bh_theme") || "{}");
  } catch {
    return {};
  }
}

function applyTheme(dark, accent, whitePaper) {
  const root = document.documentElement;
  root.setAttribute("data-theme", dark ? "dark" : "light");
  root.setAttribute("data-white-paper", whitePaper ? "true" : "false");
  root.style.setProperty("--accent", accent);
  root.style.setProperty("--accent-hover", accent);
  document.getElementById("chk-light").textContent = dark ? "" : "✓";
  document.getElementById("chk-dark").textContent = dark ? "✓" : "";
  document.getElementById("chk-white-paper").textContent = whitePaper ? "✓" : "";
  document.getElementById("btn-theme-toggle").innerHTML = icon(dark ? "sun" : "moon", 15);
  document.querySelectorAll(".swatch-dot").forEach((d) => d.classList.toggle("active", d.dataset.accent === accent));
  localStorage.setItem("bh_theme", JSON.stringify({ dark, accent, whitePaper }));
  stageCanvas?.requestRender();
}

function transitionTheme(nextDark, originEvent) {
  const cur = getSavedTheme();
  const accent = cur.accent || "#2b59c3";
  const whitePaper = !!cur.whitePaper;
  if (!document.startViewTransition || !originEvent) {
    applyTheme(nextDark, accent, whitePaper);
    return;
  }
  const x = originEvent.clientX ?? window.innerWidth - 90;
  const y = originEvent.clientY ?? 24;
  const maxR = Math.hypot(Math.max(x, window.innerWidth - x), Math.max(y, window.innerHeight - y));
  const vt = document.startViewTransition(() => {
    applyTheme(nextDark, accent, whitePaper);
  });
  vt.ready.then(() => {
    document.documentElement.animate(
      { clipPath: [`circle(0px at ${x}px ${y}px)`, `circle(${maxR}px at ${x}px ${y}px)`] },
      { duration: 420, easing: "cubic-bezier(0.22, 1, 0.36, 1)", pseudoElement: "::view-transition-new(root)" }
    );
  }).catch(() => {});
}

function togglePanel(side, forceCollapsed) {
  const key = side === "left" ? "leftCollapsed" : "rightCollapsed";
  const next = typeof forceCollapsed === "boolean" ? forceCollapsed : document.body.dataset[key] !== "true";
  document.body.dataset[key] = next ? "true" : "false";
  const btn = document.getElementById(side === "left" ? "btn-toggle-left" : "btn-toggle-right");
  btn?.classList.toggle("active", !next);
  try {
    localStorage.setItem(`bh_${key}`, next ? "1" : "0");
  } catch {}
}

function renderQueueList(queue) {
  const countEl = document.getElementById("queue-count");
  const listEl = document.getElementById("queue-list");
  if (!listEl || !countEl) return;
  const arr = Array.isArray(queue) ? queue : [];
  countEl.textContent = String(arr.length);
  const sig = JSON.stringify(arr) + "|" + Array.from(state.queueCheckedIds).join(",");
  if (sig === state.lastQueueSig) return;
  state.lastQueueSig = sig;

  const validIds = new Set(arr.map((it) => it.id));
  for (const cid of Array.from(state.queueCheckedIds)) {
    if (!validIds.has(cid)) state.queueCheckedIds.delete(cid);
  }

  if (!arr.length) {
    listEl.innerHTML = '<div class="queue-empty">暂无队列项（支持多页连写与 K_AT 自动换纸）</div>';
    return;
  }
  const statusLbl = { wait: "待写", drawing: "书写中", finished: "已完成" };
  listEl.innerHTML = arr.map((it) => {
    const checked = state.queueCheckedIds.has(it.id) ? "checked" : "";
    return `
      <label class="queue-item ${escHtml(it.status || "wait")}">
        <input type="checkbox" class="q-chk" data-qid="${it.id}" ${checked} />
        <span class="queue-name" title="${escHtml(it.file || it.label)}">${escHtml(it.label)}</span>
        <span class="queue-badge">${it.num}/${it.totalNum}份</span>
        <span class="queue-badge">${escHtml(statusLbl[it.status] || it.status)}</span>
      </label>
    `;
  }).join("");
  listEl.querySelectorAll(".q-chk").forEach((chk) => {
    chk.onchange = () => {
      const qid = Number(chk.dataset.qid);
      if (chk.checked) state.queueCheckedIds.add(qid);
      else state.queueCheckedIds.delete(qid);
      state.lastQueueSig = "";
      // 选中某项时份数框显示它的份数
      if (chk.checked) {
        const hit = arr.find((it) => it.id === qid);
        const inp = document.getElementById("queue-copies-in");
        if (hit && inp) inp.value = String(hit.totalNum || hit.num || 1);
      }
    };
  });
}

function openPaperChangePromptModal() {
  if (state.paperChangePromptOpen) return;
  state.paperChangePromptOpen = true;
  openModal("请更换下一张纸", (body, foot, close, onClean) => {
    onClean(() => { state.paperChangePromptOpen = false; });
    body.innerHTML = `
      <div style="line-height:1.75;font-size:13.5px;">
        当前页面已书写完成！请将写字机上的纸张更换为新纸并确认笔尖回零正常，然后点击下方<strong>「继续书写下一页」</strong>。
      </div>
    `;
    const stopBtn = document.createElement("button");
    stopBtn.className = "btn btn-danger";
    stopBtn.textContent = "终止队列";
    stopBtn.onclick = async () => {
      try { applyTelemetry(await invoke("stream_stop")); } catch {}
      close();
    };
    const contBtn = document.createElement("button");
    contBtn.className = "btn btn-primary";
    contBtn.textContent = "已换好纸，继续书写下一页";
    contBtn.onclick = async () => {
      try {
        applyTelemetry(await invoke("queue_action", { action: { cmd: "continueAfterPaperChange" } }));
      } catch (e) { toast(String(e)); }
      close();
    };
    foot.appendChild(stopBtn);
    foot.appendChild(contBtn);
  });
}

function openShutdownCountdownModal() {
  let remain = 10;
  let cancelled = false;
  openModal("计划任务：即将自动关闭电脑", (body, foot, close, onClean) => {
    body.innerHTML = `
      <div style="line-height:1.75;font-size:13.5px;">
        书写任务已全部完成！系统将在 <strong id="sd-cnt-sec" style="font-size:18px;color:var(--danger);">10</strong> 秒后执行关机命令。
      </div>
    `;
    const secEl = body.querySelector("#sd-cnt-sec");
    const timer = setInterval(async () => {
      remain -= 1;
      if (secEl) secEl.textContent = String(Math.max(0, remain));
      if (remain <= 0 && !cancelled) {
        clearInterval(timer);
        state.autoShutdownAfterWrite = false;
        document.getElementById("chk-auto-shutdown").textContent = "";
        try { await invoke("execute_system_shutdown"); } catch (e) { toast(String(e)); }
        close();
      }
    }, 1000);
    onClean(() => clearInterval(timer));

    const cancelBtn = document.createElement("button");
    cancelBtn.className = "btn btn-primary";
    cancelBtn.textContent = "取消本次自动关机";
    cancelBtn.onclick = async () => {
      cancelled = true;
      clearInterval(timer);
      state.autoShutdownAfterWrite = false;
      document.getElementById("chk-auto-shutdown").textContent = "";
      await invoke("cancel_system_shutdown").catch(() => {});
      toast("已取消自动关机计划");
      close();
    };
    foot.appendChild(cancelBtn);
  });
}

function openWriteCompleteModal() {
  openModal("书写完成", (body, foot, close) => {
    body.innerHTML = `
      <div style="line-height:1.75;font-size:13.5px;margin-bottom:8px;">当前书写任务已顺利完成！</div>
      <label style="display:inline-flex;align-items:center;gap:6px;font-size:12px;color:var(--muted);cursor:pointer;">
        <input type="checkbox" id="wc-no-more" /> 以后不用弹出此提示（可在「设置 → 软件显示」重新开启）
      </label>
    `;
    const okBtn = document.createElement("button");
    okBtn.className = "btn btn-primary";
    okBtn.textContent = "确定";
    okBtn.onclick = async () => {
      if (body.querySelector("#wc-no-more")?.checked && state.profile) {
        state.profile.settings.alertFileComplete = false;
        await invoke("save_profile_config", { profile: state.profile, persistToDisk: true, onlySection: "settings" }).catch(() => {});
      }
      close();
    };
    foot.appendChild(okBtn);
  });
}

let fetchingTraceRunId = 0;

function applyTelemetry(tel) {
  state.lastTel = tel;
  const pill = document.getElementById("top-conn-pill");
  const pillTxt = document.getElementById("top-conn-text");
  const connBtn = document.getElementById("btn-connect");
  if (tel.portOpen) {
    pill.classList.add("online");
    pillTxt.textContent = `已连接 ${tel.portName.replace(" (无串口模拟演练)", "")}`;
    connBtn.textContent = "断开";
    connBtn.classList.remove("btn-primary");
  } else {
    pill.classList.remove("online");
    pillTxt.textContent = "未连接";
    connBtn.textContent = "连接";
    connBtn.classList.add("btn-primary");
  }
  const portSel = document.getElementById("dev-port-select");
  const baudSel = document.getElementById("dev-baud-select");
  const refreshPortBtn = document.getElementById("btn-refresh-ports");
  if (portSel) portSel.disabled = !!tel.portOpen;
  if (baudSel) baudSel.disabled = !!tel.portOpen;
  if (refreshPortBtn) refreshPortBtn.disabled = !!tel.portOpen;

  const manualDisabled = !tel.portOpen || !!tel.isStreaming;
  document.querySelectorAll("#manual-jog-card button:not(#btn-quick-sim), #manual-jog-card input").forEach((el) => {
    el.disabled = manualDisabled;
  });

  document.getElementById("dev-status-line").textContent = `状态：${tel.statusText}`;
  // 连上后在状态栏右侧显示固件版本
  const fwText = tel.portOpen && tel.firmwareVersion ? `固件版本：${tel.firmwareVersion}` : "";
  const fwEl = document.getElementById("status-fw");
  if (fwEl && fwEl.textContent !== fwText) {
    fwEl.textContent = fwText;
    fwEl.style.display = fwText ? "" : "none";
    document.getElementById("status-fw-sep").style.display = fwText ? "" : "none";
  }

  if (tel.grblLockedBachin) {
    state.grblLockedBachin = true;
    if (state.profile?.grbl) {
      state.profile.grbl.type = "Servo_bachin";
    }
  }
  if (state.profile?.grbl) {
    if (typeof tel.grblPenUpPos === "number") state.profile.grbl.penUpPos = tel.grblPenUpPos;
    if (typeof tel.grblPenDownPos === "number") state.profile.grbl.penDownPos = tel.grblPenDownPos;
    if (typeof tel.grblEcoServo === "boolean") state.profile.grbl.ecoServo = tel.grblEcoServo;
  }

  const logEl = document.getElementById("serial-log");
  if (Array.isArray(tel.logs)) {
    const joined = tel.logs.length ? tel.logs.slice(-100).join("\n") : "就绪。";
    if (logEl.textContent !== joined) {
      logEl.textContent = joined;
      logEl.scrollTop = logEl.scrollHeight;
    }
  }

  renderQueueList(tel.queue);
  const qStartBtn = document.getElementById("btn-queue-start");
  if (qStartBtn) {
    qStartBtn.disabled = !tel.portOpen || !!tel.isStreaming || !(tel.queue && tel.queue.length);
    qStartBtn.textContent = tel.queueRunning ? "队列运行中" : "启动队列";
  }
  const qSetCopiesBtn = document.getElementById("btn-q-setcopies");
  if (qSetCopiesBtn) qSetCopiesBtn.disabled = !!tel.queueRunning;
  const clearExtBtn = document.getElementById("btn-clear-ext-gcode");
  if (clearExtBtn) clearExtBtn.disabled = !state.extGcodeName;

  const dock = document.getElementById("write-dock");
  dock.classList.toggle("streaming", !!tel.isStreaming);
  document.getElementById("dock-pct").textContent = `${Math.round(tel.progressPct)}%`;
  document.getElementById("dock-progress").style.width = `${tel.progressPct}%`;
  if (tel.isStreaming) {
    document.getElementById("dock-elapsed").textContent = `已用时 ${fmtSec(tel.elapsedSec)}`;
    if (tel.etaTotalSec > 0) {
      document.getElementById("dock-eta").textContent = `预计总时 ${fmtSec(tel.etaTotalSec)}`;
    }
    state.liveStreamTrace.ackedLine = tel.ackedLine || 0;
    if (tel.streamRunId && tel.streamRunId !== state.liveStreamTrace.runId && fetchingTraceRunId !== tel.streamRunId) {
      fetchingTraceRunId = tel.streamRunId;
      invoke("get_active_stream_trace")
        .then((tr) => {
          state.liveStreamTrace = { ...tr, ackedLine: tel.ackedLine || 0 };
          stageCanvas?.setLiveStreamTrace(tr.runId, tr.segs, state.liveStreamTrace.ackedLine);
        })
        .catch(() => {})
        .finally(() => { if (fetchingTraceRunId === tel.streamRunId) fetchingTraceRunId = 0; });
    } else {
      stageCanvas?.updateLiveStreamAcked(tel.ackedLine || 0);
    }
  } else {
    document.getElementById("dock-elapsed").textContent = "已用时 00:00:00";
    document.getElementById("dock-eta").textContent = `预计用时 ${fmtSec(state.lastStats?.estSeconds || 0)}`;
    if (state.liveStreamTrace.runId !== 0) {
      state.liveStreamTrace.runId = 0;
      state.liveStreamTrace.ackedLine = 0;
      stageCanvas?.clearLiveStreamTrace();
    }
  }

  document.getElementById("btn-start-write").disabled = !tel.portOpen || !!tel.isStreaming;
  const pauseBtn = document.getElementById("btn-pause-write");
  pauseBtn.disabled = !tel.isStreaming;
  pauseBtn.innerHTML = tel.isPaused ? `${icon("play", 12)}<span>继续书写</span>` : `${icon("pause", 12)}<span>暂停</span>`;
  document.getElementById("btn-stop-write").disabled = !tel.isStreaming && !tel.waitingPaperChange;

  if (tel.waitingPaperChange && !state.paperChangePromptOpen) {
    openPaperChangePromptModal();
  }

  if (tel.justCompleted && !tel.waitingPaperChange && !tel.queueRunning) {
    if (state.autoShutdownAfterWrite) {
      openShutdownCountdownModal();
    } else if (state.profile?.settings?.alertFileComplete !== false) {
      openWriteCompleteModal();
    }
  }

  if (tel.lastAlert) {
    toast(tel.lastAlert);
  }
}

async function doExportGcode(allPages) {
  await flushPendingRender();
  const fp = await invoke("pick_save_file", {
    title: allPages ? "选择多页 G-code 文件名前缀" : "导出 G-code 文件",
    defaultName: "workshop.gcode",
    extension: "gcode",
  });
  if (!fp) return;
  try {
    const written = await invoke("export_gcode", { path: fp, allPages, activePage: state.activePage });
    toast(`已导出 ${written.length} 份 G-code 文件`);
  } catch (e) {
    toast(String(e));
  }
}

function hideContextMenu() {
  document.getElementById("stage-ctx-menu")?.classList.remove("open");
}

function showContextMenu(clientX, clientY, sel, extraCtx = {}) {
  const menu = document.getElementById("stage-ctx-menu");
  if (!menu) return;
  const ctxMode = extraCtx.mode ?? state.activeMode;

  if (ctxMode === 1) {
    const hasSel = state.wordUi.selStart < state.wordUi.selEnd;
    menu.innerHTML = `
      <button class="ctx-item" id="cm-w-cut" ${hasSel ? "" : "disabled"} type="button">
        <span class="ctx-item-left">${icon("cut", 14)}<span>剪切选中文字</span></span><span class="ctx-item-kbd">Ctrl+X</span>
      </button>
      <button class="ctx-item" id="cm-w-copy" ${hasSel ? "" : "disabled"} type="button">
        <span class="ctx-item-left">${icon("copy", 14)}<span>复制选中文字</span></span><span class="ctx-item-kbd">Ctrl+C</span>
      </button>
      <button class="ctx-item" id="cm-w-paste" type="button">
        <span class="ctx-item-left">${icon("paste", 14)}<span>粘贴到光标处</span></span><span class="ctx-item-kbd">Ctrl+V</span>
      </button>
      <button class="ctx-item" id="cm-w-all" type="button">
        <span class="ctx-item-left">${icon("layers", 14)}<span>全选全文</span></span><span class="ctx-item-kbd">Ctrl+A</span>
      </button>
      <div class="menu-sep"></div>
      <button class="ctx-item danger" id="cm-w-del" ${hasSel ? "" : "disabled"} type="button">
        <span class="ctx-item-left">${icon("trash", 14)}<span>删除选中文字</span></span><span class="ctx-item-kbd">Del</span>
      </button>
    `;
    menu.classList.add("open");
    menu.style.left = `${Math.max(8, Math.min(clientX, window.innerWidth - 208))}px`;
    menu.style.top = `${Math.max(8, Math.min(clientY, window.innerHeight - 240))}px`;
    menu.querySelector("#cm-w-cut").onclick = async () => {
      hideContextMenu();
      if (!hasSel) return;
      const s = state.wordUi.selStart;
      const ed = state.wordUi.selEnd;
      const sub = (state.wordUi.plainText || "").slice(s, ed);
      if (sub) await navigator.clipboard.writeText(sub).catch(() => {});
      applyWordAction({ op: "deleteRange", start: s, end: ed }).catch(() => {});
    };
    menu.querySelector("#cm-w-copy").onclick = async () => {
      hideContextMenu();
      const sub = (state.wordUi.plainText || "").slice(state.wordUi.selStart, state.wordUi.selEnd);
      if (sub) await navigator.clipboard.writeText(sub).catch(() => {});
      toast("已复制选中文字");
    };
    menu.querySelector("#cm-w-paste").onclick = async () => {
      hideContextMenu();
      try {
        const clip = await navigator.clipboard.readText();
        if (clip) {
          await applyWordAction({
            op: "insertText",
            pos: state.wordUi.cursor,
            selStart: state.wordUi.selStart,
            selEnd: state.wordUi.selEnd,
            text: clip,
            charSpaceMm: numOr(state.wordParams.charSpaceMm, 1.0),
            textSizePct: numOr(state.wordParams.textSizePct, 100),
          });
        }
      } catch { toast("无法读取剪贴板，请直接按 Ctrl+V"); }
    };
    menu.querySelector("#cm-w-all").onclick = () => {
      hideContextMenu();
      const total = state.wordUi.pageGeom?.totalChars || (state.wordUi.plainText || "").length;
      applyWordAction({ op: "selectOrMove", activePage: state.activePage, cursor: total, selStart: 0, selEnd: total }).catch(() => {});
    };
    menu.querySelector("#cm-w-del").onclick = () => {
      hideContextMenu();
      if (hasSel) applyWordAction({ op: "deleteRange", start: state.wordUi.selStart, end: state.wordUi.selEnd }).catch(() => {});
    };
    return;
  }

  if (ctxMode === 3) {
    const gr = extraCtx.gridRow;
    const hitLine = typeof gr === "number"
      ? state.lastGridLineInfos.find((li) => li.page === state.activePage && li.rowInPage === gr)
      : null;
    const hasCustom = Object.keys(state.gridParams.customLineOffsets || {}).length > 0
      || Object.keys(state.gridParams.customStartOffsets || {}).length > 0;
    menu.innerHTML = `
      <button class="ctx-item" id="cm-g-line" ${hitLine ? "" : "disabled"} type="button">
        <span class="ctx-item-left">${icon("edit", 14)}<span>${hitLine ? `编辑第 ${gr + 1} 行格式…` : "该行暂无正文字符"}</span></span><span></span>
      </button>
      <button class="ctx-item" id="cm-g-reset" ${hasCustom ? "" : "disabled"} type="button">
        <span class="ctx-item-left">${icon("refresh", 14)}<span>清除全篇单行格式微调</span></span><span></span>
      </button>
    `;
    menu.classList.add("open");
    menu.style.left = `${Math.max(8, Math.min(clientX, window.innerWidth - 220))}px`;
    menu.style.top = `${Math.max(8, Math.min(clientY, window.innerHeight - 140))}px`;
    menu.querySelector("#cm-g-line").onclick = () => {
      hideContextMenu();
      if (!hitLine) return;
      const useStartKey = typeof hitLine.startOffset === "number" && hitLine.startOffset >= 0;
      const curOff = useStartKey
        ? (state.gridParams.customStartOffsets?.[hitLine.startOffset] ?? hitLine.offset ?? 0)
        : (state.gridParams.customLineOffsets?.[hitLine.lineIndex] ?? hitLine.offset ?? 0);
      openGridLineModal(modalCtx(), gr, hitLine, intOr(state.gridParams.cols, 20), curOff, (nextOff) => {
        if (useStartKey) {
          state.gridParams.customStartOffsets = { ...(state.gridParams.customStartOffsets || {}), [hitLine.startOffset]: nextOff };
          if (state.gridParams.customLineOffsets) delete state.gridParams.customLineOffsets[hitLine.lineIndex];
        } else {
          state.gridParams.customLineOffsets = { ...(state.gridParams.customLineOffsets || {}), [hitLine.lineIndex]: nextOff };
        }
        refreshActiveMode();
      });
    };
    menu.querySelector("#cm-g-reset").onclick = () => {
      hideContextMenu();
      state.gridParams.customLineOffsets = {};
      state.gridParams.customStartOffsets = {};
      refreshActiveMode();
      toast("已恢复全部行的默认段落对齐");
    };
    return;
  }

  const isSheet = sel?.kind === "sheet";
  const hitCell = extraCtx.hitCell;
  const hasBg = !!state.excelSnap?.bgImage;
  const borderOn = !!sel?.raw?.outputBorder;
  menu.innerHTML = `
    <button class="ctx-item" id="cm-edit" ${sel && !sel.locked ? "" : "disabled"} type="button">
      <span class="ctx-item-left">${icon("edit", 14)}<span>编辑元素内容</span></span><span class="ctx-item-kbd">双击</span>
    </button>
    ${isSheet ? `
      <button class="ctx-item" id="cm-edit-cell" ${!sel.locked && hitCell ? "" : "disabled"} type="button">
        <span class="ctx-item-left">${icon("addSheet", 14)}<span>编辑当前格${hitCell ? ` (R${hitCell.row + 1}C${hitCell.col + 1})` : ""}</span></span><span></span>
      </button>
      <button class="ctx-item" id="cm-auto-align" ${!sel.locked && hasBg ? "" : "disabled"} type="button">
        <span class="ctx-item-left">${icon("target", 14)}<span>自动对齐到底图表格</span></span><span></span>
      </button>
      <button class="ctx-item" id="cm-sheet-border" ${!sel.locked ? "" : "disabled"} type="button">
        <span class="ctx-item-left">${icon("grid", 14)}<span>${borderOn ? "取消输出表格边框" : "输出表格边框"}</span></span><span></span>
      </button>
      <button class="ctx-item" id="cm-sheet-batch" type="button">
        <span class="ctx-item-left">${icon("listQueue", 14)}<span>多表批量导出 G-code…</span></span><span></span>
      </button>
      <button class="ctx-item" id="cm-sheet-export-xlsx" type="button">
        <span class="ctx-item-left">${icon("download", 14)}<span>导出 Excel (.xlsx)…</span></span><span></span>
      </button>
    ` : ""}
    <button class="ctx-item" id="cm-cut" ${sel && !sel.locked ? "" : "disabled"} type="button">
      <span class="ctx-item-left">${icon("cut", 14)}<span>剪切元素</span></span><span class="ctx-item-kbd">Ctrl+X</span>
    </button>
    <button class="ctx-item" id="cm-copy" ${sel ? "" : "disabled"} type="button">
      <span class="ctx-item-left">${icon("copy", 14)}<span>复制元素</span></span><span class="ctx-item-kbd">Ctrl+C</span>
    </button>
    <button class="ctx-item" id="cm-paste" ${state.clipboardElement ? "" : "disabled"} type="button">
      <span class="ctx-item-left">${icon("paste", 14)}<span>粘贴元素</span></span><span class="ctx-item-kbd">Ctrl+V</span>
    </button>
    <button class="ctx-item" id="cm-dup" ${sel ? "" : "disabled"} type="button">
      <span class="ctx-item-left">${icon("duplicate", 14)}<span>克隆副本</span></span><span class="ctx-item-kbd">Ctrl+D</span>
    </button>
    <div class="menu-sep"></div>
    <button class="ctx-item" id="cm-front" ${sel ? "" : "disabled"} type="button">
      <span class="ctx-item-left">${icon("bringFront", 14)}<span>置于顶层</span></span><span></span>
    </button>
    <button class="ctx-item" id="cm-back" ${sel ? "" : "disabled"} type="button">
      <span class="ctx-item-left">${icon("sendBack", 14)}<span>置于底层</span></span><span></span>
    </button>
    <button class="ctx-item" id="cm-lock" ${sel ? "" : "disabled"} type="button">
      <span class="ctx-item-left">${icon(sel?.locked ? "unlock" : "lock", 14)}<span>${sel?.locked ? "解锁位置" : "锁定位置"}</span></span><span></span>
    </button>
    <div class="menu-sep"></div>
    <button class="ctx-item danger" id="cm-del" ${sel && !sel.locked ? "" : "disabled"} type="button">
      <span class="ctx-item-left">${icon("trash", 14)}<span>删除元素</span></span><span class="ctx-item-kbd">Del</span>
    </button>
  `;
  menu.classList.add("open");
  const x = Math.min(clientX, window.innerWidth - 232);
  const y = Math.min(clientY, window.innerHeight - (isSheet ? 480 : 380));
  menu.style.left = `${Math.max(8, x)}px`;
  menu.style.top = `${Math.max(8, y)}px`;

  menu.querySelector("#cm-edit").onclick = () => { hideContextMenu(); if (sel) openEditorForElement(sel); };
  const cellBtn = menu.querySelector("#cm-edit-cell");
  if (cellBtn && sel && hitCell) {
    cellBtn.onclick = () => {
      hideContextMenu();
      openSheetCellModal(modalCtx(), sel, hitCell.row, hitCell.col, (snap) => applyExcelSnapshotToUi(snap, true));
    };
  }
  const alignBtn = menu.querySelector("#cm-auto-align");
  if (alignBtn && sel) {
    alignBtn.onclick = async () => {
      hideContextMenu();
      try {
        const snap = await invoke("excel_auto_align_sheet", { id: sel.id });
        applyExcelSnapshotToUi(snap, true);
        toast("已按底图表格框线自动对齐位置与行列宽高");
      } catch (e) { toast(String(e)); }
    };
  }
  const borderBtn = menu.querySelector("#cm-sheet-border");
  if (borderBtn && sel) {
    borderBtn.onclick = async () => {
      hideContextMenu();
      try {
        const snap = await invoke("excel_toggle_sheet_border", { id: sel.id });
        applyExcelSnapshotToUi(snap, true);
        toast(borderOn ? "已取消输出表格边框" : "已开启输出表格边框");
      } catch (e) { toast(String(e)); }
    };
  }
  const batchBtn = menu.querySelector("#cm-sheet-batch");
  if (batchBtn && sel) {
    batchBtn.onclick = async () => {
      hideContextMenu();
      await runBatchExportForSheet(modalCtx(), sel.id, sel.raw?.redOnly !== false);
    };
  }
  const xlsxBtn = menu.querySelector("#cm-sheet-export-xlsx");
  if (xlsxBtn && sel) {
    xlsxBtn.onclick = async () => {
      hideContextMenu();
      const raw = sel.raw || {};
      const allData = Array.isArray(raw.allData) ? raw.allData : (Array.isArray(raw.data) ? raw.data : []);
      const merges = Array.isArray(raw.allCellRange) ? raw.allCellRange : (Array.isArray(raw.cellRange) ? raw.cellRange : []);
      const colWidthsPx = Array.isArray(raw.cellWidth) ? raw.cellWidth : [];
      const rowHeightsPx = Array.isArray(raw.allRowHeights) && raw.allRowHeights.length === allData.length
        ? raw.allRowHeights
        : (Array.isArray(raw.cellHeight) ? raw.cellHeight : []);
      const fp = await invoke("pick_save_file", {
        title: "导出 Excel (.xlsx)",
        defaultName: `${sel.name || "表格"}.xlsx`,
        extension: "xlsx",
        purpose: "excel",
      });
      if (!fp) return;
      try {
        const saved = await invoke("excel_export_xlsx", {
          req: { path: fp, allData, merges, colWidthsPx, rowHeightsPx },
        });
        toast(`导出成功！${saved}`);
      } catch (e) { toast(String(e)); }
    };
  }
  menu.querySelector("#cm-cut").onclick = () => { hideContextMenu(); document.getElementById("tb-cut").click(); };
  menu.querySelector("#cm-copy").onclick = () => { hideContextMenu(); document.getElementById("tb-copy").click(); };
  menu.querySelector("#cm-paste").onclick = () => { hideContextMenu(); document.getElementById("tb-paste").click(); };
  menu.querySelector("#cm-dup").onclick = () => { hideContextMenu(); document.getElementById("tb-dup").click(); };
  menu.querySelector("#cm-front").onclick = () => { hideContextMenu(); document.getElementById("tb-front").click(); };
  menu.querySelector("#cm-back").onclick = () => { hideContextMenu(); document.getElementById("tb-back").click(); };
  menu.querySelector("#cm-lock").onclick = () => { hideContextMenu(); document.getElementById("tb-lock").click(); };
  menu.querySelector("#cm-del").onclick = () => { hideContextMenu(); document.getElementById("tb-del").click(); };
}

function injectStaticIcons() {
  document.getElementById("brand-icon").innerHTML = icon("brandPen", 16);
  document.getElementById("btn-hide-tray").innerHTML = icon("tray", 15);
  document.getElementById("btn-toggle-left").innerHTML = icon("panelLeft", 15);
  document.getElementById("btn-toggle-right").innerHTML = icon("panelRight", 15);
  document.getElementById("ico-refresh-preview").innerHTML = icon("refresh", 13);

  document.getElementById("tb-undo").innerHTML = `${icon("undo", 14)}<span>撤销</span>`;
  document.getElementById("tb-redo").innerHTML = `${icon("redo", 14)}<span>重做</span>`;
  document.getElementById("tb-edit").innerHTML = `${icon("edit", 14)}<span>编辑</span>`;
  document.getElementById("tb-cut").innerHTML = `${icon("cut", 14)}<span>剪切</span>`;
  document.getElementById("tb-copy").innerHTML = `${icon("copy", 14)}<span>复制</span>`;
  document.getElementById("tb-paste").innerHTML = `${icon("paste", 14)}<span>粘贴</span>`;
  document.getElementById("tb-dup").innerHTML = `${icon("duplicate", 14)}<span>副本</span>`;
  document.getElementById("tb-front").innerHTML = icon("bringFront", 15);
  document.getElementById("tb-back").innerHTML = icon("sendBack", 15);
  document.getElementById("tb-lock").innerHTML = `${icon("lock", 14)}<span>锁定</span>`;
  document.getElementById("tb-del").innerHTML = `${icon("trash", 14)}<span>删除</span>`;

  document.getElementById("vb-zoom-out").innerHTML = icon("zoomOut", 15);
  document.getElementById("vb-zoom-in").innerHTML = icon("zoomIn", 15);
  document.getElementById("vb-fit").innerHTML = `${icon("fit", 14)}<span>适应页面</span>`;
  document.getElementById("vb-rot90").innerHTML = `${icon("refresh", 14)}<span>旋转90°</span>`;
  document.getElementById("vb-rot180").innerHTML = `${icon("flip", 14)}<span>旋转180°</span>`;
  document.getElementById("vb-rulers").innerHTML = `${icon("ruler", 14)}<span>标尺</span>`;
  document.getElementById("vb-grid").innerHTML = `${icon("grid", 14)}<span>网格</span>`;
  document.getElementById("vb-sim").innerHTML = `${icon("routePlay", 14)}<span>走刀模拟</span>`;
  document.getElementById("vb-prev-page").innerHTML = icon("chevronLeft", 15);
  document.getElementById("vb-next-page").innerHTML = icon("chevronRight", 15);

  document.getElementById("sim-play").innerHTML = `${icon("play", 13)}<span>播放</span>`;
  document.getElementById("sim-close").innerHTML = icon("close", 15);

  document.getElementById("ico-dev-cpu").innerHTML = icon("cpu", 14);
  document.getElementById("btn-refresh-ports").innerHTML = icon("refresh", 14);
  document.querySelectorAll("[data-jico]").forEach((el) => {
    el.innerHTML = icon(el.dataset.jico, 14);
  });
  document.getElementById("ico-terminal").innerHTML = icon("terminal", 14);
  document.getElementById("ico-queue").innerHTML = icon("listQueue", 14);
  document.getElementById("ico-console-chev").innerHTML = icon("chevronDown", 14);
  document.getElementById("ico-write-play").innerHTML = icon("play", 14);
}

async function bootstrap() {
  injectStaticIcons();
  const wordImeEl = document.getElementById("word-ime-input");

  stageCanvas = new WorkshopCanvas(document.getElementById("stage-canvas"), {
    onZoomChange: (z) => {
      document.getElementById("vb-zoom-label").textContent = `${Math.round(z * 100)}%`;
    },
    onAutoFitChange: (fit) => {
      document.getElementById("vb-fit").classList.toggle("active", fit);
    },
    onMouseCoords: (mx, my) => {
      document.getElementById("status-coords").textContent = mx === null
        ? "X —   Y —"
        : `X ${mx.toFixed(1).padStart(5, " ")}   Y ${my.toFixed(1).padStart(5, " ")} mm`;
    },
    onLiveTransform: (el) => {
      syncInspectorValuesInPlace(el);
    },
    onSelectionChange: (el) => {
      const selPill = document.getElementById("status-selection");
      if (el) {
        selPill.style.display = "inline-flex";
        selPill.textContent = `已选 ${el.name} (${el.wMm.toFixed(1)}×${el.hMm.toFixed(1)}mm)`;
      } else {
        selPill.style.display = "none";
      }
      syncToolbarState();
      if (state.activeMode === 2) renderSidePanel(false);
    },
    onSimStateChange: (active, playing, progress) => {
      document.getElementById("sim-bar").classList.toggle("open", active);
      document.getElementById("vb-sim").classList.toggle("active", active);
      document.getElementById("sim-play").innerHTML = playing
        ? `${icon("pause", 13)}<span>暂停</span>`
        : `${icon("play", 13)}<span>${progress >= 0.999 ? "重播" : "播放"}</span>`;
      document.getElementById("sim-scrub").value = String(Math.round(progress * 1000));
      document.getElementById("sim-readout").textContent = `${Math.round(progress * 100)}%`;
    },
    onOriginDragEnd: async (xMm, yMm) => {
      try {
        const snap = await invoke("excel_set_origin_offset", { xMm, yMm });
        applyExcelSnapshotToUi(snap, true);
        toast(`坐标原点偏移 X ${xMm.toFixed(1)} mm，Y ${yMm.toFixed(1)} mm（随模板保存，影响书写位置）`);
      } catch (e) {
        toast(String(e));
      }
    },
    onCommitTransform: async (id, op) => {
      try {
        const snap = await invoke("excel_transform_box", { id, op });
        applyExcelSnapshotToUi(snap, true);
      } catch (e) {
        toast(String(e));
        refreshActiveMode();
      }
    },
    onSheetDividerResize: async (el, colWidthsPx, pageRowHeightsPx) => {
      const raw = el?.raw || {};
      const pi = raw.pageInfo || {};
      const allData = Array.isArray(raw.allData) ? raw.allData : (Array.isArray(raw.data) ? raw.data : []);
      if (!allData.length) return;
      const pln = Math.max(0, intOr(raw.pageLineNum, 0));
      const pIdx = Math.max(0, intOr(raw.pageIndex, 0));
      const rowOffset = (pln > 0 && pln < allData.length) ? pIdx * pln : 0;
      const fullHeights = Array.isArray(raw.allRowHeights) && raw.allRowHeights.length === allData.length
        ? [...raw.allRowHeights]
        : (Array.isArray(raw.cellHeight) && raw.cellHeight.length === allData.length
          ? [...raw.cellHeight]
          : allData.map(() => 36));
      for (let i = 0; i < pageRowHeightsPx.length; i++) {
        if (rowOffset + i < fullHeights.length) fullHeights[rowOffset + i] = pageRowHeightsPx[i];
      }
      const merges = Array.isArray(raw.allCellRange) ? raw.allCellRange : (Array.isArray(raw.cellRange) ? raw.cellRange : []);
      const fonts = Array.isArray(pi.fontPath) && pi.fontPath.length ? pi.fontPath : effectiveFonts([]);
      const chances = effectiveChances(fonts, pi.fontChance);
      try {
        const snap = await invoke("excel_upsert_sheet", {
          req: {
            id: el.id,
            name: el.name || "表格",
            xMm: el.xMm,
            yMm: el.yMm,
            rotationDeg: el.rotationDeg || 0,
            colWidthsPx,
            rowHeightsPx: fullHeights,
            allData,
            merges,
            outputBorder: !!raw.outputBorder,
            autoGp: false,
            gpNum: 1,
            pageLineNum: pln,
            pageIndex: pIdx,
            fontSizeMm: Math.max(0.1, numOr(pi.lineGap, 5.5)),
            spaceMm: numOr(pi.space, 1.0),
            lineGapOffsetMm: numOr(pi.lineGapOffset, 1.0),
            cellRotationDeg: numOr(pi.rotation, 0),
            alignOffsetX: numOr(pi.alignOffsetX, 0),
            alignOffsetXMax: numOr(pi.alignOffsetXMax, 0),
            alignOffsetY: numOr(pi.alignOffsetY, 0),
            alignOffsetYMax: numOr(pi.alignOffsetYMax, 0),
            contentAlign: pi.contentAlign || "Center",
            fonts,
            chances,
            redOnly: typeof raw.redOnly === "boolean" ? raw.redOnly : null,
            formatAll: false,
          },
        });
        applyExcelSnapshotToUi(snap, true);
      } catch (e) {
        toast(String(e));
        refreshActiveMode();
      }
    },
    onEditElement: (el) => openEditorForElement(el),
    onContextMenu: (cx, cy, sel, extraCtx) => showContextMenu(cx, cy, sel, extraCtx),
    onDismissContextMenu: () => hideContextMenu(),
    onWordFocus: () => {
      if (wordImeEl) {
        wordImeEl.value = "";
        wordImeEl.focus({ preventScroll: true });
      }
    },
    onWordSelectionCommit: (cursor, selStart, selEnd) => {
      state.wordUi.cursor = cursor;
      state.wordUi.selStart = selStart;
      state.wordUi.selEnd = selEnd;
      applyWordAction({ op: "selectOrMove", activePage: state.activePage, cursor, selStart, selEnd }).catch(() => {});
      if (wordImeEl) wordImeEl.focus({ preventScroll: true });
    },
  });

  // 文字页画布隐藏 IME 输入框：捕获中英文输入法打字、退格、删除、回车、Tab 与快捷键
  if (wordImeEl) {
    let imeComposing = false;
    wordImeEl.addEventListener("focus", () => {
      if (stageCanvas) { stageCanvas.wordState.focused = true; stageCanvas.requestRender(); }
    });
    wordImeEl.addEventListener("blur", () => {
      if (stageCanvas) { stageCanvas.wordState.focused = false; stageCanvas.requestRender(); }
    });
    wordImeEl.addEventListener("compositionstart", () => { imeComposing = true; });
    wordImeEl.addEventListener("compositionend", () => {
      imeComposing = false;
      const typed = wordImeEl.value;
      wordImeEl.value = "";
      if (typed && state.activeMode === 1) {
        applyWordAction({
          op: "insertText",
          pos: state.wordUi.cursor,
          selStart: state.wordUi.selStart,
          selEnd: state.wordUi.selEnd,
          text: typed,
          charSpaceMm: numOr(state.wordParams.charSpaceMm, 1.0),
          textSizePct: numOr(state.wordParams.textSizePct, 100),
        }).catch((err) => toast(String(err)));
      }
    });
    wordImeEl.addEventListener("input", () => {
      if (imeComposing) return;
      const typed = wordImeEl.value;
      wordImeEl.value = "";
      if (typed && state.activeMode === 1) {
        applyWordAction({
          op: "insertText",
          pos: state.wordUi.cursor,
          selStart: state.wordUi.selStart,
          selEnd: state.wordUi.selEnd,
          text: typed,
          charSpaceMm: numOr(state.wordParams.charSpaceMm, 1.0),
          textSizePct: numOr(state.wordParams.textSizePct, 100),
        }).catch((err) => toast(String(err)));
      }
    });
    wordImeEl.addEventListener("keydown", async (e) => {
      if (imeComposing || state.activeMode !== 1) return;
      const mod = e.ctrlKey || e.metaKey;
      const k = e.key.toLowerCase();
      // 隐藏 IME 文本框聚焦时仍透传文件级快捷键（Ctrl+N/O/S/E）
      if (mod && k === "n") {
        e.preventDefault();
        document.getElementById("menu-new-tpl").click();
        return;
      }
      if (mod && k === "o") {
        e.preventDefault();
        document.getElementById("menu-open-file").click();
        return;
      }
      if (mod && k === "s") {
        e.preventDefault();
        if (e.shiftKey) document.getElementById("menu-save-tpl-as").click();
        else document.getElementById("menu-save-word").click();
        return;
      }
      if (mod && k === "e") {
        e.preventDefault();
        if (e.shiftKey) document.getElementById("menu-export-dialog").click();
        else doExportGcode(false);
        return;
      }
      if (mod && k === "a") {
        e.preventDefault();
        const total = state.wordUi.pageGeom?.totalChars || 0;
        applyWordAction({ op: "selectOrMove", activePage: state.activePage, cursor: total, selStart: 0, selEnd: total }).catch(() => {});
        return;
      }
      if (mod && k === "c") {
        if (state.wordUi.selStart < state.wordUi.selEnd) {
          e.preventDefault();
          const sub = (state.wordUi.plainText || "").slice(state.wordUi.selStart, state.wordUi.selEnd);
          if (sub) await navigator.clipboard.writeText(sub).catch(() => {});
          toast("已复制选中文字");
        }
        return;
      }
      if (mod && k === "x") {
        if (state.wordUi.selStart < state.wordUi.selEnd) {
          e.preventDefault();
          const sub = (state.wordUi.plainText || "").slice(state.wordUi.selStart, state.wordUi.selEnd);
          if (sub) await navigator.clipboard.writeText(sub).catch(() => {});
          applyWordAction({ op: "deleteRange", start: state.wordUi.selStart, end: state.wordUi.selEnd }).catch(() => {});
        }
        return;
      }
      if (e.key === "Backspace") {
        e.preventDefault();
        applyWordAction({ op: "backspace", cursor: state.wordUi.cursor, selStart: state.wordUi.selStart, selEnd: state.wordUi.selEnd }).catch(() => {});
      } else if (e.key === "Delete") {
        e.preventDefault();
        const s = state.wordUi.selStart;
        const ed = state.wordUi.selEnd;
        if (s < ed) applyWordAction({ op: "deleteRange", start: s, end: ed }).catch(() => {});
        else applyWordAction({ op: "deleteRange", start: state.wordUi.cursor, end: state.wordUi.cursor + 1 }).catch(() => {});
      } else if (e.key === "Enter") {
        e.preventDefault();
        applyWordAction({
          op: "insertText",
          pos: state.wordUi.cursor,
          selStart: state.wordUi.selStart,
          selEnd: state.wordUi.selEnd,
          text: "\n",
          charSpaceMm: numOr(state.wordParams.charSpaceMm, 1.0),
          textSizePct: numOr(state.wordParams.textSizePct, 100),
        }).catch(() => {});
      } else if (e.key === "Tab") {
        e.preventDefault();
        applyWordAction({
          op: "insertText",
          pos: state.wordUi.cursor,
          selStart: state.wordUi.selStart,
          selEnd: state.wordUi.selEnd,
          text: "\t",
          charSpaceMm: numOr(state.wordParams.charSpaceMm, 1.0),
          textSizePct: numOr(state.wordParams.textSizePct, 100),
        }).catch(() => {});
      } else if (e.key === "ArrowLeft") {
        e.preventDefault();
        const cur = state.wordUi.cursor;
        const anchor = state.wordUi.selStart < state.wordUi.selEnd
          ? (cur === state.wordUi.selStart ? state.wordUi.selEnd : state.wordUi.selStart)
          : cur;
        const next = Math.max(0, cur - 1);
        const s0 = e.shiftKey ? Math.min(anchor, next) : next;
        const s1 = e.shiftKey ? Math.max(anchor, next) : next;
        applyWordAction({ op: "selectOrMove", activePage: state.activePage, cursor: next, selStart: s0, selEnd: s1 }).catch(() => {});
      } else if (e.key === "ArrowRight") {
        e.preventDefault();
        const total = state.wordUi.pageGeom?.totalChars || 0;
        const cur = state.wordUi.cursor;
        const anchor = state.wordUi.selStart < state.wordUi.selEnd
          ? (cur === state.wordUi.selStart ? state.wordUi.selEnd : state.wordUi.selStart)
          : cur;
        const next = Math.min(total, cur + 1);
        const s0 = e.shiftKey ? Math.min(anchor, next) : next;
        const s1 = e.shiftKey ? Math.max(anchor, next) : next;
        applyWordAction({ op: "selectOrMove", activePage: state.activePage, cursor: next, selStart: s0, selEnd: s1 }).catch(() => {});
      }
    });
  }

  // 恢复外观与抽屉折叠偏好
  const savedTheme = getSavedTheme();
  applyTheme(!!savedTheme.dark, savedTheme.accent || "#2b59c3", !!savedTheme.whitePaper);
  if (localStorage.getItem("bh_leftCollapsed") === "1") togglePanel("left", true);
  if (localStorage.getItem("bh_rightCollapsed") === "1") togglePanel("right", true);

  document.getElementById("btn-toggle-left").onclick = () => togglePanel("left");
  document.getElementById("btn-toggle-right").onclick = () => togglePanel("right");
  document.getElementById("btn-theme-toggle").onclick = (e) => {
    const cur = getSavedTheme();
    transitionTheme(!cur.dark, e);
  };

  // 可折叠串口终端（默认展开，小屏可一键收起）
  document.getElementById("btn-toggle-console").onclick = () => {
    document.getElementById("console-card").classList.toggle("collapsed");
  };

  // 顶栏菜单悬停与点击平滑切换
  document.querySelectorAll(".menu-wrap").forEach((wrap) => {
    const trigger = wrap.querySelector(".menu-trigger");
    trigger.onclick = (e) => {
      e.stopPropagation();
      hideContextMenu();
      const wasOpen = wrap.classList.contains("open");
      document.querySelectorAll(".menu-wrap").forEach((w) => w.classList.remove("open"));
      if (!wasOpen) wrap.classList.add("open");
    };
    wrap.onmouseenter = () => {
      const anyOpen = document.querySelector(".menu-wrap.open");
      if (anyOpen && anyOpen !== wrap) {
        document.querySelectorAll(".menu-wrap").forEach((w) => w.classList.remove("open"));
        wrap.classList.add("open");
      }
    };
  });
  window.addEventListener("click", (e) => {
    document.querySelectorAll(".menu-wrap").forEach((w) => w.classList.remove("open"));
    if (!e.target?.closest?.("#stage-ctx-menu")) hideContextMenu();
  });

  const applyInitBundle = (bundle) => {
    state.fonts = bundle.fonts || [];
    state.derivedChars = bundle.derivedChars || [];
    state.machines = bundle.machines || [];
    state.profile = bundle.profile;
    state.wordPapers = bundle.wordPapers || [];
    if (bundle.ebbMaxPenValue) state.ebbMaxPenValue = bundle.ebbMaxPenValue;
    if (bundle.ebbMaxPenSpeed) state.ebbMaxPenSpeed = bundle.ebbMaxPenSpeed;
    state.wordSelectedPaper = state.wordPapers[0]?.name || "";
    stageCanvas.axes = bundle.profile.axes;

    const dlgFonts = bundle.profile?.fontsDialog?.fontsName;
    const dlgChances = bundle.profile?.fontsDialog?.chance;
    const initF = Array.isArray(dlgFonts) && dlgFonts.length ? [...dlgFonts] : (state.fonts[0] ? [state.fonts[0]] : []);
    const initC = Array.isArray(dlgChances) && dlgChances.length === initF.length ? [...dlgChances] : initF.map(() => 20);
    state.noteParams.fonts = [...initF]; state.noteParams.chances = [...initC];
    state.wordParams.fonts = [...initF]; state.wordParams.chances = [...initC];
    state.gridParams.fonts = [...initF]; state.gridParams.chances = [...initC];

    if (bundle.profile?.wordFormat) {
      const wf = bundle.profile.wordFormat;
      state.noteParams.autoGp = wf.autoGp !== false;
      state.noteParams.gpNum = intOr(wf.gpNum, 1);
      state.noteParams.firstLineAlign = wf.firstLineAlign || "LEFT";
      state.gridParams.autoGp = wf.autoGp !== false;
      state.gridParams.gpNum = intOr(wf.gpNum, 1);
      state.gridParams.firstLineAlign = wf.firstLineAlign || "LEFT";
    }
    if (bundle.wordPapers?.[0]) {
      const wp0 = bundle.wordPapers[0];
      Object.assign(state.wordParams, {
        pageWidthMm: wp0.pageWidth,
        pageHeightMm: wp0.pageHeight,
        leftGapMm: wp0.leftGap,
        rightGapMm: wp0.rightGap,
        topGapMm: wp0.topGap,
        bottomGapMm: wp0.bottomGap,
        lineNum: wp0.lineNum || 26,
      });
    }
    state.noteSelectedTpl = bundle.profile?.noteTemplates?.[0]?.name || "默认";
    state.gridSelectedTpl = bundle.profile?.gridTemplates?.[0]?.a || "默认";
    // 参数先按下拉框当前（第一个）模板填，再用页签存档覆盖
    if (bundle.profile?.noteTemplates?.[0]) applyNoteTemplate(state.noteParams, bundle.profile.noteTemplates[0]);
    if (bundle.profile?.gridTemplates?.[0]) applyGridTemplate(state.gridParams, bundle.profile.gridTemplates[0]);
    applySavedTabStates(bundle.tabStates);
    if (state.profile?.settings?.useSysDpi) {
      const sysDpi = Math.max(72, Math.round(96 * (window.devicePixelRatio || 1)));
      if (state.profile.settings.dpi !== sysDpi) {
        state.profile.settings.dpi = sysDpi;
        invoke("save_profile_config", { profile: state.profile, persistToDisk: false }).catch(() => {});
      }
    }
  };

  // 初始化后端状态与字体真迹目录缓存
  const init = await invoke("get_init_state");
  applyInitBundle(init);

  // 异步预热手写字体目录元数据，使侧栏直接展示真实中文书法名
  ensureFontCatalog(invoke).then(() => {
    if (state.activeMode !== 2) renderSidePanel(false);
  });

  document.getElementById("dev-machine-label").textContent = init.profile.machine.name || "默认写字机";
  document.getElementById("api-badge").textContent = init.apiBound ? `API :${init.apiPort}` : `API :${init.apiPort} 占用`;
  document.getElementById("status-info").textContent = `字体库 ${state.fonts.length} 款   机型 ${init.profile.machine.name || "默认"}`;

  const syncControllerControls = (prof) => {
    const baudSel = document.getElementById("dev-baud-select");
    const cfgBaud = String(prof?.controller?.baud || "").trim();
    if (baudSel && cfgBaud) {
      if (!Array.from(baudSel.options).some((o) => o.value === cfgBaud)) {
        const opt = document.createElement("option");
        opt.value = cfgBaud;
        opt.textContent = `${cfgBaud} bps`;
        baudSel.insertBefore(opt, baudSel.querySelector('option[value="__custom__"]'));
      }
      baudSel.value = cfgBaud;
    }
    const portSel = document.getElementById("dev-port-select");
    const cfgPort = String(prof?.controller?.port || "").trim();
    if (portSel && cfgPort && Array.from(portSel.options).some((o) => o.value === cfgPort)) {
      portSel.value = cfgPort;
    }
    const jogInp = document.getElementById("jog-step");
    if (jogInp && typeof prof?.controller?.jogDist === "number" && prof.controller.jogDist > 0) {
      jogInp.value = String(prof.controller.jogDist);
      document.querySelectorAll("#jog-step-pills .step-pill").forEach((x) => {
        x.classList.toggle("active", Number(x.dataset.step) === Number(prof.controller.jogDist));
      });
    }
    const zJogInp = document.getElementById("z-jog-step");
    if (zJogInp && typeof prof?.advanced?.zJogStepp === "number" && prof.advanced.zJogStepp > 0) {
      zJogInp.value = String(prof.advanced.zJogStepp);
    }
    const mKind = prof?.machine?.type || "Grbl";
    const isKat = mKind === "K_AT";
    const isEbb = mKind === "Ebb";
    // 表格页坐标原点手柄：EBB 机型不能拖
    stageCanvas.originDragEnabled = !isEbb;
    const jogCard = document.getElementById("manual-jog-card");
    if (jogCard) jogCard.style.display = isKat ? "none" : "";
    document.querySelectorAll('[data-hide-ebb="1"]').forEach((el) => {
      el.style.display = isEbb ? "none" : "";
    });
    const sleepMenu = document.getElementById("menu-auto-sleep");
    if (sleepMenu) sleepMenu.style.display = isKat ? "none" : "";
    const chkSleep = document.getElementById("chk-auto-sleep");
    if (chkSleep) chkSleep.textContent = prof?.controller?.autoSleep ? "✓" : "";
    if (!state.lastTel?.portOpen) {
      document.querySelectorAll("#manual-jog-card button:not(#btn-quick-sim), #manual-jog-card input").forEach((el) => {
        el.disabled = true;
      });
    }
  };

  const populatePorts = (ports) => {
    const sel = document.getElementById("dev-port-select");
    sel.innerHTML = ports.map((p) => `<option value="${escHtml(p)}">${escHtml(p)}</option>`).join("");
  };
  populatePorts(init.ports || []);
  syncControllerControls(init.profile);

  buildModeRail();
  renderSidePanel(true);
  await refreshActiveMode();
  stageCanvas.fitToView(false);

  // default.properties 未定死机型时，先选机器再进程序
  if (init.startupMachinePick) {
    const before = state.profile?.machine?.name;
    const picked = await openStartupMachinePicker(modalCtx(), (machines, profile) => {
      applyMachineChange(machines, profile).catch(() => {});
    });
    if (picked?.machine?.name !== before) stageCanvas.fitToView(false);
  }

  // 检查自动备份恢复
  try {
    const pending = await invoke("excel_check_autosave");
    if (pending) {
      openModal("恢复未保存的内容", (body, foot, close, onClean) => {
        const countDesc = pending.count > 0 ? `共 <strong>${pending.count}</strong> 个元素` : "含画布底图与页面设置";
        const fromDesc = pending.fromOtherInstance ? "，来自上次未正常退出的另一个程序窗口" : "";
        body.innerHTML = `<div style="line-height:1.7;">发现未保存的表格内容（${pending.stamp}，${countDesc}${fromDesc}）。<br>是否恢复到当前画布？<br><span style="color:var(--muted, #888);">选「不恢复」会把它另存为备份文件，不会删除。</span></div>`;
        let decided = false;
        const backup = async (fromButton) => {
          if (decided) return;
          decided = true;
          // 按钮点的先关窗；从 onClean 来的窗已经在关，不能再调 close()，否则会把之后打开的别的弹窗关掉
          if (fromButton) close();
          try {
            const name = await invoke("excel_backup_autosave");
            if (name) toast(`已另存为备份：${name}`);
          } catch (e) { toast(String(e)); }
        };
        const discardBtn = document.createElement("button");
        discardBtn.className = "btn";
        discardBtn.textContent = "不恢复（另存为备份）";
        discardBtn.onclick = () => backup(true);
        const restoreBtn = document.createElement("button");
        restoreBtn.className = "btn btn-primary";
        restoreBtn.textContent = "恢复到画布";
        restoreBtn.onclick = async () => {
          if (decided) return;
          decided = true;
          close();
          try {
            const snap = await invoke("excel_restore_autosave");
            applyExcelSnapshotToUi(snap, true);
            stageCanvas.fitToView(true);
            toast("已恢复未保存的内容");
          } catch (e) { toast(String(e)); }
        };
        foot.appendChild(discardBtn);
        foot.appendChild(restoreBtn);
        // 点 × / Esc / 点遮罩关掉也按「不恢复」处理，
        // 否则本次运行会一直不开始自动保存
        onClean(() => { if (!decided) backup(false); });
      });
    }
  } catch {}

  // 外观菜单事件
  document.getElementById("menu-theme-light").onclick = (e) => transitionTheme(false, e);
  document.getElementById("menu-theme-dark").onclick = (e) => transitionTheme(true, e);
  document.getElementById("menu-toggle-white-paper").onclick = () => {
    const cur = getSavedTheme();
    applyTheme(!!cur.dark, cur.accent || "#2b59c3", !cur.whitePaper);
  };
  document.querySelectorAll(".swatch-dot").forEach((dot) => {
    dot.onclick = (e) => {
      e.stopPropagation();
      const cur = getSavedTheme();
      applyTheme(!!cur.dark, dot.dataset.accent, !!cur.whitePaper);
    };
  });

  // 文件菜单动作（新建、保存覆盖当前文件 vs 另存为、PDF 底图选页、高级导出）
  document.getElementById("menu-new-tpl").onclick = async () => {
    const hasWork = (state.excelSnap?.elements?.length || 0) > 0 || !!state.excelSnap?.bgImage;
    if (hasWork && !window.confirm("确定清空当前自由排版画布并新建空白模板吗？")) return;
    try {
      state.activeMode = 2;
      state.currentTemplatePath = "";
      buildModeRail();
      const snap = await invoke("excel_new_template");
      applyExcelSnapshotToUi(snap, true);
      stageCanvas.fitToView(true);
      setDocTitle("未命名画布");
      toast("已新建空白画布");
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("menu-open-tpl").onclick = async () => {
    const fp = await invoke("pick_open_file", { title: "打开排版模板 JSON", extensions: ["json"], purpose: "template" });
    if (!fp) return;
    // 画布上已有内容时问「是否清空当前内容？」，选否则把模板内容合并进来
    const hasWork = (state.excelSnap?.elements?.length || 0) > 0;
    const merge = hasWork && !window.confirm("是否清空当前内容？\n「确定」清空后打开模板；「取消」把模板里的内容合并到当前画布。");
    try {
      state.activeMode = 2;
      state.currentTemplatePath = fp;
      buildModeRail();
      const snap = await invoke("excel_load_template", { path: fp, merge });
      applyExcelSnapshotToUi(snap, true);
      stageCanvas.fitToView(true);
      // 模板里的字体不在字体目录里时提示
      if (Array.isArray(snap.missingFonts) && snap.missingFonts.length) {
        window.alert(`缺少字体，可能显示不正常。\n${snap.missingFonts.join("\n")}`);
      }
      setDocTitle(fp.split(/[\\/]/).pop());
    } catch (e) { toast(String(e)); }
  };
  const saveTemplateAs = async () => {
    const defName = state.currentTemplatePath ? state.currentTemplatePath.split(/[\\/]/).pop() : "template.json";
    const fp = await invoke("pick_save_file", { title: "模板另存为 JSON", defaultName: defName, extension: "json", purpose: "template" });
    if (!fp) return;
    try {
      await invoke("excel_save_template", { path: fp });
      state.currentTemplatePath = fp;
      state.lastAutosavedRevision = state.lastApiRevision;
      setDocTitle(fp.split(/[\\/]/).pop());
      document.getElementById("doc-sub").textContent = "已保存模板";
      toast("排版模板已另存为：" + fp.split(/[\\/]/).pop());
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("menu-save-tpl").onclick = async () => {
    if (state.currentTemplatePath) {
      try {
        await invoke("excel_save_template", { path: state.currentTemplatePath });
        state.lastAutosavedRevision = state.lastApiRevision;
        document.getElementById("doc-sub").textContent = "已保存模板";
        toast(`已覆盖保存至 ${state.currentTemplatePath.split(/[\\/]/).pop()}`);
      } catch (e) { toast(String(e)); }
    } else {
      await saveTemplateAs();
    }
  };
  document.getElementById("menu-save-tpl-as").onclick = saveTemplateAs;

  // 「文件 → 打开」按当前页签选择支持的文件格式并加载
  // 笔记页提示用「编辑内容」导入）
  const openForActiveTab = async () => {
    const m = state.activeMode;
    const clickIfPresent = (id) => {
      const el = document.getElementById(id);
      if (el) { el.click(); return true; }
      return false;
    };
    if (m === 0 || m === 3) {
      toast("请使用“编辑内容”导入文字");
    } else if (m === 1) {
      if (!clickIfPresent("wd-open")) toast("请在左侧文字页面板打开 .word 文档");
    } else if (m === 2) {
      document.getElementById("menu-load-bg").click(); // 表格页打开的是底图图片或 PDF
    } else if (m >= 4 && m <= 9) {
      clickIfPresent("img-open-btn");
    } else if (m === 10 || m === 11) {
      clickIfPresent("vf-open");
    }
  };
  document.getElementById("menu-open-file").onclick = openForActiveTab;
  // 「文件 → 保存」：标准 只在文字页可用，存 .word
  const saveWordDoc = () => {
    if (state.activeMode !== 1) {
      toast("请先切换到文字页再保存 .word 文档");
      return;
    }
    document.getElementById("wd-save")?.click();
  };
  document.getElementById("menu-save-word").onclick = saveWordDoc;

  document.getElementById("menu-load-bg").onclick = async () => {
    const fp = await invoke("pick_open_file", { title: "导入背景图或 PDF 底图", extensions: ["png", "jpg", "jpeg", "bmp", "gif", "pdf"] });
    if (!fp) return;
    try {
      if (fp.toLowerCase().endsWith(".pdf")) {
        const info = await invoke("inspect_pdf_file", { path: fp, pdfPage: 0, pdfDpi: 200 });
        openPdfModal(modalCtx(), info, async (picked) => {
          try {
            const snap = await invoke("excel_load_bg_image", {
              path: fp,
              pdfPage: picked.pdfPageIndex ?? 0,
              pdfDpi: picked.pdfDpi ?? 200,
            });
            applyExcelSnapshotToUi(snap, true);
            toast("已载入 PDF 底图");
          } catch (err) { toast(String(err)); }
        }, "inspect_pdf_file");
      } else {
        const snap = await invoke("excel_load_bg_image", { path: fp, pdfPage: 0, pdfDpi: 200 });
        applyExcelSnapshotToUi(snap, true);
      }
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("menu-clear-bg").onclick = async () => {
    const snap = await invoke("excel_clear_bg_image");
    applyExcelSnapshotToUi(snap, true);
  };

  const launchExportDialog = async () => {
    await flushPendingRender();
    openExportModal(modalCtx(), { activePage: state.activePage, pageCount: state.pageCount });
  };
  document.getElementById("menu-export-dialog").onclick = launchExportDialog;
  document.getElementById("btn-open-export-modal").onclick = launchExportDialog;
  document.getElementById("menu-export-gcode").onclick = () => doExportGcode(false);
  document.getElementById("menu-export-all-gcode").onclick = () => doExportGcode(true);
  document.getElementById("menu-sd-files").onclick = async () => {
    if ((state.profile?.machine?.type || "Grbl") !== "Marlin") {
      toast("SD卡文件只支持 Marlin 固件的写字机（当前机型不是 Marlin）");
      return;
    }
    await flushPendingRender();
    openSdModal(modalCtx(), { activePage: state.activePage, pageCount: state.pageCount });
  };

  // 设置、字体管理、导出导入 ZIP 与工具菜单
  const onProfileSaved = async (saved) => {
    const prevMaxImg = state.profile?.settings?.maxImageSize;
    state.profile = saved;
    stageCanvas.axes = saved.axes;
    syncControllerControls(saved);
    document.getElementById("dev-machine-label").textContent = saved.machine.name || "写字机";
    document.getElementById("status-info").textContent = `字体库 ${state.fonts.length} 款   机型 ${saved.machine.name || "默认"}`;
    try {
      const hb = await invoke("get_telemetry");
      if (typeof hb?.apiRevision === "number") state.lastApiRevision = hb.apiRevision;
    } catch {}
    if (state.mediaInfo && saved?.settings?.maxImageSize !== prevMaxImg) {
      try {
        state.mediaInfo = await invoke("load_media_for_image_tab", {
          path: state.mediaInfo.path,
          pdfPage: state.mediaInfo.pdfPageIndex ?? 0,
          pdfDpi: state.mediaInfo.pdfDpi ?? 200,
        });
      } catch {}
    }
    await refreshActiveMode();
    toast("配置已生效");
  };
  document.getElementById("menu-open-axes").onclick = () => openSettingsModal(modalCtx(), "axes", onProfileSaved);
  document.getElementById("menu-open-fontset").onclick = () => openSettingsModal(modalCtx(), "fontset", onProfileSaved);
  document.getElementById("menu-open-firmware").onclick = () => openSettingsModal(modalCtx(), "firmware", onProfileSaved);
  document.getElementById("menu-open-app-prefs").onclick = () => openSettingsModal(modalCtx(), "appprefs", onProfileSaved);
  document.getElementById("menu-open-macros").onclick = () => openSettingsModal(modalCtx(), "macros", onProfileSaved);
  document.getElementById("menu-font-mgr").onclick = () => {
    openFontCatalogModal(
      modalCtx(),
      state.profile?.fontsDialog?.fontsName || [],
      state.profile?.fontsDialog?.chance || [],
      (nf, nc) => {
        state.noteParams.fonts = [...nf]; state.noteParams.chances = [...nc];
        state.wordParams.fonts = [...nf]; state.wordParams.chances = [...nc];
        state.gridParams.fonts = [...nf]; state.gridParams.chances = [...nc];
        renderSidePanel(false);
        refreshActiveMode();
        toast("已更新全局默认手写字体组合");
      },
      false,
      null,
      { manageOnly: true },
    );
  };
  document.getElementById("menu-export-settings").onclick = async () => {
    const fp = await invoke("pick_save_file", { title: "导出软件设置 (.zip)", defaultName: "笔绘工坊设置.zip", extension: "zip", purpose: "settings_zip" });
    if (!fp) return;
    try {
      const cnt = await invoke("export_settings_zip", { path: fp });
      toast(`已导出 ${cnt} 项配置文件到 ${fp.split(/[\\/]/).pop()}`);
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("menu-import-settings").onclick = async () => {
    const fp = await invoke("pick_open_file", { title: "选择要导入的软件设置 (.zip)", extensions: ["zip"], purpose: "settings_zip" });
    if (!fp) return;
    try {
      const bundle = await invoke("import_settings_zip", { path: fp });
      applyInitBundle(bundle);
      syncControllerControls(bundle.profile);
      document.getElementById("dev-machine-label").textContent = bundle.profile.machine.name || "写字机";
      document.getElementById("status-info").textContent = `字体库 ${state.fonts.length} 款   机型 ${bundle.profile.machine.name || "默认"}`;
      renderSidePanel(true);
      await refreshActiveMode();
      toast("软件设置已导入并立即生效！");
    } catch (e) { toast(String(e)); }
  };

  const launchPathViewer = () => openPathViewerModal(modalCtx(), () => state.liveStreamTrace.runId ? state.liveStreamTrace : null);
  document.getElementById("menu-path-viewer").onclick = launchPathViewer;
  document.getElementById("btn-dock-viewer").onclick = launchPathViewer;
  document.getElementById("menu-stepper-calc").onclick = () => openStepperCalcModal(modalCtx());
  document.getElementById("menu-font-convert").onclick = () => openFontConvertModal(modalCtx(), "shptool");
  document.getElementById("menu-auto-sleep").onclick = async () => {
    if (!state.profile) return;
    state.profile.controller.autoSleep = !state.profile.controller.autoSleep;
    syncControllerControls(state.profile);
    await invoke("save_profile_config", { profile: state.profile, persistToDisk: true, onlySection: "controller" }).catch(() => {});
    toast(state.profile.controller.autoSleep ? "已开启：书写完成后自动释放电机" : "已关闭：书写完成后释放电机");
  };
  document.getElementById("menu-auto-shutdown").onclick = () => {
    state.autoShutdownAfterWrite = !state.autoShutdownAfterWrite;
    document.getElementById("chk-auto-shutdown").textContent = state.autoShutdownAfterWrite ? "✓" : "";
    toast(state.autoShutdownAfterWrite ? "已开启计划任务：本次书写完成后将倒计时关闭电脑" : "已取消完成后自动关机计划");
  };
  const doHideToTray = async () => {
    try {
      await invoke("hide_to_tray");
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("menu-hide-tray").onclick = doHideToTray;
  document.getElementById("btn-hide-tray").onclick = doHideToTray;
  document.getElementById("menu-fw-params").onclick = () => {
    const kind = state.profile?.machine?.type || "Grbl";
    if (kind !== "Grbl" && kind !== "Marlin") {
      toast("读写机器固件参数只支持 Grbl 和 Marlin 固件（K_AT / EBB 没有这项）");
      return;
    }
    openFwParamsModal(modalCtx(), kind);
  };
  document.getElementById("menu-shortcuts").onclick = () => openShortcutsModal();
  document.getElementById("menu-about").onclick = () => {
    openModal("关于笔绘工坊 (Rust Studio)", (body, foot, close) => {
      body.innerHTML = `
        <div style="line-height:1.75;">
          <p style="margin:0 0 8px;"><strong>笔绘工坊 Rust 原生工作台</strong> — 基于 Tauri v2 与 100% 纯 Rust 几何排版引擎构建。</p>
          <div class="field-grid">
            <div class="card" style="padding:9px 11px;">
              <div style="font-weight:700;color:var(--accent-text);">真迹手写与混排内核</div>
              <div style="font-size:12px;color:var(--muted);">已加载 ${state.fonts.length} 款手写字库，支持多字体权重混排、57 种派生音标与 10 类专业符号实时检测。</div>
            </div>
            <div class="card" style="padding:9px 11px;">
              <div style="font-weight:700;color:var(--accent-text);">纯 Rust 图像与工程图纸</div>
              <div style="font-size:12px;color:var(--muted);">内置波浪线、骨架细化、轮廓描边、平行扫描、灰度点阵、交叉素描及 SVG / DXF / PDF 解析。</div>
            </div>
          </div>
          <div class="status-note" style="margin-top:8px;">本地自动化 HTTP 接口：<code>http://127.0.0.1:${init.apiPort}</code>（与画布实时同步修订栈）</div>
        </div>
      `;
      const b = document.createElement("button");
      b.className = "btn btn-primary";
      b.textContent = "确定";
      b.onclick = close;
      foot.appendChild(b);
    });
  };

  // 左侧刷新与 PDF 选页按钮（点击刷新时对笔记/文字/方格页签重新随机手写笔迹）
  document.getElementById("btn-refresh-preview").onclick = async (e) => {
    const btn = e.currentTarget;
    btn.classList.remove("spinning");
    void btn.offsetWidth;
    btn.classList.add("spinning");
    textDirty = false;
    await refreshActiveMode(true);
  };
  document.getElementById("btn-pdf-page").onclick = () => {
    if (state.mediaInfo?.isPdf) {
      openPdfModal(modalCtx(), state.mediaInfo, (picked) => {
        state.mediaInfo = picked;
        renderSidePanel(false);
        refreshActiveMode();
      });
    }
  };

  // 自由排版悬浮工具条动作
  document.getElementById("tb-undo").onclick = async () => {
    applyExcelSnapshotToUi(await invoke("excel_undo"), true);
  };
  document.getElementById("tb-redo").onclick = async () => {
    applyExcelSnapshotToUi(await invoke("excel_redo"), true);
  };
  document.getElementById("tb-edit").onclick = () => {
    const sel = stageCanvas.selectedElement();
    if (sel) openEditorForElement(sel);
  };
  document.getElementById("tb-copy").onclick = () => {
    const sel = stageCanvas.selectedElement();
    if (!sel) return;
    state.clipboardElement = JSON.parse(JSON.stringify(sel.raw));
    syncToolbarState();
    toast(`已复制「${sel.name}」`);
  };
  // 剪切 = 复制到元素剪贴板 + 删除（「剪切 (Ctrl+X)」）；锁定元素不可剪切
  document.getElementById("tb-cut").onclick = async () => {
    const sel = stageCanvas.selectedElement();
    if (!sel) return;
    if (sel.locked) { toast("元素已锁定，请先解锁"); return; }
    state.clipboardElement = JSON.parse(JSON.stringify(sel.raw));
    try {
      const snap = await invoke("excel_transform_box", { id: sel.id, op: { op: "delete" } });
      stageCanvas.selectedId = null;
      applyExcelSnapshotToUi(snap, true);
      toast(`已剪切「${sel.name}」`);
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("tb-paste").onclick = async () => {
    if (!state.clipboardElement) return;
    try {
      const snap = await invoke("excel_transform_box", {
        id: 0,
        op: { op: "paste", element: state.clipboardElement },
      });
      applyExcelSnapshotToUi(snap, true);
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("tb-dup").onclick = async () => {
    const sel = stageCanvas.selectedElement();
    if (!sel) return;
    try {
      const snap = await invoke("excel_transform_box", { id: sel.id, op: { op: "duplicate" } });
      applyExcelSnapshotToUi(snap, true);
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("tb-front").onclick = async () => {
    const sel = stageCanvas.selectedElement();
    if (!sel) return;
    try {
      const snap = await invoke("excel_transform_box", { id: sel.id, op: { op: "bringToFront" } });
      applyExcelSnapshotToUi(snap, true);
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("tb-back").onclick = async () => {
    const sel = stageCanvas.selectedElement();
    if (!sel) return;
    try {
      const snap = await invoke("excel_transform_box", { id: sel.id, op: { op: "sendToBack" } });
      applyExcelSnapshotToUi(snap, true);
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("tb-lock").onclick = async () => {
    const sel = stageCanvas.selectedElement();
    if (!sel) return;
    try {
      const snap = await invoke("excel_transform_box", { id: sel.id, op: { op: "toggleLock" } });
      applyExcelSnapshotToUi(snap, true);
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("tb-del").onclick = async () => {
    const sel = stageCanvas.selectedElement();
    if (!sel) return;
    try {
      const snap = await invoke("excel_transform_box", { id: sel.id, op: { op: "delete" } });
      stageCanvas.selectedId = null;
      applyExcelSnapshotToUi(snap, true);
    } catch (e) { toast(String(e)); }
  };

  // 底部视图与走刀仿真条动作
  document.getElementById("vb-zoom-in").onclick = () => stageCanvas.stepZoom(1);
  document.getElementById("vb-zoom-out").onclick = () => stageCanvas.stepZoom(-1);
  document.getElementById("vb-zoom-label").onclick = () => stageCanvas.resetZoom100();
  document.getElementById("vb-fit").onclick = () => stageCanvas.fitToView(true);
  document.getElementById("vb-rot90").onclick = () => rotateOutput(90);
  document.getElementById("vb-rot180").onclick = () => rotateOutput(180);
  document.getElementById("vb-rulers").onclick = (e) => {
    stageCanvas.showRulers = !stageCanvas.showRulers;
    e.currentTarget.classList.toggle("active", stageCanvas.showRulers);
    if (stageCanvas.autoFit) stageCanvas.fitToView(true);
    else stageCanvas.requestRender();
  };
  document.getElementById("vb-grid").onclick = (e) => {
    stageCanvas.showGrid = !stageCanvas.showGrid;
    e.currentTarget.classList.toggle("active", stageCanvas.showGrid);
    stageCanvas.requestRender();
  };
  document.getElementById("vb-prev-page").onclick = () => {
    if (state.activePage > 0) { state.activePage--; refreshActiveMode(); }
  };
  document.getElementById("vb-next-page").onclick = () => {
    if (state.activePage + 1 < state.pageCount) { state.activePage++; refreshActiveMode(); }
  };
  const pgJumpInput = document.getElementById("vb-page-input");
  const commitPageJump = () => {
    if (!pgJumpInput) return;
    const target = Math.max(1, Math.min(state.pageCount, intOr(pgJumpInput.value, state.activePage + 1)));
    pgJumpInput.value = String(target);
    if (target - 1 !== state.activePage) {
      state.activePage = target - 1;
      refreshActiveMode();
    }
  };
  if (pgJumpInput) {
    pgJumpInput.onchange = commitPageJump;
    pgJumpInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") { e.preventDefault(); commitPageJump(); pgJumpInput.blur(); }
    });
  }

  // 走刀模拟事件
  const toggleSim = () => {
    if (stageCanvas.simActive) stageCanvas.stopSimulation();
    else stageCanvas.startSimulation();
  };
  document.getElementById("vb-sim").onclick = toggleSim;
  document.getElementById("btn-quick-sim").onclick = toggleSim;
  document.getElementById("sim-play").onclick = () => stageCanvas.toggleSimPlay();
  document.getElementById("sim-close").onclick = () => stageCanvas.stopSimulation();
  document.getElementById("sim-scrub").oninput = (e) => {
    stageCanvas.setSimProgress(numOr(e.target.value, 0) / 1000);
  };
  document.getElementById("sim-travel").onchange = (e) => {
    stageCanvas.simShowTravel = e.target.checked;
    stageCanvas.requestRender();
  };
  document.querySelectorAll("#sim-speeds .seg-mini-btn").forEach((b) => {
    b.onclick = () => {
      stageCanvas.simSpeed = numOr(b.dataset.spd, 4);
      document.querySelectorAll("#sim-speeds .seg-mini-btn").forEach((x) => x.classList.toggle("active", x === b));
      stageCanvas.requestRender();
    };
  });

  // 全局快捷键系统
  window.addEventListener("keydown", async (e) => {
    if (document.getElementById("modal-backdrop").classList.contains("open")) return;
    if (["INPUT", "TEXTAREA", "SELECT"].includes(document.activeElement?.tagName) || document.activeElement?.isContentEditable) return;

    const mod = e.ctrlKey || e.metaKey;
    const key = e.key.toLowerCase();

    if (mod && key === "n") {
      e.preventDefault();
      document.getElementById("menu-new-tpl").click();
      return;
    }
    if (mod && key === "o") {
      e.preventDefault();
      document.getElementById("menu-open-file").click();
      return;
    }
    if (mod && key === "s") {
      e.preventDefault();
      if (e.shiftKey) document.getElementById("menu-save-tpl-as").click();
      else if (state.activeMode === 1) document.getElementById("menu-save-word").click(); // 文字页 Ctrl+S 存 .word
      else document.getElementById("menu-save-tpl").click();
      return;
    }
    if (mod && key === "e") {
      e.preventDefault();
      if (e.shiftKey) document.getElementById("menu-export-dialog").click();
      else doExportGcode(false);
      return;
    }
    if (!mod && e.key === "[") {
      e.preventDefault();
      togglePanel("left");
      return;
    }
    if (!mod && e.key === "]") {
      e.preventDefault();
      togglePanel("right");
      return;
    }
    if (!mod && key === "p") {
      e.preventDefault();
      toggleSim();
      return;
    }
    if (!mod && e.key === "?") {
      e.preventDefault();
      openShortcutsModal();
      return;
    }

    // 方向键点动机器。
    // 表格页选中了可移动的元素时方向键仍用于微调元素；K_AT 没有手动点动。
    if (!mod && !e.altKey && ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"].includes(e.key)
      && state.lastTel?.connected && !state.lastTel.isStreaming
      && (state.profile?.machine?.type || "Grbl") !== "K_AT") {
      const sel = state.activeMode === 2 && !state.extGcodeName && !stageCanvas.simActive ? stageCanvas.selectedElement() : null;
      if (!sel || sel.locked) {
        e.preventDefault();
        const ux = e.key === "ArrowLeft" ? -1 : e.key === "ArrowRight" ? 1 : 0;
        const uy = e.key === "ArrowUp" ? 1 : e.key === "ArrowDown" ? -1 : 0;
        const step = Math.max(0.01, numOr(document.getElementById("jog-step").value, 1));
        try {
          applyTelemetry(await invoke("serial_action", { action: { cmd: "jog", dx: ux * step, dy: uy * step, dz: 0 } }));
        } catch (err) { toast(String(err)); }
        return;
      }
    }

    if (state.activeMode !== 2 || state.extGcodeName || stageCanvas.simActive) return;

    if (!mod && ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"].includes(e.key)) {
      const sel = stageCanvas.selectedElement();
      if (sel && !sel.locked) {
        e.preventDefault();
        const step = e.shiftKey ? 5.0 : 0.5;
        const dx = e.key === "ArrowLeft" ? -step : e.key === "ArrowRight" ? step : 0;
        const dy = e.key === "ArrowUp" ? -step : e.key === "ArrowDown" ? step : 0;
        stageCanvas.nudgeSelected(dx, dy);
        return;
      }
    }

    if (mod && key === "z") {
      e.preventDefault();
      if (e.shiftKey) document.getElementById("tb-redo").click();
      else document.getElementById("tb-undo").click();
    } else if (mod && key === "y") {
      e.preventDefault();
      document.getElementById("tb-redo").click();
    } else if (mod && key === "c") {
      if (window.getSelection?.()?.toString()) return;
      e.preventDefault();
      document.getElementById("tb-copy").click();
    } else if (mod && key === "x") {
      const sel = stageCanvas.selectedElement();
      if (sel && !sel.locked) {
        e.preventDefault();
        document.getElementById("tb-cut").click();
      }
    } else if (mod && key === "v") {
      e.preventDefault();
      document.getElementById("tb-paste").click();
    } else if (mod && key === "d") {
      e.preventDefault();
      document.getElementById("tb-dup").click();
    } else if (e.key === "Delete" || e.key === "Backspace") {
      e.preventDefault();
      document.getElementById("tb-del").click();
    }
  });

  // 右侧设备与步距分段胶囊动作（仅单文件落盘对应配置，不顺带固化“仅本次会话”的其他设置）
  const persistControllerQuickPrefs = () => {
    if (!state.profile?.controller) return;
    invoke("save_profile_config", { profile: state.profile, persistToDisk: true, onlySection: "controller" }).catch(() => {});
  };
  document.querySelectorAll("#jog-step-pills .step-pill").forEach((pill) => {
    pill.onclick = () => {
      document.getElementById("jog-step").value = pill.dataset.step;
      document.querySelectorAll("#jog-step-pills .step-pill").forEach((x) => x.classList.toggle("active", x === pill));
      if (state.profile?.controller) {
        state.profile.controller.jogDist = Math.max(0.01, numOr(pill.dataset.step, 1));
        persistControllerQuickPrefs();
      }
    };
  });
  document.getElementById("jog-step").onchange = (e) => {
    const jv = Math.max(0.01, numOr(e.target.value, 1));
    e.target.value = String(jv);
    document.querySelectorAll("#jog-step-pills .step-pill").forEach((x) => {
      x.classList.toggle("active", Number(x.dataset.step) === jv);
    });
    if (state.profile?.controller) {
      state.profile.controller.jogDist = jv;
      persistControllerQuickPrefs();
    }
  };
  document.getElementById("dev-port-select").onchange = (e) => {
    if (state.profile?.controller && e.target.value) {
      state.profile.controller.port = e.target.value;
      persistControllerQuickPrefs();
    }
  };
  document.getElementById("dev-baud-select").onchange = (e) => {
    // 「自定义…」：手填波特率
    if (e.target.value === "__custom__") {
      const prev = String(state.profile?.controller?.baud || "115200");
      const input = window.prompt("输入波特率（bps）：", prev);
      const v = Math.round(Number(input));
      if (!input || !Number.isFinite(v) || v < 300 || v > 4000000) {
        if (input) toast("波特率要填 300 到 4000000 之间的整数");
        e.target.value = Array.from(e.target.options).some((o) => o.value === prev) ? prev : "115200";
        return;
      }
      const sv = String(v);
      if (!Array.from(e.target.options).some((o) => o.value === sv)) {
        const opt = document.createElement("option");
        opt.value = sv;
        opt.textContent = `${sv} bps`;
        e.target.insertBefore(opt, e.target.querySelector('option[value="__custom__"]'));
      }
      e.target.value = sv;
    }
    if (state.profile?.controller && e.target.value) {
      state.profile.controller.baud = String(intOr(e.target.value, 115200));
      persistControllerQuickPrefs();
    }
  };

  document.getElementById("btn-manage-machine").onclick = () => {
    openMachineModal(modalCtx(), async (machines, profile) => {
      await applyMachineChange(machines, profile);
      toast(`已切换到机型：${profile.machine.name}`);
    });
  };
  document.getElementById("btn-refresh-ports").onclick = async (e) => {
    const btn = e.currentTarget;
    btn.classList.remove("spinning");
    void btn.offsetWidth;
    btn.classList.add("spinning");
    const ports = await invoke("list_serial_ports");
    populatePorts(ports);
    syncControllerControls(state.profile);
    toast("串口列表已更新");
  };
  document.getElementById("btn-connect").onclick = async () => {
    const btn = document.getElementById("btn-connect");
    try {
      if (btn.textContent === "断开") {
        applyTelemetry(await invoke("serial_disconnect"));
      } else {
        const port = document.getElementById("dev-port-select").value;
        const baud = intOr(document.getElementById("dev-baud-select").value, 115200);
        if (state.profile?.controller) {
          if (port) state.profile.controller.port = port;
          state.profile.controller.baud = String(baud);
          persistControllerQuickPrefs();
        }
        applyTelemetry(await invoke("serial_connect", { port, baud }));
      }
    } catch (e) { toast(String(e)); }
  };

  document.querySelectorAll("[data-jog]").forEach((b) => {
    b.onclick = async () => {
      const [ux, uy] = b.dataset.jog.split(",").map(Number);
      const step = numOr(document.getElementById("jog-step").value, 1);
      try {
        applyTelemetry(await invoke("serial_action", { action: { cmd: "jog", dx: ux * step, dy: uy * step, dz: 0 } }));
      } catch (e) { toast(String(e)); }
    };
  });
  const sendZJog = async (sign) => {
    const zStep = Math.max(0.01, numOr(document.getElementById("z-jog-step").value, 1));
    try {
      applyTelemetry(await invoke("serial_action", { action: { cmd: "jog", dx: 0, dy: 0, dz: sign * zStep } }));
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("btn-jog-zpos").onclick = () => sendZJog(-1);
  document.getElementById("btn-jog-zneg").onclick = () => sendZJog(1);
  document.getElementById("z-jog-step").onchange = async (e) => {
    const zv = Math.max(0.01, numOr(e.target.value, 1));
    e.target.value = String(zv);
    if (state.profile?.advanced) {
      state.profile.advanced.zJogStepp = zv;
      await invoke("save_profile_config", { profile: state.profile, persistToDisk: true, onlySection: "advanced" }).catch(() => {});
    }
  };
  document.querySelectorAll("[data-sact]").forEach((b) => {
    b.onclick = async () => {
      try {
        applyTelemetry(await invoke("serial_action", { action: { cmd: b.dataset.sact } }));
      } catch (e) { toast(String(e)); }
    };
  });
  document.querySelectorAll("[data-macro]").forEach((b) => {
    b.onclick = async () => {
      try {
        applyTelemetry(await invoke("serial_action", { action: { cmd: "macro", index: intOr(b.dataset.macro, 1) } }));
      } catch (e) { toast(String(e)); }
    };
  });

  const sendRawGcode = async () => {
    const inp = document.getElementById("raw-gcode-input");
    if (!inp.value.trim()) return;
    try {
      applyTelemetry(await invoke("serial_action", { action: { cmd: "raw", line: inp.value.trim() } }));
      inp.value = "";
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("btn-send-raw").onclick = sendRawGcode;
  document.getElementById("btn-clear-console").onclick = async () => {
    try {
      applyTelemetry(await invoke("serial_clear_console"));
      document.getElementById("serial-log").textContent = "已清空。";
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("raw-gcode-input").addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      sendRawGcode();
    }
  });

  // 书写队列控制（当前页、全部页、范围页、文件夹递归导入、份数设定与启动）
  const runQueueAct = async (action) => {
    try {
      await flushPendingRender();
      applyTelemetry(await invoke("queue_action", { action }));
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("btn-q-cur").onclick = () => {
    const copies = Math.max(1, intOr(document.getElementById("queue-copies-in").value, 1));
    runQueueAct({ cmd: "addCurrent", activePage: state.activePage, copies });
  };
  document.getElementById("btn-q-all").onclick = () => {
    const copies = Math.max(1, intOr(document.getElementById("queue-copies-in").value, 1));
    runQueueAct({ cmd: "addAll", copies });
  };
  document.getElementById("btn-q-range").onclick = () => {
    const spec = window.prompt(`请输入要加入队列的页码范围（当前共 ${state.pageCount} 页，如 1~5、8）：`, `1~${state.pageCount}`);
    if (!spec || !spec.trim()) return;
    const copies = Math.max(1, intOr(document.getElementById("queue-copies-in").value, 1));
    runQueueAct({ cmd: "addRange", rangeSpec: spec.trim(), copies });
  };
  document.getElementById("btn-q-dir").onclick = async () => {
    const dir = await invoke("pick_directory", { title: "选择包含 .gcode 的文件夹（自动递归扫描子目录）" });
    if (!dir) return;
    const copies = Math.max(1, intOr(document.getElementById("queue-copies-in").value, 1));
    runQueueAct({ cmd: "importFolder", dirPath: dir, copies });
  };
  document.getElementById("btn-q-setcopies").onclick = () => {
    const copies = Math.max(1, intOr(document.getElementById("queue-copies-in").value, 1));
    const ids = Array.from(state.queueCheckedIds);
    runQueueAct({ cmd: "setCopies", ids, copies });
  };
  document.getElementById("btn-q-del").onclick = () => {
    const ids = Array.from(state.queueCheckedIds);
    if (!ids.length) { toast("请先勾选要移除的队列项"); return; }
    state.queueCheckedIds.clear();
    runQueueAct({ cmd: "remove", ids });
  };
  // 队列列表里按 Delete 移除勾选项；队列正在写时不让删
  document.getElementById("queue-list").addEventListener("keydown", (e) => {
    if (e.key !== "Delete") return;
    e.preventDefault();
    e.stopPropagation();
    if (state.lastTel?.queueRunning) {
      toast("队列正在书写，不能移除");
      return;
    }
    document.getElementById("btn-q-del").click();
  });
  document.getElementById("btn-q-clear").onclick = () => {
    state.queueCheckedIds.clear();
    runQueueAct({ cmd: "clear" });
  };
  document.getElementById("btn-queue-start").onclick = () => runQueueAct({ cmd: "start" });

  document.getElementById("btn-export-gcode").onclick = () => doExportGcode(false);
  document.getElementById("btn-export-all").onclick = () => doExportGcode(true);
  document.getElementById("btn-open-ext-gcode").onclick = async () => {
    const fp = await invoke("pick_open_file", { title: "打开外部 G-code 预览与书写", extensions: ["gcode", "nc", "tap", "txt"] });
    if (!fp) return;
    try {
      const resp = await invoke("load_external_gcode", { path: fp });
      const fname = fp.split(/[\\/]/).pop();
      if (stageCanvas.simActive) stageCanvas.stopSimulation();
      stageCanvas.setFlipAngle(0);
      markRotationActive(0);
      document.getElementById("excel-floating-bar").classList.add("hidden");
      state.extGcodeName = fname;
      document.getElementById("ext-gcode-name").textContent = fname;
      document.getElementById("ext-gcode-banner").classList.add("visible");
      stageCanvas.setPreviewPages(99, resp, 0);
      applyStats(resp.stats, 1);
      toast(`已载入外部 G-code：${fname}`);
    } catch (e) { toast(String(e)); }
  };
  const clearExtGcode = async () => {
    await invoke("clear_external_gcode");
    refreshActiveMode();
  };
  document.getElementById("btn-clear-ext-gcode").onclick = clearExtGcode;
  document.getElementById("btn-banner-clear-ext").onclick = clearExtGcode;

  // 开始书写任务控制舱
  document.getElementById("btn-start-write").onclick = async () => {
    try {
      await flushPendingRender();
      if ((state.profile?.machine?.type || "Grbl") === "K_AT") {
        if (!(state.lastTel?.queue && state.lastTel.queue.length)) {
          toast("K_AT 自动换纸机请先添加要写的文件或页面到书写队列！");
          return;
        }
        applyTelemetry(await invoke("queue_action", { action: { cmd: "start" } }));
      } else {
        applyTelemetry(await invoke("stream_start", { activePage: state.activePage }));
      }
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("btn-pause-write").onclick = async () => {
    try {
      applyTelemetry(await invoke("stream_pause_resume"));
    } catch (e) { toast(String(e)); }
  };
  document.getElementById("btn-stop-write").onclick = async () => {
    try {
      applyTelemetry(await invoke("stream_stop"));
    } catch (e) { toast(String(e)); }
  };

  // 若以单参数 CLI (shptool / gfonttool / oldtool) 启动，自动弹出对应字体转换工具
  if (init.startupTool) {
    setTimeout(() => openFontConvertModal(modalCtx(), init.startupTool), 160);
  }

  // 300ms 遥测与本地 HTTP API（含 /open）增量同步
  let heartbeatBusy = false;
  setInterval(async () => {
    if (heartbeatBusy) return;
    heartbeatBusy = true;
    try {
      const hb = await invoke("get_telemetry");
      applyTelemetry(hb.telemetry);

      if (hb.apiOpenEvent) {
        const ev = hb.apiOpenEvent;
        const fname = (ev.path || "").split(/[\\/]/).pop() || "外部文件";
        const ext = (ev.path || "").split(".").pop()?.toLowerCase() || "";
        setDocTitle(fname);
        if (["gcode", "gco", "nc", "tap"].includes(ext)) {
          const resp = await invoke("load_external_gcode", { path: ev.path });
          if (stageCanvas.simActive) stageCanvas.stopSimulation();
          stageCanvas.setFlipAngle(0);
          markRotationActive(0);
          document.getElementById("excel-floating-bar").classList.add("hidden");
          state.extGcodeName = fname;
          document.getElementById("ext-gcode-name").textContent = fname;
          document.getElementById("ext-gcode-banner").classList.add("visible");
          stageCanvas.setPreviewPages(99, resp, 0);
          applyStats(resp.stats, 1);
          state.lastApiRevision = hb.apiRevision;
        } else {
          state.extGcodeName = "";
          document.getElementById("ext-gcode-banner").classList.remove("visible");
          const mappedMode = apiTabToFrontendMode(ev.tabIndex);
          state.activeMode = mappedMode;
          state.activePage = 0;
          if (mappedMode === 0 && typeof ev.textContent === "string") {
            state.noteParams.text = ev.textContent;
          } else if (mappedMode === 3 && typeof ev.textContent === "string") {
            state.gridParams.text = ev.textContent;
            state.gridParams.customLineOffsets = {};
            state.gridParams.customStartOffsets = {};
          } else if (mappedMode === 1) {
            if (ext === "word") {
              state.wordUi.initialized = true;
              state.wordUi.cursor = 0;
              state.wordUi.selStart = 0;
              state.wordUi.selEnd = 0;
            } else if (typeof ev.textContent === "string") {
              state.wordParams.text = ev.textContent;
              state.wordUi.initialized = false;
            }
          } else if (mappedMode === 2 && ext === "json") {
            state.currentTemplatePath = ev.path;
          } else if (mappedMode >= 4 && mappedMode <= 9) {
            state.mediaInfo = ev.mediaInfo || await invoke("load_media_for_image_tab", { path: ev.path, pdfPage: 0, pdfDpi: 200 });
          } else if (mappedMode === 10) {
            state.svgPath = ev.path;
            await resetVectorRotation(10);
          } else if (mappedMode === 11) {
            state.dxfPath = ev.path;
            await resetVectorRotation(11);
          }
          buildModeRail();
          renderSidePanel(true);
          state.lastApiRevision = hb.apiRevision;
          if (ev.process !== false) {
            await refreshActiveMode();
          }
        }
      } else if (hb.apiRevision !== state.lastApiRevision && !stageCanvas.dragState) {
        const mappedMode = apiTabToFrontendMode(hb.apiActiveTab);
        if (mappedMode !== state.activeMode) {
          state.activeMode = mappedMode;
          state.activePage = 0;
          buildModeRail();
          renderSidePanel(true);
        }
        state.lastApiRevision = hb.apiRevision;
        await refreshActiveMode();
      }
    } catch {} finally {
      heartbeatBusy = false;
    }
  }, 300);

  // 每 30 秒静默自动备份自由排版画布
  setInterval(async () => {
    if (state.lastApiRevision === state.lastAutosavedRevision) return;
    try {
      const revSnap = state.lastApiRevision;
      const hhmm = await invoke("excel_autosave_tick");
      state.lastAutosavedRevision = revSnap;
      if (hhmm && state.activeMode === 2) {
        document.getElementById("doc-sub").textContent = `已自动保存 ${hhmm}`;
      }
    } catch {}
  }, 30000);
}

window.addEventListener("DOMContentLoaded", bootstrap);
