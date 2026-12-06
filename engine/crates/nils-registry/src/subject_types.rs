// SPDX-License-Identifier: AGPL-3.0-only

//! The ID types each subject holds an ID of, kept in the registry beside
//! the subject (schema 121, `subject_id_type`). Nima, 2026-12-06: a subject
//! is one person, with IDs of several types, memberships of several cohorts
//! and files in several datasets, and is counted once whatever it holds.
//!
//! The linkage store is the place of truth for a subject's identities, and
//! it lives on a connection of its own, on SQLite in a file of its own, so
//! a question cannot join it. What a question needs of it is which types a
//! subject holds an ID of, never a value, a lookup or a ciphertext, and
//! that is what this table keeps: one row a subject and a type, the type by
//! its name. The ask reads it as the subject field `id_types`, and the
//! catalog counts it.
//!
//! It is kept where the linkage store's identities change:
//!
//! - a digest or a pseudonymise run files identities for the subjects of a
//!   batch, and writes their types here in the registry's own transaction
//!   ([`note`]);
//! - an identifier map, a list import, a merge and a purge read the linkage
//!   store again for the subjects they touched and make their rows again
//!   ([`refresh`]);
//! - the table is made whole from the linkage store once after the update
//!   that added it, at the next open of the registry ([`backfill`]), and by
//!   a purge of every subject's identities ([`rebuild`]).

use crate::dialect::Conflict;
use crate::home::{HomeError, Registry, get_meta};
use crate::schema::table;
use crate::store::{Error, Insert, Param, SQLITE_KEY_CHUNK, Store};
use crate::time::now_iso;

/// The `registry_meta` key that says the table was made whole from the
/// linkage store, and when.
pub const MARK: &str = "subject_id_types";

/// The table's name.
pub const TABLE: &str = "subject_id_type";

