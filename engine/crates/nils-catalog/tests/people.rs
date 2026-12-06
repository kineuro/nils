// SPDX-License-Identifier: AGPL-3.0-only

//! People counted once (2026-12-06): a subject is one person, with IDs of
//! several types, memberships of several cohorts and files in several
//! datasets, and what the registry holds of it is one of three tiers.
//!
//! Planted on each backend's synthetic registry, every name invented: two
//! datasets, `site-1` and `site-2`; a cohort, `study-a`, fed by both and
//! given one member by hand with a reason; a cohort, `study-b`, that shares
//! one member with it and holds one by hand. Its people:
//!
//! - `a`: usable images, files in both datasets, a member of both cohorts,
//!   IDs of two types the answer may name and one it may not;
//! - `b` and `c`: usable images, one dataset each, an ID each;
//! - `d`: only reformats (other data), in `site-2`;
//! - `e`: a new subject with only a clinical record, added by hand;
//! - `f`: a new subject with nothing but an ID, added to `study-b` by hand.
//!
//! Held per field: each question counts each person once where it should;
//! `subjects.overlap` is true for a group by dataset, by ID type and by
//! cohort where people repeat, and false where they do not; the warning
//! `people_dropped_by_default` fires where the default image filter drops
//! members of a group and stays quiet otherwise; the catalog's cohorts,
//! the registry's total and each dataset's people; a run, its handle and a
//! preview carry `subjects`.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use common::{Lab, quasi, refresh};
use nils_ask::affordance::{self, Setting};
use nils_ask::exec::Bounds;
use nils_ask::run::{Request, Subjects, run};
use nils_ask::validate::{Code, Scope};
use nils_ask::{Error as AskError, parse, prepare};
use nils_dicom::synth::TempDir;
use nils_registry::linkage::{self, NewIdentity};
use nils_registry::place::{self, New, Role};
use nils_registry::schema::table;
use nils_registry::session::Scheme;
use nils_registry::{Insert, Param, Store};
use serde_json::{Value, json};

fn labs() -> Vec<Lab> {
    common::labs("nils_people_test")
}

fn bounds() -> Bounds {
    Bounds {
        timeout_ms: 20_000,
        max_rows: 5_000,
        max_bytes: 4 * 1024 * 1024,
    }
}

const NOW: &str = "2026-11-05T08:00:00Z";
const REASON: &str = "list of 2026-11-05";

/// The people planted, by their letter.
struct People {
    _dir: TempDir,
    a: i64,
    b: i64,
    c: i64,
    d: i64,
    e: i64,
    f: i64,
}

fn add_place(store: &mut Store, name: &str, path: &Path) -> i64 {
    place::add(
        store,
        &New {
            name,
            role: Role::Source,
            path: &path.display().to_string(),
            guarantees: json!({}),
            probed: Value::Null,
            handling: Value::Null,
            dataset: Value::Null,
        },
    )
    .unwrap()
}

fn one_id(store: &mut Store, t: &str, cols: &[&str], row: Vec<Param>) -> i64 {
    store
        .insert(&Insert::new(table(t), cols).returning(&["id"]), &[row])
        .unwrap()[0]
        .int(0)
        .unwrap()
}

/// Every stack of a subject a stack set sees: fingerprinted, not ruled out.
fn stacks_of(store: &mut Store, subject: i64) -> Vec<i64> {
    let sql = format!(
        "SELECT xa.stack_id FROM {} xa JOIN {} se ON se.id = xa.series_id \
         WHERE se.subject_id = {subject} AND xa.fingerprinted = 1 AND xa.excluded = 0 \
         ORDER BY xa.stack_id",
        store.qualified("stack_axis"),
        store.qualified("series"),
    );
    store
        .query(&sql, &[])
        .unwrap()
        .iter()
        .map(|r| r.int(0).unwrap())
        .collect()
}

/// Each of a subject's stacks holds one disposition, the one named.
fn dispose(store: &mut Store, stacks: &[i64], value: &str) {
    let list = stacks
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    store
        .execute(
            &format!(
                "DELETE FROM {} WHERE axis = 'disposition' AND stack_id IN ({list})",
                store.qualified("classification_axis")
            ),
            &[],
        )
        .unwrap();
    let rows: Vec<Vec<Param>> = stacks
        .iter()
        .map(|s| {
            vec![
                Param::Int(*s),
                Param::from("disposition"),
                Param::from(value),
                Param::Double(0.9),
                Param::from("stated"),
            ]
        })
        .collect();
    store
        .insert(
            &Insert::new(
                table("classification_axis"),
                &["stack_id", "axis", "value", "confidence", "tier"],
            ),
            &rows,
        )
        .unwrap();
    nils_registry::stack_axis::refresh(store, stacks).unwrap();
}

fn member(
    store: &mut Store,
    cohort: i64,
    subject: i64,
    source: &str,
    batch: Option<i64>,
    reason: Option<&str>,
) {
    store
        .insert(
            &Insert::new(
                table("cohort_member"),
                &[
                    "cohort_id",
                    "subject_id",
                    "joined_at",
                    "source",
                    "batch_id",
                    "reason",
                    "actor",
                ],
            ),
            &[vec![
                Param::Int(cohort),
                Param::Int(subject),
                Param::from(NOW),
                Param::from(source),
                batch.map_or(Param::Null, Param::Int),
                reason.map_or(Param::Null, Param::from),
                Param::from("test"),
            ]],
        )
        .unwrap();
}

