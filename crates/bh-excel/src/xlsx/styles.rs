//! styles.xml + theme1.xml → 每个 cellXfs 条目对应的 [`Style`]（照 POI `StylesTable` / `XSSFCellStyle` /
//! `XSSFFont` / `XSSFColor` / `ThemesTable`）。

use super::xml::{self, NS_DRAWING, NS_MAIN};
use crate::model::{Style, BUILTIN_FORMATS};
use roxmltree::Node;
use std::collections::HashMap;

/// POI `IndexedColors.BLACK`：`getTopBorderColor()` 等取不到颜色时的值。
const BLACK: i16 = 8;

/// theme1.xml 的配色（POI `ThemesTable.getThemeColor`，序号 0..=11 依次是
/// lt1、dk1、lt2、dk2、accent1..6、hlink、folHlink）。
pub struct Theme {
    /// `None`：元素不存在或既没有 `srgbClr` 也没有 `sysClr`（POI 返回 null，随后空指针）。
    /// `Some(None)`：`sysClr` 没写 `lastClr`。
    colors: [Option<Option<Vec<u8>>>; 12],
}

impl Theme {
    pub fn parse(text: &str) -> Option<Theme> {
        let doc = xml::parse(text, "theme").ok()?;
        let root = doc.root_element();
        let elems = xml::child(root, &NS_DRAWING, "themeElements")?;
        let scheme = xml::child(elems, &NS_DRAWING, "clrScheme")?;
        const NAMES: [&str; 12] =
            ["lt1", "dk1", "lt2", "dk2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6", "hlink", "folHlink"];
        let colors = NAMES.map(|n| {
            let el = xml::child(scheme, &NS_DRAWING, n)?;
            if let Some(c) = xml::child(el, &NS_DRAWING, "srgbClr") {
                Some(xml::hex_attr(c, "val"))
            } else {
                xml::child(el, &NS_DRAWING, "sysClr").map(|c| xml::hex_attr(c, "lastClr"))
            }
        });
        Some(Theme { colors })
    }
}

/// `CTColor` 里用得到的属性。
#[derive(Default)]
struct ColorSpec {
    indexed: Option<i64>,
    rgb: Option<Vec<u8>>,
    theme: Option<i64>,
}

impl ColorSpec {
    fn parse(node: Node) -> ColorSpec {
        ColorSpec { indexed: xml::uint_attr(node, "indexed"), rgb: xml::hex_attr(node, "rgb"), theme: xml::uint_attr(node, "theme") }
    }
}

/// 调色板：styles.xml 有 `<colors><indexedColors>` 时用它（POI `CustomIndexedColorMap`，越界为 null，
/// 不回落默认调色板），否则 POI `DefaultIndexedColorMap`（= `HSSFColor.getIndexHash()`）。
enum Palette {
    Default,
    Custom(Vec<Option<Vec<u8>>>),
}

impl Palette {
    fn rgb(&self, index: i16) -> Option<Vec<u8>> {
        match self {
            Palette::Default => default_rgb(index).map(|c| c.to_vec()),
            Palette::Custom(v) => usize::try_from(index).ok().and_then(|i| v.get(i)).and_then(|c| c.clone()),
        }
    }
}

