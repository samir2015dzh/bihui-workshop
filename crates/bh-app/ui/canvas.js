// 120Hz 阻尼物理交互画布引擎：
// - 帧率无关指数弹簧相机（缩放 / 平移 / 180° 翻转 / 窗口拉伸实时居中自适应）
// - 自由排版直接操纵（多手柄缩放、旋转角度磁吸、智能中心/边缘对齐辅助线、悬停高亮与浮动 HUD）
// - 全模式虚拟笔尖走刀仿真（G1 落笔实线渐进绘制 + G0 抬笔空移虚线 + 动态笔尖光斑）

const ZOOM_STEPS = [0.2, 0.25, 0.33, 0.5, 0.67, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, 4.0, 5.0];

export class WorkshopCanvas {
  constructor(canvasEl, callbacks) {
    this.canvas = canvasEl;
    this.ctx = canvasEl.getContext("2d");
    this.hudEl = document.getElementById("canvas-hud");
    this.cb = callbacks;

    this.mode = 2;
    this.pageWidthMm = 210;
    this.pageHeightMm = 297;
    this.angleDeg = 0;
    this.visualAngleDeg = 0;

    this.basePxPerMm = 3.2;
    this.zoom = 1.0;
    this.panX = 60;
    this.panY = 48;

    this.targetZoom = 1.0;
    this.targetPanX = 60;
    this.targetPanY = 48;
    this.autoFit = true;

    this.showRulers = true;
    this.showGrid = false;
    this.bgOpacity = 0.45;
    this.bgImg = null;
    this.bgImgSrc = null;

    this.axes = { pos: "LeftUp", revxy: false, xAxeRev: false, yAxeRev: true };
    this.elements = [];
    this.selectedId = null;
    this.hoverId = null;
    this.selectPop = 1;
    this.antPhase = 0;

    this.pagesPolylinesMm = [[]];
    this.guidePolylinesMm = [];
    this.activePage = 0;

    // 文字页直接编辑几何与选区状态 (mode === 1)
    this.wordState = {
      pageGeom: null,
      cursor: 0,
      selStart: 0,
      selEnd: 0,
      focused: false,
    };
    // 格子页规格缓存 (mode === 3 右键按行编辑格式)
    this.gridSpec = { cols: 20, rows: 20, rowGapMm: 2.9, colGapMm: 0.0 };
    // 真机 / MOCK 流式书写实时应答上色状态
    this.liveStream = { active: false, runId: 0, ackedLine: 0, segs: [] };

    this.isSpaceDown = false;
    this.dragState = null;
    this.snapGuides = { xs: [], ys: [] };

    // 虚拟走刀仿真状态
    this.simActive = false;
    this.simPlaying = false;
    this.simProgress = 0; // 0..1
    this.simSpeed = 4; // 倍速
    this.simShowTravel = true;
    this._simCache = null;

    this._rafId = null;
    this._lastTs = 0;
    this.cssW = 800;
    this.cssH = 600;
    this.dpr = window.devicePixelRatio || 1;

    this._bindEvents();
    let initializedSize = false;
    this._ro = new ResizeObserver(() => {
      const prevW = this.cssW;
      const prevH = this.cssH;
      this._resizeBacking();
      if (!initializedSize) {
        initializedSize = true;
        this.fitToView(false);
        return;
      }
      if (this.autoFit) {
        this.fitToView(false);
      } else {
        // 手动缩放态下拉伸窗口：保持画布视野中心不偏移，彻底消除左上角死板固定感
        const dx = (this.cssW - prevW) * 0.5;
        const dy = (this.cssH - prevH) * 0.5;
        this.panX += dx;
        this.panY += dy;
        this.targetPanX += dx;
        this.targetPanY += dy;
        this.requestRender();
      }
    });
    this._ro.observe(this.canvas.parentElement);
    this._resizeBacking();
  }

  pxPerMm(z = this.zoom) {
    return this.basePxPerMm * z;
  }

  isFlipped180() {
    return Math.round(this.angleDeg || 0) % 360 === 180;
  }

  _setAutoFit(flag) {
    if (this.autoFit !== flag) {
      this.autoFit = flag;
      this.cb.onAutoFitChange?.(flag);
    }
  }

  mmToScreen(mx, my) {
    const s = this.pxPerMm();
    const rad = (this.visualAngleDeg * Math.PI) / 180;
    if (Math.abs(rad) > 0.001) {
      const cx = this.pageWidthMm * 0.5;
      const cy = this.pageHeightMm * 0.5;
      const dx = mx - cx;
      const dy = my - cy;
      const rx = cx + dx * Math.cos(rad) - dy * Math.sin(rad);
      const ry = cy + dx * Math.sin(rad) + dy * Math.cos(rad);
      return [this.panX + rx * s, this.panY + ry * s];
    }
    return [this.panX + mx * s, this.panY + my * s];
  }

  screenToMm(sx, sy, useTarget = false) {
    const z = useTarget ? this.targetZoom : this.zoom;
    const px = useTarget ? this.targetPanX : this.panX;
    const py = useTarget ? this.targetPanY : this.panY;
    const s = this.pxPerMm(z);
    const rx = (sx - px) / s;
    const ry = (sy - py) / s;
    const ang = useTarget ? (this.angleDeg || 0) : this.visualAngleDeg;
    const rad = (-ang * Math.PI) / 180;
    if (Math.abs(rad) > 0.001) {
      const cx = this.pageWidthMm * 0.5;
      const cy = this.pageHeightMm * 0.5;
      const dx = rx - cx;
      const dy = ry - cy;
      return [
        cx + dx * Math.cos(rad) - dy * Math.sin(rad),
        cy + dx * Math.sin(rad) + dy * Math.cos(rad),
      ];
    }
    return [rx, ry];
  }

  _resizeBacking() {
    const rect = this.canvas.parentElement.getBoundingClientRect();
    const dpr = window.devicePixelRatio || 1;
    this.cssW = Math.max(100, rect.width);
    this.cssH = Math.max(100, rect.height);
    const targetW = Math.round(this.cssW * dpr);
    const targetH = Math.round(this.cssH * dpr);
    if (this.canvas.width !== targetW || this.canvas.height !== targetH) {
      this.canvas.width = targetW;
      this.canvas.height = targetH;
    }
    this.dpr = dpr;
  }

  _computeFitCamera() {
    const rulerLeft = this.showRulers ? 24 : 0;
    const rulerTop = this.showRulers ? 22 : 0;
    const topBarReserve = this.mode === 2 ? 56 : 28;
    const bottomReserve = this.simActive ? 104 : 62;
    const padX = Math.min(72, Math.max(28, this.cssW * 0.06));
    const availW = Math.max(100, this.cssW - rulerLeft - padX * 2);
    const availH = Math.max(100, this.cssH - rulerTop - topBarReserve - bottomReserve);
    // 旋转 90°/270° 时纸张在屏幕上宽高互换：按互换后的尺寸算缩放，纸张绕中心旋转，中心对准可用区中心即可
    const quarter = Math.round((this.angleDeg || 0) / 90) % 2 !== 0;
    const viewW = quarter ? this.pageHeightMm : this.pageWidthMm;
    const viewH = quarter ? this.pageWidthMm : this.pageHeightMm;
    const zx = availW / (Math.max(10, viewW) * this.basePxPerMm);
    const zy = availH / (Math.max(10, viewH) * this.basePxPerMm);
    const z = Math.min(4.0, Math.max(0.14, Math.min(zx, zy)));
    const s = this.pxPerMm(z);
    const pw = this.pageWidthMm * s;
    const ph = this.pageHeightMm * s;
    const px = rulerLeft + (this.cssW - rulerLeft - pw) * 0.5;
    const py = rulerTop + topBarReserve + (this.cssH - rulerTop - topBarReserve - bottomReserve - ph) * 0.5;
    return { z, px, py };
  }

  fitToView(animate = true) {
    this._setAutoFit(true);
    const { z, px, py } = this._computeFitCamera();
    this.targetZoom = z;
    this.targetPanX = px;
    this.targetPanY = py;
    if (!animate) {
      this.zoom = z;
      this.panX = px;
      this.panY = py;
      this.visualAngleDeg = this.angleDeg || 0;
      this.cb.onZoomChange?.(this.zoom);
    }
    this.requestRender();
  }

  resetZoom100() {
    this.setZoomAroundPoint(1.0, this.cssW * 0.5, this.cssH * 0.5);
  }

  stepZoom(dir) {
    let next = this.targetZoom;
    if (dir > 0) {
      for (const s of ZOOM_STEPS) {
        if (s > this.targetZoom + 0.015) { next = s; break; }
      }
    } else {
      for (let i = ZOOM_STEPS.length - 1; i >= 0; i--) {
        if (ZOOM_STEPS[i] < this.targetZoom - 0.015) { next = ZOOM_STEPS[i]; break; }
      }
    }
    this.setZoomAroundPoint(next, this.cssW * 0.5, this.cssH * 0.5);
  }

  setZoomAroundPoint(newZoom, sx, sy) {
    this._setAutoFit(false);
    const clamped = Math.min(6.0, Math.max(0.1, newZoom));
    const [mx, my] = this.screenToMm(sx, sy, true);
    this.targetZoom = clamped;
    const s = this.pxPerMm(clamped);
    const rad = ((this.angleDeg || 0) * Math.PI) / 180;
    let rx = mx;
    let ry = my;
    if (Math.abs(rad) > 0.001) {
      const cx = this.pageWidthMm * 0.5;
      const cy = this.pageHeightMm * 0.5;
      const dx = mx - cx;
      const dy = my - cy;
      rx = cx + dx * Math.cos(rad) - dy * Math.sin(rad);
      ry = cy + dx * Math.sin(rad) + dy * Math.cos(rad);
    }
    this.targetPanX = sx - rx * s;
    this.targetPanY = sy - ry * s;
    this.requestRender();
  }

  setFlipAngle(deg) {
    this.angleDeg = ((deg % 360) + 360) % 360;
    this.requestRender();
  }

  // ==================== 虚拟走刀仿真 ====================
  _invalidateSimCache() {
    this._simCache = null;
    if (this.simActive) {
      this._buildSimCache();
    }
  }

  _collectCurrentPolylines() {
    if (this.mode === 2) {
      const out = [];
      for (const el of this.elements) {
        if (Array.isArray(el.polylinesMm)) {
          for (const p of el.polylinesMm) {
            if (p.length >= 2) out.push(p);
          }
        }
      }
      return out;
    }
    return this.pagesPolylinesMm[this.activePage] || [];
  }

  _buildSimCache() {
    const polys = this._collectCurrentPolylines();
    const segs = [];
    let cum = 0;
    let prevX = 0;
    let prevY = 0;
    for (const poly of polys) {
      if (poly.length < 2) continue;
      const sx = poly[0][0];
      const sy = poly[0][1];
      const tLen = Math.hypot(sx - prevX, sy - prevY);
      if (tLen > 0.05) {
        // 空移速度折算为落笔 0.35 权重，避免长空移拖慢观看节奏
        const eff = tLen * 0.35;
        segs.push({ x0: prevX, y0: prevY, x1: sx, y1: sy, isTravel: true, start: cum, end: cum + eff });
        cum += eff;
      }
      for (let i = 1; i < poly.length; i++) {
        const nx = poly[i][0];
        const ny = poly[i][1];
        const dLen = Math.hypot(nx - poly[i - 1][0], ny - poly[i - 1][1]);
        if (dLen > 0.00005) {
          segs.push({ x0: poly[i - 1][0], y0: poly[i - 1][1], x1: nx, y1: ny, isTravel: false, start: cum, end: cum + dLen });
          cum += dLen;
        }
      }
      prevX = poly[poly.length - 1][0];
      prevY = poly[poly.length - 1][1];
    }
    this._simCache = { polys, segs, total: Math.max(0.001, cum), hasPaths: segs.length > 0 };
    return this._simCache;
  }