fn plant(l: &mut Lab) -> People {
    let dir = TempDir::new("ask-people");
    let tree = |name: &str| {
        let p = dir.path().join(name).join("derivatives/dcm-anon");
        std::fs::create_dir_all(&p).unwrap();
        p.canonicalize().unwrap()
    };
    let (one_tree, two_tree) = (tree("site-1"), tree("site-2"));
    let store = l.registry.store();
    add_place(store, "site-1", &dir.path().join("site-1"));
    add_place(store, "site-2", &dir.path().join("site-2"));
    let mut source_and_batch = |root: &Path| -> (i64, i64) {
        let root = root.display().to_string();
        let source = one_id(
            store,
            "source",
            &["root", "root_canonical", "first_seen_at"],
            vec![
                Param::from(root.as_str()),
                Param::from(root.as_str()),
                Param::from(NOW),
            ],
        );
        let batch = one_id(
            store,
            "ingest_batch",
            &[
                "source_id",
                "name",
                "config",
                "started_at",
                "finished_at",
                "state",
            ],
            vec![
                Param::Int(source),
                // a batch's name says nothing of its dataset: its source does
                Param::from("a name that is no dataset's"),
                Param::from("{}"),
                Param::from(NOW),
                Param::from(NOW),
                Param::from("done"),
            ],
        );
        (source, batch)
    };
    let (one_source, one_batch) = source_and_batch(&one_tree);
    let (two_source, two_batch) = source_and_batch(&two_tree);

    // four synthetic subjects with stacks, their own memberships closed so
    // the cohorts below are all they belong to
    let subjects: Vec<i64> = store
        .query(
            &format!(
                "SELECT DISTINCT se.subject_id FROM {} xa JOIN {} se ON se.id = xa.series_id \
                 WHERE xa.fingerprinted = 1 AND xa.excluded = 0 ORDER BY se.subject_id",
                store.qualified("stack_axis"),
                store.qualified("series")
            ),
            &[],
        )
        .unwrap()
        .iter()
        .map(|r| r.int(0).unwrap())
        .collect();
    let (a, b, c, d) = (subjects[0], subjects[1], subjects[2], subjects[3]);
    store
        .execute(
            &format!(
                "UPDATE {} SET left_at = '{NOW}', left_by = 'test' WHERE subject_id IN ({a}, {b}, {c}, {d}) AND left_at IS NULL",
                store.qualified("cohort_member")
            ),
            &[],
        )
        .unwrap();
    // a, b and c hold usable images, d only reformats
    let (sa, sb, sc, sd) = (
        stacks_of(store, a),
        stacks_of(store, b),
        stacks_of(store, c),
        stacks_of(store, d),
    );
    for s in [&sa, &sb, &sc] {
        dispose(store, s, "acquisition");
    }
    dispose(store, &sd, "reformat");
    // site-1 holds a's and b's files, site-2 c's and d's and a copy of one
    // of a's: a has files in both
    let set =
        |v: &[&Vec<i64>]| -> BTreeSet<i64> { v.iter().flat_map(|s| s.iter().copied()).collect() };
    nils_registry::location::record(store, one_source, &set(&[&sa, &sb]), NOW).unwrap();
    let mut two = set(&[&sc, &sd]);
    two.insert(sa[0]);
    nils_registry::location::record(store, two_source, &two, NOW).unwrap();
    // e and f are new: e has a clinical record and nothing else, f nothing
    // but an ID
    let subject = |store: &mut Store, code: &str| {
        one_id(
            store,
            "subject",
            &["code", "created_at"],
            vec![Param::from(code), Param::from(NOW)],
        )
    };
    let e = subject(store, "people-e");
    let f = subject(store, "people-f");
    let kind = store
        .query(
            &format!(
                "SELECT id FROM {} ORDER BY id",
                store.qualified("observation_type")
            ),
            &[],
        )
        .unwrap()[0]
        .int(0)
        .unwrap();
    one_id(
        store,
        "event",
        &[
            "subject_id",
            "observation_type_id",
            "event_date",
            "created_at",
        ],
        vec![
            Param::Int(e),
            Param::Int(kind),
            Param::from("2026-01-02"),
            Param::from(NOW),
        ],
    );
    // the cohorts: study-a fed by both datasets and one by hand, study-b
    // sharing a and holding f by hand
    let cohort = |store: &mut Store, name: &str| {
        one_id(
            store,
            "cohort",
            &["name", "owner", "created_at"],
            vec![Param::from(name), Param::from("test"), Param::from(NOW)],
        )
    };
    let study_a = cohort(store, "study-a");
    let study_b = cohort(store, "study-b");
    member(store, study_a, a, "digest", Some(one_batch), None);
    member(store, study_a, b, "digest", Some(one_batch), None);
    member(store, study_a, c, "digest", Some(two_batch), None);
    member(store, study_a, d, "digest", Some(two_batch), None);
    member(store, study_a, e, "manual", None, Some(REASON));
    member(store, study_b, a, "digest", Some(one_batch), None);
    member(
        store,
        study_b,
        f,
        "manual",
        None,
        Some("added after review"),
    );
    // the IDs, filed in the linkage store and kept beside the subjects as
    // every writer keeps them: a holds two types an answer may name and one
    // it may not; b, c and f one each
    let mut store_l = l.registry.open_linkage().unwrap();
    let mut file = |subject: i64, ty: &str, n: u8| {
        let (t, _) = linkage::ensure_id_type(&mut store_l, ty, None).unwrap();
        linkage::insert_identities(
            &mut store_l,
            &[NewIdentity {
                subject_id: subject,
                id_type_id: t.id,
                lookup: vec![n, n, n],
                ciphertext: Vec::new(),
                source: "csv",
                first_batch_id: None,
            }],
        )
        .unwrap();
    };
    file(a, "patient-id", 1);
    file(a, "study-x-id", 2);
    file(a, "personnummer", 3);
    file(b, "patient-id", 4);
    file(c, "patient-id", 5);
    file(f, "patient-id", 6);
    nils_registry::subject_types::refresh(l.registry.store(), &mut store_l, &[a, b, c, d, e, f])
        .unwrap();
    refresh(l);
    People {
        _dir: dir,
        a,
        b,
        c,
        d,
        e,
        f,
    }
}

