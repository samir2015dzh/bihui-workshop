use bh_formula::outline_mm;
use proptest::prelude::*;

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

fn expr_strategy() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        "[a-zA-Z0-9+\\-=*/()\\[\\]|.,!?:;'\"]",
        Just("\\alpha".to_string()),
        Just("\\sum".to_string()),
        Just("\\int".to_string()),
        Just("\\infty".to_string()),
        Just("\\!\\!\\!".to_string()),
        Just("\\text{笔绘}".to_string()),
        Just("{}".to_string()),
    ];
    leaf.prop_recursive(4, 32, 4, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("{a} {b}")),
            (inner.clone(), inner.clone()).prop_map(|(a, b)| format!("\\frac{{{a}}}{{{b}}}")),
            inner.clone().prop_map(|a| format!("\\sqrt{{{a}}}")),
            (inner.clone(), inner.clone()).prop_map(|(n, a)| format!("\\sqrt[{n}]{{{a}}}")),
            (inner.clone(), inner.clone(), inner.clone()).prop_map(|(b, s, p)| format!("{{{b}}}_{{{s}}}^{{{p}}}")),
            inner.clone().prop_map(|a| format!("\\left( {a} \\right]")),
            inner.clone().prop_map(|a| format!("\\overbrace{{{a}}}^{{k}}")),
            inner.clone().prop_map(|a| format!("\\overrightarrow{{{a}}}")),
            (inner.clone(), inner.clone(), inner.clone(), inner.clone())
                .prop_map(|(a, b, c, d)| format!("\\begin{{pmatrix}}{a} & {b} \\\\ {c} & {d}\\end{{pmatrix}}")),
        ]
    })
}

proptest! {
    #![proptest_config(fuzz_config())]

    #[test]
    fn fuzz_formula_raw_token_soup_never_panics(
        s in "[\\\\{}^_&\\[\\]()a-zA-Z0-9+\\-=*/.,! \n\t\u{4e00}-\u{4e10}]{0,96}",
        size_mm in prop_oneof![Just(8.0), -10.0f64..20000.0, Just(f64::NAN), Just(f64::INFINITY)],
    ) {
        if let Ok(f) = outline_mm(&s, size_mm) {
            prop_assert!(f.width.is_finite() && f.width >= 0.0, "invalid width: {}", f.width);
            prop_assert!(f.height.is_finite() && f.height >= 0.0, "invalid height: {}", f.height);
            for poly in &f.paths {
                for &[x, y] in poly {
                    prop_assert!(x.is_finite() && y.is_finite(), "non-finite point: [{x}, {y}]");
                }
            }
        }
    }

    #[test]
    fn fuzz_formula_structured_latex_ast_invariants(
        latex in expr_strategy(),
        size_mm in 0.5f64..64.0,
    ) {
        if let Ok(f) = outline_mm(&latex, size_mm) {
            prop_assert!(f.width.is_finite() && f.width >= 0.0, "width={}", f.width);
            prop_assert!(f.height.is_finite() && f.height >= 0.0, "height={}", f.height);
            for poly in &f.paths {
                prop_assert!(poly.len() >= 2);
                for &[x, y] in poly {
                    prop_assert!(x.is_finite() && y.is_finite(), "non-finite point: [{x}, {y}]");
                }
            }
        }
    }
}
