//! Compare JSON structures without reporting changes to scalar values.
//!
//! ```
//! use octolab_jsd::{DifferenceKind, structural_diff};
//! use serde_json::json;
//!
//! let changes = structural_diff(&json!({"items": [1, 2]}), &json!({"items": [3, "4"]}));
//! assert_eq!(changes.len(), 1);
//! assert_eq!(changes[0].pointer, "/items/1");
//! assert_eq!(changes[0].kind, DifferenceKind::TypeChanged);
//! ```

use std::{collections::BTreeSet, fmt};

use serde_json::Value;

/// The six JSON types. Integers and floating-point values are both numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonType {
    Null,
    Boolean,
    Number,
    String,
    Array,
    Object,
}

impl JsonType {
    pub fn of(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(_) => Self::Boolean,
            Value::Number(_) => Self::Number,
            Value::String(_) => Self::String,
            Value::Array(_) => Self::Array,
            Value::Object(_) => Self::Object,
        }
    }
}

impl fmt::Display for JsonType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Null => "null",
            Self::Boolean => "boolean",
            Self::Number => "number",
            Self::String => "string",
            Self::Array => "array",
            Self::Object => "object",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DifferenceKind {
    Added,
    Removed,
    TypeChanged,
}

impl fmt::Display for DifferenceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::TypeChanged => "type changed",
        })
    }
}

/// A missing side is `None`, distinct from an explicit JSON `null`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Difference {
    /// RFC 6901 JSON Pointer. The empty string identifies the root, `/` the empty key.
    pub pointer: String,
    pub kind: DifferenceKind,
    pub left_type: Option<JsonType>,
    pub right_type: Option<JsonType>,
}

impl Difference {
    pub fn path(&self) -> &str {
        &self.pointer
    }
}

/// Walk object keys in lexical order and arrays by index. Each added, removed
/// or retyped subtree produces a single record, not one per descendant.
pub fn structural_diff(left: &Value, right: &Value) -> Vec<Difference> {
    let mut changes = Vec::new();
    compare(Some(left), Some(right), &mut String::new(), &mut changes);
    changes
}

fn compare(
    left: Option<&Value>,
    right: Option<&Value>,
    path: &mut String,
    out: &mut Vec<Difference>,
) {
    let left_type = left.map(JsonType::of);
    let right_type = right.map(JsonType::of);
    match (left, right) {
        (Some(Value::Object(a)), Some(Value::Object(b))) => {
            let keys: BTreeSet<_> = a.keys().chain(b.keys()).collect();
            for key in keys {
                let len = path.len();
                path.push('/');
                path.push_str(&key.replace('~', "~0").replace('/', "~1"));
                compare(a.get(key), b.get(key), path, out);
                path.truncate(len);
            }
        }
        (Some(Value::Array(a)), Some(Value::Array(b))) => {
            for index in 0..a.len().max(b.len()) {
                let len = path.len();
                path.push('/');
                path.push_str(&index.to_string());
                compare(a.get(index), b.get(index), path, out);
                path.truncate(len);
            }
        }
        _ if left_type != right_type => out.push(Difference {
            pointer: path.clone(),
            kind: change_kind(left_type, right_type),
            left_type,
            right_type,
        }),
        _ => {}
    }
}

fn change_kind(left: Option<JsonType>, right: Option<JsonType>) -> DifferenceKind {
    match (left, right) {
        (None, _) => DifferenceKind::Added,
        (_, None) => DifferenceKind::Removed,
        _ => DifferenceKind::TypeChanged,
    }
}

#[cfg(test)]
mod tests {
    use super::{DifferenceKind, structural_diff};
    use serde_json::json;

    #[test]
    fn reports_missing_keys_and_type_changes_but_ignores_values() {
        let left = json!({"removed": true, "same": "before", "count": 3});
        let right = json!({"added": null, "same": "after", "count": "three"});
        let differences = structural_diff(&left, &right);

        assert_eq!(differences.len(), 3);
        assert_eq!(differences[0].pointer, "/added");
        assert_eq!(differences[0].kind, DifferenceKind::Added);
        assert_eq!(differences[1].pointer, "/count");
        assert_eq!(differences[1].kind, DifferenceKind::TypeChanged);
        assert_eq!(differences[2].pointer, "/removed");
        assert_eq!(differences[2].kind, DifferenceKind::Removed);
    }

    #[test]
    fn escapes_pointer_segments_and_reports_array_shape() {
        let left = json!({"a/b~c": [1]});
        let right = json!({"a/b~c": [1, {}]});
        let differences = structural_diff(&left, &right);
        assert_eq!(differences[0].pointer, "/a~1b~0c/1");
        assert_eq!(differences[0].kind, DifferenceKind::Added);
        assert_eq!(structural_diff(&json!(null), &left)[0].path(), "");
        assert_eq!(
            structural_diff(&json!({}), &json!({"":null}))[0].path(),
            "/"
        );
    }

    #[test]
    fn scalar_value_changes_have_the_same_shape() {
        assert!(structural_diff(&json!({"ok": true}), &json!({"ok": false})).is_empty());
    }
}
