// SPDX-License-Identifier: AGPL-3.0-only

//! The people the registry holds, each counted once (Nima, 2026-12-06):
//! "Counting subject as unique individuals matter and is very important
//! regardless of them having data or not."
//!
//! A subject is one person: it holds IDs of several types, is a member of
//! several cohorts and has files in several datasets. A cohort is who
//! belongs, a dataset is where files came from, and what the registry
//! holds of a person is one of three tiers (`data_tier`): its IDs alone,
//! other data (a stack of a kind a question does not count by default, or
//! a clinical record), or usable images.
//!
//! What the catalog says of them is counted here by the ask itself, over
//! the fields a question reads (`joined_through`, `data_tier`, `dataset`),
//! so a count in the catalog and a question's count are one rule: each
//! count is one grouped statement, never a statement per subject or per
//! cohort.

use std::collections::BTreeMap;

use nils_ask::compile::{BY_HAND, Context, TIER_IDS, TIER_OTHER, TIER_USABLE, compile};
use nils_ask::exec::{self, Bounds};
use nils_ask::validate::Scope;
use nils_ask::{parse, prepare};
use nils_registry::Store;
use nils_registry::session::Scheme;
use serde::{Deserialize, Serialize};

use crate::Catalog;

/// The three tiers of what the registry holds of a set of people, each
/// person in one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tiers {
    pub ids_only: i64,
    pub other_data: i64,
    pub usable_images: i64,
}

impl Tiers {
    fn add(&mut self, tier: &str, n: i64) {
        match tier {
            TIER_IDS => self.ids_only += n,
            TIER_OTHER => self.other_data += n,
            TIER_USABLE => self.usable_images += n,
            _ => {}
        }
    }

    pub fn total(&self) -> i64 {
        self.ids_only + self.other_data + self.usable_images
    }
}

/// How some of a cohort's members joined it: through a dataset's bring-in,
/// by its name, or `by_hand` (any other way: a hand with a reason, a list,
/// a promotion), with the reasons given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Joined {
    /// The dataset's name, or `by_hand`; null for a bring-in whose source
    /// no dataset holds now.
    pub through: Option<String>,
    pub members: i64,
    /// On the `by_hand` row: the reasons the hands gave, the one most
    /// members joined with first, joined by `; `. Absent where none gave
    /// one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// How many of a cohort's members are members of another cohort too.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shared {
    pub cohort: String,
    pub members: i64,
}

/// What a cohort's current members are, counted once each.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CohortPeople {
    pub joined: Vec<Joined>,
    pub tiers: Tiers,
    pub shared: Vec<Shared>,
}

/// The registry's people: every subject once, by tier.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subjects {
    pub distinct: i64,
    pub tiers: Tiers,
}

/// A dataset's people: the distinct subjects whose files it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatasetSubjects {
    pub name: String,
    pub subjects: i64,
}

/// What [`count`] counted, by cohort id.
#[derive(Debug, Clone, Default)]
pub struct People {
    pub cohorts: BTreeMap<i64, CohortPeople>,
    pub subjects: Subjects,
    pub datasets: Vec<DatasetSubjects>,
}

/// The time each count has: the catalog is built once an epoch, and a
/// count that takes longer than this on a registry is one to look at.
const COUNT_MS: u64 = 120_000;

/// The open memberships of the cohorts in use, one row each.
const MEMBERS: &str = r#""c": {"grain": "cohort", "where": [["is_null", {}, ["field", {}, "retired_at"]]]},
    "m": {"grain": "subject", "of": "c"}"#;