/// `XSSFFont.getXSSFColor().getARGB()` 的 R、G、B（有符号字节）。
/// 取不到（没有颜色、POI 返回 null 或者 POI 在这里会抛异常）时 `None`。
fn argb(spec: &ColorSpec, palette: &Palette, theme: Option<&Theme>) -> Option<[i32; 3]> {
    // ThemesTable.inheritFromThemeAsRequired：有 theme 就用主题色覆盖 rgb（不含 tint）。
    let mut stored = spec.rgb.clone();
    if let (Some(t), Some(theme)) = (spec.theme, theme) {
        // byId 越界 → UNKNOWN → getThemeColor 返回 null → 空指针
        let c = usize::try_from(t as i32).ok().and_then(|i| theme.colors.get(i)).and_then(|c| c.as_ref())?;
        stored = Some(c.clone()?);
    }
    // ExtendedColor.getRGBOrARGB：indexed > 0 且调色板里有，就用调色板
    let indexed = spec.indexed.map(|i| i as i16).filter(|&i| i > 0).and_then(|i| palette.rgb(i));
    let rgb = indexed.or(stored)?;
    match rgb.len() {
        3 => Some([rgb[0], rgb[1], rgb[2]].map(|b| b as i8 as i32)),
        4 => Some([rgb[1], rgb[2], rgb[3]].map(|b| b as i8 as i32)),
        _ => None,
    }
}

/// `cellXfs` / `cellStyleXfs` 里的 `xf`。
#[derive(Clone, Copy, Default)]
struct Xf {
    num_fmt_id: i64,
    font_id: Option<i64>,
    border_id: i64,
    xf_id: i64,
    apply_border: bool,
}

impl Xf {
    fn parse(node: Node) -> Xf {
        Xf {
            num_fmt_id: xml::uint_attr(node, "numFmtId").unwrap_or(0),
            font_id: xml::uint_attr(node, "fontId"),
            border_id: xml::uint_attr(node, "borderId").unwrap_or(0),
            xf_id: xml::uint_attr(node, "xfId").unwrap_or(0),
            // 属性没有默认值：没写就是 false
            apply_border: xml::bool_attr(node, "applyBorder").unwrap_or(false),
        }
    }
}

/// 边框一边的颜色（`XSSFCellBorder.getBorderColor`）：`None` 表示这一边没有或没写 `<color>`。
#[derive(Clone, Copy, Default)]
struct BorderColors {
    top: Option<i16>,
    bottom: Option<i16>,
}

pub struct Styles {
    /// 每个 `cellXfs` 条目对应的样式。
    styles: Vec<Style>,
}

impl Styles {
    /// 没有 styles.xml 时 POI 用 `new StylesTable()`：一个字体（`indexed=8`，黑）、一个空边框、一个默认 xf。
    pub fn default_table() -> Styles {
        let font = argb(&ColorSpec { indexed: Some(8), ..ColorSpec::default() }, &Palette::Default, None);
        Styles {
            styles: vec![Style {
                format_index: 0,
                format: BUILTIN_FORMATS[0].to_string(),
                top_border_color: BLACK,
                bottom_border_color: BLACK,
                font_rgb: font,
            }],
        }
    }

    pub fn parse(text: &str, theme: Option<&Theme>) -> Result<Styles, crate::model::Error> {
        let doc = xml::parse(text, "styles.xml")?;
        let root = doc.root_element();

        let mut palette = Palette::Default;
        if let Some(ic) = xml::child(root, &NS_MAIN, "colors").and_then(|c| xml::child(c, &NS_MAIN, "indexedColors")) {
            palette = Palette::Custom(xml::children(ic, &NS_MAIN, "rgbColor").map(|c| xml::hex_attr(c, "rgb")).collect());
        }

        // numFmts：键是 (short) numFmtId，后写的覆盖先写的；formatCode 没写时存 null（随后回落内置格式）
        let mut num_fmts: HashMap<i16, Option<String>> = HashMap::new();
        if let Some(nf) = xml::child(root, &NS_MAIN, "numFmts") {
            for n in xml::children(nf, &NS_MAIN, "numFmt") {
                let id = xml::uint_attr(n, "numFmtId").unwrap_or(0) as i16;
                num_fmts.insert(id, xml::attr(n, "formatCode").map(str::to_string));
            }
        }

        let fonts: Vec<Option<[i32; 3]>> = match xml::child(root, &NS_MAIN, "fonts") {
            Some(f) => xml::children(f, &NS_MAIN, "font")
                .map(|font| {
                    let c = xml::child(font, &NS_MAIN, "color")?;
                    argb(&ColorSpec::parse(c), &palette, theme)
                })
                .collect(),
            None => Vec::new(),
        };

        let side = |b: Node, name: &'static str| -> Option<i16> {
            let pr = xml::child(b, &NS_MAIN, name)?;
            let c = xml::child(pr, &NS_MAIN, "color")?;
            // XSSFColor.getIndexed()：没写 indexed 时是 0
            Some(xml::uint_attr(c, "indexed").unwrap_or(0) as i16)
        };
        let borders: Vec<BorderColors> = match xml::child(root, &NS_MAIN, "borders") {
            Some(bs) => xml::children(bs, &NS_MAIN, "border").map(|b| BorderColors { top: side(b, "top"), bottom: side(b, "bottom") }).collect(),
            None => Vec::new(),
        };

