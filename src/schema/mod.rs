mod types;

use std::collections::{BTreeMap, BTreeSet};

use mlua::{FromLua, Lua, Table, Value};

pub use types::{Scalar, Schema, SchemaError};

const MARKER_FIELD: &str = "__coxia_schema";
const OPT_MARKER: &str = "opt";
const LIST_MARKER: &str = "list";

fn scalar_names() -> [(&'static str, Scalar); 6] {
    [
        ("string", Scalar::String),
        ("number", Scalar::Number),
        ("integer", Scalar::Integer),
        ("boolean", Scalar::Boolean),
        ("function", Scalar::Function),
        ("table", Scalar::Table),
    ]
}

fn scalar_name(ty: Scalar) -> &'static str {
    scalar_names()
        .iter()
        .find(|(_, candidate)| *candidate == ty)
        .map(|(name, _)| *name)
        .unwrap_or("value")
}

fn join_key(path: &str, key: &str) -> String {
    if path.is_empty() {
        return key.to_string();
    }
    format!("{path}.{key}")
}

fn marker_of(table: &Table) -> Option<String> {
    table
        .metatable()?
        .get::<Option<String>>(MARKER_FIELD)
        .ok()
        .flatten()
}

fn key_label(key: &Value) -> String {
    match key {
        Value::String(text) => text.to_string_lossy(),
        other => format!("<{}>", other.type_name()),
    }
}

impl Scalar {
    fn matches(self, value: &Value) -> bool {
        match (self, value) {
            (Scalar::String, Value::String(_)) => true,
            (Scalar::Number, Value::Integer(_) | Value::Number(_)) => true,
            (Scalar::Integer, Value::Integer(_)) => true,
            (Scalar::Integer, Value::Number(number)) => number.fract() == 0.0,
            (Scalar::Boolean, Value::Boolean(_)) => true,
            (Scalar::Function, Value::Function(_)) => true,
            (Scalar::Table, Value::Table(_)) => true,
            _ => false,
        }
    }
}

impl Schema {
    pub fn from_lua(value: &Value) -> Result<Schema, SchemaError> {
        match value {
            Value::String(text) => Self::from_name(&text.to_string_lossy()),
            Value::Table(table) => Self::from_table(table),
            other => Err(SchemaError::BadSchema(format!(
                "a schema is a string or a table, found {}",
                other.type_name()
            ))),
        }
    }

    fn from_name(name: &str) -> Result<Schema, SchemaError> {
        let (base, optional) = match name.strip_suffix('?') {
            Some(base) => (base, true),
            None => (name, false),
        };
        scalar_names()
            .iter()
            .find(|(candidate, _)| *candidate == base)
            .map(|(_, ty)| Schema::Scalar { ty: *ty, optional })
            .ok_or_else(|| SchemaError::BadSchema(format!("unknown scalar type `{name}`")))
    }

    fn from_table(table: &Table) -> Result<Schema, SchemaError> {
        match marker_of(table).as_deref() {
            Some(OPT_MARKER) => Ok(Self::from_wrapped(table)?.into_optional()),
            Some(LIST_MARKER) => Ok(Schema::List {
                elem: Box::new(Self::from_wrapped(table)?),
                optional: false,
            }),
            _ => Self::from_record(table),
        }
    }

    fn from_wrapped(table: &Table) -> Result<Schema, SchemaError> {
        let inner = table
            .raw_get::<Value>(1)
            .map_err(|err| SchemaError::BadSchema(err.to_string()))?;
        Self::from_lua(&inner)
    }

    fn from_record(table: &Table) -> Result<Schema, SchemaError> {
        let mut fields = BTreeMap::new();
        for pair in table.pairs::<Value, Value>() {
            let (key, value) = pair.map_err(|err| SchemaError::BadSchema(err.to_string()))?;
            let Value::String(name) = key else {
                return Err(SchemaError::BadSchema(format!(
                    "record keys must be strings, found {}",
                    key.type_name()
                )));
            };
            fields.insert(name.to_string_lossy(), Self::from_lua(&value)?);
        }
        Ok(Schema::Record {
            fields,
            optional: false,
        })
    }

    fn into_optional(self) -> Schema {
        match self {
            Schema::Scalar { ty, .. } => Schema::Scalar { ty, optional: true },
            Schema::Record { fields, .. } => Schema::Record {
                fields,
                optional: true,
            },
            Schema::List { elem, .. } => Schema::List {
                elem,
                optional: true,
            },
        }
    }

