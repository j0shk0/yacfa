//! SQL for transactions: insert, list with a `Filter`, modify, delete.
//!
//! Functions take a connection so the caller decides the DB transaction scope.
//! Must NOT know about recurring schedules or CSV formats.

use chrono::NaiveDate;
use fca_core::{Filter, Kind, Money, NewTransaction, Origin, Transaction, TransactionPatch};
use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};

use super::labels;
use crate::StoreError;

/// Columns of a `Transaction`, with its labels folded into one text column.
const SELECT: &str = "SELECT t.id, t.date, t.amount, t.currency, t.description, t.account, \
    t.payee, t.origin, t.recurring_id, t.transfer_id, \
    (SELECT group_concat(l.name, char(31)) FROM transaction_labels tl \
     JOIN labels l ON l.id = tl.label_id WHERE tl.transaction_id = t.id) AS labels \
    FROM transactions t";

struct Row {
    id: i64,
    date: NaiveDate,
    amount: i64,
    currency: String,
    description: String,
    account: String,
    payee: Option<String>,
    origin: String,
    recurring_id: Option<i64>,
    transfer_id: Option<i64>,
    /// Label names joined by the ASCII unit separator (char 31), or NULL.
    labels: Option<String>,
}

impl Row {
    fn read(r: &rusqlite::Row) -> rusqlite::Result<Row> {
        Ok(Row {
            id: r.get("id")?,
            date: r.get("date")?,
            amount: r.get("amount")?,
            currency: r.get("currency")?,
            description: r.get("description")?,
            account: r.get("account")?,
            payee: r.get("payee")?,
            origin: r.get("origin")?,
            recurring_id: r.get("recurring_id")?,
            transfer_id: r.get("transfer_id")?,
            labels: r.get("labels")?,
        })
    }

    fn into_transaction(self) -> Result<Transaction, StoreError> {
        let origin: Origin = self
            .origin
            .parse()
            .map_err(|e| StoreError::Corrupt(format!("{e}")))?;
        let labels = labels::split_concat(self.labels);
        Ok(Transaction {
            id: self.id,
            date: self.date,
            amount: Money::from_minor(self.amount),
            currency: self.currency,
            description: self.description,
            account: self.account,
            payee: self.payee,
            origin,
            recurring_id: self.recurring_id,
            transfer_id: self.transfer_id,
            labels,
        })
    }
}

/// Insert one row plus its labels. `None` if a uniqueness rule made it a duplicate.
pub(super) fn insert_one(db: &Connection, tx: &NewTransaction) -> Result<Option<i64>, StoreError> {
    let inserted = db.execute(
        "INSERT INTO transactions \
         (date, amount, currency, description, account, payee, origin, recurring_id, import_hash) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        params![
            tx.date,
            tx.amount.minor(),
            tx.currency,
            tx.description,
            tx.account,
            tx.payee,
            tx.origin.as_str(),
            tx.recurring_id,
            tx.import_hash,
        ],
    )?;
    if inserted == 0 {
        return Ok(None);
    }
    let id = db.last_insert_rowid();
    labels::attach(db, id, &tx.labels)?;
    Ok(Some(id))
}

pub(super) fn list(db: &Connection, filter: &Filter) -> Result<Vec<Transaction>, StoreError> {
    let mut sql = format!("{SELECT} WHERE 1 = 1");
    let mut args: Vec<Value> = Vec::new();
    let mut bind = |sql: &mut String, clause: &str, value: Value| {
        sql.push_str(clause);
        args.push(value);
    };
    for label in &filter.labels {
        bind(
            &mut sql,
            " AND EXISTS (SELECT 1 FROM transaction_labels tl JOIN labels l ON l.id = tl.label_id \
             WHERE tl.transaction_id = t.id AND l.name = ?)",
            label.clone().into(),
        );
    }
    if let Some(account) = &filter.account {
        bind(
            &mut sql,
            " AND t.account = ? COLLATE NOCASE",
            account.clone().into(),
        );
    }
    if let Some(payee) = &filter.payee {
        bind(
            &mut sql,
            " AND t.payee = ? COLLATE NOCASE",
            payee.clone().into(),
        );
    }
    if let Some(from) = filter.from {
        bind(&mut sql, " AND t.date >= ?", from.to_string().into());
    }
    if let Some(to) = filter.to {
        bind(&mut sql, " AND t.date <= ?", to.to_string().into());
    }
    if let Some(origin) = filter.origin {
        bind(
            &mut sql,
            " AND t.origin = ?",
            origin.as_str().to_string().into(),
        );
    }
    // Income and expense never include transfers between your own accounts.
    sql.push_str(match filter.kind {
        Some(Kind::Income) => " AND t.amount > 0 AND t.transfer_id IS NULL",
        Some(Kind::Expense) => " AND t.amount < 0 AND t.transfer_id IS NULL",
        Some(Kind::Transfer) => " AND t.transfer_id IS NOT NULL",
        None => "",
    });
    sql.push_str(" ORDER BY t.date, t.id");

    let mut stmt = db.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(args), Row::read)?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter().map(Row::into_transaction).collect()
}

