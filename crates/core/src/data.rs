//! Settings, Data: export everything, and delete one module's data (handover 18.3 rule 1). Both go by
//! the table rule (18.3 rule 2: a module's tables are `<id>_*`), so a new module needs nothing here.
//! Full-text indexes (virtual tables and their shadow tables) are left out: they are rebuilt from rows.

use std::io::Write;
use std::path::Path;

use rusqlite::types::ValueRef;
use serde_json::{Map, Value};

use crate::{Error, Result, Store};

/// Settings whose keys start with this hold tokens; they never leave the database.
const SECRET_PREFIX: &str = "secret_";

/// The tables `<prefix>_*`, without full-text indexes, in name order.
pub fn tables(store: &Store, prefix: &str) -> Result<Vec<String>> {
    let mut stmt = store.connection().prepare_cached(
        "SELECT name, sql LIKE 'CREATE VIRTUAL%' FROM sqlite_master
         WHERE type = 'table' AND substr(name, 1, length(?1) + 1) = ?1 || '_' ORDER BY name",
    )?;
    let all: Vec<(String, bool)> =
        stmt.query_map([prefix], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let virtual_names: Vec<&str> = all.iter().filter(|(_, v)| *v).map(|(n, _)| n.as_str()).collect();
    Ok(all
        .iter()
        .filter(|(name, _)| !virtual_names.iter().any(|v| name == v || name.starts_with(&format!("{v}_"))))
        .map(|(name, _)| name.clone())
        .collect())
}

/// No rows in any table but the migration bookkeeping: a database that was just created (first run).
pub fn is_empty(store: &Store) -> Result<bool> {
    let mut stmt = store.connection().prepare_cached(
        "SELECT name, sql LIKE 'CREATE VIRTUAL%' FROM sqlite_master
         WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name <> 'schema_versions'",
    )?;
    let all: Vec<(String, bool)> =
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let virtual_names: Vec<&str> = all.iter().filter(|(_, v)| *v).map(|(n, _)| n.as_str()).collect();
    for (t, _) in all.iter().filter(|(n, _)| !virtual_names.iter().any(|v| n == v || n.starts_with(&format!("{v}_")))) {
        if store.connection().query_row(&format!("SELECT EXISTS (SELECT 1 FROM \"{t}\")"), [], |r| r.get::<_, bool>(0))? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Rows in all of the module's tables.
pub fn count(store: &Store, prefix: &str) -> Result<i64> {
    let mut n = 0;
    for t in tables(store, prefix)? {
        n += store.connection().query_row(&format!("SELECT COUNT(*) FROM \"{t}\""), [], |r| r.get::<_, i64>(0))?;
    }
    Ok(n)
}

fn json(v: ValueRef) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => i.into(),
        ValueRef::Real(f) => f.into(),
        ValueRef::Text(t) => String::from_utf8_lossy(t).into(),
        ValueRef::Blob(b) => b.iter().map(|x| format!("{x:02x}")).collect::<String>().into(),
    }
}

/// `{"table": [{"column": value, ...}, ...], ...}`; blobs as hex.
pub fn to_json(store: &Store, prefix: &str) -> Result<Value> {
    let mut out = Map::new();
    for t in tables(store, prefix)? {
        let mut stmt = store.connection().prepare(&format!("SELECT * FROM \"{t}\""))?;
        let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        let rows = stmt.query_map([], |r| {
            let mut row = Map::new();
            for (i, name) in names.iter().enumerate() {
                row.insert(name.clone(), json(r.get_ref(i)?));
            }
            Ok(Value::Object(row))
        })?;
        out.insert(t, Value::Array(rows.collect::<rusqlite::Result<_>>()?));
    }
    Ok(Value::Object(out))
}

/// Every setting except secrets.
fn settings(store: &Store) -> Result<Value> {
    let mut stmt = store.connection().prepare("SELECT key, value FROM settings WHERE substr(key, 1, length(?1)) <> ?1 ORDER BY key")?;
    let rows = stmt.query_map([SECRET_PREFIX], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut out = Map::new();
    for row in rows {
        let (k, v) = row?;
        out.insert(k, v.into());
    }
    Ok(Value::Object(out))
}

/// A zip with `<name>.json` per `(name, table prefix)` and `settings.json` (without secrets).
pub fn export_zip(store: &Store, parts: &[(&str, &str)], path: &Path) -> Result<()> {
    let file = |e: &dyn std::fmt::Display| Error::File(format!("{}: {e}", path.display()));
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).map_err(|e| file(&e))?);
    let options = zip::write::SimpleFileOptions::default();
    let mut add = |name: String, value: Value| -> Result<()> {
        zip.start_file(name, options).map_err(|e| file(&e))?;
        let text = serde_json::to_vec_pretty(&value).map_err(|e| file(&e))?;
        zip.write_all(&text).map_err(|e| file(&e))
    };
    for (name, prefix) in parts {
        add(format!("{name}.json"), to_json(store, prefix)?)?;
    }
    add("settings.json".into(), settings(store)?)?;
    zip.finish().map_err(|e| file(&e))?;
    Ok(())
}