        let xfs_of = |name: &'static str| -> Vec<Xf> {
            match xml::child(root, &NS_MAIN, name) {
                Some(x) => xml::children(x, &NS_MAIN, "xf").map(Xf::parse).collect(),
                None => Vec::new(),
            }
        };
        let cell_xfs = xfs_of("cellXfs");
        let style_xfs = xfs_of("cellStyleXfs");

        let styles = cell_xfs
            .iter()
            .map(|xf| {
                let format_index = xf.num_fmt_id as i16;
                // XSSFDataFormat.getFormat：先查 numFmts，再查内置；都没有时 POI 返回 null（这里给空串）
                let format = num_fmts
                    .get(&format_index)
                    .cloned()
                    .flatten()
                    .or_else(|| usize::try_from(format_index).ok().and_then(|i| BUILTIN_FORMATS.get(i)).map(|s| s.to_string()))
                    .unwrap_or_default();
                // XSSFCellStyle.getFontId：xf 没写 fontId 时取 cellStyleXfs[xfId] 的
                let font_id = match xf.font_id {
                    Some(f) => f,
                    None => style_xfs.get(xf.xf_id.max(0) as usize).and_then(|s| s.font_id).unwrap_or(0),
                };
                let font_rgb = usize::try_from(font_id).ok().and_then(|i| fonts.get(i)).copied().flatten();
                // getTopBorderColor：applyBorder 为真才看边框，取不到颜色时 BLACK
                let border = if xf.apply_border {
                    usize::try_from(xf.border_id).ok().and_then(|i| borders.get(i)).copied().unwrap_or_default()
                } else {
                    BorderColors::default()
                };
                Style {
                    format_index,
                    format,
                    top_border_color: border.top.unwrap_or(BLACK),
                    bottom_border_color: border.bottom.unwrap_or(BLACK),
                    font_rgb,
                }
            })
            .collect();
        Ok(Styles { styles })
    }

    /// 单元格的样式（`XSSFCell.getCellStyle()`：没写 `s` 用 0）。
    /// POI 在 cellXfs 为空或序号越界时返回 null；这里给默认样式（常规、黑边框、无字体颜色）。
    pub fn style(&self, s: Option<i64>) -> Style {
        let idx = s.unwrap_or(0);
        usize::try_from(idx).ok().and_then(|i| self.styles.get(i)).cloned().unwrap_or_else(|| Style {
            format_index: 0,
            format: BUILTIN_FORMATS[0].to_string(),
            top_border_color: BLACK,
            bottom_border_color: BLACK,
            font_rgb: None,
        })
    }
}

