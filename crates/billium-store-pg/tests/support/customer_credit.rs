use super::{
    TestResult,
    ledger::Ledger,
    ledger_fixture::{accepted, context},
};
use billium_core::Money;
use billium_ledger::{Allocate, AllocationSource, RecordCustomerCredit, RecordObligation};
use billium_store_pg::{PgStore, TenantScope};

pub(super) fn client(store: PgStore, tenant: &str, seller: usize) -> TestResult<Ledger> {
    let scope = TenantScope::new(tenant, "inst", &format!("seller-{seller}"), "test")?;
    Ok(Ledger {
        store,
        ctx: context(&scope)?,
        at: "2026-12-01T00:00:00Z".parse()?,
    })
}

pub(super) async fn seed(ledger: &Ledger, first: u64, amount: i64) -> TestResult {
    let money = Money::new(amount, "RUB".parse()?);
    let obligation = debt("bill", "contract", money);
    let credit = RecordCustomerCredit {
        billing_account_ref: "account".into(),
        credit_ref: "cash".into(),
        source_ref: "deposit".into(),
        money,
    };
    accepted(&ledger.dispatch(first, "debt", &obligation).await?)?;
    accepted(&ledger.dispatch(first + 1, "credit", &credit).await?)?;
    Ok(())
}

pub(super) fn debt(reference: &str, basis: &str, money: Money) -> RecordObligation {
    RecordObligation {
        billing_account_ref: "account".into(),
        obligation_ref: reference.into(),
        basis_ref: basis.into(),
        customer_ref: "buyer".into(),
        component_ref: "service".into(),
        money,
        terms_digest: format!("sha256:{:064x}", 1),
        price_version_ref: None,
        tax_snapshot_ref: None,
        due_policy: None,
    }
}

pub(super) fn posting(key: &str, minor: i64) -> Result<Allocate, billium_core::MoneyError> {
    Ok(Allocate {
        billing_account_ref: "account".into(),
        allocation_ref: key.into(),
        obligation_ref: "bill".into(),
        money: Money::new(minor, "RUB".parse()?),
        source: AllocationSource::CustomerCredit {
            credit_ref: "cash".into(),
        },
        cause: "manual".into(),
    })
}