/// Run one grouped question over the catalog, as plain detail reads it
/// (sealed stacks withheld), and answer its rows' columns.
fn rows(
    store: &mut Store,
    catalog: &Catalog,
    text: &str,
) -> Result<Vec<nils_registry::Row>, String> {
    let ask = parse(text).map_err(|e| e.to_string())?;
    let scope = Scope::default();
    let prepared = prepare(ask, catalog, &scope).map_err(|e| e.to_string())?;
    let scheme = Scheme::default();
    let ctx = Context {
        names: catalog,
        dialect: store.dialect(),
        schema: store.schema().map(str::to_string),
        window_days: scheme.window_days,
        scheme_digest: scheme.digest(),
        after: None,
        limit: None,
        withhold_sealed: true,
    };
    let compiled = compile(&prepared.ask, &prepared.validated, &ctx).map_err(|e| e.to_string())?;
    let answer = exec::run(
        store,
        &compiled,
        Bounds {
            timeout_ms: COUNT_MS,
            max_rows: u64::MAX,
            max_bytes: u64::MAX,
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(answer.rows)
}

/// One way in to a cohort as it is gathered: its members, and the reasons
/// by-hand memberships gave with how many gave each.
type Way = (i64, Vec<(String, i64)>);

/// The memberships of each cohort in use by how they joined: one grouped
/// question by cohort, `joined_through` and `joined_reason`.
pub fn joined(store: &mut Store, catalog: &Catalog) -> Result<BTreeMap<i64, Vec<Joined>>, String> {
    let text = format!(
        r#"{{"ast_version": 1, "sets": {{{MEMBERS},
          "g": {{"grain": "group", "group": {{"of": "m", "by": [["field", {{}}, "cohort.id"],
                ["field", {{}}, "joined_through"], ["field", {{}}, "joined_reason"]]}}}}}},
        "out": {{"set": "g", "level": "record", "columns": [["field", {{}}, "cohort.id"],
          ["field", {{}}, "joined_through"], ["field", {{}}, "joined_reason"], ["field", {{}}, "_rows"]]}}}}"#
    );
    // by cohort and the way in, the reasons by-hand rows gave with theirs
    let mut ways: BTreeMap<i64, BTreeMap<Option<String>, Way>> = BTreeMap::new();
    for r in rows(store, catalog, &text)? {
        let cohort = r.int(2).map_err(|e| e.to_string())?;
        let through = r
            .opt_text(3)
            .map_err(|e| e.to_string())?
            .map(str::to_string);
        let reason = r
            .opt_text(4)
            .map_err(|e| e.to_string())?
            .map(str::to_string);
        let n = r.int(5).map_err(|e| e.to_string())?;
        let way = ways.entry(cohort).or_default().entry(through).or_default();
        way.0 += n;
        if let Some(reason) = reason.filter(|r| !r.trim().is_empty()) {
            way.1.push((reason, n));
        }
    }
    Ok(ways
        .into_iter()
        .map(|(cohort, by)| {
            let mut out: Vec<Joined> = by
                .into_iter()
                .map(|(through, (members, mut reasons))| {
                    reasons.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                    let by_hand = through.as_deref() == Some(BY_HAND);
                    let reason = (by_hand && !reasons.is_empty()).then(|| {
                        reasons
                            .iter()
                            .map(|(r, _)| r.as_str())
                            .collect::<Vec<_>>()
                            .join("; ")
                    });
                    Joined {
                        through,
                        members,
                        reason,
                    }
                })
                .collect();
            // largest first, then by name, so the order never moves between
            // two builds of the same registry
            out.sort_by(|a, b| {
                b.members
                    .cmp(&a.members)
                    .then_with(|| a.through.cmp(&b.through))
            });
            (cohort, out)
        })
        .collect())
}

/// The tiers of each cohort's members: one grouped question by cohort and
/// `data_tier`.
pub fn cohort_tiers(store: &mut Store, catalog: &Catalog) -> Result<BTreeMap<i64, Tiers>, String> {
    let text = format!(
        r#"{{"ast_version": 1, "sets": {{{MEMBERS},
          "g": {{"grain": "group", "group": {{"of": "m", "by": [["field", {{}}, "cohort.id"], ["field", {{}}, "data_tier"]]}}}}}},
        "out": {{"set": "g", "level": "record", "columns": [["field", {{}}, "cohort.id"], ["field", {{}}, "data_tier"], ["field", {{}}, "_subjects"]]}}}}"#
    );
    let mut out: BTreeMap<i64, Tiers> = BTreeMap::new();
    for r in rows(store, catalog, &text)? {
        let cohort = r.int(2).map_err(|e| e.to_string())?;
        let tier = r.opt_text(3).map_err(|e| e.to_string())?.unwrap_or("");
        let n = r.int(4).map_err(|e| e.to_string())?;
        out.entry(cohort).or_default().add(tier, n);
    }
    Ok(out)
}