    fn is_optional(&self) -> bool {
        match self {
            Schema::Scalar { optional, .. }
            | Schema::Record { optional, .. }
            | Schema::List { optional, .. } => *optional,
        }
    }

    pub fn check(&self, value: &Value, path: &str) -> Result<(), SchemaError> {
        if value.is_nil() {
            return self.check_nil(path);
        }
        match self {
            Schema::Scalar { ty, .. } => check_scalar(*ty, value, path),
            Schema::Record { fields, .. } => check_record(fields, value, path),
            Schema::List { elem, .. } => check_list(elem, value, path),
        }
    }

    fn check_nil(&self, path: &str) -> Result<(), SchemaError> {
        if self.is_optional() {
            return Ok(());
        }
        Err(wrong_type(path, &self.expected(), "nil"))
    }

    fn expected(&self) -> String {
        match self {
            Schema::Scalar { ty, .. } => scalar_name(*ty).to_string(),
            Schema::Record { .. } => "table".to_string(),
            Schema::List { .. } => "list".to_string(),
        }
    }
}

fn wrong_type(path: &str, expected: &str, found: &str) -> SchemaError {
    SchemaError::WrongType {
        path: path.to_string(),
        expected: expected.to_string(),
        found: found.to_string(),
    }
}

fn check_scalar(ty: Scalar, value: &Value, path: &str) -> Result<(), SchemaError> {
    if ty.matches(value) {
        return Ok(());
    }
    Err(wrong_type(path, scalar_name(ty), value.type_name()))
}

fn check_record(
    fields: &BTreeMap<String, Schema>,
    value: &Value,
    path: &str,
) -> Result<(), SchemaError> {
    let Value::Table(table) = value else {
        return Err(wrong_type(path, "table", value.type_name()));
    };
    let entries = read_entries(table)?;
    for (key, _) in &entries {
        if fields.contains_key(key) {
            continue;
        }
        return Err(SchemaError::UnknownKey {
            path: path.to_string(),
            key: key.clone(),
            accepted: fields.keys().cloned().collect(),
        });
    }
    for (name, schema) in fields {
        let child = entries
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .unwrap_or(Value::Nil);
        let child_path = join_key(path, name);
        if child.is_nil() && !schema.is_optional() {
            return Err(SchemaError::Missing {
                path: path.to_string(),
                key: name.clone(),
            });
        }
        schema.check(&child, &child_path)?;
    }
    Ok(())
}

fn read_entries(table: &Table) -> Result<Vec<(String, Value)>, SchemaError> {
    let mut entries = Vec::new();
    for pair in table.pairs::<Value, Value>() {
        let (key, value) = pair.map_err(|err| SchemaError::BadSchema(err.to_string()))?;
        entries.push((key_label(&key), value));
    }
    Ok(entries)
}

fn check_list(elem: &Schema, value: &Value, path: &str) -> Result<(), SchemaError> {
    let Value::Table(table) = value else {
        return Err(wrong_type(path, "list", value.type_name()));
    };
    let entries = read_entries(table)?.len();
    if entries != table.raw_len() {
        return Err(wrong_type(path, "list", "table"));
    }
    for (index, item) in table.sequence_values::<Value>().enumerate() {
        let item = item.map_err(|err| SchemaError::BadSchema(err.to_string()))?;
        elem.check(&item, &format!("{path}[{}]", index + 1))?;
    }
    Ok(())
}

pub trait FieldType: FromLua {
    const NAME: &'static str;
}

macro_rules! field_types {
    ($($ty:ty => $name:literal),* $(,)?) => {
        $(impl FieldType for $ty {
            const NAME: &'static str = $name;
        })*
    };
}

field_types! {
    String => "string",
    i64 => "integer",
    f64 => "number",
    bool => "boolean",
    Table => "table",
    mlua::Function => "function",
}

pub struct Fields {
    table: Table,
    path: String,
    read: BTreeSet<String>,
}

impl Fields {
    pub fn new(table: Table, path: impl Into<String>) -> Fields {
        Fields {
            table,
            path: path.into(),
            read: BTreeSet::new(),
        }
    }

    pub fn req<T: FieldType>(&mut self, key: &str) -> Result<T, SchemaError> {
        let value = self.take(key)?;
        if value.is_nil() {
            return Err(SchemaError::Missing {
                path: self.path.clone(),
                key: key.to_string(),
            });
        }
        self.convert(key, value.type_name())
    }

