#![no_main]

use bh_excel::import::import_sheet_with_options;
use bh_excel::{extract_document_text, from_bytes};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(wb) = from_bytes(data) {
        for i in 0..wb.sheets.len().min(4) {
            let _ = import_sheet_with_options(&wb, i, 96, true);
            let _ = import_sheet_with_options(&wb, i, 96, false);
        }
    }
    let _ = extract_document_text(data, None);
});
