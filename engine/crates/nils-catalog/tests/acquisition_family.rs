// SPDX-License-Identifier: AGPL-3.0-only

//! The stack field `acquisition_family` is the reading the scans doors
//! give, stack for stack.
//!
//! The doors read a stack's family with
//! `nils_classify::family::families_of`: the routes' evidence, the
//! decisions in force over it, and the provenance. A question reads the
//! same from a table that reading fills (`stack_family`), brought up to
//! date before the first statement that reads it. So the two are held
//! against each other here over a whole synthetic registry, on both
//! backends, with stacks of every kind planted by the place `i` of a stack
//! among those a stack set sees:
//!
//! - `i % 10 == 0`: the SWI route's evidence, provenance `RawRecon`;
//! - `i % 10 == 1`: SyMRI's route's evidence, provenance `SyMRI`;
//! - `i % 10 == 2`: no evidence, provenance `EPIMix`;
//! - `i % 10 == 3`: STAGE's route's evidence and then the SWI's;
//! - `i % 10 == 4`: no evidence, provenance `STAGE`;
//! - the rest: no evidence, provenance `RawRecon` or none.
//!
//! and decisions of every standing: one that contradicts a route, one on a
//! series, one that decides a provenance, one withdrawn, one staged and
//! not committed.

mod common;

use std::collections::{BTreeMap, HashMap};

use common::{Lab, quasi, replant};
use nils_ask::affordance::{self, Setting};
use nils_ask::exec::Bounds;
use nils_ask::parse;
use nils_classify::family::{self, MARK_KEY};
use nils_registry::schema::table;
use nils_registry::session::Scheme;
use nils_registry::store::{Insert, Param};
use serde_json::{Value, json};

fn labs() -> Vec<Lab> {
    common::labs("nils_acq_family_test")
}

fn bounds() -> Bounds {
    Bounds {
        timeout_ms: 20_000,
        max_rows: 5_000,
        max_bytes: 4 * 1024 * 1024,
    }
}

/// The stacks a stack set sees, with the evidence and the provenances
/// planted.
fn plant(l: &mut Lab) -> Vec<i64> {
    replant(l, "provenance", |i| match i % 10 {
        0 => Some("RawRecon"),
        1 => Some("SyMRI"),
        2 => Some("EPIMix"),
        4 => Some("STAGE"),
        5 | 6 => Some("RawRecon"),
        _ => None,
    });
    let stacks = common::stacks_seen(l);
    let mut rows: Vec<Vec<Param>> = Vec::new();
    let mut said = |stack: i64, route: &str, axis: &str, value: &str| {
        rows.push(vec![
            Param::Int(stack),
            Param::from(axis),
            Param::from(value),
            Param::from("stated"),
            Param::Double(0.9),
            Param::from(route),
            Param::from("planted"),
            Param::from("test"),
        ]);
    };
    for (i, stack) in stacks.iter().enumerate() {
        match i % 10 {
            0 => said(*stack, "swi", "base", "T2starw"),
            1 => said(*stack, "symri", "base", "T1w"),
            3 => {
                said(*stack, "stage", "base", "T1w");
                said(*stack, "swi", "base", "T2starw");
            }
            _ => {}
        }
    }
    l.registry
        .store()
        .insert(
            &Insert::new(
                table("classification_evidence"),
                &[
                    "stack_id",
                    "axis",
                    "value",
                    "tier",
                    "confidence",
                    "rule_set",
                    "rule",
                    "source",
                ],
            ),
            &rows,
        )
        .unwrap();
    stacks
}

/// A decision written as a door writes one: in force unless `standing`
/// says withdrawn or staged.
fn decide(l: &mut Lab, scope: &str, reference: i64, axis: &str, value: &str, standing: &str) {
    let now = "2026-01-01T00:00:00Z";
    let at = |on: bool| if on { Param::from(now) } else { Param::Null };
    l.registry
        .store()
        .insert(
            &Insert::new(
                table("decision"),
                &[
                    "scope",
                    "ref",
                    "axis",
                    "value",
                    "actor",
                    "author_kind",
                    "decided_at",
                    "withdrawn_at",
                    "staged_at",
                ],
            ),
            &[vec![
                Param::from(scope),
                Param::from(reference.to_string().as_str()),
                Param::from(axis),
                Param::from(value),
                Param::from("a person"),
                Param::from("person"),
                Param::from(now),
                at(standing == "withdrawn"),
                at(standing == "staged"),
            ]],
        )
        .unwrap();
}

