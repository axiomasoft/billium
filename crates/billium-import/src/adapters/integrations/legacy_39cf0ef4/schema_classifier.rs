use std::collections::BTreeMap;

/// Frozen migration evidence from each donor snapshot.
pub struct Migration {
    /// SHA-256 of exact source bytes.
    pub checksum: [u8; 32],
    /// SHA-256 of the canonical DDL and data transformation operations.
    pub operations_digest: [u8; 32],
}

/// Classification after comparing the ordered donor operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    /// Source bytes changed but all database operations match.
    Cosmetic,
    /// Changed DDL or data transformation. Requires a ported backfill.
    Semantic,
}

/// Compare the shared migrations. Apply semantic ports in migration order to
/// a private copy so a missing port cannot expose a partially upgraded snapshot.
pub fn classify_and_backfill<T: Clone>(
    source: &BTreeMap<String, Migration>,
    target: &BTreeMap<String, Migration>,
    snapshot: &mut T,
    mut apply: impl FnMut(&str, &mut T) -> Result<(), &'static str>,
) -> Result<BTreeMap<String, Change>, &'static str> {
    if source.len() != 30 {
        return Err("DIRECT_IMPORT_UNEXPECTED_MIGRATION_COUNT");
    }
    let mut changes = BTreeMap::new();
    for (name, old) in source {
        let new = target.get(name).ok_or("DIRECT_IMPORT_MISSING_MIGRATION")?;
        if old.checksum == new.checksum {
            if old.operations_digest != new.operations_digest {
                return Err("DIRECT_IMPORT_INCONSISTENT_MANIFEST");
            }
            continue;
        }
        let kind = if old.operations_digest == new.operations_digest {
            Change::Cosmetic
        } else {
            Change::Semantic
        };
        changes.insert(name.clone(), kind);
    }
    let mut candidate = snapshot.clone();
    for (name, kind) in &changes {
        if *kind == Change::Semantic {
            apply(name, &mut candidate)?;
        }
    }
    *snapshot = candidate;
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::super::{Change, Migration, classify_and_backfill};
    use std::collections::BTreeMap;

    #[test]
    fn all_differences_are_classified_before_applying_backfills() -> Result<(), &'static str> {
        let manifest = |version| {
            (0..30)
                .map(|id| {
                    (
                        format!("{id:02}"),
                        Migration {
                            checksum: [version; 32],
                            operations_digest: [if id < 2 { version } else { 0 }; 32],
                        },
                    )
                })
                .collect()
        };
        let mut applied = Vec::new();
        let mut target = manifest(2);
        let source = manifest(1);
        let classify = |name: &str, rows: &mut Vec<String>| {
            rows.push(name.to_owned());
            Ok(())
        };
        let changes = classify_and_backfill(&source, &target, &mut applied, classify)?;
        assert_eq!(changes.len(), 30);
        assert_eq!(changes["29"], Change::Cosmetic);
        assert_eq!(changes["01"], Change::Semantic);
        assert_eq!(applied, ["00", "01"]);
        target.remove("29");
        assert!(classify_and_backfill(&source, &target, &mut applied, classify).is_err());
        assert_eq!(applied, ["00", "01"]);
        Ok(())
    }

    #[test]
    fn unchanged_shared_migrations_are_skipped_while_inventory_is_verified()
    -> Result<(), &'static str> {
        let build = |semantic_version| -> BTreeMap<String, Migration> {
            (0..30)
                .map(|id| {
                    let v = if id < 2 { semantic_version } else { 7 };
                    (
                        format!("{id:02}"),
                        Migration {
                            checksum: [v; 32],
                            operations_digest: [v; 32],
                        },
                    )
                })
                .collect()
        };
        let mut source = build(1);
        let mut target = build(2);
        let mut applied = Vec::new();
        let classify = |name: &str, rows: &mut Vec<String>| {
            rows.push(name.to_owned());
            Ok(())
        };
        let changes = classify_and_backfill(&source, &target, &mut applied, classify)?;
        assert_eq!(changes.len(), 2);
        assert_eq!(changes["00"], Change::Semantic);
        assert_eq!(changes["01"], Change::Semantic);
        assert_eq!(applied, ["00", "01"]);

        target.get_mut("02").expect("unchanged").operations_digest = [9; 32];
        assert_eq!(
            classify_and_backfill(&source, &target, &mut applied, classify),
            Err("DIRECT_IMPORT_INCONSISTENT_MANIFEST")
        );
        target.get_mut("02").expect("unchanged").operations_digest = [7; 32];

        target.remove("02");
        assert_eq!(
            classify_and_backfill(&source, &target, &mut applied, classify),
            Err("DIRECT_IMPORT_MISSING_MIGRATION")
        );

        source.remove("02");
        assert_eq!(
            classify_and_backfill(&source, &target, &mut applied, classify),
            Err("DIRECT_IMPORT_UNEXPECTED_MIGRATION_COUNT")
        );
        assert_eq!(applied, ["00", "01"]);
        Ok(())
    }
}