pub(super) fn get(db: &Connection, id: i64) -> Result<Transaction, StoreError> {
    let row = db
        .query_row(&format!("{SELECT} WHERE t.id = ?"), [id], Row::read)
        .optional()?;
    row.ok_or(StoreError::NotFound {
        what: "transaction",
        id,
    })?
    .into_transaction()
}

/// A transfer's sides must stay in different accounts and keep summing to zero.
/// `t` already has the patch applied; the other side follows an amount change.
fn keep_transfer_consistent(
    db: &Connection,
    t: &Transaction,
    transfer_id: i64,
    patch: &TransactionPatch,
) -> Result<(), StoreError> {
    if patch.account.is_some() {
        let clash: i64 = db.query_row(
            "SELECT COUNT(*) FROM transactions WHERE transfer_id = ? AND id != ? AND account = ? COLLATE NOCASE",
            params![transfer_id, t.id, t.account],
            |r| r.get(0),
        )?;
        if clash > 0 {
            return Err(StoreError::Invalid(format!(
                "the other side of this transfer is already in account `{}`",
                t.account
            )));
        }
    }
    if patch.amount.is_some() {
        db.execute(
            "UPDATE transactions SET amount = ? WHERE transfer_id = ? AND id != ?",
            params![(-t.amount).minor(), transfer_id, t.id],
        )?;
    }
    Ok(())
}

/// Read the row, apply the patch in memory, write it back, and fix up labels.
pub(super) fn modify(
    db: &Connection,
    id: i64,
    patch: &TransactionPatch,
) -> Result<Transaction, StoreError> {
    let mut t = get(db, id)?;
    if let Some(description) = &patch.description {
        t.description = description.clone();
    }
    if let Some(amount) = patch.amount {
        t.amount = amount;
    }
    if let Some(date) = patch.date {
        t.date = date;
    }
    if let Some(account) = &patch.account {
        t.account = account.clone();
    }
    if let Some(payee) = &patch.payee {
        t.payee = payee.clone();
    }
    if let Some(transfer_id) = t.transfer_id {
        keep_transfer_consistent(db, &t, transfer_id, patch)?;
    }
    db.execute(
        "UPDATE transactions SET date = ?, amount = ?, description = ?, account = ?, payee = ? WHERE id = ?",
        params![t.date, t.amount.minor(), t.description, t.account, t.payee, id],
    )?;
    labels::detach(db, id, &patch.remove_labels)?;
    labels::attach(db, id, &patch.add_labels)?;
    get(db, id)
}

