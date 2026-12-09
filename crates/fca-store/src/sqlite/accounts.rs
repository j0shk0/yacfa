//! SQL for account settings and balances.
//!
//! SQL only sums transactions; adding the opening balance is `fca_core::compute_balances`.

use chrono::NaiveDate;
use fca_core::{compute_balances, Account, Balance, Money};
use rusqlite::{params, Connection};

use crate::StoreError;

/// Create or replace the settings of one account.
pub(super) fn set(db: &Connection, account: &Account) -> Result<(), StoreError> {
    db.execute(
        "INSERT INTO accounts (name, currency, opening_balance) VALUES (?, ?, ?) \
         ON CONFLICT (name) DO UPDATE SET \
         currency = excluded.currency, opening_balance = excluded.opening_balance",
        params![
            account.name,
            account.currency,
            account.opening_balance.minor()
        ],
    )?;
    Ok(())
}

pub(super) fn list(db: &Connection) -> Result<Vec<Account>, StoreError> {
    let mut stmt =
        db.prepare("SELECT name, currency, opening_balance FROM accounts ORDER BY name")?;
    let accounts = stmt
        .query_map([], |r| {
            Ok(Account {
                name: r.get(0)?,
                currency: r.get(1)?,
                opening_balance: Money::from_minor(r.get(2)?),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(accounts)
}

/// Balances of all accounts including transactions dated up to and including `asof`.
pub(super) fn balances(db: &Connection, asof: NaiveDate) -> Result<Vec<Balance>, StoreError> {
    // Names differ only by case in practice ("Cash" vs "cash"), so group case-insensitively.
    let mut stmt = db.prepare(
        "SELECT MIN(account), currency, SUM(amount) FROM transactions \
         WHERE date <= ? GROUP BY lower(account), currency",
    )?;
    let sums = stmt
        .query_map([asof], |r| {
            Ok(Balance {
                account: r.get(0)?,
                currency: r.get(1)?,
                amount: Money::from_minor(r.get(2)?),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(compute_balances(&list(db)?, &sums))
}

#[cfg(test)]
mod tests {
    use super::super::memory_store;
    use crate::Store;
    use chrono::NaiveDate;
    use fca_core::{Account, Money, NewTransaction, Origin};

    fn d(day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, day).unwrap()
    }

    fn tx(day: u32, account: &str, minor: i64) -> NewTransaction {
        NewTransaction {
            date: d(day),
            amount: Money::from_minor(minor),
            currency: "EUR".into(),
            description: "x".into(),
            account: account.into(),
            payee: None,
            origin: Origin::Manual,
            recurring_id: None,
            import_hash: None,
            labels: vec![],
        }
    }

    fn acct(name: &str, opening: i64) -> Account {
        Account {
            name: name.into(),
            currency: "EUR".into(),
            opening_balance: Money::from_minor(opening),
        }
    }

    fn amounts(store: &impl Store, asof: NaiveDate) -> Vec<(String, i64)> {
        let balances = store.balances(asof).unwrap();
        balances
            .into_iter()
            .map(|b| (b.account, b.amount.minor()))
            .collect()
    }

    #[test]
    fn balance_is_opening_plus_transactions_up_to_the_date() {
        let store = memory_store();
        store.set_account(&acct("giro", 100_000)).unwrap();
        store.insert_transaction(&tx(1, "giro", -2_000)).unwrap();
        store.insert_transaction(&tx(10, "GIRO", 50_000)).unwrap();
        store.insert_transaction(&tx(5, "cash", 700)).unwrap();

        assert_eq!(
            amounts(&store, d(31)),
            [("cash".into(), 700), ("giro".into(), 148_000)]
        );
        assert_eq!(amounts(&store, d(4)), [("giro".into(), 98_000)]);
    }

    #[test]
    fn set_account_replaces_the_previous_settings() {
        let store = memory_store();
        store.set_account(&acct("Giro", 100)).unwrap();
        store.set_account(&acct("giro", 250)).unwrap();
        let accounts = store.list_accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].opening_balance.minor(), 250);
    }
}
