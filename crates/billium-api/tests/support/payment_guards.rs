use axum::Router;
use billium_core::UtcTimestamp;
use billium_wire::{Ed25519Signer, Ed25519Verifier};
use serde_json::{Value, json};

use super::pf::{NS, Res, SELLER_P, post_exec};

pub(super) fn res_cmd(
    intent: &str,
    op: &str,
    invoice: &str,
    method: &str,
    minor: i64,
    currency: &str,
    deadline: UtcTimestamp,
) -> Value {
    json!({
        "operation": "reserveInvoicePayment",
        "input": {
            "sourceContext": NS,
            "intentRef": intent,
            "operationRef": op,
            "merchantRevisionRef": "merchant-p",
            "billingAccountRef": "acct-p",
            "invoiceRef": invoice,
            "paymentMethod": method,
            "money": { "minor": minor.to_string(), "currency": currency },
            "deadline": deadline
        }
    })
}

type NegCase<'a> = (
    &'a str,
    &'a str,
    &'a str,
    i64,
    &'a str,
    UtcTimestamp,
    u16,
    &'a str,
);

pub(super) async fn assert_negative_guards(
    app: &Router,
    client: &Ed25519Signer,
    server: &Ed25519Verifier,
    tenant: &str,
    deadline: UtcTimestamp,
    expired: UtcTimestamp,
) -> Res {
    let cases: &[NegCase<'_>] = &[
        (
            "neg-draft",
            "inv-draft",
            "card",
            31_500,
            "RUB",
            deadline,
            409,
            "billium.invoice.transition_invalid",
        ),
        (
            "neg-zero",
            "inv-q8",
            "card",
            0,
            "RUB",
            deadline,
            400,
            "billium.validation.invalid",
        ),
        (
            "neg-short",
            "inv-q8",
            "card",
            31_499,
            "RUB",
            deadline,
            400,
            "billium.validation.invalid",
        ),
        (
            "neg-over",
            "inv-q8",
            "card",
            31_501,
            "RUB",
            deadline,
            409,
            "billium.allocation.exceeds_open",
        ),
        (
            "neg-cur",
            "inv-q8",
            "card",
            31_500,
            "USD",
            deadline,
            400,
            "billium.money.currency_mismatch",
        ),
        (
            "neg-method",
            "inv-q8",
            "crypto",
            31_500,
            "RUB",
            deadline,
            409,
            "billium.capability.unsupported",
        ),
        (
            "neg-exp",
            "inv-q8",
            "card",
            31_500,
            "RUB",
            expired,
            410,
            "billium.key.expired",
        ),
    ];
    for &(k, inv, method, minor, cur, dl, exp_status, exp_code) in cases {
        let (i, o) = (format!("i-{k}"), format!("o-{k}"));
        let (st, v) = post_exec(
            app,
            client,
            server,
            tenant,
            SELLER_P,
            "execution-commands",
            "execution.host.command.v1",
            Some(k),
            json!({ "commandKey": k, "command": res_cmd(&i, &o, inv, method, minor, cur, dl) }),
        )
        .await?;
        assert_eq!((k, st, v["code"].as_str()), (k, exp_status, Some(exp_code)));
    }
    Ok(())
}
