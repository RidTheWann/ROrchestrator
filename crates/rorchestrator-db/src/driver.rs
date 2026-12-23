//! The one process-wide connection and typed-as-JS access to it
//! (`driver.js`, `adapters/`, `helpers/`).

use crate::{data_dir, migrate, schema};
use jsval::{Js, JsMut, Value, json, num};
use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, ToSql, Transaction, TransactionBehavior};
use std::path::Path;
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum Error {
    /// `PROVIDER_NAME_CONFLICT`: the connection that would have been replaced.
    NameConflict { message: String, id: String, name: String },
    Other(String),
}

pub type Result<T> = std::result::Result<T, Error>;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NameConflict { message, .. } | Error::Other(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for Error {}
impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Other(e.to_string())
    }
}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Other(e.to_string())
    }
}

/// `new Error(message)`
pub(crate) fn err<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Other(message.into()))
}

/// Statement parameters from anything `json!` accepts.
macro_rules! p {
    ($($x:expr),* $(,)?) => { &[$(jsval::json!($x)),*] as &[jsval::Value] };
}
pub(crate) use p;

/// Binds a value the way better-sqlite3 does: every number is a double (the
/// column affinity turns it back into an integer), booleans and objects are
/// refused. NUL characters are dropped because SQLite text ends at the first.
struct Param<'a>(&'a Value);

impl ToSql for Param<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(match self.0 {
            Value::Null => ToSqlOutput::from(rusqlite::types::Null),
            Value::Number(n) => ToSqlOutput::from(n.as_f64().unwrap_or_default()),
            Value::String(s) if s.contains('\0') => ToSqlOutput::from(s.replace('\0', "")),
            Value::String(s) => ToSqlOutput::from(s.as_str()),
            _ => {
                return Err(rusqlite::Error::ToSqlConversionFailure(
                    "SQLite3 can only bind numbers, strings, bigints, buffers, and null".into(),
                ));
            }
        })
    }
}

pub(crate) struct Db(Connection);

