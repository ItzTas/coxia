use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scalar {
    String,
    Number,
    Integer,
    Boolean,
    Function,
    Table,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Schema {
    Scalar {
        ty: Scalar,
        optional: bool,
    },
    Record {
        fields: BTreeMap<String, Schema>,
        optional: bool,
    },
    List {
        elem: Box<Schema>,
        optional: bool,
    },
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SchemaError {
    #[error("{path}: unknown key `{key}`, accepted: {}", .accepted.join(", "))]
    UnknownKey {
        path: String,
        key: String,
        accepted: Vec<String>,
    },
    #[error("{path}: missing key `{key}`")]
    Missing { path: String, key: String },
    #[error("{path}: expected {expected}, found {found}")]
    WrongType {
        path: String,
        expected: String,
        found: String,
    },
    #[error("invalid schema: {0}")]
    BadSchema(String),
}