    pub fn opt<T: FieldType>(&mut self, key: &str) -> Result<Option<T>, SchemaError> {
        let value = self.take(key)?;
        if value.is_nil() {
            return Ok(None);
        }
        self.convert(key, value.type_name()).map(Some)
    }

    pub fn finish(self) -> Result<(), SchemaError> {
        for (key, _) in read_entries(&self.table)? {
            if self.read.contains(&key) {
                continue;
            }
            return Err(SchemaError::UnknownKey {
                path: self.path,
                key,
                accepted: self.read.into_iter().collect(),
            });
        }
        Ok(())
    }

    fn take(&mut self, key: &str) -> Result<Value, SchemaError> {
        self.read.insert(key.to_string());
        self.table
            .get::<Value>(key)
            .map_err(|err| SchemaError::BadSchema(err.to_string()))
    }

    fn convert<T: FieldType>(&self, key: &str, found: &str) -> Result<T, SchemaError> {
        self.table
            .get::<T>(key)
            .map_err(|_| wrong_type(&join_key(&self.path, key), T::NAME, found))
    }
}

fn marker_metatable(lua: &Lua, marker: &str) -> mlua::Result<Table> {
    let metatable = lua.create_table()?;
    metatable.set(MARKER_FIELD, marker)?;
    Ok(metatable)
}

