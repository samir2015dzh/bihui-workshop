//! 「导出Excel」往返：导出的 `.xlsx` 用本 crate 的读取器和导入器（只导红字）读回来，文字、合并区域、
//! 行高与表格范围都要和导出前一致；样式要是 标准 那套（红字、上下蓝框）。

use bh_excel::export::{to_xlsx_bytes, ExportTable, SHEET_NAME};
use bh_excel::import::import_sheet;
use bh_excel::model::Range;

fn s(v: &str) -> Option<String> {
    Some(v.to_string())
}

#[test]
fn export_then_import_red_only_roundtrips() {
    let data = vec![
        vec![s("姓名"), s("科目"), s("成绩"), None],
        vec![s("张三"), s("数学"), s("98"), s("合并\n两行")],
        vec![s("李四"), None, s("95"), None],
        vec![s("<&>\"_x0041_\r\t末"), s("物理"), None, s("尾")],
    ];
    let merges = vec![
        Range { first_row: 1, last_row: 2, first_col: 3, last_col: 3 },
        Range { first_row: 2, last_row: 2, first_col: 1, last_col: 2 },
    ];
    let widths = [95.0f32, 80.0, 60.0, 120.0];
    let heights = [38.0f32, 40.0, 36.0, 52.0];
    let table = ExportTable { data: &data, merges: &merges, col_widths_px: &widths, row_heights_px: &heights, dpi: 96 };
    let bytes = to_xlsx_bytes(&table).expect("导出");

    let wb = bh_excel::from_bytes(&bytes).expect("读回");
    assert_eq!(wb.sheets.len(), 1);
    assert_eq!(wb.sheets[0].name, SHEET_NAME);

    // 每个格子（含空格子）都是红字 + 上下蓝框
    for row in wb.sheets[0].rows.values() {
        assert_eq!(row.cells.len(), 4);
        for cell in row.cells.values() {
            // POI 口径：颜色分量是 标准 有符号 byte，0xFF 读出来是 -1
            assert_eq!(cell.style.font_rgb, Some([-1, 0, 0]));
            assert_eq!(cell.style.top_border_color, 12);
            assert_eq!(cell.style.bottom_border_color, 12);
        }
    }

    let imp = import_sheet(&wb, 0, 96).expect("导入").expect("有工作表");
    assert_eq!(imp.data, data, "文字（含转义、换行、制表符）原样读回");
    assert_eq!(imp.merges, merges);
    assert_eq!(imp.heights, heights.to_vec());
    assert_eq!(imp.widths.len(), widths.len());
    for (got, want) in imp.widths.iter().zip(widths) {
        assert!((got - want).abs() < 0.05, "列宽 {got} ≈ {want}");
    }
}

#[test]
fn ragged_rows_and_bad_sizes_are_tolerated() {
    let data = vec![vec![s("a")], vec![None, None, s("c")]];
    let widths = [f32::NAN, -3.0];
    let heights = [f32::INFINITY];
    let merges = [Range { first_row: 0, last_row: 5, first_col: 0, last_col: 9 }];
    let table = ExportTable { data: &data, merges: &merges, col_widths_px: &widths, row_heights_px: &heights, dpi: 0 };
    let bytes = to_xlsx_bytes(&table).expect("导出");
    let wb = bh_excel::from_bytes(&bytes).expect("读回");
    let sheet = &wb.sheets[0];
    assert_eq!(sheet.merges, vec![Range { first_row: 0, last_row: 1, first_col: 0, last_col: 2 }]);
    assert_eq!(sheet.rows.len(), 2);
    assert!(sheet.rows.values().all(|r| r.cells.len() == 3));
}