impl Db {
    fn open(file: &Path) -> Result<Self> {
        let conn = Connection::open(file)?;
        conn.set_prepared_statement_cache_capacity(128);
        // Switching a new file to WAL ignores the busy timeout, so it fails
        // when another process opens the file at the same moment.
        let give_up = Instant::now() + Duration::from_secs(5);
        while let Err(e) = conn.execute_batch(schema::PRAGMA_SQL) {
            if e.sqlite_error_code() != Some(rusqlite::ErrorCode::DatabaseBusy) || Instant::now() > give_up {
                return Err(e.into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(Self(conn))
    }

    pub fn exec(&self, sql: &str) -> Result<()> {
        Ok(self.0.execute_batch(sql)?)
    }

    /// Runs a statement and returns how many rows it changed.
    pub fn run(&self, sql: &str, params: &[Value]) -> Result<usize> {
        let mut st = self.0.prepare_cached(sql)?;
        Ok(st.execute(rusqlite::params_from_iter(params.iter().map(Param)))?)
    }

    /// Every row as an object keyed by column name.
    pub fn all(&self, sql: &str, params: &[Value]) -> Result<Vec<Value>> {
        let mut st = self.0.prepare_cached(sql)?;
        let mut rows = st.query(rusqlite::params_from_iter(params.iter().map(Param)))?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let mut o = json!({});
            // Read the columns per row: another process may have added one.
            for (i, name) in row.as_ref().column_names().into_iter().enumerate() {
                o.set(name, match row.get_ref(i)? {
                    ValueRef::Null | ValueRef::Blob(_) => Value::Null,
                    ValueRef::Integer(n) => Value::from(n),
                    ValueRef::Real(f) => num(f),
                    ValueRef::Text(t) => Value::from(String::from_utf8_lossy(t)),
                });
            }
            out.push(o);
        }
        Ok(out)
    }

    /// The first row, if any.
    pub fn get(&self, sql: &str, params: &[Value]) -> Result<Option<Value>> {
        Ok(self.all(sql, params)?.into_iter().next())
    }

    /// Runs `f` in a transaction that holds the write lock from the start, so a
    /// read-modify-write cannot lose an update made by the Node process.
    pub fn tx<T>(&self, f: impl FnOnce(&Db) -> Result<T>) -> Result<T> {
        let t = Transaction::new_unchecked(&self.0, TransactionBehavior::Immediate)?;
        let out = f(self)?;
        t.commit()?;
        Ok(out)
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let row = self.get("SELECT value FROM _meta WHERE key = ?", p![key])?;
        Ok(row.map(|r| jsval::js_string(r.at("value"))))
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.run(
            "INSERT INTO _meta(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            p![key, value],
        )?;
        Ok(())
    }

    /// Value of one `kv` row; `Some(null)` when it is not valid JSON.
    pub fn kv_get(&self, scope: &str, key: &str) -> Result<Option<Value>> {
        let row = self.get("SELECT value FROM kv WHERE scope = ? AND key = ?", p![scope, key])?;
        Ok(row.map(|r| parse_json(r.at("value"), Value::Null)))
    }

    /// All `kv` rows of a scope as one object.
    pub fn kv_all(&self, scope: &str) -> Result<Value> {
        let mut out = json!({});
        for r in self.all("SELECT key, value FROM kv WHERE scope = ?", p![scope])? {
            out.set(r.at("key").text(), parse_json(r.at("value"), Value::Null));
        }
        Ok(out)
    }

    pub fn kv_set(&self, scope: &str, key: &str, value: &Value) -> Result<()> {
        self.run(
            "INSERT INTO kv(scope, key, value) VALUES(?, ?, ?) ON CONFLICT(scope, key) DO UPDATE SET value = excluded.value",
            p![scope, key, jsval::stringify(value)],
        )?;
        Ok(())
    }

    pub fn kv_del(&self, scope: &str, key: &str) -> Result<usize> {
        self.run("DELETE FROM kv WHERE scope = ? AND key = ?", p![scope, key])
    }

    fn checkpoint(&self) {
        // Busy is normal here: the other process may be reading.
        let _ = self.exec("PRAGMA wal_checkpoint(TRUNCATE)");
    }
}

/// `parseJson(str, fallback)`: non-strings pass through.
pub(crate) fn parse_json(v: &Value, fallback: Value) -> Value {
    match v {
        Value::Null => fallback,
        Value::String(s) => jsval::parse(s).unwrap_or(fallback),
        _ => v.clone(),
    }
}

static DB: Mutex<Option<Db>> = Mutex::new(None);

/// Opens (creating or upgrading) `<data_dir>/db/data.sqlite` for the process.
/// Calling it again switches to the new directory.
pub fn init(dir: &Path) -> Result<()> {
    let db_dir = dir.join("db");
    std::fs::create_dir_all(db_dir.join("backups"))?;
    let db = Db::open(&db_dir.join("data.sqlite"))?;
    migrate::run(&db, dir)?;
    data_dir::set(dir);
    *DB.lock().unwrap_or_else(|e| e.into_inner()) = Some(db);
    static HOUSEKEEPING: Once = Once::new();
    HOUSEKEEPING.call_once(|| {
        std::thread::spawn(housekeeping);
    });
    Ok(())
}

/// Keeps the WAL small and drops expired thinking entries.
fn housekeeping() {
    for minute in 1u64.. {
        std::thread::sleep(Duration::from_secs(60));
        let _ = with(|db| {
            db.checkpoint();
            Ok(())
        });
        if minute.is_multiple_of(60) {
            crate::thinking::prune_expired();
        }
    }
}

/// Writes out buffered rows, truncates the WAL and closes the database.
pub fn close() {
    crate::request_details::flush();
    if let Some(db) = DB.lock().unwrap_or_else(|e| e.into_inner()).take() {
        db.checkpoint();
    }
}

/// Runs `f` on the connection. Not re-entrant: `f` must not call a public
/// function of this crate that opens the database again.
pub(crate) fn with<T>(f: impl FnOnce(&Db) -> Result<T>) -> Result<T> {
    match DB.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        Some(db) => f(db),
        None => err("[DB] not initialized"),
    }
}

/// [`with`] in a transaction.
pub(crate) fn write<T>(f: impl FnOnce(&Db) -> Result<T>) -> Result<T> {
    with(|db| db.tx(f))
}