  startSimulation() {
    const cache = this._buildSimCache();
    this.simActive = true;
    this.simPlaying = cache.hasPaths;
    if (this.simProgress >= 0.999) this.simProgress = 0;
    if (this.autoFit) this.fitToView(true);
    this.cb.onSimStateChange?.(this.simActive, this.simPlaying, this.simProgress);
    this.requestRender();
  }

  toggleSimPlay() {
    if (!this.simActive) {
      this.startSimulation();
      return;
    }
    if (!this._simCache) this._buildSimCache();
    if (!this._simCache.hasPaths) return;
    if (!this.simPlaying && this.simProgress >= 0.999) {
      this.simProgress = 0;
    }
    this.simPlaying = !this.simPlaying;
    this.cb.onSimStateChange?.(this.simActive, this.simPlaying, this.simProgress);
    this.requestRender();
  }

  setSimProgress(p) {
    this.simProgress = Math.max(0, Math.min(1, p));
    this.simPlaying = false;
    this.cb.onSimStateChange?.(this.simActive, this.simPlaying, this.simProgress);
    this.requestRender();
  }

  stopSimulation() {
    this.simActive = false;
    this.simPlaying = false;
    if (this.autoFit) this.fitToView(true);
    this.cb.onSimStateChange?.(false, false, this.simProgress);
    this.requestRender();
  }

  // ==================== 数据快照注入 ====================
  setExcelSnapshot(snap) {
    if (this.dragState && this.dragState.kind !== "pan") {
      this.dragState = null;
      this.snapGuides = { xs: [], ys: [] };
      this._hideHud();
      if (this.canvas && !this.isSpaceDown) this.canvas.style.cursor = "default";
    }
    const modeChanged = this.mode !== 2;
    const sizeChanged = Math.abs(this.pageWidthMm - snap.pageWidthMm) > 1 || Math.abs(this.pageHeightMm - snap.pageHeightMm) > 1;
    this.mode = 2;
    this.pageWidthMm = snap.pageWidthMm;
    this.pageHeightMm = snap.pageHeightMm;
    this.angleDeg = snap.angleDeg || 0;
    this.originOffsetMm = Array.isArray(snap.originOffsetMm) ? snap.originOffsetMm.slice(0, 2) : [0, 0];
    if (typeof snap.bgAlpha === "number" && Number.isFinite(snap.bgAlpha)) {
      this.bgOpacity = snap.bgAlpha;
    }
    const prevSel = this.selectedId;
    this.elements = snap.elements || [];
    if (this.hoverId !== null && this.hoverId >= this.elements.length) {
      this.hoverId = null;
    }
    if (typeof snap.focusId === "number" && snap.focusId < this.elements.length) {
      this.selectedId = snap.focusId;
    } else if (this.selectedId !== null && this.selectedId >= this.elements.length) {
      this.selectedId = this.elements.length > 0 ? this.elements.length - 1 : null;
    }
    if (this.selectedId !== prevSel && this.selectedId !== null) {
      this.selectPop = 0.25;
    }
    this._invalidateSimCache();

    if (snap.bgImage !== this.bgImgSrc) {
      this.bgImgSrc = snap.bgImage;
      if (snap.bgImage) {
        const im = new Image();
        im.onload = () => { this.bgImg = im; this.requestRender(); };
        im.src = snap.bgImage;
      } else {
        this.bgImg = null;
      }
    }
    if (modeChanged || sizeChanged) {
      this.fitToView(true);
    } else {
      this.requestRender();
    }
    this.cb.onSelectionChange?.(this.selectedElement());
  }

  setPreviewPages(mode, resp, activePage = 0) {
    if (this.dragState && this.dragState.kind !== "pan") {
      this.dragState = null;
      this.snapGuides = { xs: [], ys: [] };
      this._hideHud();
      if (this.canvas && !this.isSpaceDown) this.canvas.style.cursor = "default";
    }
    const sizeChanged = this.mode !== mode || Math.abs(this.pageWidthMm - resp.pageWidthMm) > 1 || Math.abs(this.pageHeightMm - resp.pageHeightMm) > 1;
    this.mode = mode;
    this.pageWidthMm = resp.pageWidthMm;
    this.pageHeightMm = resp.pageHeightMm;
    this.pagesPolylinesMm = resp.pagesPolylinesMm || [[]];
    this.guidePolylinesMm = resp.guidePolylinesMm || [];
    this.activePage = Math.min(activePage, Math.max(0, this.pagesPolylinesMm.length - 1));
    this._invalidateSimCache();
    if (sizeChanged) {
      this.fitToView(true);
    } else {
      this.requestRender();
    }
  }

  setWordDocState(resp, activePage = 0) {
    this.wordState.pageGeom = resp.pageGeom || null;
    this.wordState.cursor = resp.cursor ?? 0;
    this.wordState.selStart = resp.selStart ?? 0;
    this.wordState.selEnd = resp.selEnd ?? 0;
    this.setPreviewPages(1, resp.preview, activePage);
  }

  setWordSelectionLocal(cursor, selStart, selEnd, focused = true) {
    this.wordState.cursor = cursor;
    this.wordState.selStart = Math.min(selStart, selEnd);
    this.wordState.selEnd = Math.max(selStart, selEnd);
    this.wordState.focused = focused;
    this.requestRender();
  }

  setGridSpec(cols, rows, rowGapMm, colGapMm) {
    this.gridSpec = {
      cols: Math.max(1, Number(cols) || 20),
      rows: Math.max(1, Number(rows) || 20),
      rowGapMm: Math.max(0, Number(rowGapMm) || 0),
      colGapMm: Math.max(0, Number(colGapMm) || 0),
    };
  }

  setLiveStreamTrace(runId, segs, ackedLine = 0) {
    this.liveStream = {
      active: true,
      runId,
      ackedLine: ackedLine || 0,
      segs: Array.isArray(segs) ? segs : [],
    };
    this.requestRender();
  }

  updateLiveStreamAcked(ackedLine) {
    if (this.liveStream.active && this.liveStream.ackedLine !== ackedLine) {
      this.liveStream.ackedLine = ackedLine;
      this.requestRender();
    }
  }

  clearLiveStreamTrace() {
    if (this.liveStream.active) {
      this.liveStream = { active: false, runId: 0, ackedLine: 0, segs: [] };
      this.requestRender();
    }
  }

  selectById(id) {
    if (this.mode !== 2) return;
    if (id === null || id < 0 || id >= this.elements.length) {
      this.selectedId = null;
    } else {
      this.selectedId = id;
      this.selectPop = 0.25;
    }
    this.cb.onSelectionChange?.(this.selectedElement());
    this.requestRender();
  }

  selectedElement() {
    if (this.mode !== 2 || this.selectedId === null) return null;
    return this.elements[this.selectedId] || null;
  }

  nudgeSelected(dxMm, dyMm) {
    const el = this.selectedElement();
    if (!el || el.locked) return;
    // 方向键按屏幕方向移动：把屏幕位移逆旋转回纸面坐标（旋转 90°/180°/270° 都适用）
    const q = ((Math.round((this.angleDeg || 0) / 90) % 4) + 4) % 4;
    const [pdx, pdy] = [[dxMm, dyMm], [dyMm, -dxMm], [-dxMm, -dyMm], [-dyMm, dxMm]][q];
    const [ox0, ox1, oy0, oy1] = this._rotatedOffsets(el.wMm, el.hMm, el.rotationDeg);
    const spanW = Math.max(4, ox1 - ox0);
    const spanH = Math.max(4, oy1 - oy0);
    const minX = -ox0 - spanW * 0.5;
    const maxX = this.pageWidthMm - ox0 - 2;
    const minY = -oy0 - spanH * 0.5;
    const maxY = this.pageHeightMm - oy0 - 2;
    const nx = Math.max(minX, Math.min(maxX, Math.round((el.xMm + pdx) * 10) / 10));
    const ny = Math.max(minY, Math.min(maxY, Math.round((el.yMm + pdy) * 10) / 10));
    el.xMm = nx;
    el.yMm = ny;
    this.cb.onLiveTransform?.(el);
    this.requestRender();
    this.cb.onCommitTransform?.(el.id, { op: "move", xMm: nx, yMm: ny });
  }

  cancelInteraction() {
    if (this.dragState) {
      const st = this.dragState;
      const el = typeof st.id === "number" ? this.elements[st.id] : null;
      if (st.kind === "move" && el) {
        el.xMm = st.origX;
        el.yMm = st.origY;
        this.cb.onLiveTransform?.(el);
      } else if (st.kind === "rotate" && el) {
        el.xMm = st.origX;
        el.yMm = st.origY;
        el.rotationDeg = st.origRot;
        this.cb.onLiveTransform?.(el);
      } else if (st.kind === "resize" && st.el) {
        this.cb.onLiveTransform?.(st.el);
      }
      this.dragState = null;
    }
    this.isSpaceDown = false;
    this.snapGuides = { xs: [], ys: [] };
    this._hideHud();
    if (this.canvas) this.canvas.style.cursor = "default";
    this.requestRender();
  }

  // ==================== 几何碰撞与智能磁吸 ====================
  _elementCenterMm(el) {
    const rad = ((el.rotationDeg || 0) * Math.PI) / 180;
    const lx = el.wMm * 0.5;
    const ly = el.hMm * 0.5;
    return [
      el.xMm + lx * Math.cos(rad) - ly * Math.sin(rad),
      el.yMm + lx * Math.sin(rad) + ly * Math.cos(rad),
    ];
  }

  _rotatedOffsets(wMm, hMm, rotationDeg = 0) {
    const rad = ((rotationDeg || 0) * Math.PI) / 180;
    if (Math.abs(rad) < 0.0005) {
      return [0, wMm, 0, hMm];
    }
    const c = Math.cos(rad);
    const s = Math.sin(rad);
    const xs = [0, wMm * c, wMm * c - hMm * s, -hMm * s];
    const ys = [0, wMm * s, wMm * s + hMm * c, hMm * c];
    return [Math.min(...xs), Math.max(...xs), Math.min(...ys), Math.max(...ys)];
  }
  _toElementLocalMm(el, mx, my) {
    const dx = mx - el.xMm;
    const dy = my - el.yMm;
    const rad = (-el.rotationDeg * Math.PI) / 180;
    const c = Math.cos(rad);
    const s = Math.sin(rad);
    return [dx * c - dy * s, dx * s + dy * c];
  }

  _elementPointToScreen(el, lx, ly) {
    const rad = (el.rotationDeg * Math.PI) / 180;
    const wx = el.xMm + lx * Math.cos(rad) - ly * Math.sin(rad);
    const wy = el.yMm + lx * Math.sin(rad) + ly * Math.cos(rad);
    return this.mmToScreen(wx, wy);
  }

  _hitTestHandle(el, sx, sy) {
    const rotOffsetMm = 18 / Math.max(0.4, this.pxPerMm());
    const [rTopX, rTopY] = this._elementPointToScreen(el, el.wMm * 0.5, -rotOffsetMm);
    if (Math.hypot(sx - rTopX, sy - rTopY) <= 10) return "rotate";

    const [seX, seY] = this._elementPointToScreen(el, el.wMm, el.hMm);
    if (Math.hypot(sx - seX, sy - seY) <= 10) return "resize-se";

    const [eX, eY] = this._elementPointToScreen(el, el.wMm, el.hMm * 0.5);
    if (Math.hypot(sx - eX, sy - eY) <= 8.5) return "resize-e";

    const [sX, sY] = this._elementPointToScreen(el, el.wMm * 0.5, el.hMm);
    if (Math.hypot(sx - sX, sy - sY) <= 8.5) return "resize-s";

    return null;
  }