fn stacks_where(clauses: Value, level: &str, columns: Value) -> String {
    json!({
        "ast_version": 1,
        "name": "families",
        "sets": {"scans": {"grain": "stack", "where": clauses}},
        "out": {"set": "scans", "level": level, "columns": columns}
    })
    .to_string()
}

/// A count through a door that runs a question, which brings the kept
/// families up to date first.
fn counted(l: &mut Lab, clauses: Value) -> i64 {
    let scope = quasi();
    let scheme = Scheme::default();
    let s = Setting {
        names: &l.catalog,
        scope: &scope,
        scheme: &scheme,
        principal: "author",
        bounds: bounds(),
        values_cap: 50,
    };
    let ask = parse(&stacks_where(clauses, "count", json!([]))).unwrap();
    affordance::count_rows(&mut l.registry, &ask, &s, None)
        .unwrap_or_else(|e| panic!("{}: {e}", l.name))
        .unwrap()
}

fn family_is(value: &str) -> Value {
    json!([["=", {}, ["field", {}, "acquisition_family"], value]])
}

/// Each stack's family as a question reads it, the stacks of none left
/// out, after a door brought the kept families up to date.
fn asked(l: &mut Lab) -> BTreeMap<i64, String> {
    let named = counted(
        l,
        json!([["not_null", {}, ["field", {}, "acquisition_family"]]]),
    );
    let text = stacks_where(
        json!([["not_null", {}, ["field", {}, "acquisition_family"]]]),
        "record",
        json!([["field", {}, "id"], ["field", {}, "acquisition_family"]]),
    );
    let (_, a) = common::ask_of(l, &text);
    assert_eq!(a.rows.len() as i64, named, "{}", l.name);
    let n = a.rows[0].0.len();
    a.rows
        .iter()
        .map(|r| (r.int(n - 2).unwrap(), r.text(n - 1).unwrap().to_string()))
        .collect()
}

/// Each stack's family as the scans doors read it: the one reading, with
/// the provenance the first of the stack's rows that holds a value.
fn the_doors(l: &mut Lab, stacks: &[i64]) -> BTreeMap<i64, String> {
    let pack = l.catalog.pack_in_force().cloned();
    let store = l.registry.store();
    let mut provenance: HashMap<i64, String> = HashMap::new();
    let sql = format!(
        "SELECT stack_id, value FROM {} WHERE axis = 'provenance' AND value IS NOT NULL ORDER BY id",
        store.qualified("classification_axis")
    );
    for r in store.query(&sql, &[]).unwrap() {
        provenance
            .entry(r.int(0).unwrap())
            .or_insert_with(|| r.text(1).unwrap().to_string());
    }
    family::families_of(store, pack.as_ref(), Some(stacks), &|s| {
        provenance.get(&s).cloned()
    })
    .unwrap()
    .into_iter()
    .map(|(stack, f)| (stack, f.to_string()))
    .collect()
}

