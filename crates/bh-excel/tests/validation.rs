//! Excel/OOXML 输入容器基础健壮性校验测试。

#[test]
fn rejects_non_ole_xls_and_non_zip_xlsx() {
    assert!(bh_excel::xls::read(b"not an ole2 file").is_err());
    assert!(bh_excel::xlsx::read(b"not a zip workbook").is_err());
    assert!(bh_excel::from_bytes(b"not an office file").is_err());
}
