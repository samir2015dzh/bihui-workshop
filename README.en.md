<div align="center">

  <img src="crates/bh-slint/assets/128x128.png" alt="Bihui Workshop" width="68" />

  # Bihui Workshop (笔绘工坊)

  **A pure Rust + Slint desktop studio for single-line handwriting typesetting, font making, vector/image toolpath generation, and pen-plotter CNC control**

  [简体中文](README.md) · [Features](#features) · [Architecture](#architecture) · [Quick Start](#quick-start) · [Fonts & Config](#fonts--runtime-configuration) · [HTTP API](#local-http-automation-api) · [Layout](#repository-layout) · [FAQ](#faq)

  ![License](https://img.shields.io/badge/License-GPL--3.0-blue.svg)
  ![Rust](https://img.shields.io/badge/Rust-Edition%202021-orange.svg)
  ![Slint](https://img.shields.io/badge/Slint-1.19-2379f4.svg)
  ![Workspace](https://img.shields.io/badge/Workspace-16%20Crates-0f766e.svg)
</div>

> **Runs locally by default.** It only goes online if you choose cloud recognition or download a recognition model from inside the app. Built as a 16-crate Cargo workspace with a native UI and no browser engine — covering single-line handwriting layout, Excel/Word extraction, LaTeX math typesetting, flowchart editing, SVG/DXF/PDF/image-to-path conversion, multi-firmware serial streaming, and a local loopback HTTP automation API.

---

## Features

- **Multi-mode handwriting typesetting**: Four layout tabs (*Note / Text / Sheet / Grid*) with natural stroke jitter, multi-font weighted mixing (including zero-weight fallback fonts), CJK punctuation line-break rules, 57 rule-derived phonetic/math symbols, horizontal/vertical writing, and automatic pagination.
- **Office document import & batch export**: Pure Rust parsers for `.xlsx`, `.xls`, and `.docx` merged-cell tables (with red-text-only or full extraction and multi-sheet batch export) plus `.txt` / `.docx` / `.doc` body text, `.xlsx` export, and background table-grid detection & alignment.
- **Math formulas & flowcharts**: Pure Rust OpenType MATH LaTeX typesetting engine (reads system Cambria Math / serif fonts read-only at runtime) alongside an interactive flowchart editor (select/connect modes, 8-handle resize, auto-layout, snap-to-grid, SVG/PNG export).
- **Vector & image-to-path pipelines**:
  - Pure Rust SVG parser (including `<text>` to system TTF glyph outlines) and ASCII/Binary DXF parser (`$INSUNITS` scaling, block/insert/array expansion, splines).
  - Pure Rust PDF rasterizer and 6 image-to-toolpath algorithms: *Squiggle*, *Thinning* (skeleton), *Edge*, *Lines* (solid hatch), *Dot* (halftone), and *Sketch* (cross-hatch).
- **Line art & recognition**: Turn photos and pencil drawings into single-line art; recognize printed text, handwritten notes, tables, formulas and flowcharts and rewrite them in your own handwriting. Use a cloud service (OpenAI-compatible API, your own key, stored encrypted) or local models downloaded in-app.
- **Font making**: Write characters on the PC or a phone, or photograph a printed practice sheet, tidy stroke order, then fill in a full font from a few dozen to a few hundred samples.
- **Writing control**: Write only the selection, resume an interrupted page (you are asked before a new page starts), silent / recommended / fast speeds, brush-like stroke tips, glyph morphing and cursive joins, and camera-based positioning.
- **Multi-firmware serial streaming**: Supports **Grbl** (Servo / Stepper / Laser / inverted Bachin servo), **Marlin** (including SD card tree & upload), **K_AT** (auto paper-changer queue), and **EBB** protocols, plus a built-in `MOCK` virtual serial port for hardware-free testing.
- **Local HTTP automation API**: Binds strictly to `http://127.0.0.1:8899` while the desktop app runs, letting scripts or agents inspect/edit canvas elements, run sequential layout with overflow dry-runs, switch tabs, and undo/redo.
- **Single-line font tools**: Bidirectional conversion between `.gfont` single-line fonts and AutoCAD `.shp` / `BIGFONT`, plus legacy v0 `.gfont` upgrade (both GUI modal and headless CLI).

---

## Architecture

```mermaid
flowchart LR
    subgraph Inputs["Inputs"]
        I1["Handwriting / Note / Grid"]
        I2["Excel & Word (.xlsx .xls .docx .doc)"]
        I3["LaTeX Math & Flowcharts"]
        I4["SVG / DXF Vectors"]
        I5["PDF / Raster Images"]
    end

    subgraph Core["Pure Rust Parsing & Geometry Engine"]
        GF["bh-gfont<br/>Single-line Fonts & SHP"]
        EX["bh-excel<br/>Table & Text Extraction"]
        FM["bh-formula<br/>OpenType MATH Layout"]
        VG["bh-svg / bh-dxf<br/>Vector Expansion & RDP"]
        IM["bh-image<br/>PDF Raster & 6 Path Modes"]
        LY["bh-layout<br/>Layout Engine & Transforms"]

        I1 --> LY
        GF --> LY
        I2 --> EX --> LY
        I3 --> FM --> LY
        I4 --> VG --> LY
        I5 --> IM --> LY
    end

    subgraph Runtime["Output, Control & Desktop UI"]
        GC["bh-gcode<br/>Path Sorting & G-code"]
        SR["bh-serial<br/>Windowed Streaming (Grbl/Marlin/K_AT/EBB/MOCK)"]
        AP["bh-api<br/>127.0.0.1:8899 HTTP API"]
        UI["bh-slint / bh-desk<br/>Native Slint Studio"]

        LY --> GC --> SR
        LY --> UI
        AP <--> UI
    end
```

### Workspace Crates

| Crate | Responsibility |
| --- | --- |
| [`bh-slint`](crates/bh-slint) | Native Slint desktop UI: canvas, side panels, dialogs, tray, and themes |
| [`bh-desk`](crates/bh-desk) | UI-independent desktop logic: layout and export, job queue and resume, font making, autosave, logs, and CLI font tools |
| [`bh-ocr`](crates/bh-ocr) | Text, formula, and flowchart recognition via cloud (OpenAI-compatible) or local ONNX Runtime models |
| [`bh-capture`](crates/bh-capture) | Image capture from clipboard, screen, and camera |
| [`bh-xml`](crates/bh-xml) | XML nesting-depth check that guards recursive parsers |
| [`bh-api`](crates/bh-api) | Loopback HTTP automation server on `127.0.0.1:8899` (`/ping`, `/doc`, `/page`, `/boxes`, `/elements`, `/layout`, `/open`, `/tab`, `/undo`, `/redo`) |
| [`bh-layout`](crates/bh-layout) | Note / Text / Sheet / Grid typesetting, vertical/horizontal flow, flowchart rendering, and machine coordinate transforms |
| [`bh-gfont`](crates/bh-gfont) | `.gfont` reader/writer, 57 derived glyphs, AutoCAD `.shp` converter, and optional runtime-key v5 header decryption |
| [`bh-formula`](crates/bh-formula) | Pure Rust LaTeX math typesetting engine built on OpenType MATH tables |
| [`bh-excel`](crates/bh-excel) | Pure Rust `.xlsx` / `.xls` / `.docx` / `.doc` table & text import/export |
| [`bh-svg`](crates/bh-svg) | SVG parser, system TTF glyph outline extraction, De Casteljau curve flattening, and RDP simplification |
| [`bh-dxf`](crates/bh-dxf) | Pure Rust ASCII/Binary DXF parser, unit conversion, and entity/block expansion |
| [`bh-image`](crates/bh-image) | Pure Rust PDF rasterizer, scanned table-line detection, and 6 image-to-path algorithms |
| [`bh-gcode`](crates/bh-gcode) | Nearest-neighbor path optimization, rotation/offset transforms, and multi-dialect G-code generator |
| [`bh-serial`](crates/bh-serial) | Serial transport, line framing, protocol state machines, character-counting window flow control, and mock transport |
| [`bh-config`](crates/bh-config) | Machine profiles, user config directory (`~/.bihui-workshop`), tab persistence, and Zip-Slip-safe ZIP backup/restore |

---

## Design Principles & Security Boundaries

1. **Local by default**: No telemetry, no update checks, no hardware fingerprinting, and no online licensing. The app goes online in only two cases, both started by you: cloud recognition (the image is sent to the service you configured) and model downloads (verified by SHA-256). Phone handwriting capture opens a temporary LAN port protected by a one-time token and closes with its window.
2. **Hardware-safe by default**: The app never opens physical COM/serial ports automatically on startup (`auto_connect=false`) and ships a `MOCK` virtual controller for safe offline development.
3. **Open font format by default**: Reads and writes unencrypted **v4 `.gfont`** out of the box. No proprietary font key is embedded in this repository; users who own encrypted v5 `.gfont` files can supply a 16-byte key at runtime via environment variable or local gitignored file.
4. **Tested & defensive**: Covered by nearly **700** unit, integration, and `proptest` suites plus 6 `cargo-fuzz` targets; settings ZIP import validates against Zip Slip traversal and refuses to apply while a machine is busy.

---

## Quick Start

### Prerequisites

- **Rust toolchain** (Edition 2021, latest stable recommended)
- **Windows 10/11** with MSVC Build Tools (the desktop app uses Windows capture, networking, and encryption APIs; macOS and Linux are not supported yet)

### 1. Clone & Verify

```bash
git clone https://github.com/samir2015dzh/bihui-workshop.git
cd bihui-workshop

# Lint with zero-warning gate
cargo clippy --workspace --all-targets -- -D warnings

# Run all unit, integration, and proptest suites
cargo test --workspace
```

### 2. Run & Build the Desktop App

```bash
# Launch desktop UI (does not open physical serial ports; serves http://127.0.0.1:8899)
cargo run -p bh-slint

# Build optimized release binary
cargo build --release -p bh-slint
```

### 3. Headless CLI Font Tools

```bash
# Convert AutoCAD .shp to open unencrypted v4 .gfont
cargo run -p bh-slint -- shptool input.shp -o output.gfont --name "Engineering" --author "CAD" --baseline 30

# Export .gfont to AutoCAD BIGFONT (.shp)
cargo run -p bh-slint -- gfonttool input.gfont -o output.shp --size 96 --baseline 30

# Upgrade a legacy v0 plaintext .gfont
cargo run -p bh-slint -- oldtool legacy_v0.gfont -o upgraded.gfont
```

### 4. Fuzzing (Optional)

```bash
# Increase proptest iteration budget
PROPTEST_CASES=1000 cargo test --workspace --test proptest_fuzz
```

Six `cargo-fuzz` (`libfuzzer-sys`) targets live under `fuzz/` (`fuzz_excel`, `fuzz_svg`, `fuzz_dxf`, `fuzz_formula`, `fuzz_gfont`, `fuzz_serial`) for coverage-guided fuzzing on Rust nightly.

---

## Fonts & Runtime Configuration

| Variable / File | Default | Purpose |
| --- | --- | --- |
| `BIHUI_APP_DIR` | Auto-probes exe dir / `app/` / `config/` | Override resource root containing `default.properties` and `gcodeFonts/` |
| `BIHUI_GFONT_KEY` | Unset (uses open unencrypted v4 `.gfont`) | Optional 16-byte runtime key for encrypted v5 `.gfont` headers (32-char hex, 16 comma/space-separated `u8` values, or 16-byte ASCII) |
| `gfont.key` | Searched in exe dir, `app/`, cwd, `~/.bihui-workshop/` | Optional local key file (same text formats or raw 16-byte binary; ignored by `.gitignore`) |

Runtime profiles, autosaves, and logs live under `~/.bihui-workshop/` (`~/Library/Preferences/bihui-workshop/` on macOS):

| Path | Purpose |
| --- | --- |
| `Machine.json` / `<machine>/` | Machine profiles and Grbl / Marlin / K_AT / EBB firmware parameters |
| `Settings.json` / `Axes.json` / `FontsSet.json` | Motion speeds, coordinate axes, and handwriting jitter/font mixing settings |
| `FilePaths.properties` | Last-used open/save directory memory per file dialog |
| `autosave/` | 9-slot sheet canvas recovery snapshots |
| `logs/` | Rotating frontend & desktop diagnostic logs |

---

## Local HTTP Automation API

When the desktop app is running (or via standalone `cargo run -p bh-api`), a loopback-only HTTP server listens on `http://127.0.0.1:8899`:

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/ping` | Health check and current element count |
| `GET` | `/ui` | Active tab and undo/redo stack status |
| `GET` | `/doc` | Page dimensions and full element summary |
| `GET` | `/page` | Page dimensions and first text-box layout params |
| `POST` | `/boxes` | Create text boxes or template elements (rect / sheet / formula / flow) |
| `PUT` / `DELETE` | `/box/{id}` | Update or delete an element by index |
| `POST` | `/layout` | Batch sequential layout (supports `"apply": false` overflow dry-run) |
| `GET` / `POST` | `/elements` | Read or replace the full element array |
| `POST` / `GET` | `/open` | Open a template, background image, or office document in the active tab |
| `POST` / `GET` | `/tab?i=N` | Switch workspace tab (`2` = Sheet) |
| `POST` | `/undo` / `/redo` | Undo / redo (50-step history stack) |

```bash
curl http://127.0.0.1:8899/ping
curl -X POST http://127.0.0.1:8899/boxes \
     -H "Content-Type: application/json" \
     -d '{"type":"rect","x":20,"y":20,"width":60,"height":30,"name":"SampleBox"}'
curl http://127.0.0.1:8899/doc
```

---

## Repository Layout

```text
bihui-workshop/
├── Cargo.toml                 # 16-crate Cargo workspace (GPL-3.0-or-later)
├── config/
│   └── default.properties     # Default motion & machine parameters (auto_connect=false)
├── crates/
│   ├── bh-slint/              # Slint desktop UI and icons (ui/)
│   ├── bh-desk/               # Desktop logic, UI-independent
│   ├── bh-ocr/                # Text, formula, and flowchart recognition
│   ├── bh-capture/            # Clipboard, screen, and camera capture
│   ├── bh-xml/                # XML nesting-depth check
│   ├── bh-api/                # Loopback 127.0.0.1:8899 HTTP automation API
│   ├── bh-config/             # Machine profiles, ~/.bihui-workshop store & ZIP backup
│   ├── bh-dxf/                # ASCII / Binary DXF parser & toolpath expansion
│   ├── bh-excel/              # .xlsx / .xls / .docx / .doc import/export engine
│   ├── bh-formula/            # OpenType MATH LaTeX formula typesetting
│   ├── bh-gcode/              # Path optimization & multi-dialect G-code generator
│   ├── bh-gfont/              # .gfont single-line fonts & AutoCAD .shp converter
│   ├── bh-image/              # PDF rasterizer, table detection & 6 image-to-path modes
│   ├── bh-layout/             # Multi-mode layout engine, flowcharts & transforms
│   ├── bh-serial/             # Grbl / Marlin / K_AT / EBB serial streaming & MOCK port
│   └── bh-svg/                # SVG parser, TTF outline extraction & curve flattening
├── fuzz/                      # 6 cargo-fuzz (libfuzzer-sys) targets
├── LICENSE                    # GNU GPL v3.0 full text
├── README.md                  # Chinese documentation
└── README.en.md               # English documentation
```

---

## FAQ

**Q: Can I try the studio without a physical pen plotter?**
Yes. Startup never touches physical serial ports; select `MOCK` in the serial connection panel to simulate Grbl / Marlin / K_AT / EBB handshakes, windowed streaming, progress tracking, and EEPROM parameter reads/writes.

**Q: Why is the font list empty on first launch?**
No commercial font files are bundled in this repository. Import `.gfont` files via the in-app *Font Manager*, drop them into `app/gcodeFonts/`, or convert any open/custom AutoCAD single-line `.shp` font into open unencrypted v4 `.gfont` using the built-in font tool or `shptool`.

**Q: How do I back up or move my profiles to another machine?**
Use *Export Settings / Import Settings* in the app to bundle `~/.bihui-workshop/` into a portable ZIP archive (imports verify path safety and require the machine to be idle).

---

## License

Licensed under the **[GNU General Public License v3.0 or later (GPL-3.0-or-later)](LICENSE)**. See [LICENSE](LICENSE) for the full text.

`config/hanzi/medians.bin` is derived from [Make Me a Hanzi](https://github.com/skishore/makemeahanzi) and is distributed under the [Arphic Public License](config/hanzi/ARPHICPL.TXT), not the GPL. Recognition models are not bundled; the app downloads them from Hugging Face under their own licenses.