#[test]
fn a_question_reads_the_family_the_scans_doors_give_for_every_stack() {
    for mut l in labs() {
        let stacks = plant(&mut l);
        assert!(stacks.len() >= 40, "{}: {}", l.name, stacks.len());
        let series_of = |l: &mut Lab, stack: i64| {
            let store = l.registry.store();
            let sql = format!(
                "SELECT series_id FROM {} WHERE id = {stack}",
                store.qualified("stack")
            );
            store.query(&sql, &[]).unwrap()[0].int(0).unwrap()
        };
        // a provenance decided on a plain stack, a route's stack whose
        // series was decided against the route (its provenance still
        // names the family), a decision withdrawn and one only staged
        decide(&mut l, "stack", stacks[5], "provenance", "SWIRecon", "");
        let series = series_of(&mut l, stacks[31]);
        decide(&mut l, "series", series, "base", "T2w", "");
        decide(&mut l, "stack", stacks[10], "base", "T1w", "withdrawn");
        decide(&mut l, "stack", stacks[20], "base", "T1w", "staged");

        // the registry was never asked: nothing is kept, and the first
        // question fills the table
        let kept = nils_registry::home::get_meta(l.registry.store(), MARK_KEY).unwrap();
        assert_eq!(kept, None, "{}", l.name);
        let began = std::time::Instant::now();
        let ours = asked(&mut l);
        let first = began.elapsed();
        let theirs = the_doors(&mut l, &stacks);
        assert_eq!(ours, theirs, "{}", l.name);
        // every family is there, and the stacks the plan names
        for f in ["swi", "symri", "mix", "stage"] {
            assert!(ours.values().any(|v| v == f), "{}: no {f}", l.name);
        }
        assert_eq!(ours.get(&stacks[0]).map(String::as_str), Some("swi"));
        assert_eq!(ours.get(&stacks[1]).map(String::as_str), Some("symri"));
        assert_eq!(ours.get(&stacks[2]).map(String::as_str), Some("mix"));
        assert_eq!(ours.get(&stacks[3]).map(String::as_str), Some("stage"));
        assert_eq!(ours.get(&stacks[4]).map(String::as_str), Some("stage"));
        assert_eq!(ours.get(&stacks[5]).map(String::as_str), Some("swi"));
        assert_eq!(ours.get(&stacks[6]), None, "{}", l.name);
        assert_eq!(ours.get(&stacks[10]).map(String::as_str), Some("swi"));
        assert_eq!(ours.get(&stacks[20]).map(String::as_str), Some("swi"));
        // a clause counts what the doors say, value by value, and the
        // stacks of no family are the rest
        for f in ["swi", "symri", "mix", "stage"] {
            let n = theirs.values().filter(|v| *v == f).count() as i64;
            assert_eq!(counted(&mut l, family_is(f)), n, "{}: {f}", l.name);
        }
        let none = counted(
            &mut l,
            json!([["is_null", {}, ["field", {}, "acquisition_family"]]]),
        );
        assert_eq!(none, (stacks.len() - theirs.len()) as i64, "{}", l.name);
        // a stack of no family reads `none`, a value like the others: the
        // same stacks as no value, and a clause that leaves a family out
        // keeps them (2026-11-29: `not an SWI's image` had dropped every
        // stack of no family)
        assert_eq!(counted(&mut l, family_is("none")), none, "{}", l.name);
        let swi = theirs.values().filter(|v| *v == "swi").count() as i64;
        let all = stacks.len() as i64;
        for not_swi in [
            json!([["<>", {}, ["field", {}, "acquisition_family"], "swi"]]),
            json!([["not_in", {}, ["field", {}, "acquisition_family"], ["swi"]]]),
            json!([[
                "not",
                {},
                ["=", {}, ["field", {}, "acquisition_family"], "swi"]
            ]]),
        ] {
            assert_eq!(
                counted(&mut l, not_swi.clone()),
                all - swi,
                "{}: {not_swi}",
                l.name
            );
        }
        assert_eq!(
            counted(
                &mut l,
                json!([["not_null", {}, ["field", {}, "acquisition_family"]]])
            ),
            theirs.len() as i64,
            "{}",
            l.name
        );

        // asked again with nothing moved, the table is read as it is
        let mark = nils_registry::home::get_meta(l.registry.store(), MARK_KEY).unwrap();
        assert!(mark.is_some(), "{}", l.name);
        let pack = l.catalog.pack_in_force().cloned();
        let again = family::refresh(l.registry.store(), pack.as_ref()).unwrap();
        assert!(!again.rebuilt, "{}", l.name);

        // a person corrects a scan against its route: the doors say so at
        // once, and so does the next question
        let swi_before = counted(&mut l, family_is("swi"));
        decide(&mut l, "stack", stacks[0], "base", "T1w", "");
        let theirs = the_doors(&mut l, &stacks);
        assert_eq!(theirs.get(&stacks[0]), None, "{}", l.name);
        assert_eq!(
            counted(&mut l, family_is("swi")),
            swi_before - 1,
            "{}",
            l.name
        );
        let ours = asked(&mut l);
        assert_eq!(ours, theirs, "{}", l.name);
        assert_eq!(ours.get(&stacks[0]), None, "{}", l.name);
        // and a sort that writes evidence is seen as a decision is
        let store = l.registry.store();
        let sql = format!(
            "DELETE FROM {} WHERE stack_id = {} AND rule_set = 'symri'",
            store.qualified("classification_evidence"),
            stacks[11]
        );
        store.execute(&sql, &[]).unwrap();
        replant(&mut l, "provenance", |i| match i % 10 {
            0 => Some("RawRecon"),
            1 if i != 11 => Some("SyMRI"),
            2 => Some("EPIMix"),
            4 => Some("STAGE"),
            5 | 6 => Some("RawRecon"),
            _ => None,
        });
        // the test's own writes move no mark a sort would: say so as a
        // sort does, by a new evidence row
        l.registry
            .store()
            .insert(
                &Insert::new(
                    table("classification_evidence"),
                    &[
                        "stack_id",
                        "axis",
                        "value",
                        "tier",
                        "confidence",
                        "rule_set",
                        "rule",
                        "source",
                    ],
                ),
                &[vec![
                    Param::Int(stacks[11]),
                    Param::from("base"),
                    Param::from("T1w"),
                    Param::from("stated"),
                    Param::Double(0.9),
                    Param::from("anatomy"),
                    Param::from("planted"),
                    Param::from("test"),
                ]],
            )
            .unwrap();
        let theirs = the_doors(&mut l, &stacks);
        assert_eq!(theirs.get(&stacks[11]), None, "{}", l.name);
        assert_eq!(asked(&mut l), theirs, "{}", l.name);

        // how long the whole table takes to make, for the record
        let began = std::time::Instant::now();
        let made = family::rebuild(l.registry.store(), pack.as_ref()).unwrap();
        eprintln!(
            "{}: {} stacks seen, {} of a family; the first question {:?}, a rebuild {:?}",
            l.name,
            stacks.len(),
            made.stacks,
            first,
            began.elapsed()
        );
    }
}

