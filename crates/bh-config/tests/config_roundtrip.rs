//! 配置读写、预设模板与 ZIP 备份还原安全校验测试。

use bh_config::model::{PageInfo, Settings};
use bh_config::{from_value_with, ConfigDir, DefaultConfig};

#[test]
fn null_keeps_primitive_defaults() {
    let d = DefaultConfig::default();
    let s: Settings = from_value_with(
        serde_json::json!({"dpi": null, "feedRate": 1234, "firmware": null}),
        Settings::defaults(&d),
    )
    .unwrap();
    assert_eq!(s.dpi, 96);
    assert_eq!(s.feed_rate, 1234);
    assert_eq!(s.firmware, None);
}

#[test]
fn load_active_and_temp_save_roundtrip() {
    let d = DefaultConfig::default();
    let tmp = std::env::temp_dir().join(format!("bh_config_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let dir = ConfigDir { root: tmp.clone() };
    let mut profile = dir.load_active(&d, None).unwrap();
    assert_eq!(profile.machine.name.as_deref(), Some("默认Grbl机器"));
    profile.settings.feed_rate = 2468;
    profile.fonts_set.random_y = 0.25;
    dir.save_machines(std::slice::from_ref(&profile.machine)).unwrap();
    dir.save_machine(&profile).unwrap();

    let reloaded = dir.load_active(&d, None).unwrap();
    assert_eq!(reloaded.settings.feed_rate, 2468);
    assert_eq!(reloaded.fonts_set.random_y, 0.25);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn word_papers_note_templates_and_tab_states_roundtrip() {
    let d = DefaultConfig::default();
    let presets = PageInfo::default_word_papers(&d);
    assert_eq!(presets.len(), 12, "内置文字页纸张应为 12 款");
    assert!(presets.iter().all(|p| p.is_default));
    assert_eq!(presets[0].name.as_deref(), Some("A4普通边距"));
    assert_eq!(PageInfo::default_note_paper(&d).name.as_deref(), Some("默认"));

    let tmp = std::env::temp_dir().join(format!("bh_config_tabs_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let dir = ConfigDir { root: tmp.clone() };
    let mut profile = dir.load_active(&d, None).unwrap();
    let mut custom_note = PageInfo::default_note_paper(&d);
    custom_note.name = Some("自定义A5笔记".into());
    custom_note.page_width = 148.0;
    custom_note.page_height = 210.0;
    profile.note_templates = vec![PageInfo::default_note_paper(&d), custom_note];
    dir.save_machines(std::slice::from_ref(&profile.machine)).unwrap();
    dir.save_machine(&profile).unwrap();

    dir.save_tab_state("默认Grbl机器", "squiggle", &serde_json::json!({ "lineCount": 88, "brightness": 12 }))
        .unwrap();
    dir.save_tab_state("默认Grbl机器", "unknown_tab", &serde_json::json!({ "ignored": true }))
        .unwrap();

    let reloaded = dir.load_active(&d, None).unwrap();
    assert_eq!(reloaded.note_templates.len(), 2);
    assert_eq!(reloaded.note_templates[1].name.as_deref(), Some("自定义A5笔记"));
    let tabs = dir.load_tab_states("默认Grbl机器");
    assert_eq!(tabs["squiggle"]["lineCount"], 88);
    assert!(!tabs.contains_key("unknown_tab"));
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn export_and_import_zip_roundtrip_and_zip_slip_guard() {
    use std::io::Write as _;

    let d = DefaultConfig::default();
    let base = std::env::temp_dir().join(format!("bh_config_zip_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let src_dir = ConfigDir { root: base.join("src_cfg") };
    let mut profile = src_dir.load_active(&d, None).unwrap();
    profile.settings.feed_rate = 3333;
    profile.settings.sheet_auto_align_scale = 75;
    profile.settings.alert_file_complete = false;
    src_dir.save_machines(std::slice::from_ref(&profile.machine)).unwrap();
    src_dir.save_machine(&profile).unwrap();
    src_dir
        .save_tab_state("默认Grbl机器", "line", &serde_json::json!({ "threshold": 140 }))
        .unwrap();

    let zip_path = base.join("backup.zip");
    let exported = src_dir.export_zip(&zip_path).unwrap();
    assert!(exported >= 15);

    {
        let f = std::fs::File::open(&zip_path).unwrap();
        let mut za = zip::ZipArchive::new(f).unwrap();
        for i in 0..za.len() {
            let entry = za.by_index_raw(i).unwrap();
            assert!(
                entry.name().starts_with(".bihui-workshop/"),
                "ZIP 条目必须带 .bihui-workshop/ 顶层前缀：{}",
                entry.name()
            );
        }
    }

    let dst_dir = ConfigDir { root: base.join("dst_cfg") };
    let imported = dst_dir.import_zip(&zip_path).unwrap();
    assert_eq!(imported, exported);
    let dst_profile = dst_dir.load_active(&d, None).unwrap();
    assert_eq!(dst_profile.settings.feed_rate, 3333);
    assert_eq!(dst_profile.settings.sheet_auto_align_scale, 75);
    assert!(!dst_profile.settings.alert_file_complete);
    assert_eq!(dst_dir.load_tab_states("默认Grbl机器")["line"]["threshold"], 140);

    // 验证自包含导出防护与 Zip Slip 路径穿越拦截
    let self_zip = src_dir.root.join("in_place_backup.zip");
    let count_in_place = src_dir.export_zip(&self_zip).unwrap();
    assert_eq!(count_in_place, exported, "目标 zip 位于 root 内时不应将自身打进归档");

    let evil_prefix_zip = base.join("evil_prefix.zip");
    {
        let f = std::fs::File::create(&evil_prefix_zip).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file(".bihui-workshop/../escaped_outside.json", opts).unwrap();
        zw.write_all(b"{}").unwrap();
        zw.finish().unwrap();
    }
    assert!(
        dst_dir.import_zip(&evil_prefix_zip).is_err(),
        ".bihui-workshop/../escaped_outside.json 必须被拒绝"
    );
    assert!(!base.join("escaped_outside.json").exists());

    let evil_zip = base.join("evil.zip");
    {
        let f = std::fs::File::create(&evil_zip).unwrap();
        let mut zw = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("../../escaped.json", opts).unwrap();
        zw.write_all(b"{}").unwrap();
        zw.finish().unwrap();
    }
    assert!(dst_dir.import_zip(&evil_zip).is_err(), "Zip Slip 路径穿越应被拒绝");
    assert!(!base.join("escaped.json").exists());

    let _ = std::fs::remove_dir_all(&base);
}