/// For each cohort in use, how many of its current members are current
/// members of each other cohort in use: one grouped statement over the
/// memberships, a pair of cohorts a row, only pairs that share one.
pub fn shared(store: &mut Store) -> Result<BTreeMap<i64, Vec<Shared>>, String> {
    let (member, cohort, subject) = (
        store.qualified("cohort_member"),
        store.qualified("cohort"),
        store.qualified("subject"),
    );
    let sql = format!(
        "SELECT a.cohort_id, cb.name, COUNT(DISTINCT a.subject_id) FROM {member} a \
         JOIN {cohort} ca ON ca.id = a.cohort_id AND ca.retired_at IS NULL \
         JOIN {member} b ON b.subject_id = a.subject_id AND b.cohort_id <> a.cohort_id AND b.left_at IS NULL \
         JOIN {cohort} cb ON cb.id = b.cohort_id AND cb.retired_at IS NULL \
         JOIN {subject} su ON su.id = a.subject_id AND su.merged_into IS NULL \
         WHERE a.left_at IS NULL GROUP BY a.cohort_id, cb.name"
    );
    let mut out: BTreeMap<i64, Vec<Shared>> = BTreeMap::new();
    for r in store.query(&sql, &[]).map_err(|e| e.to_string())? {
        out.entry(r.int(0).map_err(|e| e.to_string())?)
            .or_default()
            .push(Shared {
                cohort: r.text(1).map_err(|e| e.to_string())?.to_string(),
                members: r.int(2).map_err(|e| e.to_string())?,
            });
    }
    for v in out.values_mut() {
        v.sort_by(|a, b| {
            b.members
                .cmp(&a.members)
                .then_with(|| a.cohort.cmp(&b.cohort))
        });
    }
    Ok(out)
}

/// Every subject of the registry once, by tier: one grouped question by
/// `data_tier` over all subjects.
pub fn subjects(store: &mut Store, catalog: &Catalog) -> Result<Subjects, String> {
    let text = r#"{"ast_version": 1, "sets": {"s": {"grain": "subject"},
        "g": {"grain": "group", "group": {"of": "s", "by": [["field", {}, "data_tier"]]}}},
      "out": {"set": "g", "level": "record", "columns": [["field", {}, "data_tier"], ["field", {}, "_subjects"]]}}"#;
    let mut tiers = Tiers::default();
    for r in rows(store, catalog, text)? {
        let tier = r.opt_text(2).map_err(|e| e.to_string())?.unwrap_or("");
        tiers.add(tier, r.int(3).map_err(|e| e.to_string())?);
    }
    Ok(Subjects {
        distinct: tiers.total(),
        tiers,
    })
}

/// The distinct subjects whose files each dataset holds, in the order of
/// the catalog's datasets: a subject is counted in every dataset whose
/// tree holds a file of one of its stacks, as the dataset summary and the
/// Data page count it (`nils_registry::dataset_subjects`), in one grouped
/// statement. A dataset that holds none is there with none.
pub fn datasets(store: &mut Store, catalog: &Catalog) -> Result<Vec<DatasetSubjects>, String> {
    let named: Vec<(String, Vec<i64>)> = catalog
        .datasets
        .iter()
        .map(|d| (d.name.clone(), d.sources.clone()))
        .collect();
    Ok(nils_registry::dataset_subjects::counts(store, &named)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(name, subjects)| DatasetSubjects { name, subjects })
        .collect())
}

/// Everything the catalog says of the registry's people.
pub fn count(store: &mut Store, catalog: &Catalog) -> Result<People, String> {
    let joined = joined(store, catalog)?;
    let mut tiers = cohort_tiers(store, catalog)?;
    let mut shared = shared(store)?;
    let mut cohorts: BTreeMap<i64, CohortPeople> = BTreeMap::new();
    for c in &catalog.cohorts {
        cohorts.insert(
            c.id,
            CohortPeople {
                joined: joined.get(&c.id).cloned().unwrap_or_default(),
                tiers: tiers.remove(&c.id).unwrap_or_default(),
                shared: shared.remove(&c.id).unwrap_or_default(),
            },
        );
    }
    Ok(People {
        cohorts,
        subjects: subjects(store, catalog)?,
        datasets: datasets(store, catalog)?,
    })
}
