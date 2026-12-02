use bh_config::model::{GridTemplate, PageInfo, Settings};
use bh_config::template::Template;
use bh_config::{from_value_with, properties, DefaultConfig};
use proptest::prelude::*;
use serde_json::Value;

fn fuzz_config() -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(256);
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(fuzz_config())]

    #[test]
    fn fuzz_java_properties_and_gson_config_parsers_never_panic(
        prop_text in "[a-zA-Z0-9=:#!\\\\u0-9a-fA-F \t\r\n\u{0080}-\u{00ff}]{0,240}",
        raw_json in "[{}\\[\\]\":,0-9a-zA-Z.\\-_nulltruefalse \n]{0,200}",
    ) {
        let _ = properties::parse(&prop_text);
        let d = DefaultConfig::from_latin1(prop_text.as_bytes());
        let _ = Settings::defaults(&d);
        let _ = PageInfo::defaults(&d);

        if let Ok(val) = serde_json::from_str::<Value>(&raw_json) {
            let _ = from_value_with(val.clone(), Settings::defaults(&d));
            let _ = from_value_with(val.clone(), PageInfo::defaults(&d));
            let _ = serde_json::from_value::<GridTemplate>(val.clone());
            let _ = serde_json::from_value::<Template>(val);
        }
    }
}