/// The rows of a record answer, past `_key` and `_subject`, as JSON.
fn table_of(l: &mut Lab, text: &str) -> Vec<Vec<Value>> {
    let (_, answer) = common::ask_of(l, text);
    answer
        .rows
        .iter()
        .map(|r| {
            r.0.iter()
                .skip(2)
                .map(nils_ask::handle::cell_json)
                .collect()
        })
        .collect()
}

/// A count's subjects.
fn subjects_counted(l: &mut Lab, text: &str) -> i64 {
    let (_, answer) = common::ask_of(l, text);
    answer.rows[0].int(1).unwrap()
}

/// What a run says of the people under its answer, and its handle read
/// back.
fn people_of(l: &mut Lab, text: &str) -> Option<Subjects> {
    let scheme = Scheme::default();
    let scope = quasi();
    let out = run(
        &mut l.registry,
        Request {
            ask: parse(text).unwrap(),
            names: &l.catalog,
            scope: &scope,
            principal: "test",
            node: "test",
            pack_version: None,
            scheme: &scheme,
            bounds: bounds(),
            page_rows: 50,
            name: None,
            keep: false,
            after: None,
            limit: None,
            may_project_raw: false,
            purpose: None,
            reader: None,
        },
    )
    .unwrap_or_else(|e| panic!("{}: {e}", l.name));
    let kept = nils_ask::handle::get(l.registry.store(), out.handle.id)
        .unwrap()
        .unwrap();
    assert_eq!(
        kept.subjects, out.subjects,
        "{}: the handle keeps it",
        l.name
    );
    // and the preview says the same
    let s = Setting {
        names: &l.catalog,
        scope: &scope,
        scheme: &scheme,
        principal: "test",
        bounds: bounds(),
        values_cap: 50,
    };
    let p = affordance::preview(&mut l.registry, &parse(text).unwrap(), 2, &s, None)
        .unwrap_or_else(|e| panic!("{}: {e}", l.name));
    assert_eq!(p.subjects, out.subjects, "{}: the preview says it", l.name);
    out.subjects
}

fn members(cohorts: &str, by: &str) -> String {
    format!(
        r#"{{"ast_version": 1, "sets": {{
            "c": {{"grain": "cohort", "where": [["in", {{}}, ["field", {{}}, "name"], {cohorts}]]}},
            "m": {{"grain": "subject", "of": "c"}},
            "g": {{"grain": "group", "group": {{"of": "m", "by": [["field", {{}}, "{by}"]]}}}}}},
          "out": {{"set": "g", "level": "record", "columns": [["field", {{}}, "{by}"], ["field", {{}}, "_subjects"]]}}}}"#
    )
}

