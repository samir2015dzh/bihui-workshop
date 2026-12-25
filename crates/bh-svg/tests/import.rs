//! 别的软件导出的 SVG：缺省坐标、隐藏图层、外层字号、样式表。

use bh_svg::{svg_pixel_paths, FontLibrary, Path};

fn paths(body: &str) -> Vec<Path> {
    svg_pixel_paths(&format!("<svg xmlns=\"http://www.w3.org/2000/svg\">{body}</svg>"), 96, 0.0, FontLibrary::system()).unwrap()
}

/// 左、上、右、下。
fn bounds(p: &[Path]) -> [f32; 4] {
    let mut b = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for q in p.iter().flat_map(|p| p.xy.chunks(2)) {
        b = [b[0].min(q[0]), b[1].min(q[1]), b[2].max(q[0]), b[3].max(q[1])];
    }
    b
}

#[test]
fn missing_coordinates_are_zero() {
    assert_eq!(bounds(&paths(r#"<line x2="30" y2="5"/>"#)), [0.0, 0.0, 30.0, 5.0]);
    assert_eq!(bounds(&paths(r#"<rect width="8" height="6"/>"#)), [0.0, 0.0, 8.0, 6.0]);
    let c = bounds(&paths(r#"<circle r="4"/>"#));
    assert!((c[0] + 4.0).abs() < 0.01 && (c[2] - 4.0).abs() < 0.01, "{c:?}");
    // 缺半径、缺宽高的不画，也不让整个文件打不开
    assert_eq!(paths(r#"<circle/><ellipse/><rect/><line x2="1"/>"#).iter().filter(|p| !p.is_empty()).count(), 1);
}

#[test]
fn background_rect_in_percent_is_not_drawn() {
    assert!(paths(r#"<rect width="100%" height="100%" fill="white"/>"#).iter().all(|p| p.is_empty()));
}

#[test]
fn hidden_things_are_not_drawn() {
    let ok = r#"<line x2="3"/>"#;
    for hid in [
        r#"<g display="none"><line x2="99"/></g>"#,
        r#"<g style="display:none"><line x2="99"/></g>"#,
        r#"<style>.st0{display:none}</style><g class="st0"><line x2="99"/></g>"#,
        r#"<g visibility="hidden"><line x2="99"/></g>"#,
        r#"<clipPath id="c"><rect width="99" height="99"/></clipPath>"#,
        r#"<text display="none" y="50">abc</text>"#,
        r##"<g id="a" display="none"><line x2="99"/></g><use href="#a"/>"##,
    ] {
        assert_eq!(bounds(&paths(&format!("{hid}{ok}"))), [0.0, 0.0, 3.0, 0.0], "{hid}");
    }
    // 外层看不见、里面单独改回看得见的要画
    assert_eq!(bounds(&paths(r#"<g visibility="hidden"><line x2="9" visibility="visible"/></g>"#))[2], 9.0);
}

#[test]
fn text_takes_size_and_anchor_from_outside() {
    let want = bounds(&paths(r#"<text x="50" y="60" font-size="30" text-anchor="middle" font-family="Arial">AB</text>"#));
    for s in [
        r#"<g font-size="30" text-anchor="middle" font-family="Arial"><text x="50" y="60">AB</text></g>"#,
        r#"<style>.t{font-size:30px;text-anchor:middle;font-family:Arial}</style><text class="t" x="50" y="60">AB</text>"#,
        r#"<g font-size="15"><g text-anchor="middle"><text x="50" y="60" font-size="2em" font-family="Arial">AB</text></g></g>"#,
        r#"<g font-size="99"><path d="M0 0"/></g><text x="50" y="60" font-size="30" text-anchor="middle" font-family="Arial">&#65;&#x42;</text>"#,
        r#"<text x="50 70" y="2em" font-size="30" text-anchor="middle" font-family="Arial">AB</text>"#,
    ] {
        let got = bounds(&paths(s).into_iter().filter(|p| p.len() > 1).collect::<Vec<_>>());
        assert!(got.iter().zip(&want).all(|(a, b)| (a - b).abs() < 0.1), "{s}\n{got:?}\n{want:?}");
    }
}

#[test]
fn chinese_in_an_english_font_is_not_a_box() {
    let lib = FontLibrary::system();
    if lib.find_physical("Arial").is_none() || lib.find_physical("SimSun").is_none() {
        return;
    }
    let a = paths(r#"<text y="40" font-size="40" font-family="Arial">中</text>"#);
    let b = paths(r#"<text y="40" font-size="40" font-family="Arial">国</text>"#);
    assert_ne!(a, b, "两个字写出来一样，就是缺字的方框");
}

#[test]
fn page_size_without_view_box_does_not_scale() {
    let s = r#"<svg xmlns="http://www.w3.org/2000/svg" width="210mm" height="297mm"><line x2="10"/></svg>"#;
    assert_eq!(bounds(&svg_pixel_paths(s, 96, 0.0, FontLibrary::system()).unwrap())[2], 10.0);
}

#[test]
fn nested_svg_is_moved_and_scaled() {
    let b = bounds(&paths(r#"<svg x="10" y="20" width="100" height="100" viewBox="0 0 10 10"><line x2="5" y2="5"/></svg>"#));
    assert_eq!(b, [10.0, 20.0, 60.0, 70.0]);
}

/// 折线不会多出一笔连回起点；多边形照旧首尾相连。
#[test]
fn polyline_stays_open_and_polygon_closes() {
    let p = paths(r#"<polyline points="0,0 10,5 20,0"/><polygon points="0,0 10,5 20,0"/>"#);
    assert_eq!(p[0].xy, [0.0, 0.0, 10.0, 5.0, 20.0, 0.0]);
    assert_eq!(p[1].xy, [0.0, 0.0, 10.0, 5.0, 20.0, 0.0, 0.0, 0.0]);
}

#[test]
fn rect_corners_are_rounded() {
    // 离最近的角圆心：在角上的点正好是半径，直边上的点落在边上
    let check = |attrs: &str, rx: f32, ry: f32| {
        let p = paths(&format!(r#"<rect x="10" y="20" width="60" height="40" {attrs}/>"#));
        assert_eq!(p.len(), 1);
        let b = bounds(&p);
        for (a, e) in b.iter().zip([10.0, 20.0, 70.0, 60.0]) {
            assert!((a - e).abs() < 0.01, "{attrs} {b:?}");
        }
        let xy = &p[0].xy;
        assert!((xy[0] - xy[xy.len() - 2]).abs() < 0.01 && (xy[1] - xy[xy.len() - 1]).abs() < 0.01, "{attrs} 没收口");
        for q in xy.chunks(2) {
            let (cx, cy) = (q[0].clamp(10.0 + rx, 70.0 - rx), q[1].clamp(20.0 + ry, 60.0 - ry));
            let d = ((q[0] - cx) / rx).powi(2) + ((q[1] - cy) / ry).powi(2);
            assert!((d - 1.0).abs() < 0.01, "{attrs} {q:?} {d}");
        }
    };
    check(r#"rx="8""#, 8.0, 8.0);
    check(r#"ry="5""#, 5.0, 5.0);
    check(r#"rx="12" ry="4""#, 12.0, 4.0);
    check(r#"rx="auto" ry="6""#, 6.0, 6.0);
    // 比边长一半还大的收到一半
    check(r#"rx="999""#, 30.0, 20.0);
    // 没有圆角的还是四条直边
    assert_eq!(paths(r#"<rect width="8" height="6" rx="0"/>"#)[0].xy.len(), 10);
}

/// 一个空图形不该让整份打不开。
#[test]
fn empty_shapes_are_skipped() {
    let line = r#"<line x2="30" y2="5"/>"#;
    for bad in [r#"<polyline points=""/>"#, r#"<polygon/>"#, "<path/>", r#"<path d=""/>"#, r#"<use/>"#, r#"<use href=""/>"#, r#"<rect width="" height="5"/>"#] {
        assert_eq!(bounds(&paths(&format!("{bad}{line}"))), [0.0, 0.0, 30.0, 5.0], "{bad}");
    }
}

/// 图标库里看不见的底框不写；空心的、颜色写在外层的、整份都没颜色的照写。
#[test]
fn invisible_frames_are_skipped() {
    let icon = r#"<path d="M4 4L8 8"/>"#;
    let n = |s: &str| paths(s).len();
    for frame in [
        r#"<path fill="none" d="M0 0h24v24H0z"/>"#,
        r#"<path stroke="none" fill="none" d="M0 0h24v24H0z"/>"#,
        r#"<rect width="24" height="24" style="fill:none"/>"#,
        r#"<g fill="none"><rect width="24" height="24"/></g>"#,
        r#"<style>.a{fill:none}</style><rect class="a" width="24" height="24"/>"#,
    ] {
        assert_eq!(n(&format!("{frame}{icon}")), 1, "{frame}");
    }
    assert_eq!(n(&format!(r#"<g fill="none" stroke="red"><rect width="24" height="24"/>{icon}</g>"#)), 2);
    assert_eq!(n(&format!(r#"<g fill="none" stroke="red"><rect width="24" height="24" stroke="none"/>{icon}</g>"#)), 1);
    assert_eq!(n(&format!(r##"<defs><g id="f"><rect width="9" height="9"/></g></defs><use href="#f" fill="none"/>{icon}"##)), 1);
    // 都没颜色：多半写在认不出的地方
    assert_eq!(n(r#"<g fill="none"><rect width="24" height="24"/></g>"#), 1);
    // 连写的选择器认得：有描边就画，明写了不描边的照样跳过
    for sel in ["rect.box", ".a.box", "rect#r.a", "*.box"] {
        let svg = |stroke: &str| format!(r#"<style>{sel}{{stroke:{stroke}}}</style><rect id="r" class="a box" fill="none" width="24" height="24"/>{icon}"#);
        assert_eq!((n(&svg("red")), n(&svg("none"))), (2, 1), "{sel}");
    }
    assert_eq!(n(&format!(r#"<style>path.box{{stroke:red}}</style><rect class="box" fill="none" width="24" height="24"/>{icon}"#)), 1);
    // 样式表里有认不全的规则：不敢断定
    assert_eq!(n(&format!(r#"<style>svg .b{{stroke:red}}</style><rect class="b" fill="none" width="24" height="24"/>{icon}"#)), 2);
}

#[test]
fn slanted_half_circle_stays_round() {
    for d in ["M18 129a37.5 37.5 0 0 1 -16.4 -73.2", "M83 167a32 32 0 0 1 -30.5 -56.3"] {
        assert!(paths(&format!(r#"<path d="{d}"/>"#))[0].len() > 300, "{d}");
    }
}

/// `H`、`V` 后面的 `S`、`T` 从直线终点起弯。
#[test]
fn smooth_curve_after_straight_line() {
    let same = |a: &str, b: &str| assert_eq!(paths(&format!(r#"<path d="{a}"/>"#)), paths(&format!(r#"<path d="{b}"/>"#)));
    same("M0 0C0 10 10 20 20 30H40S50 40 50 50", "M0 0C0 10 10 20 20 30H40C40 30 50 40 50 50");
    same("M0 0C0 10 10 20 20 30V40S50 40 50 50", "M0 0C0 10 10 20 20 30V40C20 40 50 40 50 50");
}

#[test]
fn hostile_files_are_refused_quickly() {
    let t = std::time::Instant::now();
    let deep = format!("<svg>{}{}</svg>", "<g>".repeat(100_000), "</g>".repeat(100_000));
    assert!(svg_pixel_paths(&deep, 96, 0.0, FontLibrary::system()).is_err());
    assert_eq!(paths(&format!(r#"<path d="M0 0L5 5{}"/>"#, "z".repeat(300_000))).len(), 1);
    // 一个文件展开出两亿个点
    let d = format!(r##"<defs><path id="a" d="M0 0{}"/></defs>{}"##, "Q1 1 2 2".repeat(5000), r##"<use href="#a"/>"##.repeat(200));
    assert!(svg_pixel_paths(&format!("<svg>{d}</svg>"), 96, 0.0, FontLibrary::system()).is_err());
    assert!(t.elapsed().as_secs() < 60);
}
