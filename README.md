<div align="center">

  <img src="crates/bh-slint/assets/128x128.png" alt="Bihui Workshop" width="68" />

  # 笔绘工坊 · Bihui Workshop

  **纯 Rust + Slint 构建的手写字库排版、造字、矢量/图像刀路转换与写字机上位机工作室**

  [English](README.en.md) · [核心功能](#核心功能) · [架构设计](#架构设计) · [快速开始](#快速开始) · [字库与配置](#字库与运行期配置) · [HTTP 接口](#本地-http-自动化接口) · [目录结构](#目录结构) · [常见问题](#常见问题)

  ![License](https://img.shields.io/badge/License-GPL--3.0-blue.svg)
  ![Rust](https://img.shields.io/badge/Rust-Edition%202021-orange.svg)
  ![Slint](https://img.shields.io/badge/Slint-1.19-2379f4.svg)
  ![Workspace](https://img.shields.io/badge/Workspace-16%20Crates-0f766e.svg)
</div>

> **默认全在本机运行。** 只有你自己选了云端识图，或在程序里点下载识别模型时才会联网。 全工作区由 16 个 Rust crate 组成，原生界面，不需要浏览器内核；从单线手写排版、办公文档表格提取、LaTeX 公式与流程图、CAD/SVG/PDF 刀路转换，到多固件串口流控与本地 HTTP 自动化接口，全部在一套原生桌面程序内闭环完成。

---

## 核心功能

- **多模式手写排版**：内置「笔记 / 文字 / 表格 / 格子」四大排版页签，支持自然笔迹随机抖动、多字体权重混排（含 0 权重缺字兜底）、中文避头尾标点、57 个常用音标与数学符号规则派生、横排/竖排及自动分页。
- **办公文档导入与批导**：纯 Rust 解析 `.xlsx` / `.xls` / `.docx` 合并单元格表格（支持按红字提取与全量提取切换、多工作表批量导出）以及 `.txt` / `.docx` / `.doc` 正文；支持表格导出 `.xlsx` 与底图表格线自动识别对齐。
- **数学公式与流程图编辑器**：内置基于 OpenType MATH 规范的纯 Rust LaTeX 公式排版引擎（运行时从系统字体目录只读加载 Cambria Math / 宋体）；集成交互式流程图画布（选择/连线双模式、8 向缩放、自动布局、网格吸附、SVG/PNG 导出）。
- **矢量与图像转路径**：
  - 纯 Rust 解析 SVG（含 `<text>` 转系统 TTF 轮廓）与 ASCII/Binary DXF（`$INSUNITS` 单位自动换算、块与阵列展开、样条曲线）。
  - 纯 Rust PDF 光栅化与 6 种图像转刀路算法：波浪图（Squiggle）、骨架细化（Thinning）、边缘轮廓（Edge）、实心排线（Lines）、灰度点阵（Dot）、交叉素描（Sketch）。
- **图片转线稿与文字识别**：照片、铅笔画转成单线线稿；识图转手写、手写笔记换成自己的字、扫描建表、公式识图、流程图识图。识别可选云端（OpenAI 兼容接口，密钥自备、加密存在本机）或本地模型（程序内下载）。
- **造字**：电脑或手机上手写录字、打印字帖拍照造字、笔顺整理，写几十到几百个字后补全整套字库。
- **书写控制**：只写选中的部分、断点续写（开始新页前会先提醒没写完的那页）、静音 / 推荐 / 狂速三档、笔锋、字符变形与连笔、摄像头定位「点哪写哪」。
- **多固件串口控制与安全调试**：支持 **Grbl**（舵机 / 步进 / 激光 / 反相舵机）、**Marlin**（含 SD 卡目录树与上传）、**K_AT**（自动换纸断点队列）与 **EBB** 协议；内置 `MOCK` 虚拟固件通道，无硬件即可完成全流程联调。
- **本地 HTTP 自动化接口**：桌面端启动后在 `http://127.0.0.1:8899` 挂载本地接口，支持外部脚本或 AI Agent 读写画布元素、批量顺序排版、溢出行预检、切换页签与撤销/重做。
- **单线字库双向工具**：内置 `.gfont` 单线手写字库与 AutoCAD `.shp` / `BIGFONT` 双向转换器，以及旧版 v0 `.gfont` 升级工具（同时提供 GUI 面板与无头 CLI 入口）。

---

## 架构设计

```mermaid
flowchart LR
    subgraph Inputs["输入源"]
        I1["手写文本 / 笔记 / 方格"]
        I2["Excel / Word (.xlsx .xls .docx .doc)"]
        I3["LaTeX 公式 & 流程图"]
        I4["SVG / DXF 矢量图"]
        I5["PDF / 位图"]
    end

    subgraph Core["纯 Rust 解析与几何引擎"]
        GF["bh-gfont<br/>单线字库 & SHP 互转"]
        EX["bh-excel<br/>表格与正文解析"]
        FM["bh-formula<br/>OpenType MATH 排版"]
        VG["bh-svg / bh-dxf<br/>矢量展开与简化"]
        IM["bh-image<br/>PDF 光栅化 & 6 种图像转路径"]
        LY["bh-layout<br/>多模式排版 & 坐标变换"]

        I1 --> LY
        GF --> LY
        I2 --> EX --> LY
        I3 --> FM --> LY
        I4 --> VG --> LY
        I5 --> IM --> LY
    end

    subgraph Runtime["输出、控制与桌面端"]
        GC["bh-gcode<br/>路径排序 & 多方言 G-code"]
        SR["bh-serial<br/>窗口流控 (Grbl/Marlin/K_AT/EBB/MOCK)"]
        AP["bh-api<br/>127.0.0.1:8899 本地 HTTP 接口"]
        UI["bh-slint / bh-desk<br/>Slint 原生工作台"]

        LY --> GC --> SR
        LY --> UI
        AP <--> UI
    end
```

### 工作区 16 个 Crate 职责

| Crate | 职责 |
| --- | --- |
| [`bh-slint`](crates/bh-slint) | Slint 原生桌面界面：画布、各页签侧栏、弹窗、托盘、主题 |
| [`bh-desk`](crates/bh-desk) | 桌面端业务层（不依赖界面框架）：排版与出图、书写队列与断点续写、造字、自动备份、错误日志及 CLI 字库工具 |
| [`bh-ocr`](crates/bh-ocr) | 文字、公式、流程图识别：云端（OpenAI 兼容接口）与本地（ONNX Runtime）共用一套输出 |
| [`bh-capture`](crates/bh-capture) | 取图：剪贴板、屏幕截图、摄像头 |
| [`bh-xml`](crates/bh-xml) | 解析 XML 前检查嵌套层数，防止栈溢出 |
| [`bh-api`](crates/bh-api) | `127.0.0.1:8899` 本地自动化 HTTP 服务（`/ping` `/doc` `/page` `/boxes` `/elements` `/layout` `/open` `/tab` `/undo` `/redo`） |
| [`bh-layout`](crates/bh-layout) | 笔记 / 文字 / 表格 / 格子四大排版模式、横竖排、流程图渲染与多坐标系变换 |
| [`bh-gfont`](crates/bh-gfont) | `.gfont` 单线字库读写、57 种派生符号合成、AutoCAD `.shp` 双向转换与可选 v5 运行期解密 |
| [`bh-formula`](crates/bh-formula) | 基于 OpenType MATH 表的纯 Rust LaTeX 数学公式排版引擎 |
| [`bh-excel`](crates/bh-excel) | 纯 Rust `.xlsx` / `.xls` / `.docx` / `.doc` 表格与正文导入导出引擎 |
| [`bh-svg`](crates/bh-svg) | SVG 解析、系统 TTF 字体转轮廓、贝塞尔曲线展平与 RDP 折线简化 |
| [`bh-dxf`](crates/bh-dxf) | 纯 Rust ASCII/Binary DXF 解析、单位换算与图元/块/阵列展开 |
| [`bh-image`](crates/bh-image) | 纯 Rust PDF 光栅化、底图表格线自动识别对齐与 6 种图像转路径算法 |
| [`bh-gcode`](crates/bh-gcode) | 路径排序优化、全局旋转偏移与 10 种机器方言 G-code 生成 |
| [`bh-serial`](crates/bh-serial) | 串口传输、行切分、四类固件协议状态机、字节窗口流控与虚拟串口 |
| [`bh-config`](crates/bh-config) | 机器档案、用户配置目录（`~/.bihui-workshop`）、页签状态与防 Zip Slip 的配置 ZIP 备份还原 |

---

## 设计原则与安全边界

1. **默认本地运行**：无遥测上报、无联网更新检查、无硬件指纹采集或在线授权校验。会联网的只有两处，都要你主动点：云端识图（把图片发给你填的服务）、下载识别模型（核对 SHA-256）。手机录字只在局域网临时开一个带一次性口令的端口，关窗即停。
2. **默认不触碰物理硬件**：桌面端启动时默认不自动打开任何物理串口（`auto_connect=false`），并提供 `MOCK` 虚拟固件通道用于离线调试与回归测试。
3. **开放字库格式优先**：默认读写开放、无加密的 **v4 `.gfont`** 格式；开源仓库不内置任何专有字库密钥，如有读取自有加密 v5 `.gfont` 的需求，仅在运行期由用户通过环境变量或本地忽略文件自行注入。
4. **可验证与防崩溃**：全工作区覆盖 近 **700 项** 单元、集成及 `proptest` 属性测试，并为解析密集型模块提供 6 个 `cargo-fuzz` 目标；设置 ZIP 还原内置 Zip Slip 路径穿越校验，表格页内置 9 槽位自动保存与错误日志轮转。

---

## 快速开始

### 环境要求

- **Rust 工具链**（Edition 2021，建议最新稳定版 `rustc` / `cargo`）
- **Windows 10/11** 与 MSVC 构建工具（桌面端用到 Windows 自带的取图、联网和加密接口，暂不支持 macOS / Linux）

### 1. 克隆与验证

```bash
git clone https://github.com/samir2015dzh/bihui-workshop.git
cd bihui-workshop

# 静态检查（零警告门禁）
cargo clippy --workspace --all-targets -- -D warnings

# 运行全部单元测试、集成测试与 proptest 随机模糊测试
cargo test --workspace
```

### 2. 启动桌面端与构建发布版

```bash
# 启动桌面端（默认不打开物理串口，后台挂载 http://127.0.0.1:8899）
cargo run -p bh-slint

# 构建优化后的发布版可执行文件
cargo build --release -p bh-slint
```

### 3. 命令行字库转换工具（无头模式）

`bh-slint` 内置三个命令行子命令，适合批量脚本化处理字库：

```bash
# AutoCAD .shp 转 .gfont（默认输出开放无加密 v4）
cargo run -p bh-slint -- shptool input.shp -o output.gfont --name "工程单线体" --author "CAD" --baseline 30

# .gfont 转 AutoCAD BIGFONT (.shp)
cargo run -p bh-slint -- gfonttool input.gfont -o output.shp --size 96 --baseline 30

# 旧版 v0 明文字库升级转换
cargo run -p bh-slint -- oldtool legacy_v0.gfont -o upgraded.gfont
```

### 4. 高强度模糊测试（可选）

```bash
# 提高 proptest 随机样本轮数
PROPTEST_CASES=1000 cargo test --workspace --test proptest_fuzz
```

`fuzz/` 目录下另包含 6 个 `cargo-fuzz`（`libfuzzer-sys`）目标（`fuzz_excel`、`fuzz_svg`、`fuzz_dxf`、`fuzz_formula`、`fuzz_gfont`、`fuzz_serial`），可在安装 nightly 工具链后执行覆盖率引导模糊测试。

---

## 字库与运行期配置

### 环境变量与本地密钥注入

| 变量 / 文件 | 默认行为 | 说明 |
| --- | --- | --- |
| `BIHUI_APP_DIR` | 自动回退探测程序同级目录 / `app/` / `config/` | 指定静态资源、`default.properties` 与 `gcodeFonts/` 所在目录 |
| `BIHUI_GFONT_KEY` | 未设置（默认读写无加密 v4 `.gfont`） | 可选：运行期注入 16 字节 `.gfont` v5 文件头密钥；支持 32 位十六进制、16 个逗号/空格分隔的 `0..=255` 十进制字节或 16 字节 ASCII |
| `gfont.key` | 按序查找程序目录、`app/`、工作目录、`~/.bihui-workshop/` | 可选：本地密钥文件（支持上述文本格式或 16 字节原始二进制；已在 `.gitignore` 中默认排除） |

> 本开源仓库**不内置**任何专有字库加密密钥。通过 `shptool` 生成或转换的开放 v4 `.gfont` 字库开箱即可直接读写，无需配置密钥。

### 运行期数据目录

运行期配置与备份统一保存在用户目录 `~/.bihui-workshop/`（macOS 为 `~/Library/Preferences/bihui-workshop/`），不会污染源码目录：

| 路径 | 用途 |
| --- | --- |
| `Machine.json` / `<机器名>/` | 机器档案及对应的 Grbl / Marlin / K_AT / EBB 固件与运动参数 |
| `Settings.json` / `Axes.json` / `FontsSet.json` | 运动速度、坐标系原点与字库随机抖动/混排配置 |
| `FilePaths.properties` | 各文件对话框最近打开/保存目录记忆 |
| `autosave/` | 表格画布 9 槽位自动保存快照（异常退出后可恢复） |
| `logs/` | 前端与桌面端运行期诊断日志（自动截断与轮转） |

---

## 本地 HTTP 自动化接口

桌面端启动后默认在回环地址 `http://127.0.0.1:8899` 提供 HTTP 接口（亦可单独运行 `cargo run -p bh-api` 启动无头接口服务），与画布修订栈实时同步：

| 方法 | 路径 | 说明 |
| --- | --- | --- |
| `GET` | `/ping` | 健康检查与当前页元素数量 |
| `GET` | `/ui` | 当前激活页签、撤销/重做栈状态 |
| `GET` | `/doc` | 页面尺寸与全部元素摘要 |
| `GET` | `/page` | 页面尺寸与首个文本框排版参数 |
| `POST` | `/boxes` | 新建文本框或指定类型模板元素（矩形 / 表格 / 公式 / 流程图等） |
| `PUT` / `DELETE` | `/box/{id}` | 修改或删除单个元素 |
| `POST` | `/layout` | 批量顺序排版（支持 `"apply": false` 预计算溢出检测） |
| `GET` / `POST` | `/elements` | 读取或整体替换当前页元素数组 |
| `POST` / `GET` | `/open` | 在当前页签加载模板、底图或办公文档 |
| `POST` / `GET` | `/tab?i=N` | 切换工作模式页签（如 `2` = 表格页） |
| `POST` | `/undo` / `/redo` | 撤销 / 重做（50 步历史栈） |

快速调用示例：

```bash
# 健康检查
curl http://127.0.0.1:8899/ping

# 在表格页新建一个矩形元素
curl -X POST http://127.0.0.1:8899/boxes \
     -H "Content-Type: application/json" \
     -d '{"type":"rect","x":20,"y":20,"width":60,"height":30,"name":"示例框"}'

# 查看当前页摘要
curl http://127.0.0.1:8899/doc
```

---

## 目录结构

```text
bihui-workshop/
├── Cargo.toml                 # Cargo 工作区定义（16 个 crate，统一 GPL-3.0-or-later）
├── config/
│   ├── default.properties     # 默认运动参数与出厂配置模板（auto_connect=false）
│   └── hanzi/                 # 标准笔顺数据（Arphic Public License）
├── crates/
│   ├── bh-slint/              # Slint 桌面端：界面、图标资源（ui/）
│   ├── bh-desk/               # 桌面端业务层，不依赖界面框架
│   ├── bh-ocr/                # 文字、公式、流程图识别（云端 / 本地）
│   ├── bh-capture/            # 剪贴板、截图、摄像头取图
│   ├── bh-xml/                # XML 嵌套层数检查
│   ├── bh-api/                # 127.0.0.1:8899 本地 HTTP 自动化接口
│   ├── bh-config/             # 机器配置模型、~/.bihui-workshop 管理与设置 ZIP 备份
│   ├── bh-dxf/                # ASCII / Binary DXF 解析与刀路转换
│   ├── bh-excel/              # .xlsx / .xls / .docx / .doc 导入导出引擎
│   ├── bh-formula/            # OpenType MATH 数学公式排版引擎
│   ├── bh-gcode/              # 路径排序优化与多固件 G-code 生成
│   ├── bh-gfont/              # .gfont 单线字库读写与 AutoCAD .shp 互转
│   ├── bh-image/              # PDF 光栅化、表格底图识别与 6 种图像转路径算法
│   ├── bh-layout/             # 四大排版模式、流程图渲染与坐标变换
│   ├── bh-serial/             # Grbl / Marlin / K_AT / EBB 串口流控与 MOCK 通道
│   └── bh-svg/                # SVG 矢量解析、TTF 轮廓提取与曲线展平/简化
├── scripts/                   # 笔顺数据打包脚本
├── fuzz/                      # 6 个 cargo-fuzz (libfuzzer-sys) 模糊测试目标
├── LICENSE                    # GNU GPL v3.0 原文
├── README.md                  # 简体中文文档
└── README.en.md               # English README
```

---

## 常见问题

**Q：手头没有物理写字机，可以体验和测试吗？**
可以。软件启动默认不打开任何物理串口；在连接面板中选择 `MOCK` 虚拟端口即可模拟 Grbl / Marlin / K_AT / EBB 完整握手、窗口流控、进度追踪与参数读写，所有排版、矢量转换与 G-code 导出功能均可离线使用。

**Q：软件启动后字库列表为空怎么办？**
本开源仓库不包含任何商业字库文件。你可以：
1. 在桌面端「字体管理」中导入 `.gfont` 字库，或将字库放入 `app/gcodeFonts/`（或 `BIHUI_APP_DIR` 指定目录下的 `gcodeFonts/`）；
2. 使用内置「字库工具」或命令行 `shptool` 将开源/自有的 AutoCAD 单线 `.shp` 字体直接转换为开放无加密的 v4 `.gfont`。

**Q：如何迁移或备份自己的机器参数和模板？**
在设置面板中使用「导出软件设置 / 导入软件设置」即可将 `~/.bihui-workshop/` 打包为标准 ZIP 归档（导入时会自动校验压缩包路径安全性并检查机器处于空闲状态）。

---

## 开源协议

本项目基于 **[GNU General Public License v3.0 or later (GPL-3.0-or-later)](LICENSE)** 协议开源，详见根目录 [LICENSE](LICENSE) 文件。

`config/hanzi/medians.bin` 由 [Make Me a Hanzi](https://github.com/skishore/makemeahanzi) 的数据抽取而来，按 [Arphic Public License](config/hanzi/ARPHICPL.TXT) 发布，不在 GPL 范围内。识别模型不随仓库分发，由程序从 Hugging Face 下载，许可见各模型主页。