fn by_key(rows: Vec<Vec<Value>>) -> BTreeMap<String, i64> {
    rows.into_iter()
        .map(|r| {
            let key = match &r[0] {
                Value::Null => "null".to_string(),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (key, r[1].as_i64().unwrap())
        })
        .collect()
}

fn counts(pairs: &[(&str, i64)]) -> BTreeMap<String, i64> {
    pairs.iter().map(|(k, n)| (k.to_string(), *n)).collect()
}

fn subjects(distinct: i64, in_groups: i64) -> Option<Subjects> {
    Some(Subjects {
        distinct,
        in_groups,
        overlap: in_groups > distinct,
    })
}

/// Each field counts each person once where it should, a group where
/// people repeat says so in `subjects`, and one where they do not says
/// they do not.
#[test]
fn the_fields_count_each_person_once() {
    for mut l in labs() {
        let p = plant(&mut l);
        let study_a = r#"["study-a"]"#;
        // per site of a cohort: how its members joined
        let q = members(study_a, "joined_through");
        assert_eq!(
            by_key(table_of(&mut l, &q)),
            counts(&[("site-1", 2), ("site-2", 2), ("by_hand", 1)]),
            "{}",
            l.name
        );
        assert_eq!(people_of(&mut l, &q), subjects(5, 5), "{}", l.name);
        // by tier: every member once, reformats and a clinical record alone
        // as other data
        let q = members(study_a, "data_tier");
        assert_eq!(
            by_key(table_of(&mut l, &q)),
            counts(&[("usable_images", 3), ("other_data", 2)]),
            "{}",
            l.name
        );
        assert_eq!(people_of(&mut l, &q), subjects(5, 5), "{}", l.name);
        // by ID type: a under each of its two types, never under the type
        // no answer may name, and d and e under none
        let q = members(study_a, "id_types");
        assert_eq!(
            by_key(table_of(&mut l, &q)),
            counts(&[("patient-id", 3), ("study-x-id", 1), ("null", 2)]),
            "{}",
            l.name
        );
        assert_eq!(people_of(&mut l, &q), subjects(5, 6), "{}", l.name);
        // by dataset: a has files in both
        let q = members(study_a, "dataset");
        assert_eq!(
            by_key(table_of(&mut l, &q)),
            counts(&[("site-1", 2), ("site-2", 3), ("null", 1)]),
            "{}",
            l.name
        );
        assert_eq!(people_of(&mut l, &q), subjects(5, 6), "{}", l.name);
        // where people do not repeat: the members who joined through
        // site-2 (c, d) by ID type and by dataset
        let only_two = |by: &str| {
            format!(
                r#"{{"ast_version": 1, "sets": {{"c": {{"grain": "cohort", "where": [["=", {{}}, ["field", {{}}, "name"], "study-a"]]}},
                    "m": {{"grain": "subject", "of": "c", "where": [["=", {{}}, ["field", {{}}, "joined_through"], "site-2"]]}},
                    "g": {{"grain": "group", "group": {{"of": "m", "by": [["field", {{}}, "{by}"]]}}}}}},
                  "out": {{"set": "g", "level": "record", "columns": [["field", {{}}, "{by}"], ["field", {{}}, "_subjects"]]}}}}"#
            )
        };
        assert_eq!(
            people_of(&mut l, &only_two("id_types")),
            subjects(2, 2),
            "{}",
            l.name
        );
        assert_eq!(
            people_of(&mut l, &only_two("dataset")),
            subjects(2, 2),
            "{}",
            l.name
        );
        // people in two cohorts: a once
        let q = members(r#"["study-a", "study-b"]"#, "cohort.id");
        assert_eq!(people_of(&mut l, &q), subjects(6, 7), "{}", l.name);
        let both = r#"{"ast_version": 1, "sets": {"c": {"grain": "cohort", "where": [["in", {}, ["field", {}, "name"], ["study-a", "study-b"]]]},
            "m": {"grain": "subject", "of": "c"}}, "out": {"set": "m", "level": "count"}}"#;
        assert_eq!(subjects_counted(&mut l, both), 6, "{}", l.name);
        // unique people across all cohorts, and the registry's own
        let all = r#"{"ast_version": 1, "sets": {"c": {"grain": "cohort"}, "m": {"grain": "subject", "of": "c"}},
            "out": {"set": "m", "level": "count"}}"#;
        let in_any: i64 = {
            let store = l.registry.store();
            store
                .query(
                    &format!(
                        "SELECT COUNT(DISTINCT m.subject_id) FROM {} m JOIN {} s ON s.id = m.subject_id \
                         WHERE m.left_at IS NULL AND s.merged_into IS NULL",
                        store.qualified("cohort_member"),
                        store.qualified("subject")
                    ),
                    &[],
                )
                .unwrap()[0]
                .int(0)
                .unwrap()
        };
        assert_eq!(subjects_counted(&mut l, all), in_any, "{}", l.name);
        // the fields filter: one person each way
        let one = |l: &mut Lab, clause: &str| {
            subjects_counted(
                l,
                &format!(
                    r#"{{"ast_version": 1, "sets": {{"c": {{"grain": "cohort", "where": [["=", {{}}, ["field", {{}}, "name"], "study-a"]]}},
                        "m": {{"grain": "subject", "of": "c", "where": [{clause}]}}}},
                      "out": {{"set": "m", "level": "count"}}}}"#
                ),
            )
        };
        assert_eq!(
            one(
                &mut l,
                r#"["has", {}, ["field", {}, "id_types"], "study-x-id"]"#
            ),
            1
        );
        assert_eq!(
            one(
                &mut l,
                r#"["=", {}, ["field", {}, "id_types"], "patient-id"]"#
            ),
            3
        );
        assert_eq!(
            one(
                &mut l,
                r#"["in", {}, ["field", {}, "data_tier"], ["other_data", "ids_only"]]"#
            ),
            2
        );
        assert_eq!(
            one(
                &mut l,
                r#"["=", {}, ["field", {}, "joined_through"], "by_hand"]"#
            ),
            1
        );
        assert_eq!(
            one(
                &mut l,
                r#"["=", {}, ["field", {}, "joined_reason"], "list of 2026-11-05"]"#
            ),
            1
        );
        assert_eq!(
            one(&mut l, r#"["is_null", {}, ["field", {}, "joined_reason"]]"#),
            4
        );
        // the tiers of the three kinds of person, read per subject
        let tiers = table_of(
            &mut l,
            &format!(
                r#"{{"ast_version": 1, "sets": {{"s": {{"grain": "subject", "where": [["in", {{}}, ["field", {{}}, "id"], [{}, {}, {}, {}]]]}}}},
                  "out": {{"set": "s", "level": "record", "columns": [["field", {{}}, "id"], ["field", {{}}, "data_tier"], ["field", {{}}, "id_types"]]}}}}"#,
                p.a, p.d, p.e, p.f
            ),
        );
        let tiers: BTreeMap<i64, (Value, Value)> = tiers
            .into_iter()
            .map(|r| (r[0].as_i64().unwrap(), (r[1].clone(), r[2].clone())))
            .collect();
        assert_eq!(
            tiers[&p.a],
            (json!("usable_images"), json!("patient-id, study-x-id")),
            "{}",
            l.name
        );
        assert_eq!(
            tiers[&p.d],
            (json!("other_data"), Value::Null),
            "{}",
            l.name
        );
        assert_eq!(
            tiers[&p.e],
            (json!("other_data"), Value::Null),
            "{}",
            l.name
        );
        assert_eq!(
            tiers[&p.f],
            (json!("ids_only"), json!("patient-id")),
            "{}",
            l.name
        );
        // a session set reads its subject's tier
        let sessions = format!(
            r#"{{"ast_version": 1, "sets": {{"v": {{"grain": "session", "where": [["=", {{}}, ["field", {{}}, "subject.id"], {}]]}},
                "g": {{"grain": "group", "group": {{"of": "v", "by": [["field", {{}}, "subject.data_tier"]]}}}}}},
              "out": {{"set": "g", "level": "record", "columns": [["field", {{}}, "subject.data_tier"], ["field", {{}}, "_subjects"]]}}}}"#,
            p.d
        );
        assert_eq!(
            by_key(table_of(&mut l, &sessions)),
            counts(&[("other_data", 1)]),
            "{}",
            l.name
        );
        // a group over rows with no subject says nothing of people
        let cohorts = r#"{"ast_version": 1, "sets": {"c": {"grain": "cohort"},
            "g": {"grain": "group", "group": {"of": "c", "by": [["field", {}, "name"]]}}},
          "out": {"set": "g", "level": "record", "columns": [["field", {}, "name"]]}}"#;
        assert_eq!(people_of(&mut l, cohorts), None, "{}", l.name);
        let _ = (p.b, p.c);
    }
}

