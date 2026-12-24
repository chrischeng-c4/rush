//! What JavaScript does with text and numbers, where Rust differs.

use crate::ipc::Json;

/// `JSON.stringify(value, null, 2)`.
pub(super) fn pretty(_value: &Json) -> String {
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_that_of_javascript() {
        let value = Json::Object(vec![
            ("a".into(), Json::Array(vec![])),
            ("b".into(), Json::Object(vec![])),
            (
                "c".into(),
                Json::Array(vec![
                    Json::Int(1),
                    Json::Float(2.0),
                    Json::Float(0.1),
                    Json::Float(1e21),
                    Json::Float(1.5e-7),
                    Json::Float(-0.0),
                    Json::Float(f64::NAN),
                    Json::Bool(true),
                    Json::Null,
                ]),
            ),
            (
                "d\"".into(),
                Json::Str("\u{8}\t\n\u{b}\u{c}\r\u{1f}\u{7f}\u{2028}/\\é".into()),
            ),
        ]);
        let want =
            "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    1,\n    2,\n    0.1,\n    1e+21,\n    \
                    1.5e-7,\n    0,\n    null,\n    true,\n    null\n  ],\n  \"d\\\"\": \
                    \"\\b\\t\\n\\u000b\\f\\r\\u001f\u{7f}\u{2028}/\\\\é\"\n}";
        assert_eq!(pretty(&value), want);
    }
}