/// Deletes every row of the module's tables in one transaction; returns how many.
pub fn delete(store: &Store, prefix: &str) -> Result<i64> {
    let n = count(store, prefix)?;
    let tx = store.connection().unchecked_transaction()?;
    // Child rows may be deleted after their parents within the transaction.
    tx.pragma_update(None, "defer_foreign_keys", true)?;
    for t in tables(store, prefix)? {
        tx.execute(&format!("DELETE FROM \"{t}\""), [])?;
    }
    tx.commit()?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let store = Store::open_in_memory().unwrap();
        store
            .connection()
            .execute_batch(
                "CREATE TABLE demo_parent (id INTEGER PRIMARY KEY, name TEXT, data BLOB);
                 CREATE TABLE demo_child (id INTEGER PRIMARY KEY, parent INTEGER NOT NULL REFERENCES demo_parent(id), at REAL);
                 CREATE VIRTUAL TABLE demo_fts USING fts5 (name);
                 CREATE TABLE demonstration_x (id INTEGER PRIMARY KEY);
                 INSERT INTO demo_parent VALUES (1, 'a', x'0aff'), (2, NULL, NULL);
                 INSERT INTO demo_child VALUES (1, 1, 1.5);
                 INSERT INTO demo_fts VALUES ('a');
                 INSERT INTO demonstration_x VALUES (7);",
            )
            .unwrap();
        store
    }

    #[test]
    fn tables_follow_the_prefix_and_skip_full_text_indexes() {
        let store = store();
        assert_eq!(tables(&store, "demo").unwrap(), ["demo_child", "demo_parent"]);
        assert_eq!(count(&store, "demo").unwrap(), 3);
    }

    #[test]
    fn json_has_every_row_and_type() {
        let v = to_json(&store(), "demo").unwrap();
        assert_eq!(v["demo_parent"][0], serde_json::json!({"id": 1, "name": "a", "data": "0aff"}));
        assert_eq!(v["demo_parent"][1]["name"], Value::Null);
        assert_eq!(v["demo_child"][0]["at"], 1.5);
    }

    #[test]
    fn a_new_database_is_empty() {
        let store = Store::open_in_memory().unwrap();
        assert!(is_empty(&store).unwrap());
        store.set_setting("theme", "warm-dark").unwrap();
        assert!(!is_empty(&store).unwrap());
        assert!(!is_empty(&self::tests::store()).unwrap());
    }

    #[test]
    fn delete_clears_only_that_module() {
        let store = store();
        assert_eq!(delete(&store, "demo").unwrap(), 3);
        assert_eq!(count(&store, "demo").unwrap(), 0);
        assert_eq!(count(&store, "demonstration").unwrap(), 1);
    }

    #[test]
    fn export_leaves_secrets_out() {
        let store = store();
        store.set_setting("theme", "warm-dark").unwrap();
        store.set_setting("secret_twitch", "token").unwrap();
        let dir = std::env::temp_dir().join(format!("mf-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("export.zip");
        export_zip(&store, &[("demo", "demo")], &path).unwrap();
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&path).unwrap()).unwrap();
        let mut text = String::new();
        std::io::Read::read_to_string(&mut zip.by_name("settings.json").unwrap(), &mut text).unwrap();
        assert!(text.contains("warm-dark") && !text.contains("secret_"));
        assert!(zip.by_name("demo.json").is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