  _hitTestElement(mx, my) {
    for (let i = this.elements.length - 1; i >= 0; i--) {
      const el = this.elements[i];
      const [lx, ly] = this._toElementLocalMm(el, mx, my);
      if (lx >= -1.8 && lx <= el.wMm + 1.8 && ly >= -1.8 && ly <= el.hMm + 1.8) {
        return i;
      }
    }
    return null;
  }

  _hitTestSheetCell(el, mx, my) {
    if (!el || el.kind !== "sheet") return null;
    const [lx, ly] = this._toElementLocalMm(el, mx, my);
    if (lx < -0.5 || lx > el.wMm + 0.5 || ly < -0.5 || ly > el.hMm + 0.5) return null;
    const cwArr = Array.isArray(el.raw?.cellWidth) ? el.raw.cellWidth : [];
    const chArr = Array.isArray(el.raw?.cellHeight) ? el.raw.cellHeight : [];
    if (!cwArr.length || !chArr.length) return null;
    const totalCw = cwArr.reduce((acc, v) => acc + Math.max(1, Number(v) || 1), 0);
    const totalCh = chArr.reduce((acc, v) => acc + Math.max(1, Number(v) || 1), 0);
    const clampedX = Math.max(0, Math.min(el.wMm, lx));
    const clampedY = Math.max(0, Math.min(el.hMm, ly));

    let col = cwArr.length - 1;
    let accW = 0;
    for (let c = 0; c < cwArr.length; c++) {
      accW += (Math.max(1, Number(cwArr[c]) || 1) / totalCw) * el.wMm;
      if (clampedX <= accW + 1e-4) {
        col = c;
        break;
      }
    }
    let row = chArr.length - 1;
    let accH = 0;
    for (let r = 0; r < chArr.length; r++) {
      accH += (Math.max(1, Number(chArr[r]) || 1) / totalCh) * el.hMm;
      if (clampedY <= accH + 1e-4) {
        row = r;
        break;
      }
    }

    const merges = Array.isArray(el.raw?.cellRange) ? el.raw.cellRange : [];
    for (const m of merges) {
      if (
        row >= Number(m.firstRow) &&
        row <= Number(m.lastRow) &&
        col >= Number(m.firstCol) &&
        col <= Number(m.lastCol)
      ) {
        row = Number(m.firstRow);
        col = Number(m.firstCol);
        break;
      }
    }
    return { row, col };
  }

  _hitTestGridRow(mx, my) {
    if (this.mode !== 3) return null;
    if (mx < -2 || mx > this.pageWidthMm + 2 || my < -2 || my > this.pageHeightMm + 2) return null;
    const rows = Math.max(1, this.gridSpec.rows || 20);
    const rg = Math.max(0, this.gridSpec.rowGapMm || 0);
    const ch = (this.pageHeightMm - Math.max(0, rows - 1) * rg) / rows;
    const stride = Math.max(0.5, ch + rg);
    const clampedY = Math.max(0, Math.min(this.pageHeightMm - 0.01, my));
    return Math.max(0, Math.min(rows - 1, Math.floor(clampedY / stride)));
  }

  _hitTestWordCharIndex(mx, my) {
    const geom = this.wordState.pageGeom;
    if (!geom || !Array.isArray(geom.lines) || geom.lines.length === 0) return 0;
    const lh = Math.max(1, geom.lineHMm || 8);
    let bestLine = geom.lines[geom.lines.length - 1];
    for (const ln of geom.lines) {
      const topY = geom.topGapMm + ln.lineTyMm;
      if (my <= topY + lh) {
        bestLine = ln;
        break;
      }
    }
    if (!bestLine || !bestLine.chars.length) return geom.totalChars || 0;
    for (const ch of bestLine.chars) {
      if (ch.ch === 10 || ch.ch === 12) {
        return ch.index;
      }
      const midX = ch.xMm + Math.max(0.5, ch.advMm) * 0.5;
      if (mx <= midX) {
        return ch.index;
      }
    }
    const last = bestLine.chars[bestLine.chars.length - 1];
    if (last.ch === 10 || last.ch === 12) return last.index;
    return last.index + 1;
  }

  _computeMagneticSnap(dragIdx, rawX, rawY, wMm, hMm, rotationDeg, disableSnap) {
    if (disableSnap) {
      this.snapGuides = { xs: [], ys: [] };
      return [rawX, rawY];
    }
    const thresh = Math.min(3.0, Math.max(1.2, 6.5 / this.pxPerMm()));
    const candX = [0, 15, this.pageWidthMm * 0.5, this.pageWidthMm - 15, this.pageWidthMm];
    const candY = [0, 15, this.pageHeightMm * 0.5, this.pageHeightMm - 15, this.pageHeightMm];

    for (let i = 0; i < this.elements.length; i++) {
      if (i === dragIdx) continue;
      const o = this.elements[i];
      const [ox0, ox1, oy0, oy1] = this._rotatedOffsets(o.wMm, o.hMm, o.rotationDeg);
      candX.push(o.xMm + ox0, o.xMm + (ox0 + ox1) * 0.5, o.xMm + ox1);
      candY.push(o.yMm + oy0, o.yMm + (oy0 + oy1) * 0.5, o.yMm + oy1);
    }

    const [ax0, ax1, ay0, ay1] = this._rotatedOffsets(wMm, hMm, rotationDeg);
    let bestDx = Infinity;
    let snapLineX = null;
    for (const anchor of [ax0, (ax0 + ax1) * 0.5, ax1]) {
      const curEdge = rawX + anchor;
      for (const cx of candX) {
        const diff = cx - curEdge;
        if (Math.abs(diff) <= thresh && Math.abs(diff) < Math.abs(bestDx)) {
          bestDx = diff;
          snapLineX = cx;
        }
      }
    }

    let bestDy = Infinity;
    let snapLineY = null;
    for (const anchor of [ay0, (ay0 + ay1) * 0.5, ay1]) {
      const curEdge = rawY + anchor;
      for (const cy of candY) {
        const diff = cy - curEdge;
        if (Math.abs(diff) <= thresh && Math.abs(diff) < Math.abs(bestDy)) {
          bestDy = diff;
          snapLineY = cy;
        }
      }
    }

    const finalX = Number.isFinite(bestDx) ? rawX + bestDx : rawX;
    const finalY = Number.isFinite(bestDy) ? rawY + bestDy : rawY;
    this.snapGuides = {
      xs: snapLineX !== null ? [snapLineX] : [],
      ys: snapLineY !== null ? [snapLineY] : [],
    };
    return [finalX, finalY];
  }

  _showHud(sx, sy, text) {
    if (!this.hudEl) return;
    this.hudEl.textContent = text;
    this.hudEl.style.left = `${sx}px`;
    this.hudEl.style.top = `${sy}px`;
    this.hudEl.classList.add("visible");
  }

  _hideHud() {
    this.hudEl?.classList.remove("visible");
  }