#[test]
fn the_catalog_lists_the_family_field_with_its_values() {
    for l in labs() {
        let f = l
            .catalog
            .fields
            .get(&("stack".to_string(), "acquisition_family".to_string()))
            .unwrap_or_else(|| panic!("{}: no such field", l.name));
        assert_eq!(
            f.values,
            ["symri", "swi", "mix", "stage", "none"],
            "{}",
            l.name
        );
        assert_eq!(f.type_, "text", "{}", l.name);
        for word in [
            "swi",
            "symri",
            "mix",
            "stage",
            "none",
            "provenance",
            "RawRecon",
        ] {
            assert!(f.description.contains(word), "{}: {word}", l.name);
        }
        let served = serde_json::to_value(f).unwrap();
        assert_eq!(
            served["values"],
            json!(["symri", "swi", "mix", "stage", "none"]),
            "{}",
            l.name
        );
        // no other field lists values but the subject's tier and ID types
        // (2026-12-06), whose values are the engine's own too
        let listed: Vec<String> = l
            .catalog
            .fields
            .values()
            .filter(|f| !f.values.is_empty())
            .map(|f| format!("{}.{}", f.level, f.path))
            .collect();
        assert_eq!(
            listed,
            [
                "stack.acquisition_family",
                "subject.data_tier",
                "subject.id_types"
            ],
            "{}",
            l.name
        );
    }
}