/// Delete the transaction, plus the other side if it is part of a transfer.
/// Returns the ids that were removed.
pub(super) fn delete(db: &Connection, id: i64) -> Result<Vec<i64>, StoreError> {
    let ids: Vec<i64> = match get(db, id)?.transfer_id {
        Some(transfer_id) => {
            let mut stmt =
                db.prepare("SELECT id FROM transactions WHERE transfer_id = ? ORDER BY id")?;
            let ids = stmt
                .query_map([transfer_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            ids
        }
        None => vec![id],
    };
    for id in &ids {
        db.execute("DELETE FROM transactions WHERE id = ?", [id])?;
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::super::memory_store;
    use crate::{InsertSummary, Store, StoreError};
    use chrono::NaiveDate;
    use fca_core::{Filter, Kind, Money, NewTransaction, Origin, TransactionPatch};

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    fn tx(date: NaiveDate, minor: i64, desc: &str, labels: &[&str]) -> NewTransaction {
        NewTransaction {
            date,
            amount: Money::from_minor(minor),
            currency: "EUR".into(),
            description: desc.into(),
            account: "cash".into(),
            payee: Some("Rewe".into()),
            origin: Origin::Manual,
            recurring_id: None,
            import_hash: None,
            labels: labels.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn insert_and_list_round_trip() {
        let store = memory_store();
        let id = store
            .insert_transaction(&tx(d(2026, 10, 1), -1250, "Groceries", &["food", "weekly"]))
            .unwrap();
        assert_eq!(id, Some(1));
        let all = store.list_transactions(&Filter::default()).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].amount.minor(), -1250);
        assert_eq!(all[0].labels, ["food", "weekly"]);
        assert_eq!(all[0].payee.as_deref(), Some("Rewe"));
    }

    #[test]
    fn filters_combine() {
        let store = memory_store();
        store
            .insert_transaction(&tx(d(2026, 10, 1), -1250, "Groceries", &["food"]))
            .unwrap();
        store
            .insert_transaction(&tx(d(2026, 10, 15), 250000, "Salary", &["work"]))
            .unwrap();
        store
            .insert_transaction(&tx(d(2026, 11, 2), -999, "Book", &["food", "fun"]))
            .unwrap();

        let count = |f: Filter| {
            let store = &store;
            {
                store.list_transactions(&f).unwrap().len()
            }
        };
        assert_eq!(
            count(Filter {
                labels: vec!["FOOD".into()],
                ..Filter::default()
            }),
            2
        );
        assert_eq!(
            count(Filter {
                labels: vec!["food".into(), "fun".into()],
                ..Filter::default()
            }),
            1
        );
        assert_eq!(
            count(Filter {
                kind: Some(Kind::Income),
                ..Filter::default()
            }),
            1
        );
        assert_eq!(
            count(Filter {
                from: Some(d(2026, 10, 2)),
                to: Some(d(2026, 10, 31)),
                ..Filter::default()
            }),
            1
        );
        assert_eq!(
            count(Filter {
                account: Some("CASH".into()),
                ..Filter::default()
            }),
            3
        );
        assert_eq!(
            count(Filter {
                origin: Some(Origin::Import),
                ..Filter::default()
            }),
            0
        );
    }

    #[test]
    fn duplicate_import_hash_is_skipped() {
        let store = memory_store();
        let mut a = tx(d(2026, 10, 1), -100, "A", &[]);
        a.import_hash = Some("h1".into());
        let mut b = tx(d(2026, 10, 2), -200, "B", &[]);
        b.import_hash = Some("h2".into());
        let first = store.insert_transactions(&[a.clone(), b.clone()]).unwrap();
        assert_eq!(
            first,
            InsertSummary {
                inserted: 2,
                skipped: 0
            }
        );
        let second = store.insert_transactions(&[a, b]).unwrap();
        assert_eq!(
            second,
            InsertSummary {
                inserted: 0,
                skipped: 2
            }
        );
    }

    #[test]
    fn modify_changes_fields_and_labels() {
        let store = memory_store();
        store
            .insert_transaction(&tx(d(2026, 10, 1), -1250, "Groceries", &["food", "old"]))
            .unwrap();
        let patch = TransactionPatch {
            description: Some("Weekly shop".into()),
            amount: Some(Money::from_minor(-1300)),
            payee: Some(None),
            add_labels: vec!["new".into()],
            remove_labels: vec!["OLD".into()],
            ..TransactionPatch::default()
        };
        let updated = store.modify_transaction(1, &patch).unwrap();
        assert_eq!(updated.description, "Weekly shop");
        assert_eq!(updated.amount.minor(), -1300);
        assert_eq!(updated.payee, None);
        assert_eq!(updated.labels, ["food", "new"]);
        assert_eq!(updated.date, d(2026, 10, 1));
    }

    #[test]
    fn delete_and_not_found() {
        let store = memory_store();
        store
            .insert_transaction(&tx(d(2026, 10, 1), -100, "X", &["a"]))
            .unwrap();
        store.delete_transaction(1).unwrap();
        assert!(store
            .list_transactions(&Filter::default())
            .unwrap()
            .is_empty());
        assert!(
            store.list_labels().unwrap().is_empty(),
            "label links cascade"
        );
        assert!(matches!(
            store.delete_transaction(1),
            Err(StoreError::NotFound { .. })
        ));
        assert!(matches!(
            store.modify_transaction(9, &TransactionPatch::default()),
            Err(StoreError::NotFound { id: 9, .. })
        ));
    }

    #[test]
    fn label_counts() {
        let store = memory_store();
        store
            .insert_transaction(&tx(d(2026, 10, 1), -100, "X", &["food", "fun"]))
            .unwrap();
        store
            .insert_transaction(&tx(d(2026, 10, 2), -100, "Y", &["food"]))
            .unwrap();
        let labels = store.list_labels().unwrap();
        let pairs: Vec<_> = labels.iter().map(|l| (l.name.as_str(), l.count)).collect();
        assert_eq!(pairs, [("food", 2), ("fun", 1)]);
    }
}
