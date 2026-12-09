//! SQLite implementation of `Store`: connection setup, migrations, and dispatch.
//!
//! The SQL itself lives in the sibling files (one per topic) as functions that
//! take a connection, so several of them can share one DB transaction.
//! Must NOT hold business rules.

mod accounts;
mod labels;
mod recurring;
mod transactions;
mod transfers;

use chrono::NaiveDate;
use fca_core::{
    Account, Balance, Filter, NewRecurring, NewTransaction, NewTransfer, Recurring, Transaction,
    TransactionPatch,
};
use rusqlite::Connection;

use crate::{InsertSummary, LabelCount, Store, StoreError};

/// Schema migrations, applied in order. The schema version stored in
/// `PRAGMA user_version` is the number of entries already applied.
/// Only ever append to this list; never edit or reorder an entry.
const MIGRATIONS: &[&str] = &[
    include_str!("../../migrations/sqlite/0001_init.sql"),
    include_str!("../../migrations/sqlite/0002_accounts_transfers.sql"),
    include_str!("../../migrations/sqlite/0003_recurring_transfers.sql"),
];

pub struct SqliteStore {
    conn: Connection,
}

impl SqliteStore {
    /// Open (creating if needed) a database and apply pending migrations.
    ///
    /// `target` is a file path, or a `sqlite:` URL such as `sqlite::memory:`.
    pub fn connect(target: &str) -> Result<Self, StoreError> {
        let conn = Connection::open(path_of(target))?;
        conn.pragma_update(None, "foreign_keys", true)?;
        migrate(&conn)?;
        Ok(SqliteStore { conn })
    }

    /// Run `f` inside one DB transaction; it is rolled back if `f` fails.
    fn atomically<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        // `unchecked` only means rusqlite cannot prove at compile time that no
        // other transaction is open; the store never nests them.
        let db = self.conn.unchecked_transaction()?;
        let value = f(&db)?;
        db.commit()?;
        Ok(value)
    }
}

/// Turn a `sqlite:` URL (kept for configs written for the old sqlx backend)
/// into what `Connection::open` expects. Plain paths pass through unchanged.
fn path_of(target: &str) -> &str {
    let Some(rest) = target.strip_prefix("sqlite:") else {
        return target;
    };
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    rest.split('?').next().unwrap_or(rest)
}

/// Bring the schema up to date.
fn migrate(conn: &Connection) -> Result<(), StoreError> {
    let mut version: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version == 0 {
        version = adopt_sqlx_history(conn)?;
    }
    let latest = MIGRATIONS.len() as i64;
    if version > latest {
        return Err(StoreError::Migrate(format!(
            "database schema version {version} is newer than this program supports ({latest})"
        )));
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        let db = conn.unchecked_transaction()?;
        db.execute_batch(sql)?;
        db.pragma_update(None, "user_version", index as i64 + 1)?;
        db.commit()?;
    }
    Ok(())
}

/// Databases created by the former sqlx backend record applied migrations in
/// `_sqlx_migrations` instead of `user_version`. Move that record over once.
fn adopt_sqlx_history(conn: &Connection) -> Result<i64, StoreError> {
    let has_history: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations')",
        [],
        |r| r.get(0),
    )?;
    if !has_history {
        return Ok(0);
    }
    let db = conn.unchecked_transaction()?;
    let version: i64 = db.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success",
        [],
        |r| r.get(0),
    )?;
    db.pragma_update(None, "user_version", version)?;
    db.execute_batch("DROP TABLE _sqlx_migrations")?;
    db.commit()?;
    Ok(version)
}

impl Store for SqliteStore {
    fn insert_transaction(&self, tx: &NewTransaction) -> Result<Option<i64>, StoreError> {
        self.atomically(|db| transactions::insert_one(db, tx))
    }

    fn insert_transactions(&self, txs: &[NewTransaction]) -> Result<InsertSummary, StoreError> {
        self.atomically(|db| {
            let mut summary = InsertSummary::default();
            for tx in txs {
                match transactions::insert_one(db, tx)? {
                    Some(_) => summary.inserted += 1,
                    None => summary.skipped += 1,
                }
            }
            Ok(summary)
        })
    }

    fn list_transactions(&self, filter: &Filter) -> Result<Vec<Transaction>, StoreError> {
        transactions::list(&self.conn, filter)
    }

    fn modify_transaction(
        &self,
        id: i64,
        patch: &TransactionPatch,
    ) -> Result<Transaction, StoreError> {
        self.atomically(|db| transactions::modify(db, id, patch))
    }

    fn delete_transaction(&self, id: i64) -> Result<Vec<i64>, StoreError> {
        self.atomically(|db| transactions::delete(db, id))
    }

    fn list_labels(&self) -> Result<Vec<LabelCount>, StoreError> {
        labels::list_with_counts(&self.conn)
    }

    fn add_transfer(&self, transfer: &NewTransfer) -> Result<(i64, i64), StoreError> {
        self.atomically(|db| transfers::add(db, transfer))
    }

    fn link_transfers(&self, a: i64, b: i64) -> Result<(), StoreError> {
        self.atomically(|db| transfers::link(db, a, b))
    }

    fn unlink_transfer(&self, id: i64) -> Result<(), StoreError> {
        self.atomically(|db| transfers::unlink(db, id))
    }

    fn set_account(&self, account: &Account) -> Result<(), StoreError> {
        accounts::set(&self.conn, account)
    }

    fn list_accounts(&self) -> Result<Vec<Account>, StoreError> {
        accounts::list(&self.conn)
    }

    fn balances(&self, asof: NaiveDate) -> Result<Vec<Balance>, StoreError> {
        accounts::balances(&self.conn, asof)
    }

    fn add_recurring(&self, rec: &NewRecurring) -> Result<i64, StoreError> {
        self.atomically(|db| recurring::insert(db, rec))
    }

    fn list_recurring(&self) -> Result<Vec<Recurring>, StoreError> {
        recurring::list(&self.conn)
    }

    fn delete_recurring(&self, id: i64) -> Result<(), StoreError> {
        recurring::delete(&self.conn, id)
    }

    fn sync_recurring(&self, today: NaiveDate) -> Result<usize, StoreError> {
        self.atomically(|db| recurring::sync(db, today))
    }
}

/// Test helper: a fresh in-memory store.
#[cfg(test)]
pub(crate) fn memory_store() -> SqliteStore {
    SqliteStore::connect("sqlite::memory:").unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_urls_become_paths() {
        assert_eq!(path_of("sqlite::memory:"), ":memory:");
        assert_eq!(path_of("sqlite://data/x.db?mode=rwc"), "data/x.db");
        assert_eq!(path_of("sqlite:x.db"), "x.db");
        assert_eq!(path_of("/home/me/x.db"), "/home/me/x.db");
    }

    #[test]
    fn fresh_database_gets_every_migration_once() {
        let store = memory_store();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);
        migrate(&store.conn).unwrap();
    }

    #[test]
    fn database_from_sqlx_backend_is_adopted() {
        // What sqlx left behind after applying the first two migrations.
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.execute_batch(MIGRATIONS[1]).unwrap();
        conn.execute_batch(
            "CREATE TABLE _sqlx_migrations (version BIGINT PRIMARY KEY, success BOOLEAN NOT NULL);
             INSERT INTO _sqlx_migrations VALUES (1, TRUE), (2, TRUE);",
        )
        .unwrap();

        migrate(&conn).unwrap();
        let version: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, 3);
        // Migration 3 ran: its column exists.
        conn.execute("UPDATE recurring SET transfer_to = NULL", [])
            .unwrap();
    }
}