fn refused(l: &mut Lab, text: &str) -> Vec<nils_ask::Issue> {
    match prepare(parse(text).unwrap(), &l.catalog, &quasi()) {
        Err(AskError::Invalid(issues)) => issues,
        Ok(_) => panic!("{}: accepted {text}", l.name),
        Err(e) => panic!("{}: {e}", l.name),
    }
}

/// A misspelt tier, a dataset no member joined through, an ID type no
/// answer may name, and a membership's field where there is no membership,
/// are refused with what to write.
#[test]
fn the_fields_refuse_what_they_cannot_answer() {
    for mut l in labs() {
        plant(&mut l);
        let on_members = |clause: &str| {
            format!(
                r#"{{"ast_version": 1, "sets": {{"c": {{"grain": "cohort"}}, "m": {{"grain": "subject", "of": "c", "where": [{clause}]}}}},
                  "out": {{"set": "m", "level": "count"}}}}"#
            )
        };
        for (clause, said) in [
            (
                r#"["=", {}, ["field", {}, "data_tier"], "usable"]"#,
                "usable is not a tier",
            ),
            (
                r#"["=", {}, ["field", {}, "joined_through"], "site-9"]"#,
                "site-9 is not a dataset a member joined through",
            ),
            (
                r#"["has", {}, ["field", {}, "id_types"], "personnummer"]"#,
                "personnummer is not an ID type an answer may name",
            ),
        ] {
            let issues = refused(&mut l, &on_members(clause));
            assert!(
                issues
                    .iter()
                    .any(|i| i.code == Code::UnknownValue && i.message.starts_with(said)),
                "{}: {clause}: {issues:?}",
                l.name
            );
        }
        // how a member joined is the membership's: a subject set drawn of
        // no cohort set has none
        let issues = refused(
            &mut l,
            r#"{"ast_version": 1, "sets": {"s": {"grain": "subject", "where": [["=", {}, ["field", {}, "joined_through"], "by_hand"]]}},
              "out": {"set": "s", "level": "count"}}"#,
        );
        assert!(
            issues.iter().any(|i| i.code == Code::UnknownField
                && i.message
                    .contains("carried by a subject set drawn of a cohort set")),
            "{}: {issues:?}",
            l.name
        );
    }
}