fn marks(store: &Store, from: usize, n: usize) -> String {
    let d = store.dialect();
    (0..n)
        .map(|i| d.param(from + i, crate::schema::Type::Int))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What the linkage store holds of `subjects`, or of every subject where
/// none are named: each subject with each type it holds an identity of, by
/// the type's name, each pair once.
pub fn held(linkage: &mut Store, subjects: Option<&[i64]>) -> Result<Vec<(i64, String)>, Error> {
    let base = format!(
        "SELECT DISTINCT i.subject_id, t.name FROM {} i JOIN {} t ON t.id = i.id_type_id",
        linkage.qualified("identity"),
        linkage.qualified("id_type")
    );
    let read = |rows: Vec<crate::store::Row>| -> Result<Vec<(i64, String)>, Error> {
        rows.iter()
            .map(|r| Ok((r.int(0)?, r.text(1)?.to_string())))
            .collect()
    };
    let Some(subjects) = subjects else {
        return read(linkage.query(&base, &[])?);
    };
    let mut out = Vec::new();
    for chunk in subjects.chunks(SQLITE_KEY_CHUNK) {
        let sql = format!(
            "{base} WHERE i.subject_id IN ({})",
            marks(linkage, 1, chunk.len())
        );
        let params: Vec<Param> = chunk.iter().map(|s| Param::Int(*s)).collect();
        out.extend(read(linkage.query(&sql, &params)?)?);
    }
    Ok(out)
}

/// Write the pairs the registry does not hold yet; a pair it holds is left
/// as it is. The caller owns the transaction.
pub fn note(registry: &mut Store, pairs: &[(i64, String)]) -> Result<u64, Error> {
    let mut written = 0u64;
    let insert = Insert::new(table(TABLE), &["subject_id", "id_type"])
        .on_conflict(Conflict::Nothing(&["subject_id", "id_type"]));
    for chunk in pairs.chunks(500) {
        let rows: Vec<Vec<Param>> = chunk
            .iter()
            .map(|(s, t)| vec![Param::Int(*s), Param::from(t.as_str())])
            .collect();
        registry.insert(&insert, &rows)?;
        written += rows.len() as u64;
    }
    Ok(written)
}

/// Make the rows of `subjects` again from what the linkage store holds of
/// them now: theirs removed, and a row written for each type they hold an
/// identity of. What a writer calls after it moved or removed identities
/// (a merge, a purge) or filed them outside a digest (a map, a list). The
/// caller owns the transactions; a read of the linkage store inside its
/// own sees what it wrote there.
pub fn refresh(registry: &mut Store, linkage: &mut Store, subjects: &[i64]) -> Result<u64, Error> {
    if subjects.is_empty() {
        return Ok(0);
    }
    let pairs = held(linkage, Some(subjects))?;
    let mine = registry.qualified(TABLE);
    for chunk in subjects.chunks(SQLITE_KEY_CHUNK) {
        let sql = format!(
            "DELETE FROM {mine} WHERE subject_id IN ({})",
            marks(registry, 1, chunk.len())
        );
        let params: Vec<Param> = chunk.iter().map(|s| Param::Int(*s)).collect();
        registry.execute(&sql, &params)?;
    }
    note(registry, &pairs)
}

/// Every row made again from the linkage store, in one transaction of the
/// registry, and the mark set: the backfill after the update, and what a
/// purge of every subject's identities leaves. Answers how many rows the
/// table holds.
pub fn rebuild(registry: &mut Store, linkage: &mut Store) -> Result<u64, Error> {
    let pairs = held(linkage, None)?;
    registry.begin()?;
    let done = (|| -> Result<u64, Error> {
        registry.execute(&format!("DELETE FROM {}", registry.qualified(TABLE)), &[])?;
        let n = note(registry, &pairs)?;
        crate::home::set_meta(registry, MARK, &now_iso())?;
        Ok(n)
    })();
    match done {
        Ok(n) => {
            registry.commit()?;
            Ok(n)
        }
        Err(e) => {
            let _ = registry.rollback();
            Err(e)
        }
    }
}

/// The table made whole from the linkage store where the mark says it never
/// was: once, at the first open of a registry after the update that added
/// it. None where it was made before. A registry whose linkage store cannot
/// be opened or read is left as it is, and the next open tries again.
pub fn backfill(registry: &mut Registry) -> Result<Option<u64>, HomeError> {
    if get_meta(registry.store(), MARK)?.is_some() {
        return Ok(None);
    }
    let mut linkage = registry.open_linkage()?;
    Ok(Some(rebuild(registry.store(), &mut linkage)?))
}

/// The types a subject holds an ID of, as the registry keeps them, by
/// name: what a test and a door read back.
pub fn of_subject(registry: &mut Store, subject: i64) -> Result<Vec<String>, Error> {
    let sql = format!(
        "SELECT id_type FROM {} WHERE subject_id = {} ORDER BY id_type",
        registry.qualified(TABLE),
        registry.dialect().param(1, crate::schema::Type::Int)
    );
    registry
        .query(&sql, &[Param::Int(subject)])?
        .iter()
        .map(|r| Ok(r.text(0)?.to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::linkage::{self, NewIdentity};
    use crate::migrate::{self, Kind};

    fn stores() -> (Store, Store) {
        let mut registry = Store::sqlite_in_memory().unwrap();
        migrate::migrate(&mut registry, Kind::Registry).unwrap();
        let mut linkage = Store::sqlite_in_memory().unwrap();
        migrate::migrate(&mut linkage, Kind::Linkage).unwrap();
        (registry, linkage)
    }

    fn file(linkage: &mut Store, subject: i64, ty: &str, lookup: &[u8]) {
        let (ty, _) = linkage::ensure_id_type(linkage, ty, None).unwrap();
        linkage::insert_identities(
            linkage,
            &[NewIdentity {
                subject_id: subject,
                id_type_id: ty.id,
                lookup: lookup.to_vec(),
                ciphertext: Vec::new(),
                source: "test",
                first_batch_id: None,
            }],
        )
        .unwrap();
    }

    /// Made whole once, made again for the subjects a writer touched, and
    /// never a value: the type's name alone.
    #[test]
    fn the_types_follow_the_linkage_store() {
        let (mut registry, mut linkage) = stores();
        file(&mut linkage, 1, "patient-id", b"a");
        file(&mut linkage, 1, "study-x-id", b"b");
        file(&mut linkage, 1, "patient-id", b"c");
        file(&mut linkage, 2, "patient-id", b"d");
        assert_eq!(rebuild(&mut registry, &mut linkage).unwrap(), 3);
        assert_eq!(
            of_subject(&mut registry, 1).unwrap(),
            vec!["patient-id", "study-x-id"]
        );
        assert!(get_meta(&mut registry, MARK).unwrap().is_some());
        // the identities of 2 move to 1, as a merge moves them
        linkage
            .execute(
                "UPDATE identity SET subject_id = 1 WHERE subject_id = 2",
                &[],
            )
            .unwrap();
        file(&mut linkage, 1, "subject-code", b"e");
        refresh(&mut registry, &mut linkage, &[1, 2]).unwrap();
        assert_eq!(
            of_subject(&mut registry, 1).unwrap(),
            vec!["patient-id", "study-x-id", "subject-code"]
        );
        assert!(of_subject(&mut registry, 2).unwrap().is_empty());
        // a pair written twice is one row
        note(
            &mut registry,
            &[(1, "patient-id".into()), (3, "patient-id".into())],
        )
        .unwrap();
        let n = registry
            .query("SELECT COUNT(*) FROM subject_id_type", &[])
            .unwrap()[0]
            .int(0)
            .unwrap();
        assert_eq!(n, 4);
    }
}
