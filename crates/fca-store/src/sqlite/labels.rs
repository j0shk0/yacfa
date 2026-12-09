//! SQL for labels. Labels are created implicitly the first time they are used.
//!
//! Must NOT decide which labels a transaction should have; callers pass names in.

use rusqlite::{params, Connection};

use crate::{LabelCount, StoreError};

/// Decode the `group_concat(name, char(31))` column used by list queries, sorted.
pub(super) fn split_concat(concat: Option<String>) -> Vec<String> {
    let mut names: Vec<String> = concat
        .map(|s| s.split('\u{1f}').map(str::to_string).collect())
        .unwrap_or_default();
    names.sort();
    names
}

/// Create the label if it does not exist yet.
fn ensure(db: &Connection, name: &str) -> Result<(), StoreError> {
    db.execute("INSERT OR IGNORE INTO labels (name) VALUES (?)", [name])?;
    Ok(())
}

/// Give recurring entry `recurring_id` all of `names`, creating labels as needed.
pub(super) fn attach_to_recurring(
    db: &Connection,
    recurring_id: i64,
    names: &[String],
) -> Result<(), StoreError> {
    for name in names {
        ensure(db, name)?;
        db.execute(
            "INSERT OR IGNORE INTO recurring_labels (recurring_id, label_id) \
             SELECT ?, id FROM labels WHERE name = ?",
            params![recurring_id, name],
        )?;
    }
    Ok(())
}

/// Give transaction `transaction_id` all of `names`, creating labels as needed.
pub(super) fn attach(
    db: &Connection,
    transaction_id: i64,
    names: &[String],
) -> Result<(), StoreError> {
    for name in names {
        ensure(db, name)?;
        db.execute(
            "INSERT OR IGNORE INTO transaction_labels (transaction_id, label_id) \
             SELECT ?, id FROM labels WHERE name = ?",
            params![transaction_id, name],
        )?;
    }
    Ok(())
}

/// Remove `names` from a transaction. Unknown or unattached names are ignored.
pub(super) fn detach(
    db: &Connection,
    transaction_id: i64,
    names: &[String],
) -> Result<(), StoreError> {
    for name in names {
        db.execute(
            "DELETE FROM transaction_labels WHERE transaction_id = ? \
             AND label_id = (SELECT id FROM labels WHERE name = ?)",
            params![transaction_id, name],
        )?;
    }
    Ok(())
}

pub(super) fn list_with_counts(db: &Connection) -> Result<Vec<LabelCount>, StoreError> {
    let mut stmt = db.prepare(
        "SELECT l.name, COUNT(*) FROM labels l \
         JOIN transaction_labels tl ON tl.label_id = l.id \
         GROUP BY l.id ORDER BY l.name",
    )?;
    let counts = stmt
        .query_map([], |r| {
            Ok(LabelCount {
                name: r.get(0)?,
                count: r.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(counts)
}