/// A group of a cohort's scans by dataset, written as text, reads its stack
/// set with the default clause; a member whose only stacks are reformats
/// drops out of it, and the diagnosis says so with the number; where no
/// member drops, or the question names every kind, it says nothing.
#[test]
fn a_default_clause_that_drops_people_is_warned_of() {
    for mut l in labs() {
        plant(&mut l);
        let scheme = Scheme::default();
        let scope = quasi();
        let per_site = |cohort: &str, stacks_where: &str, level: &str| {
            format!(
                r#"{{"ast_version": 1, "sets": {{"c": {{"grain": "cohort", "where": [["=", {{}}, ["field", {{}}, "name"], "{cohort}"]]}},
                    "m": {{"grain": "subject", "of": "c"}},
                    "scans": {{"grain": "stack", "of": "m"{stacks_where}}},
                    "g": {{"grain": "group", "group": {{"of": "scans", "by": [["field", {{}}, "dataset"]]}}}}}},
                  "out": {{"set": "g", "level": "{level}", "columns": [["field", {{}}, "dataset"], ["field", {{}}, "_subjects"]]}}}}"#
            )
        };
        let warned = |l: &mut Lab, text: &str| -> Vec<nils_ask::Issue> {
            let s = Setting {
                names: &l.catalog,
                scope: &scope,
                scheme: &scheme,
                principal: "test",
                bounds: bounds(),
                values_cap: 50,
            };
            let drafted = affordance::draft(&mut l.registry, text, &s, None)
                .unwrap_or_else(|e| panic!("{}: {e}", l.name));
            assert!(
                drafted.diagnosis.valid,
                "{}: {:?}",
                l.name, drafted.diagnosis.issues
            );
            drafted
                .diagnosis
                .warnings
                .into_iter()
                .filter(|w| w.code == Code::PeopleDroppedByDefault)
                .collect()
        };
        // d holds only reformats: the default clause drops one person
        let w = warned(&mut l, &per_site("study-a", "", "record"));
        assert_eq!(w.len(), 1, "{}: {w:?}", l.name);
        assert_eq!(w[0].path, "sets.scans", "{}", l.name);
        assert_eq!(w[0].dropped, Some(1), "{}", l.name);
        assert_eq!(
            w[0].next,
            nils_ask::diagnose::PEOPLE_DROPPED_NEXT,
            "{}",
            l.name
        );
        assert!(
            w[0].message.contains("1 of the 4 people"),
            "{}: {}",
            l.name,
            w[0].message
        );
        let as_json = serde_json::to_value(&w[0]).unwrap();
        assert_eq!(as_json["code"], "people_dropped_by_default", "{}", l.name);
        assert_eq!(as_json["dropped"], 1, "{}", l.name);
        // a count of the same people warns too
        let counted = r#"{"ast_version": 1, "sets": {"c": {"grain": "cohort", "where": [["=", {}, ["field", {}, "name"], "study-a"]]},
                "m": {"grain": "subject", "of": "c"}, "scans": {"grain": "stack", "of": "m"}},
              "out": {"set": "scans", "level": "count"}}"#;
        assert_eq!(warned(&mut l, counted).len(), 1, "{}", l.name);
        // quiet: study-b's members all hold usable images where they hold
        // stacks; the question names every kind; a list of stacks
        assert!(
            warned(&mut l, &per_site("study-b", "", "record")).is_empty(),
            "{}",
            l.name
        );
        let every = r#", "where": [["in", {}, ["axis", {}, "disposition"], ["acquisition", "scanner_derived", "reformat", "scout", "working_scan", "display_composite"]]]"#;
        assert!(
            warned(&mut l, &per_site("study-a", every, "record")).is_empty(),
            "{}",
            l.name
        );
        let listed = r#"{"ast_version": 1, "sets": {"c": {"grain": "cohort", "where": [["=", {}, ["field", {}, "name"], "study-a"]]},
            "m": {"grain": "subject", "of": "c"}, "scans": {"grain": "stack", "of": "m"}},
          "out": {"set": "scans", "level": "record"}}"#;
        assert!(warned(&mut l, listed).is_empty(), "{}", l.name);
    }
}

/// The catalog: each cohort's ways in, tiers and shared members, the
/// registry's people once each by tier, each dataset's people, the ID types
/// an answer may name, and a line for each new field.
#[test]
fn the_catalog_counts_people_once() {
    for mut l in labs() {
        let p = plant(&mut l);
        let doc = l.catalog.document(&Scope::default());
        let cohort = |name: &str| -> Value {
            doc["cohorts"]
                .as_array()
                .unwrap()
                .iter()
                .find(|c| c["name"] == name)
                .cloned()
                .unwrap_or_else(|| panic!("{}: no {name}", l.name))
        };
        let a = cohort("study-a");
        assert_eq!(a["members"], 5, "{}", l.name);
        assert_eq!(
            a["joined"],
            json!([
                {"through": "site-1", "members": 2},
                {"through": "site-2", "members": 2},
                {"through": "by_hand", "members": 1, "reason": REASON},
            ]),
            "{}",
            l.name
        );
        assert_eq!(
            a["tiers"],
            json!({"ids_only": 0, "other_data": 2, "usable_images": 3}),
            "{}",
            l.name
        );
        assert_eq!(
            a["shared"],
            json!([{"cohort": "study-b", "members": 1}]),
            "{}",
            l.name
        );
        let b = cohort("study-b");
        assert_eq!(b["members"], 2, "{}", l.name);
        assert_eq!(
            b["joined"],
            json!([
                {"through": "by_hand", "members": 1, "reason": "added after review"},
                {"through": "site-1", "members": 1},
            ]),
            "{}",
            l.name
        );
        assert_eq!(
            b["tiers"],
            json!({"ids_only": 1, "other_data": 0, "usable_images": 1}),
            "{}",
            l.name
        );
        assert_eq!(
            b["shared"],
            json!([{"cohort": "study-a", "members": 1}]),
            "{}",
            l.name
        );
        // every cohort's tiers and ways in sum to its members
        for c in doc["cohorts"].as_array().unwrap() {
            let t = &c["tiers"];
            let tiers = t["ids_only"].as_i64().unwrap()
                + t["other_data"].as_i64().unwrap()
                + t["usable_images"].as_i64().unwrap();
            let joined: i64 = c["joined"]
                .as_array()
                .unwrap()
                .iter()
                .map(|j| j["members"].as_i64().unwrap())
                .sum();
            assert_eq!(tiers, c["members"].as_i64().unwrap(), "{}: {c}", l.name);
            assert_eq!(joined, c["members"].as_i64().unwrap(), "{}: {c}", l.name);
        }
        // the registry's people, each once, held against the rows: a tier
        // read straight from the tables
        let expected = tiers_read_directly(l.registry.store());
        let total: i64 = expected.values().sum();
        assert_eq!(doc["subjects"]["distinct"], total, "{}", l.name);
        for (tier, n) in &expected {
            assert_eq!(doc["subjects"]["tiers"][tier], *n, "{}: {tier}", l.name);
        }
        assert!(
            expected["ids_only"] >= 1 && expected["other_data"] >= 2,
            "{}: {expected:?}",
            l.name
        );
        // each dataset's people: a in both
        assert_eq!(
            doc["dataset_subjects"],
            json!([{"name": "site-1", "subjects": 2}, {"name": "site-2", "subjects": 3}]),
            "{}",
            l.name
        );
        // the ID types an answer may name, never the one it may not
        let types: Vec<&str> = doc["id_types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert!(
            types.contains(&"study-x-id") && types.contains(&"patient-id"),
            "{}: {types:?}",
            l.name
        );
        assert!(!types.contains(&"personnummer"), "{}: {types:?}", l.name);
        // a line for each new field
        let page = l.catalog.page("subject", &Scope::default(), None, 1 << 20);
        for field in ["data_tier", "id_types", "joined_through", "joined_reason"] {
            let f = page
                .fields
                .iter()
                .find(|f| f["path"] == field)
                .unwrap_or_else(|| panic!("{}: no {field}", l.name));
            assert!(
                !f["description"].as_str().unwrap().is_empty(),
                "{}: {field}",
                l.name
            );
        }
        let _ = p;
    }
}

