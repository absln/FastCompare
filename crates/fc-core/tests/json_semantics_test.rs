//! JSON 结构比较的口径（UX-58）：**属性值相同就没有差异**，不拿「JSON 本身的写法」
//! 当差异 —— 缩进、键顺序、转义写法、BOM、数字写法都不算。

use fc_core::structview::json_sides;
use fc_core::table;

/// 两侧摊开比一遍，返回（相同, 不同, 仅左, 仅右）。
fn diff(left: &[u8], right: &[u8]) -> (usize, usize, usize, usize) {
    let sides = json_sides(Some(left), Some(right)).expect("两侧都该能解析");
    let d = table::compare(&sides.left, &sides.right, &sides.opts);
    (d.same, d.different, d.left_only, d.right_only)
}

/// 「只是写法不同」的都必须判成没有差异。
#[test]
fn json_formatting_never_counts_as_a_difference() {
    let cases: Vec<(&str, &[u8], &[u8])> = vec![
        (
            "紧凑 vs 缩进",
            br#"{"a":1,"b":2}"#,
            b"{\n  \"a\": 1,\n  \"b\": 2\n}\n",
        ),
        ("键顺序", br#"{"a":1,"b":2}"#, br#"{"b":2,"a":1}"#),
        (
            "嵌套键顺序",
            br#"{"o":{"a":1,"b":2}}"#,
            br#"{"o":{"b":2,"a":1}}"#,
        ),
        ("带 BOM", b"\xef\xbb\xbf{\"a\":1}", br#"{"a":1}"#),
        (
            "CRLF vs LF",
            b"{\"a\":1,\r\n\"b\":2}",
            b"{\"a\":1,\n\"b\":2}",
        ),
        ("末尾换行", b"{\"a\":1}\n", b"{\"a\":1}"),
        ("小数末尾零", br#"{"a":1.50}"#, br#"{"a":1.5}"#),
        ("指数写法", br#"{"a":1e3}"#, br#"{"a":1000}"#),
        ("斜杠转义", br#"{"a":"x\/y"}"#, br#"{"a":"x/y"}"#),
        (
            "unicode 转义",
            br#"{"a":"\u4e2d"}"#,
            "{\"a\":\"中\"}".as_bytes(),
        ),
        (
            "unicode 转义的键",
            br#"{"\u540d\u79f0":1}"#,
            "{\"名称\":1}".as_bytes(),
        ),
        (
            "代理对",
            br#"{"a":"\ud83d\ude00"}"#,
            "{\"a\":\"😀\"}".as_bytes(),
        ),
        ("空对象空格", b"{ }", b"{}"),
    ];
    for (name, left, right) in cases {
        let (same, different, left_only, right_only) = diff(left, right);
        assert_eq!(
            (different, left_only, right_only),
            (0, 0, 0),
            "{name}：写法不同不该算差异"
        );
        assert!(same > 0, "{name}：一行都没对上");
    }
}

/// 值真不一样时还得照常报差异：别为了「不敏感」把该看的也放过。
#[test]
fn json_real_value_changes_stay_different() {
    let cases: Vec<(&str, &[u8], &[u8])> = vec![
        ("值变了", br#"{"a":1}"#, br#"{"a":2}"#),
        ("类型变了", br#"{"a":"1"}"#, br#"{"a":1}"#),
        ("多一个键", br#"{"a":1}"#, br#"{"a":1,"b":2}"#),
        ("少一个键", br#"{"a":1,"b":2}"#, br#"{"a":1}"#),
        ("嵌套少一层", br#"{"a":{"b":1}}"#, br#"{"a":1}"#),
        ("数组顺序变了", b"[1,2]", b"[2,1]"),
        ("转义引号不同", br#"{"a":"x"}"#, br#"{"a":"y"}"#),
        ("字符串空格不同", br#"{"a":"x "}"#, br#"{"a":"x"}"#),
    ];
    for (name, left, right) in cases {
        let (_, different, left_only, right_only) = diff(left, right);
        assert!(
            different + left_only + right_only > 0,
            "{name}：真差异被当成相同了"
        );
    }
}

/// 写回用的区间仍按原文：归一的是显示/比较，`span` 必须指向文件里那段字节。
#[test]
fn json_spans_still_point_at_the_original_bytes() {
    let text = "{\n  \"a\": \"\\u4e2d\"\n}";
    let side = fc_core::structview::json_rows(text.as_bytes()).unwrap();
    let (start, end) = side.span(".a").expect("要能找到 .a 的区间");
    assert_eq!(&text[start..end], "\"\\u4e2d\"");
}