/// POI `HSSFColor.getIndexHash()`：按 `HSSFColorPredefined` 的注册顺序，主序号和第二序号先到先得
/// （所以 25 是 PLUM 而不是 MAROON）；`AUTOMATIC`(64) 没有注册，0..=7 也没有。
fn default_rgb(index: i16) -> Option<[u8; 3]> {
    // (index, index2, rgb)，顺序同 HSSFColor.mapEnumToColorClass
    const TABLE: [(i16, i16, u32); 47] = [
        (8, -1, 0x000000),   // BLACK
        (60, -1, 0x993300),  // BROWN
        (59, -1, 0x333300),  // OLIVE_GREEN
        (58, -1, 0x003300),  // DARK_GREEN
        (56, -1, 0x003366),  // DARK_TEAL
        (18, 32, 0x000080),  // DARK_BLUE
        (62, -1, 0x333399),  // INDIGO
        (63, -1, 0x333333),  // GREY_80_PERCENT
        (53, -1, 0xFF6600),  // ORANGE
        (19, -1, 0x808000),  // DARK_YELLOW
        (17, -1, 0x008000),  // GREEN
        (21, 38, 0x008080),  // TEAL
        (12, 39, 0x0000FF),  // BLUE
        (54, -1, 0x666699),  // BLUE_GREY
        (23, -1, 0x808080),  // GREY_50_PERCENT
        (10, -1, 0xFF0000),  // RED
        (52, -1, 0xFF9900),  // LIGHT_ORANGE
        (50, -1, 0x99CC00),  // LIME
        (57, -1, 0x339966),  // SEA_GREEN
        (49, -1, 0x33CCCC),  // AQUA
        (48, -1, 0x3366FF),  // LIGHT_BLUE
        (20, 36, 0x800080),  // VIOLET
        (55, -1, 0x969696),  // GREY_40_PERCENT
        (14, 33, 0xFF00FF),  // PINK
        (51, -1, 0xFFCC00),  // GOLD
        (13, 34, 0xFFFF00),  // YELLOW
        (11, -1, 0x00FF00),  // BRIGHT_GREEN
        (15, 35, 0x00FFFF),  // TURQUOISE
        (16, 37, 0x800000),  // DARK_RED
        (40, -1, 0x00CCFF),  // SKY_BLUE
        (61, 25, 0x993366),  // PLUM
        (22, -1, 0xC0C0C0),  // GREY_25_PERCENT
        (45, -1, 0xFF99CC),  // ROSE
        (43, -1, 0xFFFF99),  // LIGHT_YELLOW
        (42, -1, 0xCCFFCC),  // LIGHT_GREEN
        (41, 27, 0xCCFFFF),  // LIGHT_TURQUOISE
        (44, -1, 0x99CCFF),  // PALE_BLUE
        (46, -1, 0xCC99FF),  // LAVENDER
        (9, -1, 0xFFFFFF),   // WHITE
        (24, -1, 0x9999FF),  // CORNFLOWER_BLUE
        (26, -1, 0xFFFFCC),  // LEMON_CHIFFON
        (25, -1, 0x7F0000),  // MAROON
        (28, -1, 0x660066),  // ORCHID
        (29, -1, 0xFF8080),  // CORAL
        (30, -1, 0x0066CC),  // ROYAL_BLUE
        (31, -1, 0xCCCCFF),  // LIGHT_CORNFLOWER_BLUE
        (47, -1, 0xFFCC99),  // TAN
        // AUTOMATIC(64) 不在 mapEnumToColorClass 里
    ];
    // POI 逐个颜色先放主序号、再放第二序号，已有的不覆盖：等于按表的顺序找第一个两个序号之一相等的。
    TABLE.iter().find(|&&(i1, i2, _)| i1 == index || (i2 != -1 && i2 == index)).map(|&(_, _, rgb)| {
        [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8]
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette() {
        assert_eq!(default_rgb(8), Some([0, 0, 0]));
        assert_eq!(default_rgb(10), Some([255, 0, 0]));
        assert_eq!(default_rgb(12), Some([0, 0, 255]));
        assert_eq!(default_rgb(25), Some([0x99, 0x33, 0x66]));
        assert_eq!(default_rgb(39), Some([0, 0, 255]));
        assert_eq!(default_rgb(64), None);
        assert_eq!(default_rgb(0), None);
        assert_eq!(default_rgb(-2), None);
    }
}
