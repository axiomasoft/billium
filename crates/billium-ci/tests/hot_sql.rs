//! Keep JSON extraction out of the selected FORCE RLS predicates even if a
//! fixture has no matching rows. PG19 plan assertions live in hot_queries.
#[test]
fn selective_predicates_use_typed_columns() {
    for sql in [
        include_str!("../../billium-store-pg/src/adapters/usage/capture.sql"),
        include_str!("../../billium-store-pg/src/adapters/accounting/checkpoint.sql"),
        include_str!("../../billium-store-pg/src/adapters/relay_claim.sql"),
    ] {
        let sql = sql.to_ascii_lowercase();
        let predicates = sql.split("where").skip(1);
        for predicate in predicates {
            let compact = predicate.split_whitespace().collect::<String>();
            let condition = compact.split("orderby").next().unwrap_or_default();
            assert!(!condition.contains("body::jsonb->>"), "{predicate}");
        }
    }
}