/// 2026-11-29: a question that asked for the stacks of no family with
/// `is_null` read it as "not known" and said so. Read as text, `is_null`
/// on the field is `= none` and `not_null` is `<> none`, said as readings,
/// also inside an `or`; the stored clauses count what the written ones did.
#[test]
fn no_value_of_the_family_is_read_as_none() {
    for mut l in labs() {
        plant(&mut l);
        let field = || json!(["field", {}, "acquisition_family"]);
        let text = stacks_where(
            json!([
                [
                    "or",
                    {},
                    ["is_null", {}, field()],
                    ["=", {}, field(), "mix"]
                ],
                ["not_null", {}, ["field", {}, "id"]]
            ]),
            "count",
            json!([]),
        );
        let (read, repairs) = nils_ask::parse_read(&text, &l.catalog).unwrap();
        let absent: Vec<_> = repairs
            .iter()
            .filter_map(|r| r.read.as_ref().map(|x| (r, x)))
            .filter(|(_, x)| x.kind == "absent")
            .collect();
        assert_eq!(absent.len(), 1, "{}: {repairs:?}", l.name);
        let (r, x) = absent[0];
        assert_eq!(r.path, "sets.scans.where[0][2]", "{}", l.name);
        assert_eq!(
            (x.axis.as_str(), x.wrote.as_str(), x.as_value.as_str()),
            ("acquisition_family", "is_null", "none"),
            "{}",
            l.name
        );
        let stored = serde_json::to_value(&read).unwrap();
        assert_eq!(
            stored["sets"]["scans"]["where"][0][2],
            json!(["=", {}, field(), "none"]),
            "{}",
            l.name
        );
        // a field of no such value is left as written
        assert_eq!(
            stored["sets"]["scans"]["where"][1],
            json!(["not_null", {}, ["field", {}, "id"]]),
            "{}",
            l.name
        );
        let written = counted(
            &mut l,
            json!([[
                "or",
                {},
                ["is_null", {}, field()],
                ["=", {}, field(), "mix"]
            ]]),
        );
        let as_read = counted(
            &mut l,
            json!([[
                "or",
                {},
                ["=", {}, field(), "none"],
                ["=", {}, field(), "mix"]
            ]]),
        );
        assert_eq!(written, as_read, "{}", l.name);
        // not_null is `<> none`, and reading what was read reads nothing
        let text = stacks_where(json!([["not_null", {}, field()]]), "count", json!([]));
        let (read, repairs) = nils_ask::parse_read(&text, &l.catalog).unwrap();
        let stored = serde_json::to_value(&read).unwrap();
        assert_eq!(
            stored["sets"]["scans"]["where"][0],
            json!(["<>", {}, field(), "none"]),
            "{}: {repairs:?}",
            l.name
        );
        let again = serde_json::to_string(&read).unwrap();
        let (_, repairs) = nils_ask::parse_read(&again, &l.catalog).unwrap();
        assert!(
            repairs
                .iter()
                .all(|r| r.read.as_ref().is_none_or(|x| x.kind != "absent")),
            "{}: {repairs:?}",
            l.name
        );
    }
}

/// The values a question samples of the field list the stacks of no family
/// as `none`, beside the families.
#[test]
fn the_values_of_the_family_list_none() {
    for mut l in labs() {
        plant(&mut l);
        let scope = quasi();
        let scheme = Scheme::default();
        let s = Setting {
            names: &l.catalog,
            scope: &scope,
            scheme: &scheme,
            principal: "author",
            bounds: bounds(),
            values_cap: 50,
        };
        let sample =
            affordance::values(&mut l.registry, "stack", "acquisition_family", &s, 50, None)
                .unwrap_or_else(|e| panic!("{}: {e:?}", l.name));
        let v = serde_json::to_value(&sample).unwrap();
        let text = v.to_string();
        for f in ["swi", "symri", "mix", "stage", "none"] {
            assert!(
                text.contains(&format!("\"{f}\"")),
                "{}: {f} in {text}",
                l.name
            );
        }
        // and no value is missing: the stacks of no family are `none`
        assert!(!text.contains("[null"), "{}: {text}", l.name);
    }
}