/// The tiers of every subject read straight from the tables, as the pack's
/// default counts images: a fingerprinted stack the pack did not rule out
/// whose disposition is acquisition or scanner_derived, or none yet.
fn tiers_read_directly(store: &mut Store) -> BTreeMap<String, i64> {
    let q = |t: &str| store.qualified(t);
    let sql = format!(
        "SELECT CASE \
           WHEN EXISTS (SELECT 1 FROM {series} se JOIN {stack} st ON st.series_id = se.id \
              JOIN {fp} f ON f.stack_id = st.id \
              WHERE se.subject_id = su.id \
              AND NOT EXISTS (SELECT 1 FROM {ax} x WHERE x.stack_id = st.id AND x.axis = 'disposition' AND x.value = 'excluded') \
              AND (EXISTS (SELECT 1 FROM {ax} x WHERE x.stack_id = st.id AND x.axis = 'disposition' AND x.value IN ('acquisition', 'scanner_derived')) \
                   OR NOT EXISTS (SELECT 1 FROM {ax} x WHERE x.stack_id = st.id AND x.axis = 'disposition'))) THEN 'usable_images' \
           WHEN EXISTS (SELECT 1 FROM {series} se JOIN {stack} st ON st.series_id = se.id WHERE se.subject_id = su.id) \
             OR EXISTS (SELECT 1 FROM {event} e WHERE e.subject_id = su.id AND e.superseded_by IS NULL) \
             OR EXISTS (SELECT 1 FROM {sd} d WHERE d.subject_id = su.id AND d.superseded_by IS NULL) \
             OR su.birth_date IS NOT NULL OR NULLIF(su.sex, '') IS NOT NULL OR su.deceased_at IS NOT NULL THEN 'other_data' \
           ELSE 'ids_only' END, COUNT(*) FROM {subject} su WHERE su.merged_into IS NULL GROUP BY 1",
        series = q("series"),
        stack = q("stack"),
        fp = q("stack_fingerprint"),
        ax = q("classification_axis"),
        event = q("event"),
        sd = q("subject_disease"),
        subject = q("subject"),
    );
    let mut out: BTreeMap<String, i64> = ["ids_only", "other_data", "usable_images"]
        .iter()
        .map(|t| (t.to_string(), 0))
        .collect();
    for r in store.query(&sql, &[]).unwrap() {
        out.insert(r.text(0).unwrap().to_string(), r.int(1).unwrap());
    }
    out
}

/// The ID types follow the linkage store through a merge and a purge.
#[test]
fn the_id_types_follow_a_merge_and_a_purge() {
    for mut l in labs() {
        let p = plant(&mut l);
        let keys = nils_registry::Subkeys::derive(&l.registry.pseudonym_key().unwrap());
        let mut store_l = l.registry.open_linkage().unwrap();
        // f merged into c: c holds f's ID type and f's code
        nils_registry::merge::merge(
            l.registry.store(),
            &mut store_l,
            &keys,
            &nils_registry::merge::Ask {
                canonical: p.c,
                alias: p.f,
                why: "one person",
                actor: "test",
                job_id: None,
                place_id: None,
            },
        )
        .unwrap();
        let types = |l: &mut Lab, s: i64| {
            nils_registry::subject_types::of_subject(l.registry.store(), s).unwrap()
        };
        assert_eq!(
            types(&mut l, p.c),
            vec!["patient-id", "subject-code"],
            "{}",
            l.name
        );
        assert!(types(&mut l, p.f).is_empty(), "{}", l.name);
        // a's identities purged: its types go with them
        linkage::purge(&mut store_l, Some(p.a)).unwrap();
        nils_registry::subject_types::refresh(l.registry.store(), &mut store_l, &[p.a]).unwrap();
        assert!(types(&mut l, p.a).is_empty(), "{}", l.name);
        // made whole again from the linkage store, the same rows
        let before: Vec<(i64, String)> = all_types(l.registry.store());
        nils_registry::subject_types::rebuild(l.registry.store(), &mut store_l).unwrap();
        assert_eq!(all_types(l.registry.store()), before, "{}", l.name);
        let _ = (p.b, p.d, p.e);
    }
}