  // ==================== 交互事件绑定 ====================
  _bindEvents() {
    this.canvas.addEventListener("wheel", (e) => {
      e.preventDefault();
      const rect = this.canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      if (e.ctrlKey || e.metaKey) {
        const factor = Math.exp(-e.deltaY * 0.0018);
        this.setZoomAroundPoint(this.targetZoom * factor, sx, sy);
      } else {
        this._setAutoFit(false);
        this.targetPanX -= e.deltaX;
        this.targetPanY -= e.deltaY;
        this.requestRender();
      }
    }, { passive: false });

    window.addEventListener("keydown", (e) => {
      if (
        e.code === "Space" &&
        !["INPUT", "TEXTAREA", "SELECT"].includes(document.activeElement?.tagName) &&
        !document.activeElement?.isContentEditable
      ) {
        if (!document.getElementById("modal-backdrop")?.classList.contains("open")) {
          e.preventDefault();
          if (this.simActive) {
            this.toggleSimPlay();
            return;
          }
          this.isSpaceDown = true;
          if (!this.dragState) this.canvas.style.cursor = "grab";
        }
      }
    });
    window.addEventListener("keyup", (e) => {
      if (e.code === "Space") {
        this.isSpaceDown = false;
        if (!this.dragState) this.canvas.style.cursor = "default";
      }
    });
    window.addEventListener("blur", () => {
      this.cancelInteraction();
    });

    this.canvas.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      const rect = this.canvas.getBoundingClientRect();
      const [mx, my] = this.screenToMm(e.clientX - rect.left, e.clientY - rect.top);
      if (this.mode === 2) {
        const hitIdx = this._hitTestElement(mx, my);
        if (hitIdx !== null && hitIdx !== this.selectedId) {
          this.selectedId = hitIdx;
          this.selectPop = 0.35;
          this.cb.onSelectionChange?.(this.elements[hitIdx]);
          this.requestRender();
        }
        const sel = this.selectedElement();
        const hitCell = sel?.kind === "sheet" ? this._hitTestSheetCell(sel, mx, my) : null;
        this.cb.onContextMenu?.(e.clientX, e.clientY, sel, { mode: 2, hitCell });
      } else if (this.mode === 1) {
        this.wordState.focused = true;
        this.cb.onContextMenu?.(e.clientX, e.clientY, null, { mode: 1 });
      } else if (this.mode === 3) {
        const gridRow = this._hitTestGridRow(mx, my);
        this.cb.onContextMenu?.(e.clientX, e.clientY, null, { mode: 3, gridRow });
      }
    });

    this.canvas.addEventListener("mousedown", (e) => {
      this.cb.onDismissContextMenu?.();
      if (e.button !== 0 && e.button !== 1) return;
      const rect = this.canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      const [mx, my] = this.screenToMm(sx, sy);

      if (e.button === 1 || this.isSpaceDown) {
        this._setAutoFit(false);
        this.canvas.style.cursor = "grabbing";
        this.dragState = { kind: "pan", startSx: sx, startSy: sy, origPanX: this.panX, origPanY: this.panY };
        return;
      }

      if (this.mode === 1 && !this.simActive && !this.liveStream.active) {
        if (mx >= -5 && mx <= this.pageWidthMm + 5 && my >= -5 && my <= this.pageHeightMm + 5) {
          const idx = this._hitTestWordCharIndex(mx, my);
          const anchor = e.shiftKey ? this.wordState.cursor : idx;
          this.setWordSelectionLocal(idx, anchor, idx, true);
          this.dragState = { kind: "word-select", anchorIdx: anchor, curIdx: idx };
          this.cb.onWordFocus?.();
          return;
        }
      }

      // 表格页拖坐标原点手柄
      if (this.mode === 2 && !this.simActive && e.button === 0 && this.originDragEnabled) {
        const [ox, oy] = this._axesOriginScreen();
        if (Math.hypot(sx - ox, sy - oy) <= 10) {
          const o = this.originOffsetMm || [0, 0];
          this.dragState = { kind: "origin", startSx: sx, startSy: sy, orig: [o[0], o[1]], moved: false };
          this.canvas.style.cursor = "move";
          return;
        }
      }

      if (this.mode === 2 && !this.simActive) {
        const curSel = this.selectedElement();
        if (curSel && !curSel.locked) {
          const sheetDiv = curSel.kind === "sheet" ? this._hitTestSheetDivider(curSel, sx, sy) : null;
          if (sheetDiv) {
            this.dragState = {
              kind: sheetDiv.kind,
              id: curSel.id,
              el: curSel,
              index: sheetDiv.index,
              origWidths: [...sheetDiv.colWidthsPx],
              origHeights: [...sheetDiv.rowHeightsPx],
              previewWidths: [...sheetDiv.colWidthsPx],
              previewHeights: [...sheetDiv.rowHeightsPx],
              startSx: sx,
              startSy: sy,
              moved: false,
            };
            this.canvas.style.cursor = sheetDiv.kind === "sheet-col" ? "col-resize" : "row-resize";
            return;
          }
          const handle = this._hitTestHandle(curSel, sx, sy);
          if (handle && handle.startsWith("resize")) {
            this.dragState = {
              kind: "resize",
              axis: handle,
              id: curSel.id,
              el: curSel,
              startSx: sx,
              startSy: sy,
              previewW: curSel.wMm,
              previewH: curSel.hMm,
              moved: false,
            };
            return;
          }
          if (handle === "rotate") {
            const [cxMm, cyMm] = this._elementCenterMm(curSel);
            const [cx, cy] = this.mmToScreen(cxMm, cyMm);
            const startAng = Math.atan2(sy - cy, sx - cx);
            this.dragState = {
              kind: "rotate",
              id: curSel.id,
              origRot: curSel.rotationDeg,
              origX: curSel.xMm,
              origY: curSel.yMm,
              cxMm,
              cyMm,
              startSx: sx,
              startSy: sy,
              cx,
              cy,
              startAng,
              previewRot: curSel.rotationDeg,
              moved: false,
            };
            return;
          }
        }

        const hitIdx = this._hitTestElement(mx, my);
        if (hitIdx !== null) {
          const changed = this.selectedId !== hitIdx;
          this.selectedId = hitIdx;
          if (changed) this.selectPop = 0.3;
          const el = this.elements[hitIdx];
          this.cb.onSelectionChange?.(el);
          if (!el.locked) {
            this.dragState = {
              kind: "move",
              id: hitIdx,
              startMx: mx,
              startMy: my,
              origX: el.xMm,
              origY: el.yMm,
              moved: false,
            };
          }
          this.requestRender();
          return;
        } else if (this.selectedId !== null) {
          this.selectedId = null;
          this.cb.onSelectionChange?.(null);
          this.requestRender();
        }
      }

      this._setAutoFit(false);
      this.canvas.style.cursor = "grabbing";
      this.dragState = { kind: "pan", startSx: sx, startSy: sy, origPanX: this.panX, origPanY: this.panY };
    });

    window.addEventListener("mousemove", (e) => {
      const rect = this.canvas.getBoundingClientRect();
      const sx = e.clientX - rect.left;
      const sy = e.clientY - rect.top;
      if (sx >= 0 && sy >= 0 && sx <= this.cssW && sy <= this.cssH) {
        const [mx, my] = this.screenToMm(sx, sy);
        this.cb.onMouseCoords?.(mx, my);

        if (!this.dragState && !this.isSpaceDown) {
          if (this.mode === 2 && !this.simActive) {
            const curSel = this.selectedElement();
            const h = curSel && !curSel.locked ? this._hitTestHandle(curSel, sx, sy) : null;
            const hit = this._hitTestElement(mx, my);
            if (hit !== this.hoverId) {
              this.hoverId = hit;
              this.requestRender();
            }
            if (h === "resize-se") this.canvas.style.cursor = "nwse-resize";
            else if (h === "resize-e") this.canvas.style.cursor = "ew-resize";
            else if (h === "resize-s") this.canvas.style.cursor = "ns-resize";
            else if (h === "rotate") this.canvas.style.cursor = "crosshair";
            else if (hit !== null) this.canvas.style.cursor = "move";
            else this.canvas.style.cursor = "default";
          } else if (this.mode === 1 && !this.simActive && !this.liveStream.active) {
            const onPaper = mx >= 0 && mx <= this.pageWidthMm && my >= 0 && my <= this.pageHeightMm;
            this.canvas.style.cursor = onPaper ? "text" : "default";
          } else {
            this.canvas.style.cursor = "default";
          }
        }
      }

      if (!this.dragState) return;
      const st = this.dragState;
      if (st.kind === "word-select") {
        const [mx, my] = this.screenToMm(sx, sy);
        const idx = this._hitTestWordCharIndex(mx, my);
        if (idx !== st.curIdx) {
          st.curIdx = idx;
          this.setWordSelectionLocal(idx, st.anchorIdx, idx, true);
        }
        return;
      }
      if (st.kind === "origin") {
        const s = this.pxPerMm();
        this.originOffsetMm = [
          Math.round((st.orig[0] + (sx - st.startSx) / s) * 10) / 10,
          Math.round((st.orig[1] + (sy - st.startSy) / s) * 10) / 10,
        ];
        st.moved = true;
        this.requestRender();
      } else if (st.kind === "pan") {
        const nx = st.origPanX + (sx - st.startSx);
        const ny = st.origPanY + (sy - st.startSy);
        this.panX = nx;
        this.panY = ny;
        this.targetPanX = nx;
        this.targetPanY = ny;
        this.requestRender();
      } else if (st.kind === "move") {
        const [mx, my] = this.screenToMm(sx, sy);
        const dx = mx - st.startMx;
        const dy = my - st.startMy;
        if (Math.hypot(dx, dy) > 0.2) st.moved = true;
        if (st.moved) {
          const el = this.elements[st.id];
          if (el) {
            const [ox0, ox1, oy0, oy1] = this._rotatedOffsets(el.wMm, el.hMm, el.rotationDeg);
            const spanW = Math.max(4, ox1 - ox0);
            const spanH = Math.max(4, oy1 - oy0);
            const rawX = Math.max(-ox0 - spanW * 0.5, Math.min(this.pageWidthMm - ox0 - 2, st.origX + dx));
            const rawY = Math.max(-oy0 - spanH * 0.5, Math.min(this.pageHeightMm - oy0 - 2, st.origY + dy));
            const [snappedX, snappedY] = this._computeMagneticSnap(st.id, rawX, rawY, el.wMm, el.hMm, el.rotationDeg, e.altKey);
            el.xMm = Math.round(snappedX * 10) / 10;
            el.yMm = Math.round(snappedY * 10) / 10;
            st.deltaX = el.xMm - st.origX;
            st.deltaY = el.yMm - st.origY;
            this._showHud(sx, sy, `X ${el.xMm.toFixed(1)}   Y ${el.yMm.toFixed(1)} mm`);
            this.cb.onLiveTransform?.(el);
            this.requestRender();
          }
        }
      } else if (st.kind === "sheet-col" || st.kind === "sheet-row") {
        if (Math.hypot(sx - st.startSx, sy - st.startSy) > 2) st.moved = true;
        if (st.moved) {
          const [mx, my] = this.screenToMm(sx, sy);
          const [lx, ly] = this._toElementLocalMm(st.el, mx, my);
          const pxPerMm96 = 96 / 25.4;
          if (st.kind === "sheet-col") {
            let prevPx = 0;
            for (let c = 0; c < st.index; c++) prevPx += st.origWidths[c];
            const nextW = Math.max(8, Math.round(lx * pxPerMm96 - prevPx));
            st.previewWidths = [...st.origWidths];
            st.previewWidths[st.index] = nextW;
            this._showHud(sx, sy, `第 ${st.index + 1} 列宽：${(nextW / pxPerMm96).toFixed(1)} mm (${nextW}px)`);
          } else {
            let prevPx = 0;
            for (let r = 0; r < st.index; r++) prevPx += st.origHeights[r];
            const nextH = Math.max(8, Math.round(ly * pxPerMm96 - prevPx));
            st.previewHeights = [...st.origHeights];
            st.previewHeights[st.index] = nextH;
            this._showHud(sx, sy, `第 ${st.index + 1} 行高：${(nextH / pxPerMm96).toFixed(1)} mm (${nextH}px)`);
          }
          this.requestRender();
        }
      } else if (st.kind === "resize") {
        if (Math.hypot(sx - st.startSx, sy - st.startSy) > 2) st.moved = true;
        if (st.moved) {
          const [mx, my] = this.screenToMm(sx, sy);
          const [lx, ly] = this._toElementLocalMm(st.el, mx, my);
          if (st.axis === "resize-e") {
            st.previewW = Math.round(Math.max(5, lx) * 10) / 10;
          } else if (st.axis === "resize-s") {
            st.previewH = Math.round(Math.max(5, ly) * 10) / 10;
          } else {
            st.previewW = Math.round(Math.max(5, lx) * 10) / 10;
            st.previewH = Math.round(Math.max(5, ly) * 10) / 10;
          }
          this._showHud(sx, sy, `${st.previewW.toFixed(1)} × ${st.previewH.toFixed(1)} mm`);
          this.cb.onLiveTransform?.({ ...st.el, wMm: st.previewW, hMm: st.previewH });
          this.requestRender();
        }
      } else if (st.kind === "rotate") {
        if (Math.hypot(sx - st.startSx, sy - st.startSy) > 2) st.moved = true;
        if (st.moved) {
          const curAng = Math.atan2(sy - st.cy, sx - st.cx);
          const sign = 1;
          const dAng = Math.atan2(Math.sin(curAng - st.startAng), Math.cos(curAng - st.startAng)) * sign;
          let deg = st.origRot + (dAng * 180) / Math.PI;
          if (e.shiftKey) {
            deg = Math.round(deg / 15) * 15;
          } else {
            deg = Math.round(deg * 2) / 2;
          }
          st.previewRot = deg;
          const el = this.elements[st.id];
          if (el) {
            const rad = (st.previewRot * Math.PI) / 180;
            const lx = el.wMm * 0.5;
            const ly = el.hMm * 0.5;
            el.xMm = Math.round((st.cxMm - (lx * Math.cos(rad) - ly * Math.sin(rad))) * 10) / 10;
            el.yMm = Math.round((st.cyMm - (lx * Math.sin(rad) + ly * Math.cos(rad))) * 10) / 10;
            el.rotationDeg = st.previewRot;
            this._showHud(sx, sy, `${st.previewRot.toFixed(1)}°${e.shiftKey ? " (15°吸附)" : ""}`);
            this.cb.onLiveTransform?.(el);
          }
          this.requestRender();
        }
      }
    });

    window.addEventListener("mouseup", () => {
      if (!this.dragState) return;
      const st = this.dragState;
      this.dragState = null;
      this.snapGuides = { xs: [], ys: [] };
      this._hideHud();
      if (!this.isSpaceDown) this.canvas.style.cursor = "default";

      if (st.kind === "origin") {
        if (st.moved) this.cb.onOriginDragEnd?.(this.originOffsetMm[0], this.originOffsetMm[1]);
        return;
      }
      if (st.kind === "word-select") {
        const s0 = Math.min(st.anchorIdx, st.curIdx);
        const s1 = Math.max(st.anchorIdx, st.curIdx);
        this.cb.onWordSelectionCommit?.(st.curIdx, s0, s1);
        this.requestRender();
        return;
      }
      if (st.kind === "sheet-col" || st.kind === "sheet-row") {
        if (st.moved) {
          this.cb.onSheetDividerResize?.(st.el, st.previewWidths, st.previewHeights);
        } else {
          this.requestRender();
        }
        return;
      }
      if (st.kind === "move" && st.moved) {
        const el = this.elements[st.id];
        if (el) this.cb.onCommitTransform?.(st.id, { op: "move", xMm: el.xMm, yMm: el.yMm });
      } else if (st.kind === "resize" && st.moved) {
        this.cb.onCommitTransform?.(st.id, {
          op: "resize",
          newWMm: st.previewW,
          newHMm: st.previewH,
          autoHeight: st.axis === "resize-e",
        });
      } else if (st.kind === "rotate" && st.moved) {
        const el = this.elements[st.id];
        if (el) {
          this.cb.onCommitTransform?.(st.id, {
            op: "rotate",
            rotationDeg: st.previewRot,
            xMm: el.xMm,
            yMm: el.yMm,
          });
        }
      } else {
        this.requestRender();
      }
    });

    this.canvas.addEventListener("dblclick", (e) => {
      if (this.mode !== 2 || this.simActive) return;
      const rect = this.canvas.getBoundingClientRect();
      const [mx, my] = this.screenToMm(e.clientX - rect.left, e.clientY - rect.top);
      const hit = this._hitTestElement(mx, my);
      if (hit !== null) {
        this.selectedId = hit;
        const el = this.elements[hit];
        this.cb.onSelectionChange?.(el);
        this.cb.onEditElement?.(el);
      }
    });

    this.canvas.addEventListener("mouseleave", () => {
      if (this.hoverId !== null) {
        this.hoverId = null;
        this.requestRender();
      }
      this.cb.onMouseCoords?.(null, null);
    });
  }

  // ==================== 120Hz rAF 动画调度与绘制 ====================
  requestRender() {
    if (this._rafId !== null) return;
    this._rafId = requestAnimationFrame((ts) => this._tick(ts));
  }

  render() {
    this.requestRender();
  }

  _tick(ts) {
    this._rafId = null;
    const dt = this._lastTs ? Math.min(0.05, Math.max(0.001, (ts - this._lastTs) / 1000)) : 1 / 60;
    this._lastTs = ts;

    let keepAlive = false;
    const damp = 1 - Math.exp(-20 * dt);

    // 1. 相机阻尼插值
    const dz = this.targetZoom - this.zoom;
    const dx = this.targetPanX - this.panX;
    const dy = this.targetPanY - this.panY;
    if (Math.abs(dz) > 0.0004 || Math.abs(dx) > 0.12 || Math.abs(dy) > 0.12) {
      this.zoom += dz * damp;
      this.panX += dx * damp;
      this.panY += dy * damp;
      this.cb.onZoomChange?.(this.zoom);
      keepAlive = true;
    } else if (dz !== 0 || dx !== 0 || dy !== 0) {
      this.zoom = this.targetZoom;
      this.panX = this.targetPanX;
      this.panY = this.targetPanY;
      this.cb.onZoomChange?.(this.zoom);
    }

    // 2. 180° 页面平滑翻转插值
    const targetAng = this.angleDeg || 0;
    let dAng = targetAng - this.visualAngleDeg;
    if (dAng > 180) dAng -= 360;
    if (dAng < -180) dAng += 360;
    if (Math.abs(dAng) > 0.12) {
      this.visualAngleDeg = (this.visualAngleDeg + dAng * (1 - Math.exp(-16 * dt)) + 360) % 360;
      keepAlive = true;
    } else {
      this.visualAngleDeg = targetAng;
    }

    // 3. 选中手柄弹出弹簧
    if (this.selectPop < 0.995) {
      this.selectPop += (1 - this.selectPop) * (1 - Math.exp(-24 * dt));
      keepAlive = true;
    } else {
      this.selectPop = 1;
    }

    // 4. 走刀模拟推进
    if (this.simActive && this.simPlaying) {
      const cache = this._simCache || this._buildSimCache();
      if (cache.hasPaths) {
        const baseMmPerSec = 36;
        this.simProgress += (baseMmPerSec * this.simSpeed * dt) / cache.total;
        if (this.simProgress >= 1) {
          this.simProgress = 1;
          this.simPlaying = false;
        } else {
          keepAlive = true;
        }
        this.cb.onSimStateChange?.(this.simActive, this.simPlaying, this.simProgress);
      } else {
        this.simPlaying = false;
      }
    }

    this._paintFrame();

    if (keepAlive) {
      this._lastTs = ts;
      this._rafId = requestAnimationFrame((nextTs) => this._tick(nextTs));
    } else {
      this._lastTs = 0;
    }
  }

  _paintFrame() {
    const ctx = this.ctx;
    const styles = getComputedStyle(document.documentElement);
    const paperCol = styles.getPropertyValue("--paper").trim() || "#ffffff";
    const inkCol = styles.getPropertyValue("--ink").trim() || "#1b2028";
    const panelCol = styles.getPropertyValue("--panel").trim() || "#ffffff";
    const lineCol = styles.getPropertyValue("--line").trim() || "#e2e6ee";
    const mutedCol = styles.getPropertyValue("--muted").trim() || "#646e7d";
    const accentCol = styles.getPropertyValue("--accent").trim() || "#2b59c3";
    const snapCol = styles.getPropertyValue("--snap").trim() || "#ec4899";
    const guideCol = styles.getPropertyValue("--guide").trim() || "rgba(43,89,195,0.18)";

    ctx.save();
    ctx.scale(this.dpr, this.dpr);
    ctx.clearRect(0, 0, this.cssW, this.cssH);

    const s = this.pxPerMm();
    const pw = this.pageWidthMm * s;
    const ph = this.pageHeightMm * s;

    // 纸面整体旋转变换（支持平滑过渡）
    ctx.save();
    if (Math.abs(this.visualAngleDeg) > 0.05) {
      const cx = this.panX + pw * 0.5;
      const cy = this.panY + ph * 0.5;
      ctx.translate(cx, cy);
      ctx.rotate((this.visualAngleDeg * Math.PI) / 180);
      ctx.translate(-cx, -cy);
    }

    // 1. 悬浮宣纸立体双层柔和阴影
    ctx.save();
    ctx.shadowColor = "rgba(15, 23, 42, 0.16)";
    ctx.shadowBlur = 28;
    ctx.shadowOffsetY = 8;
    ctx.fillStyle = paperCol;
    ctx.fillRect(this.panX, this.panY, pw, ph);
    ctx.restore();

    ctx.strokeStyle = lineCol;
    ctx.lineWidth = 1;
    ctx.strokeRect(this.panX, this.panY, pw, ph);

    // 四角精微裁切参考线（增强实体纸张精密感）
    this._paintCornerTicks(ctx, pw, ph, mutedCol);

    // 2. 背景底图
    if (this.mode === 2 && this.bgImg) {
      ctx.save();
      ctx.globalAlpha = this.bgOpacity;
      ctx.drawImage(this.bgImg, this.panX, this.panY, pw, ph);
      ctx.restore();
    }

    // 3. 10mm 网格与 50mm 主干线
    if (this.showGrid) {
      this._paintGrid(ctx, pw, ph, s, guideCol);
    }

    // 4. 内容绘制（走刀模拟模式 vs 真机实时书写上色 vs 正常排版预览模式）
    if (this.simActive) {
      if (this.mode !== 2 && this.guidePolylinesMm.length > 0) {
        ctx.save();
        ctx.strokeStyle = guideCol;
        ctx.lineWidth = 0.9;
        ctx.beginPath();
        for (const g of this.guidePolylinesMm) {
          if (g.length < 2) continue;
          ctx.moveTo(this.panX + g[0][0] * s, this.panY + g[0][1] * s);
          for (let k = 1; k < g.length; k++) {
            ctx.lineTo(this.panX + g[k][0] * s, this.panY + g[k][1] * s);
          }
        }
        ctx.stroke();
        ctx.restore();
      }
      this._paintSimulation(ctx, s, inkCol, accentCol);
    } else if (this.liveStream.active && this.liveStream.segs.length > 0) {
      this._paintLiveStreamProgress(ctx, s, inkCol, guideCol);
    } else if (this.mode === 2) {
      this._paintExcelElements(ctx, s, inkCol, accentCol, mutedCol);
      this._paintSnapGuides(ctx, pw, ph, s, snapCol);
    } else {
      this._paintPreviewPolys(ctx, s, inkCol, guideCol, mutedCol);
      if (this.mode === 1) {
        this._paintWordOverlay(ctx, s, accentCol, mutedCol);
      }
    }

    ctx.restore(); // 结束纸面变换

    // 5. 坐标原点轴向指示器
    this._paintAxesOrigin(ctx, pw, ph);

    // 6. 顶/左动态毫米标尺
    if (this.showRulers) {
      this._paintRulers(ctx, panelCol, lineCol, mutedCol, accentCol);
    }

    ctx.restore();
  }

  _paintCornerTicks(ctx, pw, ph, mutedCol) {
    const len = 7;
    const off = 5;
    const x0 = this.panX;
    const y0 = this.panY;
    const x1 = x0 + pw;
    const y1 = y0 + ph;
    ctx.save();
    ctx.strokeStyle = mutedCol;
    ctx.globalAlpha = 0.34;
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(x0 - off, y0); ctx.lineTo(x0 - off - len, y0);
    ctx.moveTo(x0, y0 - off); ctx.lineTo(x0, y0 - off - len);
    ctx.moveTo(x1 + off, y0); ctx.lineTo(x1 + off + len, y0);
    ctx.moveTo(x1, y0 - off); ctx.lineTo(x1, y0 - off - len);
    ctx.moveTo(x0 - off, y1); ctx.lineTo(x0 - off - len, y1);
    ctx.moveTo(x0, y1 + off); ctx.lineTo(x0, y1 + off + len);
    ctx.moveTo(x1 + off, y1); ctx.lineTo(x1 + off + len, y1);
    ctx.moveTo(x1, y1 + off); ctx.lineTo(x1, y1 + off + len);
    ctx.stroke();
    ctx.restore();
  }

  _paintGrid(ctx, pw, ph, s, guideCol) {
    const stepPx = 10 * s;
    if (stepPx < 5) return;
    ctx.save();
    ctx.strokeStyle = guideCol;
    ctx.lineWidth = 0.7;
    ctx.beginPath();
    for (let x = 10; x < this.pageWidthMm; x += 10) {
      if (x % 50 === 0) continue;
      const sx = this.panX + x * s;
      ctx.moveTo(sx, this.panY);
      ctx.lineTo(sx, this.panY + ph);
    }
    for (let y = 10; y < this.pageHeightMm; y += 10) {
      if (y % 50 === 0) continue;
      const sy = this.panY + y * s;
      ctx.moveTo(this.panX, sy);
      ctx.lineTo(this.panX + pw, sy);
    }
    ctx.stroke();

    // 50mm 加重参考线
    ctx.lineWidth = 1.15;
    ctx.beginPath();
    for (let x = 50; x < this.pageWidthMm; x += 50) {
      const sx = this.panX + x * s;
      ctx.moveTo(sx, this.panY);
      ctx.lineTo(sx, this.panY + ph);
    }
    for (let y = 50; y < this.pageHeightMm; y += 50) {
      const sy = this.panY + y * s;
      ctx.moveTo(this.panX, sy);
      ctx.lineTo(this.panX + pw, sy);
    }
    ctx.stroke();
    ctx.restore();
  }

  /** 表格元素的单元格参考线：按 cellWidth / cellHeight 比例分格，合并格（cellRange）只画外框。 */
  _paintSheetCellGuides(ctx, el, mutedCol) {
    const cw = Array.isArray(el.raw?.cellWidth) ? el.raw.cellWidth.map((v) => Math.max(1, Number(v) || 1)) : [];
    const ch = Array.isArray(el.raw?.cellHeight) ? el.raw.cellHeight.map((v) => Math.max(1, Number(v) || 1)) : [];
    if (!cw.length || !ch.length) return;
    const tw = cw.reduce((a, v) => a + v, 0);
    const th = ch.reduce((a, v) => a + v, 0);
    const xs = [0];
    cw.forEach((v) => xs.push(xs[xs.length - 1] + (v / tw) * el.wMm));
    const ys = [0];
    ch.forEach((v) => ys.push(ys[ys.length - 1] + (v / th) * el.hMm));
    const merges = (Array.isArray(el.raw?.cellRange) ? el.raw.cellRange : []).map((m) => ({
      r0: Number(m.firstRow), r1: Number(m.lastRow), c0: Number(m.firstCol), c1: Number(m.lastCol),
    }));
    const mergeOf = (r, c) => merges.find((m) => r >= m.r0 && r <= m.r1 && c >= m.c0 && c <= m.c1);
    ctx.save();
    ctx.strokeStyle = mutedCol;
    ctx.globalAlpha = 0.55;
    ctx.lineWidth = 1;
    ctx.setLineDash([4, 3]);
    ctx.beginPath();
    const rect = (x0, y0, x1, y1) => {
      const pts = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]].map(([lx, ly]) => this._elementPointToScreen(el, lx, ly));
      ctx.moveTo(pts[0][0], pts[0][1]);
      for (let k = 1; k < 4; k++) ctx.lineTo(pts[k][0], pts[k][1]);
      ctx.closePath();
    };
    for (let r = 0; r < ch.length; r++) {
      for (let c = 0; c < cw.length; c++) {
        const m = mergeOf(r, c);
        if (m) {
          if (r !== m.r0 || c !== m.c0) continue;
          rect(xs[m.c0], ys[m.r0], xs[Math.min(m.c1 + 1, cw.length)], ys[Math.min(m.r1 + 1, ch.length)]);
        } else {
          rect(xs[c], ys[r], xs[c + 1], ys[r + 1]);
        }
      }
    }
    ctx.stroke();
    ctx.restore();
  }

  _paintExcelElements(ctx, s, inkCol, accentCol, mutedCol) {
    if (this.elements.length === 0 && !this.bgImg) {
      this._paintEmptyHint(ctx, mutedCol, accentCol);
    }
    for (let i = 0; i < this.elements.length; i++) {
      const el = this.elements[i];
      const moveDrag = this.dragState?.kind === "move" && this.dragState.id === i ? this.dragState : null;
      const rotDrag = this.dragState?.kind === "rotate" && this.dragState.id === i ? this.dragState : null;
      const dxPx = moveDrag ? (moveDrag.deltaX || 0) * s : 0;
      const dyPx = moveDrag ? (moveDrag.deltaY || 0) * s : 0;

      ctx.save();
      ctx.translate(dxPx, dyPx);
      if (rotDrag && rotDrag.moved) {
        const pivX = this.panX + rotDrag.cxMm * s;
        const pivY = this.panY + rotDrag.cyMm * s;
        ctx.translate(pivX, pivY);
        ctx.rotate(((rotDrag.previewRot - rotDrag.origRot) * Math.PI) / 180);
        ctx.translate(-pivX, -pivY);
      }
      // 表格不输出边框时也画出格子（浅色虚线，只显示不出图），预览总画单元格
      if (el.kind === "sheet" && !el.raw?.outputBorder) {
        this._paintSheetCellGuides(ctx, el, mutedCol);
      }
      ctx.strokeStyle = inkCol;
      ctx.lineWidth = Math.max(1.05, 0.32 * s);
      ctx.lineCap = "round";
      ctx.lineJoin = "round";
      ctx.beginPath();
      for (const poly of el.polylinesMm) {
        if (poly.length < 2) continue;
        ctx.moveTo(this.panX + poly[0][0] * s, this.panY + poly[0][1] * s);
        for (let k = 1; k < poly.length; k++) {
          ctx.lineTo(this.panX + poly[k][0] * s, this.panY + poly[k][1] * s);
        }
      }
      ctx.stroke();
      ctx.restore();

      const isSel = i === this.selectedId;
      const isHover = !isSel && i === this.hoverId;
      ctx.save();
      ctx.translate(this.panX + el.xMm * s, this.panY + el.yMm * s);
      ctx.rotate((el.rotationDeg * Math.PI) / 180);
      const bw = (this.dragState?.kind === "resize" && this.dragState.id === i ? this.dragState.previewW : el.wMm) * s;
      const bh = (this.dragState?.kind === "resize" && this.dragState.id === i ? this.dragState.previewH : el.hMm) * s;

      if (isSel) {
        ctx.fillStyle = "rgba(43, 89, 195, 0.045)";
        ctx.fillRect(-3, -3, bw + 6, bh + 6);
        ctx.strokeStyle = accentCol;
        ctx.lineWidth = 1.5;
        ctx.strokeRect(-3, -3, bw + 6, bh + 6);

        const pop = this.selectPop;
        if (!el.locked) {
          // 顶部旋转控制杆
          ctx.beginPath();
          ctx.moveTo(bw * 0.5, -3);
          ctx.lineTo(bw * 0.5, -18);
          ctx.stroke();

          this._drawCircleHandle(ctx, bw * 0.5, -18, 5 * pop, accentCol);
          // 右侧宽度、底部高度、右下等比缩放手柄
          this._drawSquareHandle(ctx, bw + 3, bh + 3, 9 * pop, accentCol);
          this._drawPillHandle(ctx, bw + 3, bh * 0.5, 4.5 * pop, 12 * pop, accentCol);
          this._drawPillHandle(ctx, bw * 0.5, bh + 3, 12 * pop, 4.5 * pop, accentCol);

          // 表格元素：每列/每行分隔处绘制可拖动胶囊柄
          if (el.kind === "sheet") {
            const metrics = this._sheetMetricsPx(el);
            if (metrics) {
              const widths = this.dragState?.kind === "sheet-col" && this.dragState.id === i ? this.dragState.previewWidths : metrics.colWidthsPx;
              const heights = this.dragState?.kind === "sheet-row" && this.dragState.id === i ? this.dragState.previewHeights : metrics.rowHeightsPx;
              const mmPerPx = 25.4 / 96;
              let accX = 0;
              for (let c = 0; c < widths.length; c++) {
                accX += widths[c] * mmPerPx * s;
                if (accX > 6 && accX < bw + 12) {
                  this._drawPillHandle(ctx, accX, -4, 5, 11, accentCol);
                }
              }
              let accY = 0;
              for (let r = 0; r < heights.length; r++) {
                accY += heights[r] * mmPerPx * s;
                if (accY > 6 && accY < bh + 12) {
                  this._drawPillHandle(ctx, -4, accY, 11, 5, accentCol);
                }
              }
            }
          }
        } else {
          // 锁定态琥珀徽章
          ctx.fillStyle = "#d97706";
          ctx.beginPath();
          ctx.roundRect(-3, -21, 44, 16, 4);
          ctx.fill();
          ctx.fillStyle = "#ffffff";
          ctx.font = "600 10px sans-serif";
          ctx.fillText("已锁定", 5, -9);
        }
      } else if (isHover) {
        ctx.strokeStyle = accentCol;
        ctx.globalAlpha = 0.65;
        ctx.lineWidth = 1.25;
        ctx.setLineDash([4, 3]);
        ctx.strokeRect(-1.5, -1.5, bw + 3, bh + 3);
        ctx.setLineDash([]);
      } else {
        ctx.strokeStyle = "rgba(148, 163, 184, 0.36)";
        ctx.lineWidth = 0.9;
        ctx.strokeRect(0, 0, bw, bh);
      }
      ctx.restore();
    }
  }

  _drawSquareHandle(ctx, cx, cy, size, accentCol) {
    ctx.save();
    ctx.fillStyle = "#ffffff";
    ctx.strokeStyle = accentCol;
    ctx.lineWidth = 2;
    ctx.shadowColor = "rgba(15,23,42,0.18)";
    ctx.shadowBlur = 4;
    ctx.beginPath();
    ctx.roundRect(cx - size * 0.5, cy - size * 0.5, size, size, 2.5);
    ctx.fill();
    ctx.stroke();
    ctx.restore();
  }

  _drawPillHandle(ctx, cx, cy, w, h, accentCol) {
    ctx.save();
    ctx.fillStyle = "#ffffff";
    ctx.strokeStyle = accentCol;
    ctx.lineWidth = 1.6;
    ctx.beginPath();
    ctx.roundRect(cx - w * 0.5, cy - h * 0.5, w, h, 3);
    ctx.fill();
    ctx.stroke();
    ctx.restore();
  }

  _drawCircleHandle(ctx, cx, cy, r, accentCol) {
    ctx.save();
    ctx.fillStyle = "#ffffff";
    ctx.strokeStyle = accentCol;
    ctx.lineWidth = 2;
    ctx.shadowColor = "rgba(15,23,42,0.18)";
    ctx.shadowBlur = 4;
    ctx.beginPath();
    ctx.arc(cx, cy, Math.max(1, r), 0, Math.PI * 2);
    ctx.fill();
    ctx.stroke();
    ctx.restore();
  }

  _paintSnapGuides(ctx, pw, ph, s, snapCol) {
    const { xs, ys } = this.snapGuides;
    if (!xs.length && !ys.length) return;
    ctx.save();
    ctx.strokeStyle = snapCol;
    ctx.lineWidth = 1.2;
    ctx.setLineDash([4, 3]);
    ctx.beginPath();
    for (const x of xs) {
      const sx = this.panX + x * s;
      ctx.moveTo(sx, this.panY - 8);
      ctx.lineTo(sx, this.panY + ph + 8);
    }
    for (const y of ys) {
      const sy = this.panY + y * s;
      ctx.moveTo(this.panX - 8, sy);
      ctx.lineTo(this.panX + pw + 8, sy);
    }
    ctx.stroke();
    ctx.setLineDash([]);
    ctx.restore();
  }

  _paintPreviewPolys(ctx, s, inkCol, guideCol, mutedCol) {
    if (this.guidePolylinesMm.length > 0) {
      ctx.save();
      ctx.strokeStyle = guideCol;
      ctx.lineWidth = 0.9;
      ctx.beginPath();
      for (const g of this.guidePolylinesMm) {
        if (g.length < 2) continue;
        ctx.moveTo(this.panX + g[0][0] * s, this.panY + g[0][1] * s);
        for (let k = 1; k < g.length; k++) {
          ctx.lineTo(this.panX + g[k][0] * s, this.panY + g[k][1] * s);
        }
      }
      ctx.stroke();
      ctx.restore();
    }

    const polys = this.pagesPolylinesMm[this.activePage] || [];
    if (polys.length === 0 && this.mode >= 4 && this.mode <= 11) {
      const cx = this.panX + (this.pageWidthMm * s) * 0.5;
      const cy = this.panY + (this.pageHeightMm * s) * 0.42;
      ctx.save();
      ctx.textAlign = "center";
      ctx.fillStyle = mutedCol;
      ctx.font = "600 14px 'Microsoft YaHei UI', sans-serif";
      ctx.fillText(this.mode >= 10 ? "请从左侧打开 SVG 或 CAD (.dxf) 文件" : "请从左侧打开图片或 PDF 文件生成刀路", cx, cy);
      ctx.restore();
      return;
    }

    // 笔记页四角 -50px 对位角标
    if (this.mode === 0) {
      const m = (50 / 96) * 25.4 * s;
      const tick = Math.max(6, Math.min(14, 4.5 * s));
      const pw = this.pageWidthMm * s;
      const ph = this.pageHeightMm * s;
      if (pw > m * 2.2 && ph > m * 2.2) {
        ctx.save();
        ctx.strokeStyle = "rgba(100, 116, 139, 0.45)";
        ctx.lineWidth = 1;
        ctx.beginPath();
        for (const [cx, cy, dx, dy] of [
          [this.panX + m, this.panY + m, -1, -1],
          [this.panX + pw - m, this.panY + m, 1, -1],
          [this.panX + m, this.panY + ph - m, -1, 1],
          [this.panX + pw - m, this.panY + ph - m, 1, 1],
        ]) {
          ctx.moveTo(cx, cy); ctx.lineTo(cx + dx * tick, cy);
          ctx.moveTo(cx, cy); ctx.lineTo(cx, cy + dy * tick);
        }
        ctx.stroke();
        ctx.restore();
      }
    }

    // 格子页顶栏红字标注单个格子物理宽高
    if (this.mode === 3 && this.gridSpec) {
      const cols = Math.max(1, this.gridSpec.cols || 1);
      const rows = Math.max(1, this.gridSpec.rows || 1);
      const cw = (this.pageWidthMm - (cols - 1) * (this.gridSpec.colGapMm || 0)) / cols;
      const ch = (this.pageHeightMm - (rows - 1) * (this.gridSpec.rowGapMm || 0)) / rows;
      ctx.save();
      ctx.fillStyle = "#dc2626";
      ctx.font = "600 11.5px 'Microsoft YaHei UI', sans-serif";
      ctx.fillText(`格子宽度(mm)：${cw.toFixed(2)}，格子高度(mm)：${ch.toFixed(2)}`, this.panX, this.panY - 7);
      ctx.restore();
    }

    ctx.save();
    ctx.strokeStyle = inkCol;
    // 高密波浪/素描概览按线密度自适应半透明叠加
    if (this.mode >= 4 && this.mode <= 9 && polys.length > 40) {
      let totalLenMm = 0;
      let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
      for (const poly of polys) {
        for (let k = 0; k < poly.length; k++) {
          const [px, py] = poly[k];
          if (px < minX) minX = px;
          if (py < minY) minY = py;
          if (px > maxX) maxX = px;
          if (py > maxY) maxY = py;
          if (k > 0) {
            totalLenMm += Math.hypot(px - poly[k - 1][0], py - poly[k - 1][1]);
          }
        }
      }
      const areaMm2 = Math.max(1, (maxX - minX) * (maxY - minY));
      const linesPerPx = (totalLenMm / areaMm2) / Math.max(0.05, s);
      if (linesPerPx > 0.6) {
        ctx.globalAlpha = Math.max(0.05, Math.min(1.0, 0.15 / linesPerPx));
      }
    }
    ctx.lineWidth = Math.max(0.95, 0.28 * s);
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.beginPath();
    for (const poly of polys) {
      if (poly.length < 2) continue;
      ctx.moveTo(this.panX + poly[0][0] * s, this.panY + poly[0][1] * s);
      for (let k = 1; k < poly.length; k++) {
        ctx.lineTo(this.panX + poly[k][0] * s, this.panY + poly[k][1] * s);
      }
    }
    ctx.stroke();
    ctx.restore();
  }

  _sheetMetricsPx(el) {
    const raw = el?.raw;
    if (!raw) return null;
    const cols = Math.max(1, Number(raw.col || (Array.isArray(raw.cellWidth) ? raw.cellWidth.length : 0)));
    const rows = Math.max(1, Number(raw.row || (Array.isArray(raw.cellHeight) ? raw.cellHeight.length : 0)));
    const cw = Array.isArray(raw.cellWidth) ? raw.cellWidth.map((v) => Math.max(8, Number(v) || 50)) : [];
    const ch = Array.isArray(raw.cellHeight) ? raw.cellHeight.map((v) => Math.max(8, Number(v) || 30)) : [];
    while (cw.length < cols) cw.push(50);
    while (ch.length < rows) ch.push(30);
    return { colWidthsPx: cw.slice(0, cols), rowHeightsPx: ch.slice(0, rows) };
  }

  _hitTestSheetDivider(el, sx, sy) {
    const metrics = this._sheetMetricsPx(el);
    if (!metrics) return null;
    const [mx, my] = this.screenToMm(sx, sy);
    const [lx, ly] = this._toElementLocalMm(el, mx, my);
    const s = this.pxPerMm();
    const mmPerPx = 25.4 / 96;
    const tolMm = 7 / Math.max(0.5, s);
    // 顶部列分隔柄（y ≈ -4px）
    if (Math.abs(ly + 4 / Math.max(0.5, s)) <= tolMm * 1.4) {
      let accMm = 0;
      for (let c = 0; c < metrics.colWidthsPx.length; c++) {
        accMm += metrics.colWidthsPx[c] * mmPerPx;
        if (Math.abs(lx - accMm) <= tolMm) {
          return { kind: "sheet-col", index: c, ...metrics };
        }
      }
    }
    // 左侧行分隔柄（x ≈ -4px）
    if (Math.abs(lx + 4 / Math.max(0.5, s)) <= tolMm * 1.4) {
      let accMm = 0;
      for (let r = 0; r < metrics.rowHeightsPx.length; r++) {
        accMm += metrics.rowHeightsPx[r] * mmPerPx;
        if (Math.abs(ly - accMm) <= tolMm) {
          return { kind: "sheet-row", index: r, ...metrics };
        }
      }
    }
    return null;
  }

  _paintSimulation(ctx, s, inkCol, accentCol) {
    const cache = this._simCache || this._buildSimCache();
    // 1. 浅色底稿虚影
    ctx.save();
    ctx.strokeStyle = inkCol;
    ctx.globalAlpha = 0.12;
    ctx.lineWidth = Math.max(0.9, 0.28 * s);
    ctx.beginPath();
    for (const poly of cache.polys) {
      if (poly.length < 2) continue;
      ctx.moveTo(this.panX + poly[0][0] * s, this.panY + poly[0][1] * s);
      for (let k = 1; k < poly.length; k++) {
        ctx.lineTo(this.panX + poly[k][0] * s, this.panY + poly[k][1] * s);
      }
    }
    ctx.stroke();
    ctx.restore();

    if (!cache.hasPaths) return;

    const targetDist = this.simProgress * cache.total;
    let penX = 0;
    let penY = 0;
    let penDown = false;

    // 2. G0 空移虚线轨迹
    if (this.simShowTravel) {
      ctx.save();
      ctx.strokeStyle = "rgba(14, 165, 233, 0.5)";
      ctx.lineWidth = 1.05;
      ctx.setLineDash([4, 4]);
      ctx.beginPath();
      for (const seg of cache.segs) {
        if (seg.start >= targetDist) break;
        if (!seg.isTravel) continue;
        const frac = seg.end <= targetDist ? 1 : (targetDist - seg.start) / Math.max(0.0001, seg.end - seg.start);
        const ex = seg.x0 + (seg.x1 - seg.x0) * frac;
        const ey = seg.y0 + (seg.y1 - seg.y0) * frac;
        ctx.moveTo(this.panX + seg.x0 * s, this.panY + seg.y0 * s);
        ctx.lineTo(this.panX + ex * s, this.panY + ey * s);
      }
      ctx.stroke();
      ctx.restore();
    }

    // 3. 已书写的实心墨迹
    ctx.save();
    ctx.strokeStyle = inkCol;
    ctx.lineWidth = Math.max(1.1, 0.32 * s);
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.beginPath();
    for (const seg of cache.segs) {
      if (seg.start > targetDist) break;
      const frac = seg.end <= targetDist ? 1 : (targetDist - seg.start) / Math.max(0.0001, seg.end - seg.start);
      const ex = seg.x0 + (seg.x1 - seg.x0) * frac;
      const ey = seg.y0 + (seg.y1 - seg.y0) * frac;
      penX = ex;
      penY = ey;
      penDown = !seg.isTravel;
      if (!seg.isTravel) {
        ctx.moveTo(this.panX + seg.x0 * s, this.panY + seg.y0 * s);
        ctx.lineTo(this.panX + ex * s, this.panY + ey * s);
      }
      if (seg.end >= targetDist) break;
    }
    ctx.stroke();
    ctx.restore();

    // 4. 虚拟笔尖光标指示器
    const px = this.panX + penX * s;
    const py = this.panY + penY * s;
    ctx.save();
    if (penDown) {
      ctx.fillStyle = accentCol;
      ctx.globalAlpha = 0.22;
      ctx.beginPath();
      ctx.arc(px, py, 11, 0, Math.PI * 2);
      ctx.fill();
      ctx.globalAlpha = 1;
      ctx.fillStyle = accentCol;
      ctx.strokeStyle = "#ffffff";
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.arc(px, py, 4.5, 0, Math.PI * 2);
      ctx.fill();
      ctx.stroke();
    } else {
      // 抬笔态悬空圆环
      ctx.strokeStyle = "#0ea5e9";
      ctx.fillStyle = "rgba(255,255,255,0.9)";
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.arc(px, py - 3, 5, 0, Math.PI * 2);
      ctx.fill();
      ctx.stroke();
    }
    ctx.restore();
  }

  _paintEmptyHint(ctx, mutedCol, accentCol) {
    const cx = this.panX + (this.pageWidthMm * this.pxPerMm()) * 0.5;
    const cy = this.panY + (this.pageHeightMm * this.pxPerMm()) * 0.36;
    ctx.save();
    ctx.textAlign = "center";
    ctx.fillStyle = accentCol;
    ctx.globalAlpha = 0.85;
    ctx.font = "700 15px 'Microsoft YaHei UI', sans-serif";
    ctx.fillText("自由混排画布", cx, cy);
    ctx.fillStyle = mutedCol;
    ctx.font = "12px 'Microsoft YaHei UI', sans-serif";
    ctx.globalAlpha = 0.78;
    ctx.fillText("从左侧磁贴放入手写文字框、Excel/Word 表格、数学公式、矢量画板、SVG 或流程图", cx, cy + 26);
    ctx.fillText("拖拽自动磁吸中心与边缘 / 右下缩放重排 / 顶部手柄旋转 / 双击元素进入编辑", cx, cy + 47);
    ctx.restore();
  }

  /* * 屏幕上的坐标原点：旋转后纸张外框的对应角 + 原点偏移。 */
  _axesOriginScreen() {
    const s = this.pxPerMm();
    const pw = this.pageWidthMm * s;
    const ph = this.pageHeightMm * s;
    const quarter = Math.round((this.visualAngleDeg || 0) / 90) % 2 !== 0;
    const bw = quarter ? ph : pw;
    const bh = quarter ? pw : ph;
    const left = this.panX + pw / 2 - bw / 2;
    const top = this.panY + ph / 2 - bh / 2;
    const pos = this.axes?.pos || "LeftUp";
    const off = this.mode === 2 ? (this.originOffsetMm || [0, 0]) : [0, 0];
    return [
      (pos.includes("Right") ? left + bw : left) + off[0] * s,
      (pos.includes("Down") ? top + bh : top) + off[1] * s,
    ];
  }

  _paintAxesOrigin(ctx, pw, ph) {
    const pos = this.axes?.pos || "LeftUp";
    const isEbb = !this.originDragEnabled;
    const [ox, oy] = this._axesOriginScreen();
    // 根据原点角、轴反向与 X/Y 互换计算红(X)绿(Y)正方向箭头与文字标注
    const drawArrow = (x0, y0, dx, dy, color, label) => {
      const len = 28;
      const ex = x0 + dx * len;
      const ey = y0 + dy * len;
      ctx.strokeStyle = color;
      ctx.fillStyle = color;
      ctx.beginPath();
      ctx.moveTo(x0, y0);
      ctx.lineTo(ex, ey);
      ctx.stroke();
      const ang = Math.atan2(dy, dx);
      const ah = 6;
      ctx.beginPath();
      ctx.moveTo(ex, ey);
      ctx.lineTo(ex - ah * Math.cos(ang - 0.45), ey - ah * Math.sin(ang - 0.45));
      ctx.lineTo(ex - ah * Math.cos(ang + 0.45), ey - ah * Math.sin(ang + 0.45));
      ctx.closePath();
      ctx.fill();
      ctx.font = "700 10.5px 'JetBrains Mono', monospace";
      ctx.textAlign = "center";
      ctx.textBaseline = "middle";
      ctx.fillText(label, ex + dx * 9, ey + dy * 9);
    };

    let xDx, xDy, yDx, yDy;
    if (isEbb) {
      // EBB 坐标：纵向为 X+，横向为 Y+
      xDx = 0; xDy = 1;
      yDx = 1; yDy = 0;
    } else {
      let hx = this.axes?.xAxeRev ? -1 : 1;
      let vy = this.axes?.yAxeRev ? 1 : -1;
      if (this.axes?.revxy) {
        xDx = 0; xDy = vy;
        yDx = hx; yDy = 0;
      } else {
        xDx = hx; xDy = 0;
        yDx = 0; yDy = vy;
      }
      // 保留原点位于右上/左下/右下时箭头指向清晰不跑出视野的兜底仅作用于标签偏移，轴向严格忠实于机器坐标系
      void pos;
    }

    ctx.save();
    ctx.lineWidth = 2;
    ctx.lineCap = "round";
    drawArrow(ox, oy, xDx, xDy, "#e5484d", "X");
    drawArrow(ox, oy, yDx, yDy, "#10b981", "Y");

    ctx.fillStyle = "#e5484d";
    ctx.strokeStyle = "#ffffff";
    ctx.lineWidth = 1.5;
    ctx.beginPath();
    ctx.arc(ox, oy, 3.8, 0, Math.PI * 2);
    ctx.fill();
    ctx.stroke();
    ctx.restore();
  }

  _paintWordOverlay(ctx, s, accentCol, mutedCol) {
    const geom = this.wordState.pageGeom;
    if (!geom || !Array.isArray(geom.lines)) return;
    const { cursor, selStart, selEnd, focused } = this.wordState;
    const lh = Math.max(2, geom.lineHMm || 8);

    ctx.save();
    let caretX = this.panX + geom.leftGapMm * s;
    let caretY = this.panY + geom.topGapMm * s;
    let caretFound = false;

    for (const ln of geom.lines) {
      for (const ch of ln.chars) {
        const sx = this.panX + ch.xMm * s;
        const sy = this.panY + ch.yMm * s;
        const sw = Math.max(2.5, ch.advMm * s);
        const sh = lh * s;

        if (selStart < selEnd && ch.index >= selStart && ch.index < selEnd) {
          ctx.fillStyle = "rgba(43, 89, 195, 0.20)";
          ctx.fillRect(sx, sy, sw, sh);
        }

        if (ch.ch === 10) {
          ctx.fillStyle = mutedCol;
          ctx.globalAlpha = 0.45;
          ctx.font = `${Math.max(9, Math.min(13, sh * 0.45))}px sans-serif`;
          ctx.fillText("↵", sx + 1, sy + sh * 0.72);
          ctx.globalAlpha = 1;
        } else if (ch.ch === 12) {
          ctx.strokeStyle = accentCol;
          ctx.globalAlpha = 0.55;
          ctx.setLineDash([3, 3]);
          ctx.beginPath();
          ctx.moveTo(this.panX + geom.leftGapMm * s, sy + sh - 1);
          ctx.lineTo(this.panX + (geom.pageWMm - geom.rightGapMm) * s, sy + sh - 1);
          ctx.stroke();
          ctx.setLineDash([]);
          ctx.font = "600 9px sans-serif";
          ctx.fillStyle = accentCol;
          ctx.fillText("分页符", sx + 2, sy + sh * 0.68);
          ctx.globalAlpha = 1;
        } else if (!ch.hasGlyph && ch.ch > 32) {
          ctx.strokeStyle = "#dc3545";
          ctx.lineWidth = 1;
          ctx.setLineDash([2, 2]);
          ctx.strokeRect(sx + 0.5, sy + sh * 0.14, Math.max(4, ch.wMm * s), sh * 0.74);
          ctx.setLineDash([]);
        }

        if (ch.index === cursor) {
          caretX = sx;
          caretY = sy;
          caretFound = true;
        }
      }
      if (!caretFound && ln.chars.length > 0) {
        const last = ln.chars[ln.chars.length - 1];
        if (cursor === last.index + 1) {
          if (last.ch === 10) {
            caretX = this.panX + geom.leftGapMm * s;
            caretY = this.panY + (last.yMm + lh) * s;
          } else {
            caretX = this.panX + (last.xMm + last.advMm) * s;
            caretY = this.panY + last.yMm * s;
          }
          caretFound = true;
        }
      }
    }

    if (selStart === selEnd) {
      ctx.strokeStyle = focused ? "#e5484d" : accentCol;
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.moveTo(caretX, caretY + 1);
      ctx.lineTo(caretX, caretY + lh * s - 1);
      ctx.stroke();
    }
    ctx.restore();
  }

  _paintLiveStreamProgress(ctx, s, inkCol, guideCol) {
    if (this.mode !== 2 && this.guidePolylinesMm.length > 0) {
      ctx.save();
      ctx.strokeStyle = guideCol;
      ctx.lineWidth = 0.9;
      ctx.beginPath();
      for (const g of this.guidePolylinesMm) {
        if (g.length < 2) continue;
        ctx.moveTo(this.panX + g[0][0] * s, this.panY + g[0][1] * s);
        for (let k = 1; k < g.length; k++) {
          ctx.lineTo(this.panX + g[k][0] * s, this.panY + g[k][1] * s);
        }
      }
      ctx.stroke();
      ctx.restore();
    }

    // 1. 待写底稿虚影：用正在发送的 G-code 本身逆映射出的画线段，保证和绿色已写轨迹是同一页
    //    （队列逐页写、书写中翻页或切页签时，不再叠在正在看的那一页上）
    const traceSegs = this.liveStream?.segs || [];
    const polys = traceSegs.length
      ? traceSegs.filter((sg) => !sg.isTravel).map((sg) => [[sg.x0, sg.y0], [sg.x1, sg.y1]])
      : this._collectCurrentPolylines();
    ctx.save();
    ctx.strokeStyle = inkCol;
    ctx.globalAlpha = 0.16;
    ctx.lineWidth = Math.max(0.95, 0.28 * s);
    ctx.beginPath();
    for (const poly of polys) {
      if (poly.length < 2) continue;
      ctx.moveTo(this.panX + poly[0][0] * s, this.panY + poly[0][1] * s);
      for (let k = 1; k < poly.length; k++) {
        ctx.lineTo(this.panX + poly[k][0] * s, this.panY + poly[k][1] * s);
      }
    }
    ctx.stroke();
    ctx.restore();

    // 2. 已确认完成的书写线段实时上色（翡翠绿）
    const acked = this.liveStream.ackedLine || 0;
    let tipX = null;
    let tipY = null;
    ctx.save();
    ctx.strokeStyle = "#16a34a";
    ctx.lineWidth = Math.max(1.25, 0.36 * s);
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.beginPath();
    for (const seg of this.liveStream.segs) {
      if (seg.lineNo > acked) break;
      tipX = seg.x1;
      tipY = seg.y1;
      if (!seg.isTravel) {
        ctx.moveTo(this.panX + seg.x0 * s, this.panY + seg.y0 * s);
        ctx.lineTo(this.panX + seg.x1 * s, this.panY + seg.y1 * s);
      }
    }
    ctx.stroke();
    ctx.restore();

    if (tipX !== null && tipY !== null) {
      const px = this.panX + tipX * s;
      const py = this.panY + tipY * s;
      ctx.save();
      ctx.fillStyle = "rgba(22, 163, 74, 0.24)";
      ctx.beginPath();
      ctx.arc(px, py, 10, 0, Math.PI * 2);
      ctx.fill();
      ctx.fillStyle = "#16a34a";
      ctx.strokeStyle = "#ffffff";
      ctx.lineWidth = 2;
      ctx.beginPath();
      ctx.arc(px, py, 4.5, 0, Math.PI * 2);
      ctx.fill();
      ctx.stroke();
      ctx.restore();
    }
  }

  _paintRulers(ctx, panelCol, lineCol, mutedCol, accentCol) {
    const w = this.cssW;
    const h = this.cssH;
    ctx.save();
    ctx.fillStyle = panelCol;
    ctx.fillRect(0, 0, w, 22);
    ctx.fillRect(0, 0, 24, h);
    ctx.fillStyle = lineCol;
    ctx.fillRect(24, 21, w - 24, 1);
    ctx.fillRect(23, 22, 1, h - 22);

    // 左上角 mm 标记
    ctx.fillStyle = accentCol;
    ctx.globalAlpha = 0.72;
    ctx.font = "600 8.5px sans-serif";
    ctx.fillText("mm", 4, 14);
    ctx.globalAlpha = 1;

    const s = this.pxPerMm();
    let stepMm = 10;
    let stepPx = stepMm * s;
    while (stepPx > 0 && stepPx < 28) { stepPx *= 2; stepMm *= 2; }
    while (stepPx > 100 && stepMm > 1) { stepPx /= 2; stepMm = Math.max(1, stepMm / 2); }
    if (stepPx <= 2) { ctx.restore(); return; }

    ctx.font = "9.5px 'JetBrains Mono', 'Microsoft YaHei UI', sans-serif";

    // 顶标尺
    ctx.save();
    ctx.beginPath();
    ctx.rect(24, 0, w - 24, 22);
    ctx.clip();
    // 高亮纸张横向范围
    const pw = this.pageWidthMm * s;
    ctx.fillStyle = "rgba(43, 89, 195, 0.05)";
    ctx.fillRect(this.panX, 0, pw, 21);

    const nStartX = Math.floor((24 - this.panX) / stepPx);
    for (let n = nStartX; this.panX + n * stepPx < w; n++) {
      const xx = Math.round(this.panX + n * stepPx);
      const major = n % 5 === 0;
      const [mmX] = this.screenToMm(this.panX + n * stepPx, this.panY);
      ctx.fillStyle = lineCol;
      ctx.fillRect(xx, major ? 11 : 15, 1, major ? 10 : 6);
      ctx.fillStyle = mutedCol;
      ctx.fillText(String(Math.round(mmX)), xx + 3, 10);
    }
    ctx.restore();

    // 左标尺
    ctx.save();
    ctx.beginPath();
    ctx.rect(0, 22, 24, h - 22);
    ctx.clip();
    const ph = this.pageHeightMm * s;
    ctx.fillStyle = "rgba(43, 89, 195, 0.05)";
    ctx.fillRect(0, this.panY, 23, ph);

    const nStartY = Math.floor((22 - this.panY) / stepPx);
    for (let n = nStartY; this.panY + n * stepPx < h; n++) {
      const yy = Math.round(this.panY + n * stepPx);
      const major = n % 5 === 0;
      const [, mmY] = this.screenToMm(this.panX, this.panY + n * stepPx);
      ctx.fillStyle = lineCol;
      ctx.fillRect(major ? 12 : 16, yy, major ? 11 : 7, 1);
      ctx.save();
      ctx.translate(10, yy - 2);
      ctx.rotate(-Math.PI / 2);
      ctx.fillStyle = mutedCol;
      ctx.fillText(String(Math.round(mmY)), 0, 0);
      ctx.restore();
    }
    ctx.restore();
    ctx.restore();
  }
}