fn wrapper(lua: &Lua, metatable: Table) -> mlua::Result<mlua::Function> {
    lua.create_function(move |lua, inner: Value| {
        let table = lua.create_table()?;
        table.raw_set(1, inner)?;
        table.set_metatable(Some(metatable.clone()))?;
        Ok(table)
    })
}

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let schema = lua.create_table()?;
    schema.set("opt", wrapper(lua, marker_metatable(lua, OPT_MARKER)?)?)?;
    schema.set("list", wrapper(lua, marker_metatable(lua, LIST_MARKER)?)?)?;
    Ok(schema)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(lua: &Lua, code: &str) -> Value {
        lua.load(code).eval().unwrap()
    }

    fn schema(lua: &Lua, code: &str) -> Schema {
        Schema::from_lua(&eval(lua, code)).unwrap()
    }

    #[test]
    fn record_rejects_unknown_key_and_lists_accepted() {
        let lua = Lua::new();
        let record = schema(&lua, r#"{ name = "string", port = "integer?" }"#);
        let err = record
            .check(&eval(&lua, r#"{ nmae = "x" }"#), "env \"a\"")
            .unwrap_err();
        assert_eq!(
            err,
            SchemaError::UnknownKey {
                path: "env \"a\"".into(),
                key: "nmae".into(),
                accepted: vec!["name".into(), "port".into()],
            }
        );
        assert_eq!(
            err.to_string(),
            "env \"a\": unknown key `nmae`, accepted: name, port"
        );
    }

    #[test]
    fn record_reports_missing_required_key() {
        let lua = Lua::new();
        let record = schema(&lua, r#"{ name = "string" }"#);
        let err = record.check(&eval(&lua, "{}"), "env").unwrap_err();
        assert_eq!(
            err,
            SchemaError::Missing {
                path: "env".into(),
                key: "name".into()
            }
        );
    }

    #[test]
    fn optional_scalar_accepts_nil() {
        let lua = Lua::new();
        let optional = schema(&lua, r#""string?""#);
        assert!(optional.check(&Value::Nil, "x").is_ok());
        let required = schema(&lua, r#""string""#);
        assert!(required.check(&Value::Nil, "x").is_err());
    }

    #[test]
    fn integer_rejects_fraction() {
        let lua = Lua::new();
        let integer = schema(&lua, r#""integer""#);
        assert!(integer.check(&eval(&lua, "3"), "port").is_ok());
        assert_eq!(
            integer.check(&eval(&lua, "1.5"), "port").unwrap_err(),
            SchemaError::WrongType {
                path: "port".into(),
                expected: "integer".into(),
                found: "number".into(),
            }
        );
    }

    #[test]
    fn list_checks_each_element_with_index_in_path() {
        let lua = Lua::new();
        let schema_table = install(&lua).unwrap();
        lua.globals().set("schema", schema_table).unwrap();
        let list = schema(&lua, r#"schema.list("string")"#);
        let err = list
            .check(&eval(&lua, r#"{ "a", 2 }"#), "users")
            .unwrap_err();
        assert_eq!(
            err,
            SchemaError::WrongType {
                path: "users[2]".into(),
                expected: "string".into(),
                found: "integer".into(),
            }
        );
    }

    #[test]
    fn list_rejects_map_holes_and_extra_keys() {
        let lua = Lua::new();
        lua.globals().set("schema", install(&lua).unwrap()).unwrap();
        let list = schema(&lua, r#"schema.list("string")"#);
        for code in [
            r#"{ id = "x" }"#,
            r#"{ "a", nil, "c" }"#,
            r#"{ "a", extra = "b" }"#,
        ] {
            assert_eq!(
                list.check(&eval(&lua, code), "xs").unwrap_err(),
                SchemaError::WrongType {
                    path: "xs".into(),
                    expected: "list".into(),
                    found: "table".into()
                },
                "{code}"
            );
        }
        assert!(list.check(&eval(&lua, "{}"), "xs").is_ok());
    }

    #[test]
    fn fields_wrong_type_names_the_lua_type() {
        let lua = Lua::new();
        let Value::Table(table) = eval(&lua, "{ port = \"x\" }") else {
            panic!("not a table");
        };
        let mut fields = Fields::new(table, "env");
        let err = fields.req::<i64>("port").unwrap_err();
        assert_eq!(err.to_string(), "env.port: expected integer, found string");
    }

    #[test]
    fn nested_record_path_uses_dots() {
        let lua = Lua::new();
        lua.globals().set("schema", install(&lua).unwrap()).unwrap();
        let record = schema(&lua, r#"{ clients = schema.list({ id = "string" }) }"#);
        let err = record
            .check(
                &eval(&lua, r#"{ clients = { { id = "a" }, { id = 5 } } }"#),
                "keycloak",
            )
            .unwrap_err();
        assert_eq!(
            err,
            SchemaError::WrongType {
                path: "keycloak.clients[2].id".into(),
                expected: "string".into(),
                found: "integer".into(),
            }
        );
        let err = record
            .check(&eval(&lua, r#"{ clients = { { id = 1 } } }"#), "keycloak")
            .unwrap_err();
        assert!(err.to_string().starts_with("keycloak.clients[1].id"));
    }

    #[test]
    fn schema_opt_and_list_are_recognized() {
        let lua = Lua::new();
        lua.globals().set("schema", install(&lua).unwrap()).unwrap();
        assert_eq!(
            schema(&lua, r#"schema.opt("string")"#),
            Schema::Scalar {
                ty: Scalar::String,
                optional: true
            }
        );
        assert_eq!(
            schema(&lua, r#"schema.list("integer")"#),
            Schema::List {
                elem: Box::new(Schema::Scalar {
                    ty: Scalar::Integer,
                    optional: false
                }),
                optional: false
            }
        );
        let optional_record = schema(&lua, r#"schema.opt({ a = "string" })"#);
        assert!(optional_record.check(&Value::Nil, "x").is_ok());
    }

    #[test]
    fn unknown_scalar_name_is_a_bad_schema() {
        let lua = Lua::new();
        let err = Schema::from_lua(&eval(&lua, r#""strng""#)).unwrap_err();
        assert!(matches!(err, SchemaError::BadSchema(_)));
    }

    #[test]
    fn fields_read_required_and_optional_values() {
        let lua = Lua::new();
        let Value::Table(table) = eval(&lua, r#"{ name = "x", port = 5 }"#) else {
            panic!("not a table");
        };
        let mut fields = Fields::new(table, "env");
        assert_eq!(fields.req::<String>("name").unwrap(), "x");
        assert_eq!(fields.opt::<i64>("port").unwrap(), Some(5));
        assert_eq!(fields.opt::<String>("host").unwrap(), None);
        assert!(fields.finish().is_ok());
    }

    #[test]
    fn fields_req_reports_missing_key() {
        let lua = Lua::new();
        let Value::Table(table) = eval(&lua, "{}") else {
            panic!("not a table");
        };
        let mut fields = Fields::new(table, "env");
        assert_eq!(
            fields.req::<String>("name").unwrap_err(),
            SchemaError::Missing {
                path: "env".into(),
                key: "name".into()
            }
        );
    }

    #[test]
    fn fields_finish_reports_unread_keys() {
        let lua = Lua::new();
        let Value::Table(table) = eval(&lua, r#"{ name = "x", extra = 1 }"#) else {
            panic!("not a table");
        };
        let mut fields = Fields::new(table, "env");
        fields.req::<String>("name").unwrap();
        assert_eq!(
            fields.finish().unwrap_err(),
            SchemaError::UnknownKey {
                path: "env".into(),
                key: "extra".into(),
                accepted: vec!["name".into()],
            }
        );
    }
}