fn all_types(store: &mut Store) -> Vec<(i64, String)> {
    let sql = format!(
        "SELECT subject_id, id_type FROM {} ORDER BY subject_id, id_type",
        store.qualified("subject_id_type")
    );
    store
        .query(&sql, &[])
        .unwrap()
        .iter()
        .map(|r| (r.int(0).unwrap(), r.text(1).unwrap().to_string()))
        .collect()
}

/// The worked questions of the assistant's notes, as YAML text, word for
/// word: each drafts valid and answers what the notes say it answers.
#[test]
fn the_worked_questions_answer_as_written() {
    let per_site = "ast_version: 1
sets:
  c: {grain: cohort, where: [[\"=\", {}, [\"field\", {}, \"name\"], \"study-a\"]]}
  m: {grain: subject, of: c}
  g: {grain: group, group: {of: m, by: [[\"field\", {}, \"joined_through\"]]}}
out:
  set: g
  level: record
  columns: [[\"field\", {}, \"joined_through\"], [\"field\", {}, \"_subjects\"]]
";
    let by_tier = per_site.replace("joined_through", "data_tier");
    let by_type = per_site.replace("joined_through", "id_types");
    let two_cohorts = "ast_version: 1
sets:
  c:
    grain: cohort
    where: [[\"in\", {}, [\"field\", {}, \"name\"], [\"study-a\", \"study-b\"]]]
    bind: {cohort: [\"field\", {}, \"name\"]}
  m: {grain: subject, of: c}
  g: {grain: group, group: {of: m, by: [[\"field\", {}, \"c.cohort\"]]}}
out:
  set: g
  level: record
  columns: [[\"field\", {}, \"c.cohort\"], [\"field\", {}, \"_subjects\"]]
";
    let in_both = "ast_version: 1
sets:
  ca: {grain: cohort, where: [[\"=\", {}, [\"field\", {}, \"name\"], \"study-a\"]]}
  cb: {grain: cohort, where: [[\"=\", {}, [\"field\", {}, \"name\"], \"study-b\"]]}
  a: {grain: subject, of: ca}
  b: {grain: subject, of: cb}
  both: {grain: subject, algebra: {op: intersect, sets: [a, b]}}
out: {set: both, level: count}
";
    let unique = "ast_version: 1
sets:
  c: {grain: cohort}
  m: {grain: subject, of: c}
out: {set: m, level: count}
";
    for mut l in labs() {
        plant(&mut l);
        let scheme = Scheme::default();
        let scope = quasi();
        for text in [per_site, &by_tier, &by_type, two_cohorts, in_both, unique] {
            let s = Setting {
                names: &l.catalog,
                scope: &scope,
                scheme: &scheme,
                principal: "test",
                bounds: bounds(),
                values_cap: 50,
            };
            let drafted = affordance::draft(&mut l.registry, text, &s, None)
                .unwrap_or_else(|e| panic!("{}: {e}\n{text}", l.name));
            assert!(
                drafted.diagnosis.valid,
                "{}: {:?}\n{text}",
                l.name, drafted.diagnosis.issues
            );
            assert!(
                drafted.repairs.is_empty(),
                "{}: {:?}",
                l.name,
                drafted.repairs
            );
        }
        assert_eq!(
            by_key(table_of(&mut l, per_site)),
            counts(&[("site-1", 2), ("site-2", 2), ("by_hand", 1)]),
            "{}",
            l.name
        );
        assert_eq!(people_of(&mut l, per_site), subjects(5, 5), "{}", l.name);
        assert_eq!(people_of(&mut l, &by_tier), subjects(5, 5), "{}", l.name);
        assert_eq!(people_of(&mut l, &by_type), subjects(5, 6), "{}", l.name);
        assert_eq!(
            by_key(table_of(&mut l, two_cohorts)),
            counts(&[("study-a", 5), ("study-b", 2)]),
            "{}",
            l.name
        );
        assert_eq!(people_of(&mut l, two_cohorts), subjects(6, 7), "{}", l.name);
        assert_eq!(subjects_counted(&mut l, in_both), 1, "{}", l.name);
        // a count's rows are memberships and its subjects people: a person
        // in two cohorts is two rows and one subject
        let (_, answer) = common::ask_of(&mut l, unique);
        let (rows, people) = (
            answer.rows[0].int(0).unwrap(),
            answer.rows[0].int(1).unwrap(),
        );
        assert!(rows > people, "{}: {rows} rows, {people} people", l.name);
    }
}
