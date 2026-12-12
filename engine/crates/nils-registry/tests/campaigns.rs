// SPDX-License-Identifier: AGPL-3.0-only

//! Record 42 S5, S6 and S7 on both backends: campaigns with raters, leases
//! and an adjudicator, the close through the one write path, and label sets
//! and v0's labels.

use std::env;
use std::sync::{Mutex, MutexGuard};

use nils_dicom::synth::TempDir;
use nils_registry::campaign::{self, Close, Given, Items, New, Role};
use nils_registry::home::{Home, InitOptions};
use nils_registry::labels::{self, DecisionQuery, Of};
use nils_registry::schema::{Type, table};
use nils_registry::{Backend, Insert, Param, Registry, Scheme, Store};
use serde_json::json;

static POSTGRES: Mutex<()> = Mutex::new(());

const SCHEMA: &str = "nils_campaign_test";

fn postgres_dsn() -> Option<String> {
    match env::var("NILS_TEST_POSTGRES_DSN") {
        Ok(dsn) if !dsn.is_empty() => Some(dsn),
        _ => {
            eprintln!("NILS_TEST_POSTGRES_DSN is not set; the Postgres half is skipped");
            None
        }
    }
}

struct Lab {
    name: &'static str,
    registry: Registry,
    _dir: TempDir,
    _guard: Option<MutexGuard<'static, ()>>,
}

impl Drop for Lab {
    fn drop(&mut self) {
        if let Some(dsn) = postgres_dsn().filter(|_| self._guard.is_some()) {
            let mut store = Store::connect_postgres(&dsn, SCHEMA).expect("connect");
            store
                .batch(&format!(
                    "DROP SCHEMA IF EXISTS {SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {SCHEMA}_linkage CASCADE"
                ))
                .expect("drop");
        }
    }
}

fn lab(name: &'static str, backend: Backend, dsn: Option<String>) -> Lab {
    let dir = TempDir::new("campaign-home");
    let home = Home::new(dir.path());
    home.keys(None).add("k", b"nils-campaign-test-key").unwrap();
    let registry = home
        .init(&InitOptions {
            backend,
            dsn,
            schema: (backend == Backend::Postgres).then(|| SCHEMA.to_string()),
            scheme: Scheme::Blake2b32,
            key: "k".to_string(),
            display_length: 12,
            session_scheme: None,
        })
        .unwrap();
    Lab {
        name,
        registry,
        _dir: dir,
        _guard: None,
    }
}

fn labs() -> Vec<Lab> {
    let mut out = vec![lab("sqlite", Backend::Sqlite, None)];
    if let Some(dsn) = postgres_dsn() {
        let guard = POSTGRES.lock().unwrap_or_else(|e| e.into_inner());
        let mut store = Store::connect_postgres(&dsn, SCHEMA).expect("connect");
        store
            .batch(&format!(
                "DROP SCHEMA IF EXISTS {SCHEMA} CASCADE; DROP SCHEMA IF EXISTS {SCHEMA}_linkage CASCADE"
            ))
            .expect("drop");
        let mut l = lab("postgres", Backend::Postgres, Some(dsn));
        l._guard = Some(guard);
        out.push(l);
    }
    out
}

/// A value of the column's type for a row made up by the test.
fn filler(ty: Type) -> Param {
    match ty {
        Type::Int | Type::Id => Param::Int(1),
        Type::Double => Param::Double(1.0),
        Type::Bool => Param::Bool(false),
        Type::Date => Param::from("2026-01-01"),
        Type::Time => Param::from("00:00:00"),
        Type::Timestamp => Param::from("2026-01-01T00:00:00Z"),
        Type::Json => Param::from("{}"),
        Type::Text => Param::from("x"),
        Type::Bytes => Param::Bytes(vec![0]),
    }
}

/// One row of a table with the columns given and every other required
/// column filled.
fn row(store: &mut Store, name: &str, given: &[(&str, Param)]) -> i64 {
    let t = table(name);
    let mut cols: Vec<&str> = Vec::new();
    let mut vals: Vec<Param> = Vec::new();
    for c in t.columns.iter().filter(|c| c.ty != Type::Id) {
        if let Some((_, v)) = given.iter().find(|(n, _)| *n == c.name) {
            cols.push(c.name);
            vals.push(v.clone());
        } else if c.not_null {
            cols.push(c.name);
            vals.push(filler(c.ty));
        }
    }
    store
        .insert(&Insert::new(t, &cols).returning(&["id"]), &[vals])
        .unwrap()[0]
        .int(0)
        .unwrap()
}

/// Two subjects, a series each with the UID given, and `per` stacks in
/// each series. Answers the stack ids.
fn stacks(reg: &mut Registry, per: usize) -> Vec<i64> {
    let store = reg.store();
    let mut out = Vec::new();
    for (n, uid) in ["1.2.840.9.1", "1.2.840.9.2"].iter().enumerate() {
        let subject = row(store, "subject", &[("code", Param::from(format!("s{n}")))]);
        let study = row(
            store,
            "study",
            &[
                ("subject_id", Param::Int(subject)),
                ("study_instance_uid", Param::from(format!("{uid}.0"))),
            ],
        );
        let series = row(
            store,
            "series",
            &[
                ("subject_id", Param::Int(subject)),
                ("study_id", Param::Int(study)),
                ("series_instance_uid", Param::from(*uid)),
            ],
        );
        for i in 0..per {
            out.push(row(
                store,
                "stack",
                &[
                    ("series_id", Param::Int(series)),
                    ("stack_index", Param::Int(i as i64)),
                    ("stack_key", Param::from(format!("{uid}#{i}"))),
                ],
            ));
        }
    }
    out
}

fn body_part() -> serde_json::Value {
    json!({"kind": "axis", "axis": "body_part", "values": ["brain", "spine", "neck", "brain-neck"]})
}

fn new<'a>(
    name: &'a str,
    q: &'a serde_json::Value,
    adj: &'a serde_json::Value,
    items: Items,
    raters: i64,
    closes_into: &'a str,
) -> New<'a> {
    New {
        name,
        owner: "cleo@lab",
        question: q,
        source: json!({"test": true}),
        items,
        handle_id: None,
        content_hash: None,
        pack_version: Some("mri@0.3.0"),
        raters_per_item: raters,
        raters: Vec::new(),
        adjudicators: Vec::new(),
        adjudication: adj,
        closes_into,
        lease_seconds: 600,
        inputs: Default::default(),
        hold_back: None,
        suggest: Some(nils_registry::campaign::Suggest::Rules),
        hide_header: false,
    }
}

/// A derivative row as the derivative door registers one (record 42 S4),
/// made from one stack; the file itself is the door's and not read here.
fn derivative(reg: &mut Registry, stack: i64, kind: &str) -> i64 {
    let store = reg.store();
    let belongs = nils_registry::derivative::belongs(store, Some(stack), None, None, None).unwrap();
    nils_registry::derivative::insert(
        store,
        &nils_registry::derivative::New {
            kind,
            belongs: &belongs,
            place_id: 1,
            path: "derivatives/mask/ab/ab",
            bytes: 1,
            sha256: "ab",
            media_type: "application/octet-stream",
            registered_by: "anna@lab",
            actor: None,
            model_id: None,
            run_id: None,
            preprocess_version: None,
            supersedes_id: None,
            created_at: "2026-09-24T10:00:00Z",
        },
    )
    .unwrap()
}

fn at(minute: u32) -> String {
    format!("2026-09-24T10:{minute:02}:00Z")
}

fn give<'a>(assignment: i64, who: &'a str, value: &'a str) -> Given<'a> {
    Given {
        assignment,
        principal: who,
        author_kind: "person",
        model: None,
        value: Some(value),
        form: None,
        derivative_id: None,
        why: None,
        unsure: false,
        reasons: None,
    }
}

/// Rows of a statement made with the store at hand, for its qualified names.
fn select(reg: &mut Registry, sql: impl Fn(&Store) -> String) -> Vec<nils_registry::Row> {
    let store = reg.store();
    let text = sql(store);
    store.query(&text, &[]).unwrap()
}

fn count(reg: &mut Registry, t: &str, filter: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {}{filter}", reg.store().qualified(t));
    reg.store().query(&sql, &[]).unwrap()[0].int(0).unwrap()
}

/// S5: two raters on each of two items, one lease that runs out and returns
/// its item to the pool, and no rater given the same item twice.
/// 2026-11-05: where a campaign names one rater alone, an item whose
/// lease ran out, or was given back, is that rater's to take again; two
/// items of a curation campaign sat open and unreachable behind the one
/// rater's expired leases. A study's rater still reads an item once.
#[test]
fn the_only_rater_takes_an_expired_lease_again() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let q = body_part();
        let adj = json!({"when": "never"});
        let mut n = new("alone", &q, &adj, Items::Stacks(ids.clone()), 1, "decision");
        n.raters = vec!["anna@lab".to_string()];
        n.lease_seconds = 600;
        let c = campaign::create(reg, &n).unwrap();
        let a1 = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        // the lease ran out: the same item comes back to her
        let a2 = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(13))
            .unwrap()
            .unwrap();
        assert_eq!(a2.item.id, a1.item.id, "{name}");
        assert_ne!(a2.assignment.id, a1.assignment.id, "{name}");
        // given back unanswered, it comes back too
        campaign::release(reg, a2.assignment.id, "anna@lab", &at(14)).unwrap();
        let a3 = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(15))
            .unwrap()
            .unwrap();
        assert_eq!(a3.item.id, a1.item.id, "{name}");
        let done =
            campaign::answer(reg, &give(a3.assignment.id, "anna@lab", "brain"), &at(16)).unwrap();
        assert_eq!(done.state, "agreed", "{name}");
        // answered, it is hers no more: the next claim is another item or none
        let again = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(17)).unwrap();
        assert!(
            again.as_ref().is_none_or(|x| x.item.id != a1.item.id),
            "{name}"
        );
    }
}

#[test]
fn two_raters_share_the_items_and_an_expired_lease_returns_one() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let q = body_part();
        let adj = json!({"when": "disagree", "metric": "exact"});
        let c = campaign::create(
            reg,
            &new(
                "curate",
                &q,
                &adj,
                Items::Stacks(ids.clone()),
                2,
                "decision",
            ),
        )
        .unwrap();
        assert_eq!(c.grain, "stack", "{name}");
        let items = campaign::items(reg.store(), c.id).unwrap();
        assert_eq!(items.len(), 2, "{name}");
        // every item is backed by a review item of its own, open in the queue
        for it in &items {
            let r = nils_registry::review::item(reg.store(), it.review_item_id)
                .unwrap()
                .unwrap();
            assert_eq!(r.kind, "campaign.axis", "{name}");
            assert_eq!(r.status, "open", "{name}");
            assert_eq!(r.evidence["axis"], "body_part", "{name}");
        }

        // anna takes the first item; asking again hands the same lease back
        let a1 = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        assert_eq!(a1.item.position, 0, "{name}");
        let again = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(1))
            .unwrap()
            .unwrap();
        assert!(again.held, "{name}");
        assert_eq!(again.assignment.id, a1.assignment.id, "{name}");
        // bo takes the first item too, since it wants two raters
        let b1 = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(1))
            .unwrap()
            .unwrap();
        assert_eq!(b1.item.id, a1.item.id, "{name}");
        // a third rater finds the first full and takes the second
        let c1 = campaign::claim(reg, c.id, "cy@lab", Role::Rater, &at(2))
            .unwrap()
            .unwrap();
        assert_eq!(c1.item.position, 1, "{name}");
        // anna and bo answer the first
        campaign::answer(reg, &give(a1.assignment.id, "anna@lab", "brain"), &at(3)).unwrap();
        let done =
            campaign::answer(reg, &give(b1.assignment.id, "bo@lab", "brain"), &at(4)).unwrap();
        assert_eq!(done.state, "agreed", "{name}");
        // an answer is not a decision
        assert_eq!(count(reg, "decision", ""), 0, "{name}");
        // anna's next claim is the second item; she never gets the first again
        let a2 = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(5))
            .unwrap()
            .unwrap();
        assert_eq!(a2.item.position, 1, "{name}");
        campaign::answer(reg, &give(a2.assignment.id, "anna@lab", "spine"), &at(6)).unwrap();
        // cy's lease ran out (ten minutes): bo may now take the second item
        let b2 = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(13))
            .unwrap()
            .unwrap();
        assert_eq!(b2.item.position, 1, "{name}");
        let states: Vec<String> = campaign::assignments(reg.store(), c.id)
            .unwrap()
            .into_iter()
            .filter(|a| a.id == c1.assignment.id)
            .map(|a| a.state)
            .collect();
        assert_eq!(states, ["expired"], "{name}");
        // cy's expired lease cannot be answered, and cy is never given the
        // item again
        let late = campaign::answer(reg, &give(c1.assignment.id, "cy@lab", "spine"), &at(14));
        assert!(late.is_err(), "{name}");
        assert!(
            campaign::claim(reg, c.id, "cy@lab", Role::Rater, &at(14))
                .unwrap()
                .is_none(),
            "{name}"
        );
        // a rater may give an item back unanswered, and does not get it again
        campaign::release(reg, b2.assignment.id, "bo@lab", &at(15)).unwrap();
        assert!(
            campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(15))
                .unwrap()
                .is_none(),
            "{name}"
        );
        let d2 = campaign::claim(reg, c.id, "dan@lab", Role::Rater, &at(16))
            .unwrap()
            .unwrap();
        assert_eq!(d2.item.position, 1, "{name}");
        // an assignment is its rater's own
        assert!(
            campaign::answer(reg, &give(d2.assignment.id, "anna@lab", "brain"), &at(16)).is_err(),
            "{name}"
        );
        campaign::answer(reg, &give(d2.assignment.id, "dan@lab", "spine"), &at(17)).unwrap();
        // an answer outside the vocabulary is refused before anything is written
        let e2 = campaign::claim(reg, c.id, "eve@lab", Role::Rater, &at(18)).unwrap();
        assert!(e2.is_none(), "{name}: both items are full");
        let counts = campaign::counts(reg.store(), c.id).unwrap();
        assert_eq!(counts["items"]["agreed"], 2, "{name}: {counts}");
        assert_eq!(counts["answers"], 4, "{name}: {counts}");

        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(20),
        )
        .unwrap();
        assert_eq!(closed.decisions.len(), 2, "{name}: {closed:?}");
        assert_eq!(closed.resolved, 2, "{name}");
        assert_eq!(closed.agreement["exact"], 1.0, "{name}: {closed:?}");
        // the decisions are the person's who closed it, and every answer stays
        let who = select(reg, |s| {
            format!(
                "SELECT actor, author_kind, value FROM {} WHERE withdrawn_at IS NULL ORDER BY id",
                s.qualified("decision")
            )
        });
        assert_eq!(who[0].text(0).unwrap(), "cleo@lab", "{name}");
        assert_eq!(who[0].text(1).unwrap(), "person", "{name}");
        assert_eq!(who[0].text(2).unwrap(), "brain", "{name}");
        assert_eq!(who[1].text(2).unwrap(), "spine", "{name}");
        assert_eq!(count(reg, "campaign_answer", ""), 4, "{name}");
        // record 42 S1's columns: the campaign each came from, and who put
        // it in force, its own author, since it was written in force
        let from = c.id;
        let rows = select(reg, |s| {
            format!(
                "SELECT campaign_id, committed_by FROM {} ORDER BY id",
                s.qualified("decision")
            )
        });
        for r in &rows {
            assert_eq!(r.opt_int(0).unwrap(), Some(from), "{name}");
            assert_eq!(r.text(1).unwrap(), "cleo@lab", "{name}");
        }
        // the review items are closed by the decisions
        for it in campaign::items(reg.store(), c.id).unwrap() {
            let r = nils_registry::review::item(reg.store(), it.review_item_id)
                .unwrap()
                .unwrap();
            assert_eq!(r.status, "accepted", "{name}");
            assert_eq!(it.state, "resolved", "{name}");
        }
        // a closed campaign takes no more claims
        assert!(campaign::claim(reg, c.id, "fay@lab", Role::Rater, &at(21)).is_err());
    }
}

/// S6: three raters who disagree give one adjudicator assignment and
/// exactly one decision per item, and every answer is kept.
#[test]
fn three_raters_who_disagree_give_one_adjudicator_and_one_decision() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let q = body_part();
        let adj = json!({"when": "disagree", "metric": "kappa"});
        let mut n = new(
            "disagree",
            &q,
            &adj,
            Items::Stacks(ids[..1].to_vec()),
            3,
            "decision",
        );
        n.adjudicators = vec!["judge@lab".into()];
        let c = campaign::create(reg, &n).unwrap();
        let mut opened = Vec::new();
        for (who, value) in [
            ("anna@lab", "brain"),
            ("bo@lab", "brain"),
            ("cy@lab", "neck"),
        ] {
            let a = campaign::claim(reg, c.id, who, Role::Rater, &at(0))
                .unwrap()
                .unwrap();
            let done = campaign::answer(reg, &give(a.assignment.id, who, value), &at(1)).unwrap();
            opened.extend(done.adjudication);
        }
        assert_eq!(opened.len(), 1, "{name}: one adjudicator assignment");
        let adjudicators: Vec<_> = campaign::assignments(reg.store(), c.id)
            .unwrap()
            .into_iter()
            .filter(|a| a.role == "adjudicator")
            .collect();
        assert_eq!(adjudicators.len(), 1, "{name}");
        assert_eq!(
            adjudicators[0].principal.as_deref(),
            Some("judge@lab"),
            "{name}"
        );
        // the queue shows the item waiting for its adjudicator
        let it = &campaign::items(reg.store(), c.id).unwrap()[0];
        assert_eq!(it.state, "needs_adjudication", "{name}");
        let r = nils_registry::review::item(reg.store(), it.review_item_id)
            .unwrap()
            .unwrap();
        assert_eq!(r.evidence["campaign_state"], "needs_adjudication", "{name}");
        // a rater is not the adjudicator, and the policy names who is
        assert!(matches!(
            campaign::claim(reg, c.id, "anna@lab", Role::Adjudicator, &at(2)),
            Err(campaign::Error::Forbidden(_))
        ));
        let j = campaign::claim(reg, c.id, "judge@lab", Role::Adjudicator, &at(2))
            .unwrap()
            .unwrap();
        assert_eq!(j.assignment.round, 2, "{name}");
        let done = campaign::answer(
            reg,
            &give(j.assignment.id, "judge@lab", "brain-neck"),
            &at(3),
        )
        .unwrap();
        assert_eq!(done.state, "adjudicated", "{name}");
        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(4),
        )
        .unwrap();
        assert_eq!(closed.decisions.len(), 1, "{name}");
        let rows = select(reg, |s| {
            format!(
                "SELECT actor, value, why FROM {} WHERE withdrawn_at IS NULL",
                s.qualified("decision")
            )
        });
        assert_eq!(rows.len(), 1, "{name}: exactly one decision");
        assert_eq!(rows[0].text(0).unwrap(), "judge@lab", "{name}");
        assert_eq!(rows[0].text(1).unwrap(), "brain-neck", "{name}");
        assert!(
            rows[0]
                .text(2)
                .unwrap()
                .contains("adjudicated by judge@lab over 3"),
            "{name}"
        );
        assert_eq!(
            count(reg, "campaign_answer", ""),
            4,
            "{name}: every answer kept"
        );
        // no rater agreed with the adjudicator
        let it = &campaign::items(reg.store(), c.id).unwrap()[0];
        assert_eq!(it.agreement, Some(0.0), "{name}");
        assert_eq!(closed.agreement["exact"], 0.0, "{name}");
    }
}

/// S6: masks are compared by a number something with pixels computed; below
/// the threshold the item goes to an adjudicator, and the campaign closes
/// into nothing, its outcome the adjudicator's file.
#[test]
fn an_external_metric_sends_masks_to_adjudication_and_closes_into_nothing() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let q = json!({"kind": "derivative", "derivative_kind": "mask", "form": {
            "properties": {"lesions": {"type": "integer"}}, "required": ["lesions"]}});
        let adj = json!({"when": "disagree", "metric": "external", "threshold": 0.8});
        // a mask question is never compared by the engine
        let exact = json!({"when": "disagree", "metric": "exact"});
        assert!(
            campaign::create(
                reg,
                &new("x", &q, &exact, Items::Stacks(ids.clone()), 2, "none")
            )
            .is_err()
        );
        // nor closed into a decision
        assert!(
            campaign::create(
                reg,
                &new("y", &q, &adj, Items::Stacks(ids.clone()), 2, "decision")
            )
            .is_err()
        );
        let c = campaign::create(
            reg,
            &new("segment", &q, &adj, Items::Stacks(ids.clone()), 2, "none"),
        )
        .unwrap();
        let form = json!({"lesions": 3});
        let mut item = 0;
        let mut files = Vec::new();
        for who in ["anna@lab", "bo@lab"] {
            let a = campaign::claim(reg, c.id, who, Role::Rater, &at(0))
                .unwrap()
                .unwrap();
            item = a.item.id;
            let stack = a.item.stack_id.unwrap();
            let other = *ids.iter().find(|s| **s != stack).unwrap();
            // a mask answer names its file
            assert!(campaign::answer(reg, &give(a.assignment.id, who, "x"), &at(1)).is_err());
            // a file the derivative door registered, of the kind asked, made
            // from the item's stack
            let refused = |reg: &mut Registry, file: i64, says: &str| {
                let e = campaign::answer(
                    reg,
                    &Given {
                        assignment: a.assignment.id,
                        principal: who,
                        author_kind: "person",
                        model: None,
                        value: None,
                        form: Some(&form),
                        derivative_id: Some(file),
                        why: None,
                        unsure: false,
                        reasons: None,
                    },
                    &at(1),
                )
                .unwrap_err()
                .to_string();
                assert!(e.contains(says), "{name}: {e}");
            };
            refused(reg, 9999, "no derivative 9999");
            let embedding = derivative(reg, other, "embedding");
            refused(reg, embedding, "asks for a mask");
            let elsewhere = derivative(reg, other, "mask");
            refused(reg, elsewhere, "was made from stack");
            let file = derivative(reg, stack, "mask");
            files.push(file);
            campaign::answer(
                reg,
                &Given {
                    assignment: a.assignment.id,
                    principal: who,
                    author_kind: "person",
                    model: None,
                    value: None,
                    form: Some(&form),
                    derivative_id: Some(file),
                    why: None,
                    unsure: false,
                    reasons: None,
                },
                &at(1),
            )
            .unwrap();
        }
        assert_eq!(
            campaign::item(reg.store(), item).unwrap().unwrap().state,
            "awaiting_metric"
        );
        let posted = campaign::post_metric(reg, item, "app@lab", "dice", 0.61, &at(2)).unwrap();
        assert_eq!(posted.state, "needs_adjudication", "{name}");
        let j = campaign::claim(reg, c.id, "judge@lab", Role::Adjudicator, &at(3))
            .unwrap()
            .unwrap();
        let union = derivative(reg, j.item.stack_id.unwrap(), "mask");
        files.push(union);
        campaign::answer(
            reg,
            &Given {
                assignment: j.assignment.id,
                principal: "judge@lab",
                author_kind: "person",
                model: None,
                value: None,
                form: Some(&form),
                derivative_id: Some(union),
                why: Some("the union, trimmed"),
                unsure: false,
                reasons: None,
            },
            &at(4),
        )
        .unwrap();
        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(5),
        )
        .unwrap();
        assert!(closed.decisions.is_empty(), "{name}");
        // the second stack was never rated and is left open in the queue
        assert_eq!((closed.resolved, closed.unresolved), (1, 1), "{name}");
        assert_eq!(count(reg, "decision", ""), 0, "{name}");
        let outcomes = labels::campaign_labels(reg.store(), c.id, Of::Outcomes).unwrap();
        assert_eq!(outcomes.len(), 1, "{name}");
        assert_eq!(outcomes[0].derivative_id, Some(union), "{name}");
        assert_eq!(outcomes[0].author, "judge@lab", "{name}");
        let answers = labels::campaign_labels(reg.store(), c.id, Of::Answers).unwrap();
        assert_eq!(answers.len(), 3, "{name}");
        let named: Vec<i64> = answers.iter().filter_map(|a| a.derivative_id).collect();
        assert_eq!(named, files, "{name}");
    }
}

/// S5: a campaign over review items adopts them as they are, and one open
/// campaign at a time asks each.
#[test]
fn a_campaign_adopts_review_items_and_one_campaign_asks_each() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let now = nils_registry::time::now_iso();
        let store = reg.store();
        for (i, s) in ids.iter().enumerate() {
            row(
                store,
                "review_item",
                &[
                    (
                        "kind",
                        Param::from(if i == 0 {
                            "body_part:low_confidence"
                        } else {
                            "body_part:conflict"
                        }),
                    ),
                    ("scope", Param::from("stack")),
                    ("ref", Param::from(json!({"stack_id": s}).to_string())),
                    (
                        "evidence",
                        Param::from(json!({"axis": "body_part", "confidence": 0.4}).to_string()),
                    ),
                    ("status", Param::from("open")),
                    ("created_at", Param::from(now.as_str())),
                ],
            );
        }
        let q = body_part();
        let adj = json!({"when": "never"});
        let found = campaign::review_items(
            reg.store(),
            &campaign::ReviewQuery {
                kind_prefix: Some("body_part:".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(found.len(), 2, "{name}");
        let c = campaign::create(
            reg,
            &new("adopt", &q, &adj, Items::Review(found.clone()), 1, "stage"),
        )
        .unwrap();
        assert!(
            campaign::create(
                reg,
                &new("twice", &q, &adj, Items::Review(found.clone()), 1, "stage")
            )
            .is_err(),
            "{name}"
        );
        let it = &campaign::items(reg.store(), c.id).unwrap()[0];
        assert_eq!(it.review_item_id, found[0], "{name}");
        assert_eq!(it.stack_id, Some(ids[0]), "{name}");
        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        campaign::answer(reg, &give(a.assignment.id, "anna@lab", "spine"), &at(1)).unwrap();
        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(2),
        )
        .unwrap();
        assert!(closed.staged, "{name}");
        assert_eq!(closed.decisions.len(), 1, "{name}");
        // staged: written, not in force, the adopted item staged by it
        let r = nils_registry::review::item(reg.store(), found[0])
            .unwrap()
            .unwrap();
        assert_eq!(r.status, "staged", "{name}");
        assert_eq!(
            count(reg, "decision", " WHERE committed_at IS NULL"),
            1,
            "{name}"
        );
    }
}

/// S7: the same state gives the same digest, one new decision changes it,
/// and every row resolves to a decision and its author.
#[test]
fn a_label_set_is_the_decisions_in_force_and_its_bytes_follow_them() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let q = body_part();
        let adj = json!({"when": "never"});
        let c = campaign::create(
            reg,
            &new(
                "labels",
                &q,
                &adj,
                Items::Stacks(ids[..3].to_vec()),
                1,
                "decision",
            ),
        )
        .unwrap();
        for (i, v) in ["brain", "brain", "spine"].iter().enumerate() {
            let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(i as u32)).unwrap();
            let a = match a {
                Some(a) => a,
                None => panic!("{name}: nothing to claim"),
            };
            campaign::answer(reg, &give(a.assignment.id, "anna@lab", v), &at(i as u32)).unwrap();
        }
        campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(9),
        )
        .unwrap();
        let q = DecisionQuery {
            axis: "body_part",
            ..Default::default()
        };
        let first = labels::decision_labels(reg.store(), &q).unwrap();
        assert_eq!(first.len(), 3, "{name}");
        for l in &first {
            assert!(l.decision_id.is_some(), "{name}");
            assert_eq!(l.author, "cleo@lab", "{name}");
            assert_eq!(l.campaign_id, Some(c.id), "{name}");
            assert!(l.subject_id.is_some(), "{name}");
        }
        let one = labels::tsv(&first);
        let again = labels::tsv(&labels::decision_labels(reg.store(), &q).unwrap());
        assert_eq!(one, again, "{name}: the same state, the same bytes");
        // a person's decision on the fourth stack changes the set
        let now = nils_registry::time::now_iso();
        let item = row(
            reg.store(),
            "review_item",
            &[
                ("kind", Param::from("body_part:missing")),
                ("scope", Param::from("stack")),
                ("ref", Param::from(json!({"stack_id": ids[3]}).to_string())),
                (
                    "evidence",
                    Param::from(json!({"axis": "body_part"}).to_string()),
                ),
                ("status", Param::from("open")),
                ("created_at", Param::from(now.as_str())),
            ],
        );
        nils_registry::review::apply(
            reg,
            &nils_registry::review::Apply {
                item,
                member: None,
                scope: "stack",
                value: Some("neck"),
                author: nils_registry::review::Author {
                    who: "dan@lab",
                    kind: "person",
                    version: None,
                    model: None,
                },
                stage: false,
                why: None,
                campaign: None,
            },
        )
        .unwrap();
        let later = labels::tsv(&labels::decision_labels(reg.store(), &q).unwrap());
        assert_ne!(one, later, "{name}");
        // held to a campaign, to a frozen list, to an author kind
        let only = labels::decision_labels(
            reg.store(),
            &DecisionQuery {
                axis: "body_part",
                campaign: Some(c.id),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(only.len(), 3, "{name}");
        let few = [ids[0], ids[3]];
        let listed = labels::decision_labels(
            reg.store(),
            &DecisionQuery {
                axis: "body_part",
                stacks: Some(&few),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(listed.len(), 2, "{name}");
        let models = ["model".to_string()];
        let none = labels::decision_labels(
            reg.store(),
            &DecisionQuery {
                axis: "body_part",
                authors: &models,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(none.is_empty(), "{name}");
        // a sealed set is recorded, and refused for training
        let set = labels::record(
            reg,
            &labels::NewSet {
                name: "sealed-draw",
                version: 1,
                kind: "decisions",
                what: "body_part",
                source: json!({"axis": "body_part"}),
                campaign_id: None,
                handle_id: None,
                pack_version: None,
                scheme_digest: None,
                sealed: true,
                rows: 4,
                digest: "abc",
                place_id: None,
                path: None,
                created_by: "cleo@lab",
            },
        )
        .unwrap();
        assert!(
            labels::usable_for_training(reg.store(), set.id).is_err(),
            "{name}"
        );
        assert_eq!(set.as_json()["sealed"], true, "{name}");
    }
}

/// R5: v0's labels, by SeriesInstanceUID, become person decisions marked
/// imported from v0 and dated as v0 dated them; a person's decision that
/// already stands keeps its place; an import run twice writes nothing new.
#[test]
fn v0_labels_become_dated_person_decisions_marked_as_imported() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        // a person already decided the first stack of the second series
        let now = nils_registry::time::now_iso();
        let item = row(
            reg.store(),
            "review_item",
            &[
                ("kind", Param::from("body_part:missing")),
                ("scope", Param::from("stack")),
                ("ref", Param::from(json!({"stack_id": ids[2]}).to_string())),
                (
                    "evidence",
                    Param::from(json!({"axis": "body_part"}).to_string()),
                ),
                ("status", Param::from("open")),
                ("created_at", Param::from(now.as_str())),
            ],
        );
        nils_registry::review::apply(
            reg,
            &nils_registry::review::Apply {
                item,
                member: None,
                scope: "stack",
                value: Some("neck"),
                author: nils_registry::review::Author {
                    who: "dan@lab",
                    kind: "person",
                    version: None,
                    model: None,
                },
                stage: false,
                why: None,
                campaign: None,
            },
        )
        .unwrap();
        let (v0, bad) = labels::parse_v0(
            "SeriesInstanceUID\tbody_part\tdate\n\
             1.2.840.9.1\tBrain\t2024-05-06\n\
             1.2.840.9.2\tSpine\t2024-05-07T08:30:00Z\n\
             1.2.840.9.3\tBrain\t2024-05-07\n\
             1.2.840.9.1\tChest\t2024-05-07\n\
             1.2.840.9.2\tSpine\tnot a date\n",
        );
        assert_eq!((v0.len(), bad), (5, 0), "{name}");
        let allowed: Vec<String> = ["brain", "spine", "neck", "brain-neck"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let dry = labels::import_v0(reg, &v0, "body_part", &allowed, "cleo@lab", true).unwrap();
        assert!(dry.decisions.is_empty(), "{name}");
        assert_eq!(
            count(reg, "decision", ""),
            1,
            "{name}: a dry run writes nothing"
        );
        let done = labels::import_v0(reg, &v0, "body_part", &allowed, "cleo@lab", false).unwrap();
        assert_eq!(done.series_matched, 2, "{name}: {done:?}");
        assert_eq!(done.series_unmatched, 1, "{name}");
        assert_eq!(done.refused_values, 1, "{name}");
        assert_eq!(done.bad_dates, 1, "{name}");
        assert_eq!(done.held, 1, "{name}: the person's decision stands");
        assert_eq!(done.decisions.len(), 3, "{name}");
        let rows = select(reg, |s| {
            format!(
                "SELECT ref, value, actor, author_kind, author_version, {} FROM {} \
                 WHERE author_version = 'imported:v0' ORDER BY id",
                s.dialect()
                    .text_of(table("decision").column("decided_at").unwrap()),
                s.qualified("decision")
            )
        });
        assert_eq!(rows.len(), 3, "{name}");
        assert_eq!(rows[0].text(1).unwrap(), "brain", "{name}");
        assert_eq!(rows[0].text(3).unwrap(), "person", "{name}");
        assert_eq!(rows[0].text(5).unwrap(), "2024-05-06T00:00:00Z", "{name}");
        assert_eq!(rows[2].text(0).unwrap(), ids[3].to_string(), "{name}");
        assert_eq!(rows[2].text(5).unwrap(), "2024-05-07T08:30:00Z", "{name}");
        let again = labels::import_v0(reg, &v0, "body_part", &allowed, "cleo@lab", false).unwrap();
        assert!(again.decisions.is_empty(), "{name}");
        assert_eq!(again.already, 3, "{name}");
        let set = labels::imported_labels(reg.store(), "body_part").unwrap();
        assert_eq!(set.len(), 3, "{name}");
        assert!(
            set.iter()
                .all(|l| l.author == "imported:v0" && l.decision_id.is_some())
        );
    }
}

/// S6: a close into staged decisions, then a commit by a minimum confidence
/// that takes only its part and leaves the rest staged; a commit by filter
/// that names no filter is refused.
#[test]
fn a_commit_by_minimum_confidence_commits_only_its_part() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let q = body_part();
        let adj = json!({"when": "disagree", "metric": "exact"});
        let c = campaign::create(
            reg,
            &new("staged", &q, &adj, Items::Stacks(ids.clone()), 2, "stage"),
        )
        .unwrap();
        for i in 0..ids.len() {
            let other = if i == 0 { "spine" } else { "brain" };
            for (who, value) in [("anna@lab", "brain"), ("bo@lab", other)] {
                let a = campaign::claim(reg, c.id, who, Role::Rater, &at(i as u32))
                    .unwrap()
                    .unwrap();
                campaign::answer(reg, &give(a.assignment.id, who, value), &at(i as u32)).unwrap();
            }
        }
        let j = campaign::claim(reg, c.id, "judge@lab", Role::Adjudicator, &at(8))
            .unwrap()
            .unwrap();
        campaign::answer(reg, &give(j.assignment.id, "judge@lab", "brain"), &at(8)).unwrap();
        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(9),
        )
        .unwrap();
        assert_eq!(closed.decisions.len(), ids.len(), "{name}");
        assert!(
            nils_registry::review::commit_where(
                reg,
                &nils_registry::review::CommitFilter::default(),
                false,
                "cleo@lab",
                "person",
            )
            .is_err(),
            "{name}"
        );
        let done = nils_registry::review::commit_where(
            reg,
            &nils_registry::review::CommitFilter {
                min_confidence: Some(0.9),
                campaign: Some(c.id),
                ..Default::default()
            },
            false,
            "cleo@lab",
            "person",
        )
        .unwrap();
        assert_eq!(done.decisions.len(), ids.len() - 1, "{name}: {done:?}");
        assert_eq!(done.left, 1, "{name}");
        assert_eq!(
            count(reg, "decision", " WHERE committed_at IS NULL"),
            1,
            "{name}: the adjudicated one, half its raters behind it, stays staged"
        );
        let by = select(reg, |s| {
            format!(
                "SELECT DISTINCT committed_by FROM {} WHERE committed_at IS NOT NULL",
                s.qualified("decision")
            )
        });
        assert_eq!(by.len(), 1, "{name}");
        assert_eq!(by[0].text(0).unwrap(), "cleo@lab", "{name}");
        // the confidence is the item's agreement: one rater of two
        let it = &campaign::items(reg.store(), c.id).unwrap()[0];
        assert_eq!(it.agreement, Some(0.5), "{name}");
    }
}

/// S6: a pick question is asked of sessions and closes into a person's
/// pick of the role through the writer the engine passes in, which is
/// record 42 S3's (`nils_classify::picking::set_person`, proved in the
/// engine's own tests): the close hands it the role, the scheme, the
/// item's occasion, the stacks, the person and the campaign, and keeps the
/// pick it answers on the item. A close without a writer, or an answer
/// that is not a person's, leaves the item unresolved and says why.
#[test]
fn a_pick_campaign_closes_into_a_persons_pick() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let subject = select(reg, |s| {
            format!(
                "SELECT r.subject_id FROM {} k JOIN {} r ON r.id = k.series_id WHERE k.id = {}",
                s.qualified("stack"),
                s.qualified("series"),
                ids[0]
            )
        })[0]
            .int(0)
            .unwrap();
        let q = json!({"kind": "pick", "role": "t1w"});
        let adj = json!({"when": "never"});
        // a pick is asked of sessions, not stacks
        assert!(
            campaign::create(
                reg,
                &new("wrong", &q, &adj, Items::Stacks(ids.clone()), 1, "pick")
            )
            .is_err(),
            "{name}"
        );
        let ask = |reg: &mut Registry, c: &str| {
            let made = campaign::create(
                reg,
                &new(
                    c,
                    &q,
                    &adj,
                    Items::Sessions(vec![(subject, "2026-01-01".into())]),
                    1,
                    "pick",
                ),
            )
            .unwrap();
            assert_eq!(made.grain, "session", "{name}");
            let a = campaign::claim(reg, made.id, "anna@lab", Role::Rater, &at(0))
                .unwrap()
                .unwrap();
            assert_eq!(a.item.subject_id, Some(subject), "{name}");
            let pick = format!("{},{}", ids[1], ids[0]);
            campaign::answer(reg, &give(a.assignment.id, "anna@lab", &pick), &at(1)).unwrap();
            made
        };

        // without a writer the item stays unresolved, and says why
        let c = ask(reg, "first");
        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(2),
        )
        .unwrap();
        assert!(closed.picks.is_empty(), "{name}");
        assert_eq!(closed.unresolved, 1, "{name}");
        assert!(closed.refused[0].1.contains("pick writer"), "{name}");

        // an agent closing is refused a pick: an agent's answer is evidence
        let c = ask(reg, "second");
        let never = |_: &mut Registry, _: &campaign::PickAsk<'_>| -> Result<i64, String> {
            panic!("an agent's close never reaches the writer")
        };
        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "bot@lab",
                author_kind: "agent",
                model: None,
                picks: Some(&never),
                sealed: None,
            },
            &at(2),
        )
        .unwrap();
        assert!(closed.picks.is_empty(), "{name}");
        assert!(
            closed.refused[0].1.contains("a pick is a person's"),
            "{name}"
        );

        // with the writer, the pick it wrote is the item's
        let c = ask(reg, "third");
        let asked = std::cell::RefCell::new(Vec::new());
        let writer = |_: &mut Registry, a: &campaign::PickAsk<'_>| -> Result<i64, String> {
            asked.borrow_mut().push(json!({
                "role": a.role, "scheme": a.scheme, "subject": a.subject_id,
                "day": a.session_day, "stacks": a.stacks, "who": a.who,
                "why": a.why, "campaign": a.campaign,
            }));
            Ok(4242)
        };
        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: Some(&writer),
                sealed: None,
            },
            &at(2),
        )
        .unwrap();
        assert_eq!(closed.picks, [4242], "{name}: {closed:?}");
        assert_eq!(closed.resolved, 1, "{name}");
        let asked = asked.into_inner();
        assert_eq!(asked.len(), 1, "{name}");
        let a = &asked[0];
        assert_eq!(a["role"], "t1w", "{name}");
        assert_eq!(a["scheme"], "default", "{name}");
        assert_eq!(a["subject"], subject, "{name}");
        assert_eq!(a["day"], "2026-01-01", "{name}");
        let mut want = vec![ids[0], ids[1]];
        want.sort_unstable();
        assert_eq!(a["stacks"], json!(want), "{name}");
        assert_eq!(a["who"], "cleo@lab", "{name}");
        assert_eq!(a["campaign"], c.id, "{name}");
        assert!(a["why"].as_str().unwrap().contains("third"), "{name}: {a}");
        let it = &campaign::items(reg.store(), c.id).unwrap()[0];
        assert_eq!(it.pick_id, Some(4242), "{name}");
        assert_eq!(it.state, "resolved", "{name}");
        assert_eq!(
            count(reg, "decision", ""),
            0,
            "{name}: a pick is not a decision"
        );
    }
}

/// Record 42 S2 with S6: a model that answers in a campaign names its
/// registered model, and the close carries it onto the decision, which is
/// staged, as a model's answer always is (R6). A model's answer without its
/// model, or a person's naming one, is refused before it is written.
#[test]
fn a_model_s_answer_keeps_its_model_on_the_decision() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let digest = format!("sha256:{}", "b".repeat(64));
        let model = nils_registry::model::register(
            reg,
            &json!({"name": "bp", "version": "1", "kind": "pass", "digest": digest, "task": "axis:body_part"}),
            "anna@lab",
        )
        .unwrap();
        nils_registry::model::admit(
            reg,
            model.id,
            &json!({"suite": "heldout", "passed": true, "checks": [{"name": "ece", "passed": true}]}),
            "anna@lab",
        )
        .unwrap();
        let q = json!({"kind": "axis", "axis": "body_part", "values": ["brain", "spine"]});
        let adj = json!({"when": "always"});
        let c = campaign::create(
            reg,
            &new("bp", &q, &adj, Items::Stacks(vec![ids[0]]), 1, "decision"),
        )
        .unwrap();
        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        campaign::answer(reg, &give(a.assignment.id, "anna@lab", "brain"), &at(1)).unwrap();
        let j = campaign::claim(reg, c.id, "bp@lab", Role::Adjudicator, &at(2))
            .unwrap()
            .unwrap();
        let by = |kind: &'static str, model: Option<i64>| Given {
            assignment: j.assignment.id,
            principal: "bp@lab",
            author_kind: kind,
            model,
            value: Some("brain"),
            form: None,
            derivative_id: None,
            why: None,
            unsure: false,
            reasons: None,
        };
        let e = campaign::answer(reg, &by("model", None), &at(3)).unwrap_err();
        assert!(
            e.to_string().contains("names the registered model"),
            "{name}: {e}"
        );
        let e = campaign::answer(reg, &by("person", Some(model.id)), &at(3)).unwrap_err();
        assert!(e.to_string().contains("not a model"), "{name}: {e}");
        let e = campaign::answer(reg, &by("model", Some(9999)), &at(3)).unwrap_err();
        assert!(
            e.to_string().contains("no registered model 9999"),
            "{name}: {e}"
        );
        campaign::answer(reg, &by("model", Some(model.id)), &at(3)).unwrap();
        let kept = campaign::answers(reg.store(), c.id).unwrap();
        assert_eq!(kept.last().unwrap().model_id, Some(model.id), "{name}");
        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(4),
        )
        .unwrap();
        assert_eq!(closed.decisions.len(), 1, "{name}: {closed:?}");
        let rows = select(reg, |s| {
            format!(
                "SELECT author_kind, model_id, campaign_id, staged_at IS NOT NULL, committed_at IS NULL FROM {}",
                s.qualified("decision")
            )
        });
        assert_eq!(rows[0].text(0).unwrap(), "model", "{name}");
        assert_eq!(rows[0].opt_int(1).unwrap(), Some(model.id), "{name}");
        assert_eq!(rows[0].opt_int(2).unwrap(), Some(c.id), "{name}");
        assert_eq!(rows[0].int(3).unwrap(), 1, "{name}: staged (R6)");
        assert_eq!(rows[0].int(4).unwrap(), 1, "{name}: not in force");
        // R6 by filter as by id: an agent or a model does not put a model's
        // answer in force, and nothing is committed when it is refused
        let filter = nils_registry::review::CommitFilter {
            min_confidence: None,
            campaign: Some(c.id),
            ..Default::default()
        };
        for kind in ["agent", "model"] {
            let e = nils_registry::review::commit_where(reg, &filter, true, "bot@lab", kind)
                .unwrap_err();
            assert!(e.to_string().contains("R6"), "{name}: {e}");
        }
        assert_eq!(
            count(reg, "decision", " WHERE committed_at IS NOT NULL"),
            0,
            "{name}"
        );
        let done =
            nils_registry::review::commit_where(reg, &filter, true, "cleo@lab", "person").unwrap();
        assert_eq!(done.decisions.len(), 1, "{name}");
    }
}

/// Record 42 R6 at the close: an item a model's answer settled is written
/// staged, whoever closes, and only a person commits it. Two answers of
/// one model that agree keep the model as the author; a person and a model
/// who agree keep the person closing as the author, and the model's answer
/// on the item still holds the commit to a person. A close by an agent is
/// staged whoever rated, and two persons closed by a person stay in force.
#[test]
fn a_close_stages_what_a_model_answered_and_what_an_agent_closed() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let digest = format!("sha256:{}", "c".repeat(64));
        let model = nils_registry::model::register(
            reg,
            &json!({"name": "bp", "version": "1", "kind": "pass", "digest": digest, "task": "axis:body_part"}),
            "anna@lab",
        )
        .unwrap();
        nils_registry::model::admit(
            reg,
            model.id,
            &json!({"suite": "heldout", "passed": true, "checks": [{"name": "ece", "passed": true}]}),
            "anna@lab",
        )
        .unwrap();
        let q = body_part();
        let adj = json!({"when": "disagree", "metric": "exact"});
        let as_model = |assignment: i64, who: &'static str| Given {
            assignment,
            principal: who,
            author_kind: "model",
            model: Some(model.id),
            value: Some("brain"),
            form: None,
            derivative_id: None,
            why: None,
            unsure: false,
            reasons: None,
        };
        let close = |reg: &mut Registry, id: i64, who: &str, kind: &str, minute: u32| {
            campaign::close(
                reg,
                &Close {
                    campaign: id,
                    who,
                    author_kind: kind,
                    model: None,
                    picks: None,
                    sealed: None,
                },
                &at(minute),
            )
            .unwrap()
        };
        let decision = |reg: &mut Registry, id: i64| {
            let sql = format!(
                "SELECT author_kind, actor, model_id, staged_at IS NOT NULL, committed_at IS NULL FROM {} WHERE id = {id}",
                reg.store().qualified("decision")
            );
            let r = reg.store().query(&sql, &[]).unwrap().remove(0);
            (
                r.text(0).unwrap().to_string(),
                r.text(1).unwrap().to_string(),
                r.opt_int(2).unwrap(),
                r.int(3).unwrap() == 1,
                r.int(4).unwrap() == 1,
            )
        };

        // one model twice, agreeing, closed by a person: the model's, staged
        let c = campaign::create(
            reg,
            &new(
                "models",
                &q,
                &adj,
                Items::Stacks(vec![ids[0]]),
                2,
                "decision",
            ),
        )
        .unwrap();
        for who in ["bp-1@lab", "bp-2@lab"] {
            let a = campaign::claim(reg, c.id, who, Role::Rater, &at(0))
                .unwrap()
                .unwrap();
            campaign::answer(reg, &as_model(a.assignment.id, who), &at(1)).unwrap();
        }
        let closed = close(reg, c.id, "cleo@lab", "person", 2);
        assert_eq!(closed.decisions.len(), 1, "{name}: {closed:?}");
        assert!(closed.staged, "{name}");
        let (kind, _, m, staged, open) = decision(reg, closed.decisions[0]);
        assert_eq!(kind, "model", "{name}");
        assert_eq!(m, Some(model.id), "{name}");
        assert!(staged && open, "{name}: staged, not in force (R6)");

        // a person and the model, agreeing, closed by a person: the
        // person's, staged, and an agent may not commit it
        let c = campaign::create(
            reg,
            &new(
                "mixed",
                &q,
                &adj,
                Items::Stacks(vec![ids[1]]),
                2,
                "decision",
            ),
        )
        .unwrap();
        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(3))
            .unwrap()
            .unwrap();
        campaign::answer(reg, &give(a.assignment.id, "anna@lab", "brain"), &at(3)).unwrap();
        let a = campaign::claim(reg, c.id, "bp-1@lab", Role::Rater, &at(3))
            .unwrap()
            .unwrap();
        campaign::answer(reg, &as_model(a.assignment.id, "bp-1@lab"), &at(3)).unwrap();
        let closed = close(reg, c.id, "cleo@lab", "person", 4);
        let mixed = closed.decisions[0];
        let (kind, actor, m, staged, open) = decision(reg, mixed);
        assert_eq!(
            (kind.as_str(), actor.as_str()),
            ("person", "cleo@lab"),
            "{name}"
        );
        assert_eq!(m, None, "{name}");
        assert!(staged && open, "{name}: a model answered, so it is staged");
        let e = nils_registry::review::commit_as(reg, Some(mixed), true, "bot@lab", "agent")
            .unwrap_err();
        assert!(e.to_string().contains("R6"), "{name}: {e}");
        nils_registry::review::commit_as(reg, Some(mixed), true, "cleo@lab", "person").unwrap();

        // a person and an agent, agreeing, closed by a person: staged as a
        // model's would be (R6 holds for agents), and only a person commits
        let c = campaign::create(
            reg,
            &new(
                "with-agent",
                &q,
                &adj,
                Items::Stacks(vec![ids[0]]),
                2,
                "decision",
            ),
        )
        .unwrap();
        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(4))
            .unwrap()
            .unwrap();
        campaign::answer(reg, &give(a.assignment.id, "anna@lab", "brain"), &at(4)).unwrap();
        let a = campaign::claim(reg, c.id, "helper@lab", Role::Rater, &at(4))
            .unwrap()
            .unwrap();
        campaign::answer(
            reg,
            &Given {
                author_kind: "agent",
                ..give(a.assignment.id, "helper@lab", "brain")
            },
            &at(4),
        )
        .unwrap();
        let closed = close(reg, c.id, "cleo@lab", "person", 5);
        let with_agent = closed.decisions[0];
        let (kind, _, _, staged, open) = decision(reg, with_agent);
        assert_eq!(kind, "person", "{name}");
        assert!(staged && open, "{name}: an agent answered, so it is staged");
        let filter = nils_registry::review::CommitFilter {
            min_confidence: None,
            campaign: Some(c.id),
            ..Default::default()
        };
        let e = nils_registry::review::commit_where(reg, &filter, true, "bot@lab", "agent")
            .unwrap_err();
        assert!(e.to_string().contains("R6"), "{name}: {e}");
        let e = nils_registry::review::commit_as(reg, Some(with_agent), true, "bot@lab", "agent")
            .unwrap_err();
        assert!(e.to_string().contains("R6"), "{name}: {e}");
        // the rule does not hang on the item's link to its decision alone:
        // a close that died before it wrote the link still holds it
        let unlink = format!(
            "UPDATE {} SET decision_id = NULL WHERE campaign_id = {}",
            reg.store().qualified("campaign_item"),
            c.id
        );
        reg.store().batch(&unlink).unwrap();
        let e = nils_registry::review::commit_as(reg, Some(with_agent), true, "bot@lab", "agent")
            .unwrap_err();
        assert!(e.to_string().contains("R6"), "{name}: unlinked: {e}");
        nils_registry::review::commit_where(reg, &filter, true, "cleo@lab", "person").unwrap();

        // two persons, closed by an agent: staged
        let c = campaign::create(
            reg,
            &new(
                "by-agent",
                &q,
                &adj,
                Items::Stacks(vec![ids[2]]),
                2,
                "decision",
            ),
        )
        .unwrap();
        for who in ["anna@lab", "bo@lab"] {
            let a = campaign::claim(reg, c.id, who, Role::Rater, &at(5))
                .unwrap()
                .unwrap();
            campaign::answer(reg, &give(a.assignment.id, who, "brain"), &at(5)).unwrap();
        }
        let closed = close(reg, c.id, "helper@lab", "agent", 6);
        let by_agent = closed.decisions[0];
        let (kind, _, _, staged, open) = decision(reg, by_agent);
        assert_eq!(kind, "agent", "{name}");
        assert!(staged && open, "{name}: an agent's close is staged");
        // and the agent does not put its own close in force
        let e = nils_registry::review::commit_as(reg, Some(by_agent), true, "helper@lab", "agent")
            .unwrap_err();
        assert!(e.to_string().contains("R6"), "{name}: {e}");

        // two persons, closed by a person: in force, as before
        let c = campaign::create(
            reg,
            &new(
                "people",
                &q,
                &adj,
                Items::Stacks(vec![ids[3]]),
                2,
                "decision",
            ),
        )
        .unwrap();
        for who in ["anna@lab", "bo@lab"] {
            let a = campaign::claim(reg, c.id, who, Role::Rater, &at(7))
                .unwrap()
                .unwrap();
            campaign::answer(reg, &give(a.assignment.id, who, "brain"), &at(7)).unwrap();
        }
        let closed = close(reg, c.id, "cleo@lab", "person", 8);
        assert!(!closed.staged, "{name}");
        let (kind, _, _, staged, _) = decision(reg, closed.decisions[0]);
        assert_eq!(kind, "person", "{name}");
        assert!(!staged, "{name}: in force");
    }
}

/// Hold the campaign's writers the way a second process would: a
/// transaction on another connection that holds the campaign's row (on
/// SQLite the immediate transaction holds the database), changes what it
/// is given, and lets go after the call on this side has read the state it
/// would act on.
fn while_held<T: Send + 'static>(
    home: &std::path::Path,
    campaign: i64,
    change: &str,
    call: impl FnOnce(&mut Registry) -> T + Send + 'static,
) -> T {
    let mut holder = Home::new(home).open().unwrap();
    let mut caller = Home::new(home).open().unwrap();
    let store = holder.store();
    store.begin().unwrap();
    if matches!(store, Store::Postgres { .. }) {
        let sql = format!(
            "SELECT id FROM {} WHERE id = {campaign} FOR UPDATE",
            store.qualified("campaign")
        );
        store.query(&sql, &[]).unwrap();
    }
    let t = std::thread::spawn(move || call(&mut caller));
    std::thread::sleep(std::time::Duration::from_millis(400));
    let sql = change
        .replace("{campaign}", &holder.store().qualified("campaign"))
        .replace(
            "{assignment}",
            &holder.store().qualified("campaign_assignment"),
        )
        .replace("{item}", &holder.store().qualified("campaign_item"));
    holder.store().batch(&sql).unwrap();
    holder.store().commit().unwrap();
    t.join().unwrap()
}

/// Record 42 S5 and S6 under a second writer: an answer and a metric read
/// the lease and the state again inside their transaction, so a lease that
/// ended or an item that moved on while they waited refuses them; an answer
/// is one per item, rater and round, and a repeat of the same answer on the
/// same assignment is answered again rather than written twice; and two
/// closes cannot both write, since a close takes the campaign from open to
/// closing before it writes anything.
#[test]
fn a_second_writer_never_gets_a_stale_answer_or_a_second_close_in() {
    for mut l in labs() {
        let name = l.name;
        let home = l._dir.path().to_path_buf();
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let q = body_part();
        let adj = json!({"when": "never", "metric": "exact"});
        let c = campaign::create(
            reg,
            &new("race", &q, &adj, Items::Stacks(ids.clone()), 1, "decision"),
        )
        .unwrap();
        let first = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        // the lease ends while the answer waits for the campaign
        let a = first.assignment.id;
        let e = while_held(
            &home,
            c.id,
            &format!("UPDATE {{assignment}} SET state = 'expired' WHERE id = {a}"),
            move |r| campaign::answer(r, &give(a, "anna@lab", "brain"), &at(1)).map(|x| x.answer),
        )
        .unwrap_err();
        assert!(e.to_string().contains("expired"), "{name}: {e}");
        assert_eq!(count(reg, "campaign_answer", ""), 0, "{name}");

        // a repeat of one answer on one assignment is the same answer
        let again = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(2))
            .unwrap()
            .unwrap();
        let one =
            campaign::answer(reg, &give(again.assignment.id, "bo@lab", "brain"), &at(3)).unwrap();
        let two =
            campaign::answer(reg, &give(again.assignment.id, "bo@lab", "brain"), &at(3)).unwrap();
        assert_eq!(one.answer, two.answer, "{name}");
        let e = campaign::answer(reg, &give(again.assignment.id, "bo@lab", "spine"), &at(3))
            .unwrap_err();
        assert!(e.to_string().contains("answered"), "{name}: {e}");
        assert_eq!(count(reg, "campaign_answer", ""), 1, "{name}");
        // and the table holds one answer per item, rater and round
        let dup = format!(
            "INSERT INTO {} (campaign_id, item_id, assignment_id, principal, role, round, author_kind, answered_at) \
             SELECT campaign_id, item_id, assignment_id, principal, role, round, author_kind, answered_at FROM {}",
            reg.store().qualified("campaign_answer"),
            reg.store().qualified("campaign_answer")
        );
        assert!(reg.store().batch(&dup).is_err(), "{name}");

        // a close that waited behind another close writes nothing
        let id = c.id;
        let e = while_held(
            &home,
            c.id,
            "UPDATE {campaign} SET status = 'closed'",
            move |r| {
                campaign::close(
                    r,
                    &Close {
                        campaign: id,
                        who: "cleo@lab",
                        author_kind: "person",
                        model: None,
                        picks: None,
                        sealed: None,
                    },
                    &at(4),
                )
                .map(|x| x.decisions.len())
            },
        );
        assert!(e.is_err(), "{name}: {e:?}");
        assert_eq!(count(reg, "decision", ""), 0, "{name}");
    }
}

/// Record 40 R3: a sample an operator sealed makes every label set holding
/// any of its items sealed, the registry's own finding and never a flag a
/// caller sets, and a model registered as trained on a sealed set, or on a
/// digest no set has, is refused.
#[test]
fn a_sealed_sample_seals_the_sets_that_hold_it_and_trains_nothing() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let label = |stack: Option<i64>, subject: Option<i64>| labels::Label {
            stack_id: stack,
            subject_id: subject,
            what: "body_part".into(),
            value: Some("brain".into()),
            author_kind: "person".into(),
            author: "anna@lab".into(),
            ..labels::Label::default()
        };
        let drawn = vec![label(Some(ids[0]), None)];
        assert!(
            !labels::sealed_among(reg.store(), &drawn).unwrap(),
            "{name}"
        );
        let sealed = labels::seal(reg, "selection:draw@1", None, &ids[..2], "op@lab").unwrap();
        assert_eq!((sealed.stacks, sealed.already), (2, 0), "{name}");
        let again = labels::seal(reg, "selection:draw@1", None, &ids[..2], "op@lab").unwrap();
        assert_eq!((again.stacks, again.already), (0, 2), "{name}");
        assert!(labels::seal(reg, "selection:draw@1", None, &[999_999], "op@lab").is_err());
        assert!(labels::sealed_among(reg.store(), &drawn).unwrap(), "{name}");
        let other = vec![label(Some(ids[2]), None)];
        assert!(
            !labels::sealed_among(reg.store(), &other).unwrap(),
            "{name}"
        );
        // a session's label is sealed when its subject has a sealed stack
        let subject = select(reg, |s| {
            format!(
                "SELECT r.subject_id FROM {} k JOIN {} r ON r.id = k.series_id WHERE k.id = {}",
                s.qualified("stack"),
                s.qualified("series"),
                ids[0]
            )
        })[0]
            .int(0)
            .unwrap();
        let session = vec![label(None, Some(subject))];
        assert!(
            labels::sealed_among(reg.store(), &session).unwrap(),
            "{name}"
        );
        let set = |reg: &mut Registry, digest: &str, sealed: bool, path: Option<&str>| {
            let version = labels::next_version(reg.store(), "bp").unwrap();
            labels::record(
                reg,
                &labels::NewSet {
                    name: "bp",
                    version,
                    kind: "decisions",
                    what: "body_part",
                    source: json!({}),
                    campaign_id: None,
                    handle_id: None,
                    pack_version: None,
                    scheme_digest: None,
                    sealed,
                    rows: 1,
                    digest,
                    place_id: None,
                    path,
                    created_by: "cleo@lab",
                },
            )
            .unwrap()
        };
        let a = "a".repeat(64);
        // record 48 R2: a set trains only from a file its digest names
        let open_dir = TempDir::new("bp-open");
        let text = labels::tsv(&other);
        std::fs::write(open_dir.path().join("labels.tsv"), &text).unwrap();
        let b = hex::encode(ring::digest::digest(&ring::digest::SHA256, text.as_bytes()).as_ref());
        let open_path = open_dir.path().display().to_string();
        let sealed_set = labels::sealed_among(reg.store(), &drawn).unwrap();
        set(reg, &a, sealed_set, None);
        let open_set = labels::sealed_among(reg.store(), &other).unwrap();
        let second = set(reg, &b, open_set, Some(&open_path));
        assert_eq!(second.version, 2, "{name}: a name's next version");
        // a name and a version are one set
        let taken = labels::record(
            reg,
            &labels::NewSet {
                name: "bp",
                version: 1,
                kind: "decisions",
                what: "body_part",
                source: json!({}),
                campaign_id: None,
                handle_id: None,
                pack_version: None,
                scheme_digest: None,
                sealed: false,
                rows: 1,
                digest: &b,
                place_id: None,
                path: None,
                created_by: "cleo@lab",
            },
        );
        assert!(taken.is_err(), "{name}");
        let card = |digest: &str, trained: &str| {
            json!({"name": format!("h-{}", &digest[7..9]), "version": "1", "kind": "pass",
                   "digest": digest, "task": "axis:body_part",
                   "trained_on": {"label_set": format!("sha256:{trained}")}})
        };
        // a set no registry here holds is a foreign claim: the model
        // registers, held at the training site
        let foreign = nils_registry::model::register(
            reg,
            &card(&format!("sha256:{}", "1".repeat(64)), &"c".repeat(64)),
            "op@lab",
        )
        .unwrap();
        assert_eq!(foreign.trained_on_held(), Some("training_site"), "{name}");
        let e = nils_registry::model::register(
            reg,
            &card(&format!("sha256:{}", "2".repeat(64)), &a),
            "op@lab",
        )
        .unwrap_err();
        assert!(e.to_string().contains("R3"), "{name}: {e}");
        nils_registry::model::register(
            reg,
            &card(&format!("sha256:{}", "3".repeat(64)), &b),
            "op@lab",
        )
        .unwrap();
        assert_eq!(count(reg, "audit", " WHERE action = 'labels.seal'"), 2);
    }
}

/// R5 with C15: a person's decision holds a stack at every scope that
/// covers it, not only its own: a series' or a subject's decision keeps
/// v0's label out as a stack's does, and an import that holds everything
/// writes nothing, not even the review items it would have answered.
#[test]
fn v0_labels_keep_out_of_a_person_s_decision_at_any_scope() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let now = nils_registry::time::now_iso();
        for (stack, scope) in [(ids[0], "series"), (ids[2], "subject")] {
            let item = row(
                reg.store(),
                "review_item",
                &[
                    ("kind", Param::from("body_part:missing")),
                    ("scope", Param::from("stack")),
                    ("ref", Param::from(json!({"stack_id": stack}).to_string())),
                    (
                        "evidence",
                        Param::from(json!({"axis": "body_part"}).to_string()),
                    ),
                    ("status", Param::from("open")),
                    ("created_at", Param::from(now.as_str())),
                ],
            );
            nils_registry::review::apply(
                reg,
                &nils_registry::review::Apply {
                    item,
                    member: None,
                    scope,
                    value: Some("neck"),
                    author: nils_registry::review::Author {
                        who: "dan@lab",
                        kind: "person",
                        version: None,
                        model: None,
                    },
                    stage: false,
                    why: None,
                    campaign: None,
                },
            )
            .unwrap();
        }
        let items = count(reg, "review_item", "");
        let (v0, _) = labels::parse_v0(
            "SeriesInstanceUID\tbody_part\tdate\n\
             1.2.840.9.1\tBrain\t2024-05-06\n\
             1.2.840.9.2\tSpine\t2024-05-07\n",
        );
        let allowed: Vec<String> = vec!["brain".into(), "spine".into(), "neck".into()];
        let done = labels::import_v0(reg, &v0, "body_part", &allowed, "cleo@lab", false).unwrap();
        assert_eq!(done.stacks, 4, "{name}: {done:?}");
        assert_eq!(done.held, 4, "{name}: {done:?}");
        assert!(done.decisions.is_empty(), "{name}");
        assert_eq!(count(reg, "decision", ""), 2, "{name}");
        assert_eq!(count(reg, "review_item", ""), items, "{name}");
    }
}

/// A close that died part way leaves its campaign closing; a person runs
/// the close again, which writes the items not yet resolved and counts the
/// ones that were, and an agent or a model may not.
#[test]
fn a_close_that_died_is_run_again_by_a_person() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let q = body_part();
        let adj = json!({"when": "never", "metric": "exact"});
        let c = campaign::create(
            reg,
            &new("again", &q, &adj, Items::Stacks(ids.clone()), 1, "decision"),
        )
        .unwrap();
        for _ in 0..ids.len() {
            let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
                .unwrap()
                .unwrap();
            campaign::answer(reg, &give(a.assignment.id, "anna@lab", "brain"), &at(1)).unwrap();
        }
        let first = campaign::items(reg.store(), c.id).unwrap()[0].id;
        let died = format!(
            "UPDATE {} SET status = 'closing' WHERE id = {}; UPDATE {} SET state = 'resolved' WHERE id = {first}",
            reg.store().qualified("campaign"),
            c.id,
            reg.store().qualified("campaign_item"),
        );
        reg.store().batch(&died).unwrap();
        let by = |kind: &'static str| Close {
            campaign: c.id,
            who: "cleo@lab",
            author_kind: kind,
            model: None,
            picks: None,
            sealed: None,
        };
        let e = campaign::close(reg, &by("agent"), &at(2)).unwrap_err();
        assert!(e.to_string().contains("closing"), "{name}: {e}");
        let closed = campaign::close(reg, &by("person"), &at(3)).unwrap();
        assert_eq!(closed.decisions.len(), ids.len() - 1, "{name}: {closed:?}");
        assert_eq!(closed.resolved, ids.len() as i64, "{name}");
        assert_eq!(closed.unresolved, 0, "{name}");
        let status = campaign::get(reg.store(), c.id).unwrap().unwrap().status;
        assert_eq!(status, "closed", "{name}");
    }
}

/// R5 under a second writer: an import reads what stands inside its own
/// transaction, so a person's decision another process commits while the
/// import waits for the registry holds the stack, and v0's label never
/// writes over it.
#[test]
fn a_v0_import_reads_what_stands_inside_its_transaction() {
    for mut l in labs() {
        let name = l.name;
        let home = l._dir.path().to_path_buf();
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let mut holder = Home::new(&home).open().unwrap();
        let mut caller = Home::new(&home).open().unwrap();
        let store = holder.store();
        store.begin().unwrap();
        let now = nils_registry::time::now_iso();
        row(
            store,
            "decision",
            &[
                ("scope", Param::from("stack")),
                ("ref", Param::from(ids[0].to_string())),
                ("axis", Param::from("body_part")),
                ("value", Param::from("neck")),
                ("actor", Param::from("dan@lab")),
                ("author_kind", Param::from("person")),
                ("decided_at", Param::from(now.as_str())),
                ("committed_at", Param::from(now.as_str())),
            ],
        );
        let t = std::thread::spawn(move || {
            let (v0, _) = labels::parse_v0("1.2.840.9.1\tBrain\t2024-05-06\n");
            labels::import_v0(
                &mut caller,
                &v0,
                "body_part",
                &["brain".to_string()],
                "cleo@lab",
                false,
            )
            .unwrap()
        });
        std::thread::sleep(std::time::Duration::from_millis(400));
        holder.store().commit().unwrap();
        let done = t.join().unwrap();
        assert_eq!(done.held, 1, "{name}: {done:?}");
        assert!(done.decisions.is_empty(), "{name}");
    }
}

// ------------------------------------------------------------ record 45

/// The constraints an axes question carries, as the engine freezes them
/// from a pack (`nils_pack::legal`): three axes, a multi-valued one with an
/// exclusion group, and a technique that implies its base contrast.
fn axes_question() -> serde_json::Value {
    json!({
        "kind": "axes",
        "axes": ["base", "technique", "modifier"],
        "constraints": {
            "pack": "test@1",
            "values": {
                "base": ["T1w", "T2w", "PDw"],
                "technique": ["MPRAGE", "TSE", "SE"],
                "modifier": ["FLAIR", "STIR", "FatSat"]
            },
            "multi": ["modifier"],
            "groups": {"modifier": {"IR_CONTRAST": ["FLAIR", "STIR"]}},
            "implications": [{
                "rule": "base/technique:MPRAGE",
                "when": {"axis": "technique", "is": "MPRAGE"},
                "then": [{"axis": "base", "value": "T1w"}]
            }]
        }
    })
}

fn person_closes(c: i64) -> Close<'static> {
    Close {
        campaign: c,
        who: "cleo@lab",
        author_kind: "person",
        model: None,
        picks: None,
        sealed: None,
    }
}

/// Record 45 E4: an answer the pack forbids is refused before anything is
/// written, and three raters on an axes campaign give one decision per axis
/// per item, agreement measured whole and per axis, the label set one row
/// per axis.
#[test]
fn three_raters_on_an_axes_campaign_give_one_decision_per_axis_per_item() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let q = axes_question();
        let adj = json!({"when": "disagree", "metric": "kappa"});
        let c = campaign::create(
            reg,
            &new("axes", &q, &adj, Items::Stacks(ids.clone()), 3, "decision"),
        )
        .unwrap();
        let items = campaign::items(reg.store(), c.id).unwrap();
        assert_eq!(items.len(), 2, "{name}");
        let r = nils_registry::review::item(reg.store(), items[0].review_item_id)
            .unwrap()
            .unwrap();
        assert_eq!(r.kind, "campaign.axes", "{name}");
        assert_eq!(
            r.evidence["axes"],
            json!(["base", "technique", "modifier"]),
            "{name}"
        );
        // an axes question is not made without its constraints
        let bare = json!({"kind": "axes", "axes": ["base"]});
        assert!(
            campaign::create(
                reg,
                &new("bare", &bare, &adj, Items::Stacks(ids.clone()), 1, "none")
            )
            .is_err(),
            "{name}"
        );

        // the refusals, each before anything is written
        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        for (bad, says) in [
            (
                r#"{"base": "T2w", "technique": "MPRAGE", "modifier": []}"#,
                "technique:MPRAGE",
            ),
            (
                r#"{"base": "T1w", "technique": "TSE", "modifier": ["FLAIR", "STIR"]}"#,
                "IR_CONTRAST",
            ),
            (
                r#"{"base": "T1w", "technique": "TSE"}"#,
                "modifier is missing",
            ),
            (
                r#"{"base": "T1w", "technique": "TSE", "modifier": null, "construct": "x"}"#,
                "does not ask",
            ),
            (
                r#"{"base": ["T1w", "T2w"], "technique": "TSE", "modifier": null}"#,
                "holds one value",
            ),
            (
                r#"{"base": "T3w", "technique": "TSE", "modifier": null}"#,
                "not a value of base",
            ),
            ("T1w", "an object"),
        ] {
            let e =
                campaign::answer(reg, &give(a.assignment.id, "anna@lab", bad), &at(1)).unwrap_err();
            assert!(
                matches!(e, campaign::Error::Invalid(_)) && e.to_string().contains(says),
                "{name}: {bad}: {e}"
            );
        }
        assert_eq!(count(reg, "campaign_answer", ""), 0, "{name}");

        // three raters on each item; the same joint answer in another order
        // is the same answer
        let first = [
            r#"{"base": "T1w", "technique": "MPRAGE", "modifier": ["FatSat"]}"#,
            r#"{"modifier": "FatSat", "technique": "MPRAGE", "base": "T1w"}"#,
            r#"{"technique": "MPRAGE", "modifier": ["FatSat"], "base": "T1w"}"#,
        ];
        let second = [
            r#"{"base": "T2w", "technique": "TSE", "modifier": ["FatSat", "FLAIR"]}"#,
            r#"{"base": "T2w", "technique": "TSE", "modifier": ["FLAIR", "FatSat"]}"#,
            r#"{"base": "T2w", "technique": "TSE", "modifier": ["FLAIR", "FatSat", "FLAIR"]}"#,
        ];
        let mut asked = vec![(a, "anna@lab")];
        for who in ["bo@lab", "cy@lab"] {
            asked.push((
                campaign::claim(reg, c.id, who, Role::Rater, &at(0))
                    .unwrap()
                    .unwrap(),
                who,
            ));
        }
        for (i, (cl, who)) in asked.iter().enumerate() {
            assert_eq!(cl.item.position, 0, "{name}");
            let done =
                campaign::answer(reg, &give(cl.assignment.id, who, first[i]), &at(2)).unwrap();
            assert_eq!(done.state, if i == 2 { "agreed" } else { "open" }, "{name}");
        }
        for (i, who) in ["anna@lab", "bo@lab", "cy@lab"].iter().enumerate() {
            let cl = campaign::claim(reg, c.id, who, Role::Rater, &at(3))
                .unwrap()
                .unwrap();
            assert_eq!(cl.item.position, 1, "{name}");
            campaign::answer(reg, &give(cl.assignment.id, who, second[i]), &at(4)).unwrap();
        }
        let it = &campaign::items(reg.store(), c.id).unwrap()[1];
        assert_eq!(it.state, "agreed", "{name}");
        assert_eq!(it.outcome["per_axis"]["modifier"], 1.0, "{name}");
        assert_eq!(
            count(reg, "decision", ""),
            0,
            "{name}: an answer is no decision"
        );

        let closed = campaign::close(reg, &person_closes(c.id), &at(5)).unwrap();
        assert_eq!(closed.resolved, 2, "{name}: {:?}", closed.refused);
        assert_eq!(closed.decisions.len(), 6, "{name}: three axes of two items");
        assert!(!closed.staged, "{name}: persons only, in force");
        // one decision in force per axis per stack, and no other
        let rows = select(reg, |s| {
            format!(
                "SELECT ref, axis, value, campaign_id FROM {} WHERE withdrawn_at IS NULL AND committed_at IS NOT NULL ORDER BY ref, axis",
                s.qualified("decision")
            )
        });
        let got: Vec<(String, String, Option<String>)> = rows
            .iter()
            .map(|r| {
                (
                    r.text(0).unwrap().to_string(),
                    r.text(1).unwrap().to_string(),
                    r.opt_text(2).unwrap().map(str::to_string),
                )
            })
            .collect();
        let (s0, s1) = (ids[0].to_string(), ids[1].to_string());
        let mut want = vec![
            (s0.clone(), "base".to_string(), Some("T1w".to_string())),
            (
                s0.clone(),
                "modifier".to_string(),
                Some("FatSat".to_string()),
            ),
            (
                s0.clone(),
                "technique".to_string(),
                Some("MPRAGE".to_string()),
            ),
            (s1.clone(), "base".to_string(), Some("T2w".to_string())),
            (
                s1.clone(),
                "modifier".to_string(),
                Some("FLAIR,FatSat".to_string()),
            ),
            (s1.clone(), "technique".to_string(), Some("TSE".to_string())),
        ];
        want.sort();
        assert_eq!(got, want, "{name}");
        assert!(
            rows.iter().all(|r| r.opt_int(3).unwrap() == Some(c.id)),
            "{name}: each names its campaign"
        );
        // the item's review item is closed, naming every decision
        let it = &campaign::items(reg.store(), c.id).unwrap()[0];
        assert_eq!(it.state, "resolved", "{name}");
        assert_eq!(
            it.outcome["decisions"].as_object().unwrap().len(),
            3,
            "{name}"
        );
        let r = nils_registry::review::item(reg.store(), it.review_item_id)
            .unwrap()
            .unwrap();
        assert_eq!(r.status, "accepted", "{name}");
        // agreement whole and per axis
        assert_eq!(closed.agreement["exact"], 1.0, "{name}");
        for axis in ["base", "technique", "modifier"] {
            assert_eq!(closed.agreement["per_axis"][axis]["exact"], 1.0, "{name}");
        }
        // the label set: a row per axis per item, each its decision
        let rows = labels::campaign_labels(reg.store(), c.id, Of::Outcomes).unwrap();
        assert_eq!(rows.len(), 6, "{name}");
        assert!(rows.iter().all(|l| l.decision_id.is_some()), "{name}");
        let answers = labels::campaign_labels(reg.store(), c.id, Of::Answers).unwrap();
        assert_eq!(
            answers.len(),
            18,
            "{name}: three raters, two items, three axes"
        );
    }
}

/// Record 45 E4: an axes campaign over open review items asks each stack
/// once, and its close answers the adopted questions axis by axis: a
/// group's member is decided on its own, a stack's question is closed by
/// the decision on its axis; raters who disagree on one axis are measured
/// per axis.
#[test]
fn an_axes_campaign_over_review_items_answers_them_axis_by_axis() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let now = nils_registry::time::now_iso();
        let store = reg.store();
        // a base question on each stack, grouped, and a technique question
        // on the first
        let group = row(
            store,
            "review_item",
            &[
                ("kind", Param::from("base:low_confidence")),
                ("scope", Param::from("group")),
                ("ref", Param::from(json!({"group": "g"}).to_string())),
                (
                    "evidence",
                    Param::from(json!({"axis": "base", "confidence": 0.4}).to_string()),
                ),
                ("status", Param::from("open")),
                ("created_at", Param::from(now.as_str())),
                ("members", Param::Int(2)),
            ],
        );
        for s in &ids {
            row(
                store,
                "review_member",
                &[("item_id", Param::Int(group)), ("stack_id", Param::Int(*s))],
            );
        }
        let own = row(
            store,
            "review_item",
            &[
                ("kind", Param::from("technique:missing")),
                ("scope", Param::from("stack")),
                ("ref", Param::from(json!({"stack_id": ids[0]}).to_string())),
                (
                    "evidence",
                    Param::from(json!({"axis": "technique", "confidence": 0.2}).to_string()),
                ),
                ("status", Param::from("open")),
                ("created_at", Param::from(now.as_str())),
            ],
        );
        let q = axes_question();
        let adj = json!({"when": "never"});
        // an item about an axis the question does not ask is refused
        let only_base = json!({"kind": "axes", "axes": ["modifier"],
            "constraints": {"values": {"modifier": ["FLAIR"]}, "multi": ["modifier"], "groups": {}, "implications": []}});
        assert!(
            campaign::create(
                reg,
                &new(
                    "wrong",
                    &only_base,
                    &adj,
                    Items::Review(vec![own]),
                    1,
                    "decision"
                )
            )
            .is_err(),
            "{name}"
        );
        let c = campaign::create(
            reg,
            &new(
                "adopt-axes",
                &q,
                &adj,
                Items::Review(vec![group, own]),
                2,
                "decision",
            ),
        )
        .unwrap();
        let items = campaign::items(reg.store(), c.id).unwrap();
        assert_eq!(items.len(), 2, "{name}: one item per stack");
        assert_eq!(items[0].stack_id, Some(ids[0]), "{name}");
        // one open campaign asks each adopted item
        assert!(
            campaign::create(
                reg,
                &new("again", &q, &adj, Items::Review(vec![own]), 1, "decision")
            )
            .is_err(),
            "{name}"
        );
        let answer = [
            (
                0,
                r#"{"base": "T1w", "technique": "MPRAGE", "modifier": null}"#,
                r#"{"base": "T1w", "technique": "MPRAGE", "modifier": []}"#,
            ),
            (
                1,
                r#"{"base": "PDw", "technique": "TSE", "modifier": null}"#,
                r#"{"base": "PDw", "technique": "SE", "modifier": null}"#,
            ),
        ];
        for (_, x, y) in answer {
            for (who, v) in [("anna@lab", x), ("bo@lab", y)] {
                let cl = campaign::claim(reg, c.id, who, Role::Rater, &at(0))
                    .unwrap()
                    .unwrap();
                campaign::answer(reg, &give(cl.assignment.id, who, v), &at(1)).unwrap();
            }
        }
        let items = campaign::items(reg.store(), c.id).unwrap();
        assert_eq!(items[0].state, "agreed", "{name}");
        assert_eq!(items[1].state, "disagreed", "{name}");
        let agreement = campaign::agreement(reg.store(), c.id).unwrap();
        assert_eq!(agreement["exact"], 0.5, "{name}");
        assert_eq!(agreement["per_axis"]["base"]["exact"], 1.0, "{name}");
        assert_eq!(agreement["per_axis"]["technique"]["exact"], 0.5, "{name}");
        let closed = campaign::close(reg, &person_closes(c.id), &at(2)).unwrap();
        assert_eq!(closed.resolved, 1, "{name}: {:?}", closed.refused);
        assert_eq!(closed.unresolved, 1, "{name}");
        assert_eq!(closed.decisions.len(), 3, "{name}");
        // the first stack's base decided as the group's member, its
        // technique question closed by the technique decision
        let members = nils_registry::review::members(reg.store(), group).unwrap();
        let decided: Vec<(i64, bool)> = members
            .iter()
            .map(|m| (m.stack_id, m.decided_at.is_some()))
            .collect();
        assert_eq!(decided, [(ids[0], true), (ids[1], false)], "{name}");
        let g = nils_registry::review::item(reg.store(), group)
            .unwrap()
            .unwrap();
        assert_eq!(g.status, "open", "{name}: the second member waits");
        let t = nils_registry::review::item(reg.store(), own)
            .unwrap()
            .unwrap();
        assert_eq!(t.status, "accepted", "{name}");
        assert_eq!(
            count(
                reg,
                "decision",
                &format!(" WHERE ref = '{}' AND withdrawn_at IS NULL", ids[0])
            ),
            3,
            "{name}"
        );
    }
}

/// Record 45 R5: System 1's question is held to its shape, and to the
/// pack's legal combinations where they are given; one open per stack; and
/// a chosen candidate answers every axis at once, a decision per axis, the
/// item closed.
#[test]
fn a_classify_asked_item_is_its_shape_and_a_candidate_answers_every_axis() {
    let example: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../contracts/review-item/v4/classify.asked.example.json"),
        )
        .unwrap(),
    )
    .unwrap();
    let evidence = example["evidence"].clone();
    assert_eq!(example["kind"], "classify.asked");
    nils_registry::asked::check(&evidence, None).unwrap();
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let constraints = axes_question()["constraints"].clone();
        // an illegal candidate is refused with the pack's constraints
        let mut bad = evidence.clone();
        bad["candidates"][1]["values"]["base"] = json!("T2w");
        bad["candidates"][1]["values"]["technique"] = json!("MPRAGE");
        let e = nils_registry::asked::raise(reg.store(), ids[0], &bad, Some(&constraints), None)
            .unwrap_err();
        assert!(e.to_string().contains("MPRAGE"), "{name}: {e}");
        // out of order, or not summing to one or less, is not the shape
        let mut swapped = evidence.clone();
        swapped["candidates"][0]["p"] = json!(0.1);
        assert!(
            nils_registry::asked::check(&swapped, None).is_err(),
            "{name}"
        );
        let first =
            nils_registry::asked::raise(reg.store(), ids[0], &evidence, Some(&constraints), None)
                .unwrap();
        let second =
            nils_registry::asked::raise(reg.store(), ids[0], &evidence, Some(&constraints), None)
                .unwrap();
        let was = nils_registry::review::item(reg.store(), first)
            .unwrap()
            .unwrap();
        assert_eq!(was.status, "superseded", "{name}: one open per stack");
        let item = nils_registry::review::item(reg.store(), second)
            .unwrap()
            .unwrap();
        assert_eq!(item.kind, "classify.asked", "{name}");
        // the first candidate, chosen in Review
        let values: Vec<(String, Option<String>)> = vec![
            ("base".into(), Some("T1w".into())),
            ("technique".into(), Some("MPRAGE".into())),
            ("modifier".into(), Some("FatSat".into())),
        ];
        let applied = nils_registry::review::apply_values(
            reg,
            &nils_registry::review::Apply {
                item: second,
                member: None,
                scope: "stack",
                value: None,
                author: nils_registry::review::Author {
                    who: "anna@lab",
                    kind: "person",
                    version: None,
                    model: None,
                },
                stage: false,
                why: Some("the first candidate"),
                campaign: None,
            },
            &values,
        )
        .unwrap();
        assert_eq!(applied.len(), 3, "{name}");
        let item = nils_registry::review::item(reg.store(), second)
            .unwrap()
            .unwrap();
        assert_eq!(item.status, "accepted", "{name}");
        assert_eq!(
            count(
                reg,
                "decision",
                &format!(" WHERE ref = '{}' AND committed_at IS NOT NULL", ids[0])
            ),
            3,
            "{name}"
        );
        // an axis the item does not ask is refused, and nothing is written
        let third =
            nils_registry::asked::raise(reg.store(), ids[1], &evidence, None, None).unwrap();
        let before = count(reg, "decision", "");
        let e = nils_registry::review::apply_values(
            reg,
            &nils_registry::review::Apply {
                item: third,
                member: None,
                scope: "stack",
                value: None,
                author: nils_registry::review::Author {
                    who: "anna@lab",
                    kind: "person",
                    version: None,
                    model: None,
                },
                stage: false,
                why: None,
                campaign: None,
            },
            &[
                ("base".into(), Some("T1w".into())),
                ("construct".into(), None),
            ],
        )
        .unwrap_err();
        assert!(
            e.to_string().contains("does not ask about construct"),
            "{name}: {e}"
        );
        assert_eq!(
            count(reg, "decision", ""),
            before,
            "{name}: nothing written"
        );
    }
}

/// Wave 43's proof: a campaign made from the model's grouped review items
/// had 3 items for 239 stacks, so a rater answered a confidence band, not
/// a stack. A group is asked member by member: one item per stack not yet
/// decided, each closing into that member's decision, and the group stays
/// open until its last member is decided.
#[test]
fn a_campaign_asks_a_grouped_review_item_stack_by_stack() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let now = nils_registry::time::now_iso();
        let store = reg.store();
        let group = row(
            store,
            "review_item",
            &[
                ("kind", Param::from("body_part:model")),
                ("scope", Param::from("group")),
                ("ref", Param::from(json!({"band": "0.5-0.7"}).to_string())),
                (
                    "evidence",
                    Param::from(json!({"axis": "body_part", "value": "brain"}).to_string()),
                ),
                ("status", Param::from("open")),
                ("created_at", Param::from(now.as_str())),
                ("members", Param::Int(3)),
            ],
        );
        for s in &ids[..3] {
            row(
                store,
                "review_member",
                &[
                    ("item_id", Param::Int(group)),
                    ("stack_id", Param::Int(*s)),
                    (
                        "evidence",
                        Param::from(json!({"value": "brain", "p": 0.6}).to_string()),
                    ),
                ],
            );
        }
        let single = row(
            store,
            "review_item",
            &[
                ("kind", Param::from("body_part:conflict")),
                ("scope", Param::from("stack")),
                ("ref", Param::from(json!({"stack_id": ids[3]}).to_string())),
                (
                    "evidence",
                    Param::from(json!({"axis": "body_part"}).to_string()),
                ),
                ("status", Param::from("open")),
                ("created_at", Param::from(now.as_str())),
            ],
        );
        let q = body_part();
        let adj = json!({"when": "never"});
        let found = campaign::review_items(
            reg.store(),
            &campaign::ReviewQuery {
                kind_prefix: Some("body_part:".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(found, vec![group, single], "{name}");
        let c = campaign::create(
            reg,
            &new("bands", &q, &adj, Items::Review(found), 1, "decision"),
        )
        .unwrap();
        let items = campaign::items(reg.store(), c.id).unwrap();
        assert_eq!(items.len(), 4, "one item per stack: {name}");
        let of_group: Vec<&campaign::Item> =
            items.iter().filter(|i| i.review_item_id == group).collect();
        assert_eq!(
            of_group
                .iter()
                .map(|i| i.stack_id.unwrap())
                .collect::<Vec<_>>(),
            ids[..3].to_vec(),
            "{name}"
        );
        assert_eq!(
            of_group[0].key,
            format!("review:{group}:stack:{}", ids[0]),
            "{name}"
        );
        // every item answered but one member of the group, whose lease bo
        // holds and leaves to run
        let mut left = None;
        let mut minute = 0;
        while left.is_none() {
            let a = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(minute))
                .unwrap()
                .unwrap();
            if a.item.review_item_id == group {
                left = a.item.stack_id;
            } else {
                campaign::answer(reg, &give(a.assignment.id, "bo@lab", "spine"), &at(minute))
                    .unwrap();
            }
            minute += 1;
        }
        while let Some(a) =
            campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(minute)).unwrap()
        {
            campaign::answer(
                reg,
                &give(a.assignment.id, "anna@lab", "spine"),
                &at(minute),
            )
            .unwrap();
            minute += 1;
        }
        let left = left.unwrap();
        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(5),
        )
        .unwrap();
        assert_eq!((closed.resolved, closed.unresolved), (3, 1), "{name}");
        assert_eq!(closed.decisions.len(), 3, "{name}");
        // one decision per answered member, at its stack
        let decided = count(
            reg,
            "decision",
            " WHERE scope = 'stack' AND value = 'spine' AND committed_at IS NOT NULL",
        );
        assert_eq!(decided, 3, "{name}");
        // the group waits for its last member
        let r = nils_registry::review::item(reg.store(), group)
            .unwrap()
            .unwrap();
        assert_eq!(r.status, "open", "{name}");
        let undecided: Vec<i64> = nils_registry::review::members(reg.store(), group)
            .unwrap()
            .iter()
            .filter(|m| m.decided_at.is_none())
            .map(|m| m.stack_id)
            .collect();
        assert_eq!(undecided, vec![left], "{name}");
        // a later campaign asks only the member left, and closes the group
        let c2 = campaign::create(
            reg,
            &new("rest", &q, &adj, Items::Review(vec![group]), 1, "decision"),
        )
        .unwrap();
        let items = campaign::items(reg.store(), c2.id).unwrap();
        assert_eq!(items.len(), 1, "{name}");
        assert_eq!(items[0].stack_id, Some(left), "{name}");
        let a = campaign::claim(reg, c2.id, "anna@lab", Role::Rater, &at(10))
            .unwrap()
            .unwrap();
        campaign::answer(reg, &give(a.assignment.id, "anna@lab", "brain"), &at(10)).unwrap();
        campaign::close(
            reg,
            &Close {
                campaign: c2.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(11),
        )
        .unwrap();
        let r = nils_registry::review::item(reg.store(), group)
            .unwrap()
            .unwrap();
        assert_eq!(r.status, "accepted", "{name}");
    }
}

/// The review of wave 43's fixes: a member of a group a campaign asks,
/// which a person decided on their own while the campaign was open, keeps
/// that person's decision; the close skips it and says so, as it refuses
/// a stack item whose review item was closed meanwhile.
#[test]
fn a_member_decided_while_the_campaign_was_open_is_skipped_at_close() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let now = nils_registry::time::now_iso();
        let store = reg.store();
        let group = row(
            store,
            "review_item",
            &[
                ("kind", Param::from("body_part:model")),
                ("scope", Param::from("group")),
                ("ref", Param::from(json!({"band": "0.5-0.7"}).to_string())),
                (
                    "evidence",
                    Param::from(json!({"axis": "body_part", "value": "brain"}).to_string()),
                ),
                ("status", Param::from("open")),
                ("created_at", Param::from(now.as_str())),
                ("members", Param::Int(2)),
            ],
        );
        for s in &ids {
            row(
                store,
                "review_member",
                &[
                    ("item_id", Param::Int(group)),
                    ("stack_id", Param::Int(*s)),
                    (
                        "evidence",
                        Param::from(json!({"value": "brain"}).to_string()),
                    ),
                ],
            );
        }
        let q = body_part();
        let adj = json!({"when": "never"});
        let c = campaign::create(
            reg,
            &new("race", &q, &adj, Items::Review(vec![group]), 1, "decision"),
        )
        .unwrap();
        for minute in 0..2 {
            let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(minute))
                .unwrap()
                .unwrap();
            campaign::answer(
                reg,
                &give(a.assignment.id, "anna@lab", "spine"),
                &at(minute),
            )
            .unwrap();
        }
        // a person decides the first member on their own meanwhile
        nils_registry::review::apply(
            reg,
            &nils_registry::review::Apply {
                item: group,
                member: Some(ids[0]),
                scope: "stack",
                value: Some("neck"),
                author: nils_registry::review::Author {
                    who: "dora@lab",
                    kind: "person",
                    version: None,
                    model: None,
                },
                stage: false,
                why: Some("looked myself"),
                campaign: None,
            },
        )
        .unwrap();
        let closed = campaign::close(
            reg,
            &Close {
                campaign: c.id,
                who: "cleo@lab",
                author_kind: "person",
                model: None,
                picks: None,
                sealed: None,
            },
            &at(5),
        )
        .unwrap();
        assert_eq!(closed.decisions.len(), 1, "{name}: {closed:?}");
        assert_eq!(closed.skipped.len(), 1, "{name}: {closed:?}");
        assert!(
            closed.skipped[0].1.contains("decided"),
            "{name}: {closed:?}"
        );
        assert_eq!(closed.as_json()["skipped"].as_array().unwrap().len(), 1);
        // the person's value stands on the first member
        let standing = select(reg, |s| {
            format!(
                "SELECT value FROM {} WHERE scope = 'stack' AND ref = '{}' AND withdrawn_at IS NULL",
                s.qualified("decision"),
                ids[0]
            )
        });
        assert_eq!(standing.len(), 1, "{name}");
        assert_eq!(standing[0].text(0).unwrap(), "neck", "{name}");
        // and the group is closed, its last member decided by the campaign
        let r = nils_registry::review::item(reg.store(), group)
            .unwrap()
            .unwrap();
        assert_eq!(r.status, "accepted", "{name}");
    }
}

/// Wave 43's fix and record 45 together: an axis question asks a grouped
/// review item one item per undecided member, an axes question over the same
/// group asks each stack once, one open campaign asks the group at a time,
/// and a member someone decided while an axes campaign was open keeps that
/// decision, its axis skipped at the close and the stack's other axes
/// written.
#[test]
fn a_grouped_item_is_asked_once_per_stack_by_an_axis_or_an_axes_campaign() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let now = nils_registry::time::now_iso();
        let store = reg.store();
        let mut groups = Vec::new();
        for g in ["g1", "g2"] {
            let group = row(
                store,
                "review_item",
                &[
                    ("kind", Param::from("base:low_confidence")),
                    ("scope", Param::from("group")),
                    ("ref", Param::from(json!({"group": g}).to_string())),
                    (
                        "evidence",
                        Param::from(json!({"axis": "base", "confidence": 0.4}).to_string()),
                    ),
                    ("status", Param::from("open")),
                    ("created_at", Param::from(now.as_str())),
                    ("members", Param::Int(2)),
                ],
            );
            for s in &ids {
                row(
                    store,
                    "review_member",
                    &[("item_id", Param::Int(group)), ("stack_id", Param::Int(*s))],
                );
            }
            groups.push(group);
        }
        let adj = json!({"when": "never"});
        let base = json!({"kind": "axis", "axis": "base", "values": ["T1w", "T2w", "PDw"]});
        let c1 = campaign::create(
            reg,
            &new(
                "by-member",
                &base,
                &adj,
                Items::Review(vec![groups[0]]),
                1,
                "decision",
            ),
        )
        .unwrap();
        let items = campaign::items(reg.store(), c1.id).unwrap();
        assert_eq!(
            items.iter().map(|i| i.stack_id).collect::<Vec<_>>(),
            ids.iter().copied().map(Some).collect::<Vec<_>>(),
            "{name}: one item per member"
        );
        // an axes campaign may not ask the group the open one asks
        let q = axes_question();
        assert!(
            campaign::create(
                reg,
                &new(
                    "twice",
                    &q,
                    &adj,
                    Items::Review(vec![groups[0]]),
                    1,
                    "decision"
                )
            )
            .is_err(),
            "{name}"
        );
        // over the other group, and the first again through it: each stack once
        let c2 = campaign::create(
            reg,
            &new(
                "axes-once",
                &q,
                &adj,
                Items::Review(vec![groups[1]]),
                1,
                "decision",
            ),
        )
        .unwrap();
        let items = campaign::items(reg.store(), c2.id).unwrap();
        assert_eq!(items.len(), 2, "{name}: one item per stack");
        for _ in 0..2 {
            let a = campaign::claim(reg, c2.id, "anna@lab", Role::Rater, &at(0))
                .unwrap()
                .unwrap();
            campaign::answer(
                reg,
                &give(
                    a.assignment.id,
                    "anna@lab",
                    r#"{"base": "T2w", "technique": "TSE", "modifier": null}"#,
                ),
                &at(1),
            )
            .unwrap();
        }
        // a person decides the first stack's base through the group meanwhile
        nils_registry::review::apply(
            reg,
            &nils_registry::review::Apply {
                item: groups[1],
                member: Some(ids[0]),
                scope: "stack",
                value: Some("PDw"),
                author: nils_registry::review::Author {
                    who: "dora@lab",
                    kind: "person",
                    version: None,
                    model: None,
                },
                stage: false,
                why: Some("looked myself"),
                campaign: None,
            },
        )
        .unwrap();
        let closed = campaign::close(reg, &person_closes(c2.id), &at(2)).unwrap();
        assert_eq!(closed.resolved, 2, "{name}: {closed:?}");
        assert_eq!(closed.skipped.len(), 1, "{name}: {closed:?}");
        assert!(
            closed.skipped[0].1.starts_with("base of stack"),
            "{name}: {closed:?}"
        );
        // the first stack: technique and modifier; the second: every axis
        assert_eq!(closed.decisions.len(), 5, "{name}: {closed:?}");
        let standing = select(reg, |s| {
            format!(
                "SELECT value FROM {} WHERE scope = 'stack' AND ref = '{}' AND axis = 'base' AND withdrawn_at IS NULL",
                s.qualified("decision"),
                ids[0]
            )
        });
        assert_eq!(standing.len(), 1, "{name}");
        assert_eq!(
            standing[0].text(0).unwrap(),
            "PDw",
            "{name}: the person's stands"
        );
        let g = nils_registry::review::item(reg.store(), groups[1])
            .unwrap()
            .unwrap();
        assert_eq!(g.status, "accepted", "{name}: both members decided");
    }
}

/// Record 48, how the reference is read: a rater answers can't tell on an
/// axis where the data give no clue, and may mark a stack unsure. Can't
/// tell is an answer the pack's constraints never reject and that stands
/// alone; two raters who say it agree, and one who says a value disagrees;
/// the close writes no decision on it; it is counted per axis, and the
/// label sets carry it as can't tell and carry the unsure mark.
#[test]
fn can_t_tell_is_an_answer_that_never_becomes_a_decision() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let q = axes_question();
        let adj = json!({"when": "disagree", "metric": "kappa"});
        let c = campaign::create(
            reg,
            &new(
                "cant-tell",
                &q,
                &adj,
                Items::Stacks(ids.clone()),
                2,
                "decision",
            ),
        )
        .unwrap();
        // a pack that names the word as a value is refused
        let mut clash = axes_question();
        clash["constraints"]["values"]["base"] = json!(["T1w", "cant_tell"]);
        let e = campaign::create(
            reg,
            &new("clash", &clash, &adj, Items::Stacks(ids.clone()), 1, "none"),
        )
        .unwrap_err();
        assert!(e.to_string().contains("never a value"), "{name}: {e}");
        // the word is a rater's answer only: a suggestion, a candidate or
        // the pack's own read of a joint refuses it
        let constraints = &q["constraints"];
        let axes: Vec<String> = ["base", "technique", "modifier"].map(String::from).to_vec();
        let text = r#"{"base": "cant_tell", "technique": "TSE", "modifier": null}"#;
        assert!(
            campaign::joint_of(&axes, constraints, text).is_err(),
            "{name}"
        );
        assert!(
            campaign::answer_joint_of(&axes, constraints, text).is_ok(),
            "{name}"
        );

        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        for (bad, says) in [
            (
                r#"{"base": "T1w", "technique": "TSE", "modifier": ["cant_tell", "FLAIR"]}"#,
                "stands alone",
            ),
            (
                r#"{"base": "cant_tell", "technique": "TSE"}"#,
                "modifier is missing",
            ),
        ] {
            let e =
                campaign::answer(reg, &give(a.assignment.id, "anna@lab", bad), &at(1)).unwrap_err();
            assert!(e.to_string().contains(says), "{name}: {bad}: {e}");
        }
        assert_eq!(count(reg, "campaign_answer", ""), 0, "{name}");

        // item 0: both say can't tell on base; MPRAGE's implication on base
        // does not reject it, and anna marks the stack unsure
        let first = r#"{"base": "cant_tell", "technique": "MPRAGE", "modifier": null}"#;
        let first_again = r#"{"modifier": [], "technique": "MPRAGE", "base": ["cant_tell"]}"#;
        let done = campaign::answer(
            reg,
            &Given {
                unsure: true,
                ..give(a.assignment.id, "anna@lab", first)
            },
            &at(1),
        )
        .unwrap();
        assert_eq!(done.state, "open", "{name}");
        let b = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(1))
            .unwrap()
            .unwrap();
        assert_eq!(b.item.position, 0, "{name}");
        let done =
            campaign::answer(reg, &give(b.assignment.id, "bo@lab", first_again), &at(2)).unwrap();
        assert_eq!(done.state, "agreed", "{name}: two can't tells agree");

        // item 1: can't tell against a value disagrees
        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(3))
            .unwrap()
            .unwrap();
        campaign::answer(
            reg,
            &give(
                a.assignment.id,
                "anna@lab",
                r#"{"base": "T2w", "technique": "cant_tell", "modifier": ["FLAIR"]}"#,
            ),
            &at(3),
        )
        .unwrap();
        let b = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(3))
            .unwrap()
            .unwrap();
        let done = campaign::answer(
            reg,
            &give(
                b.assignment.id,
                "bo@lab",
                r#"{"base": "T2w", "technique": "TSE", "modifier": ["FLAIR"]}"#,
            ),
            &at(4),
        )
        .unwrap();
        assert_eq!(done.state, "needs_adjudication", "{name}");
        let j = campaign::claim(reg, c.id, "cleo@lab", Role::Adjudicator, &at(4))
            .unwrap()
            .unwrap();
        campaign::answer(
            reg,
            &give(
                j.assignment.id,
                "cleo@lab",
                r#"{"base": "T2w", "technique": "TSE", "modifier": "FLAIR"}"#,
            ),
            &at(5),
        )
        .unwrap();

        // the answers keep the word and the mark
        let all = campaign::answers(reg.store(), c.id).unwrap();
        assert_eq!(
            all[0].value.as_deref(),
            Some(r#"{"base":"cant_tell","modifier":[],"technique":"MPRAGE"}"#),
            "{name}"
        );
        assert_eq!(
            all[0].value, all[1].value,
            "{name}: one text for one answer"
        );
        assert!(all[0].unsure && !all[1].unsure, "{name}");
        assert_eq!(all[0].as_json()["unsure"], true, "{name}");
        // counted per axis, a finding of its own, with the unsure marks
        let agreement = campaign::agreement(reg.store(), c.id).unwrap();
        assert_eq!(agreement["per_axis"]["base"]["cant_tell"], 2, "{name}");
        assert_eq!(agreement["per_axis"]["technique"]["cant_tell"], 1, "{name}");
        assert_eq!(agreement["per_axis"]["modifier"]["cant_tell"], 0, "{name}");
        assert_eq!(agreement["per_axis"]["base"]["exact"], 1.0, "{name}");
        assert_eq!(agreement["per_axis"]["technique"]["exact"], 0.5, "{name}");
        assert_eq!(agreement["unsure"], 1, "{name}");

        // the close: no decision on a can't-tell axis, and none says the word
        let closed = campaign::close(reg, &person_closes(c.id), &at(6)).unwrap();
        assert_eq!(closed.resolved, 2, "{name}: {:?}", closed.refused);
        assert_eq!(
            closed.decisions.len(),
            5,
            "{name}: two axes of item 0, three of item 1"
        );
        assert_eq!(
            count(reg, "decision", " WHERE value LIKE '%cant_tell%'"),
            0,
            "{name}"
        );
        let base_of_first = select(reg, |s| {
            format!(
                "SELECT COUNT(*) FROM {} WHERE ref = '{}' AND axis = 'base'",
                s.qualified("decision"),
                ids[0]
            )
        });
        assert_eq!(base_of_first[0].int(0).unwrap(), 0, "{name}");
        let it = &campaign::items(reg.store(), c.id).unwrap()[0];
        assert_eq!(it.state, "resolved", "{name}");
        assert_eq!(it.outcome["cant_tell"], json!(["base"]), "{name}");
        assert_eq!(
            it.outcome["decisions"].as_object().unwrap().len(),
            2,
            "{name}"
        );

        // the label sets: can't tell as itself, with no decision, and the mark
        let outcomes = labels::campaign_labels(reg.store(), c.id, Of::Outcomes).unwrap();
        assert_eq!(outcomes.len(), 6, "{name}");
        let base0 = outcomes
            .iter()
            .find(|l| l.stack_id == Some(ids[0]) && l.what == "base")
            .unwrap();
        assert_eq!(base0.value.as_deref(), Some("cant_tell"), "{name}");
        assert_eq!(base0.decision_id, None, "{name}");
        assert_eq!(base0.unsure, Some(true), "{name}: anna's answer settled it");
        assert!(
            outcomes
                .iter()
                .filter(|l| l.value.as_deref() != Some("cant_tell"))
                .all(|l| l.decision_id.is_some()),
            "{name}"
        );
        let answers = labels::campaign_labels(reg.store(), c.id, Of::Answers).unwrap();
        assert_eq!(answers.len(), 15, "{name}: five answers, three axes");
        assert_eq!(
            answers
                .iter()
                .filter(|l| l.value.as_deref() == Some("cant_tell"))
                .count(),
            3,
            "{name}"
        );
        assert_eq!(
            answers.iter().filter(|l| l.unsure == Some(true)).count(),
            3,
            "{name}: anna's first answer, a row per axis"
        );
        let tsv = labels::tsv(&answers);
        assert!(
            tsv.lines()
                .next()
                .unwrap()
                .ends_with("\tanswer_id\tunsure\tderived\tsuperseded_by"),
            "{name}"
        );
        assert!(tsv.contains("\tcant_tell\t"), "{name}");
        // a decision's label set never holds the word
        let decided = labels::decision_labels(
            reg.store(),
            &labels::DecisionQuery {
                axis: "base",
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            decided
                .iter()
                .all(|l| l.value.as_deref() != Some("cant_tell") && l.unsure.is_none()),
            "{name}"
        );
        assert_eq!(decided.len(), 1, "{name}: item 1's base only");
    }
}

/// A lease past its end holds nothing (2026-09-25, found when a requestion
/// was refused over a lease that had ended 25 minutes before): a
/// requestion goes ahead and ends it as expired, a close ends it as
/// expired rather than released, and the campaign's owner or an operator
/// who oversees campaigns gives back a live claim of another rater's,
/// audited with its holder, which anyone else is refused.
#[test]
fn an_expired_lease_never_blocks_and_an_operator_releases_another_s_claim() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let q = axes_question();
        let adj = json!({"when": "disagree", "metric": "exact"});
        let c = campaign::create(
            reg,
            &new("expiry", &q, &adj, Items::Stacks(ids), 1, "decision"),
        )
        .unwrap();

        // anna's lease (ten minutes) ends at 10:10; at 10:35 it holds nothing
        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        let mut fewer = axes_question();
        fewer["axes"] = json!(["base", "technique"]);
        let moved = campaign::requestion(reg, &c.id.to_string(), &fewer, "cleo@lab", &at(35));
        assert!(moved.is_ok(), "{name}: {moved:?}");
        let state = |reg: &mut Registry, id: i64| {
            campaign::assignments(reg.store(), c.id)
                .unwrap()
                .into_iter()
                .find(|x| x.id == id)
                .unwrap()
                .state
        };
        assert_eq!(state(reg, a.assignment.id), "expired", "{name}");

        // a live lease still stands in a requestion's way
        let b = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(40))
            .unwrap()
            .unwrap();
        assert!(
            campaign::requestion(reg, &c.id.to_string(), &fewer, "cleo@lab", &at(41)).is_err(),
            "{name}"
        );
        // another rater may not give bo's claim back; nor may an operator
        // who does not oversee campaigns
        assert!(
            campaign::release(reg, b.assignment.id, "anna@lab", &at(41)).is_err(),
            "{name}"
        );
        assert!(
            campaign::release_as(reg, b.assignment.id, "dan@lab", false, &at(41)).is_err(),
            "{name}"
        );
        assert_eq!(state(reg, b.assignment.id), "leased", "{name}");
        // the campaign's owner may, and the audit names the holder
        let r = campaign::release(reg, b.assignment.id, "cleo@lab", &at(42)).unwrap();
        assert_eq!(r.state, "released", "{name}");
        let audit = select(reg, |s| {
            format!(
                "SELECT principal, details FROM {} WHERE action = 'campaign.release' ORDER BY id",
                s.qualified("audit")
            )
        });
        let last = audit.last().unwrap();
        assert_eq!(last.text(0).unwrap(), "cleo@lab", "{name}");
        assert!(last.text(1).unwrap().contains("bo@lab"), "{name}");

        // a holder of review:work may too
        let d = campaign::claim(reg, c.id, "dan@lab", Role::Rater, &at(43))
            .unwrap()
            .unwrap();
        let r = campaign::release_as(reg, d.assignment.id, "eve@lab", true, &at(44)).unwrap();
        assert_eq!(r.state, "released", "{name}");

        // an expired lease is no one's claim: anyone ends it, as expired
        let f = campaign::claim(reg, c.id, "fay@lab", Role::Rater, &at(45))
            .unwrap()
            .unwrap();
        let g = campaign::claim(reg, c.id, "gus@lab", Role::Rater, &at(46))
            .unwrap()
            .unwrap();
        assert_ne!(f.item.id, g.item.id, "{name}");
        let r = campaign::release(reg, f.assignment.id, "gus@lab", &at(56)).unwrap();
        assert_eq!(r.state, "expired", "{name}");
        assert_eq!(state(reg, g.assignment.id), "leased", "{name}");

        // and a close ends a lease past its time as expired, a live one as
        // released
        let h = campaign::claim(reg, c.id, "hal@lab", Role::Rater, &at(57))
            .unwrap()
            .unwrap();
        campaign::close(reg, &person_closes(c.id), &at(58)).unwrap();
        assert_eq!(state(reg, g.assignment.id), "expired", "{name}");
        assert_eq!(state(reg, h.assignment.id), "released", "{name}");
    }
}

/// 2026-11-05: a close runs as a job, one close of a campaign at a time: a
/// second close of the same campaign is refused while the first runs, a
/// close of another campaign is not, and once the first is over the next
/// may start. The campaign's page reads the latest close job.
#[test]
fn one_close_of_a_campaign_runs_at_a_time() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let q = body_part();
        let adj = json!({"when": "never"});
        let one = campaign::create(
            reg,
            &new("one", &q, &adj, Items::Stacks(vec![ids[0]]), 1, "none"),
        )
        .unwrap();
        let two = campaign::create(
            reg,
            &new("two", &q, &adj, Items::Stacks(vec![ids[1]]), 1, "none"),
        )
        .unwrap();
        assert!(
            campaign::close_job(reg.store(), one.id).unwrap().is_none(),
            "{name}"
        );
        let first = campaign::claim_close(reg.store(), &one, "cleo@lab").unwrap();
        match campaign::claim_close(reg.store(), &one, "cleo@lab") {
            Err(campaign::Error::Refused(why)) => {
                assert!(why.contains("closing now"), "{name}: {why}")
            }
            other => panic!("{name}: {other:?}"),
        }
        let other = campaign::claim_close(reg.store(), &two, "cleo@lab").unwrap();
        let j = campaign::close_job(reg.store(), one.id).unwrap().unwrap();
        assert_eq!(j.id, first, "{name}");
        let shown = campaign::close_job_json(&j);
        assert_eq!(shown["running"], true, "{name}: {shown}");
        assert_eq!(shown["by"], "cleo@lab", "{name}: {shown}");
        assert!(shown.get("args").is_none(), "{name}: {shown}");

        nils_registry::job::set_result(reg.store(), first, &json!({"decisions": []})).unwrap();
        nils_registry::job::finish(reg.store(), first, nils_registry::job::State::Done, None)
            .unwrap();
        let next = campaign::claim_close(reg.store(), &one, "cleo@lab").unwrap();
        assert!(next > other, "{name}");
        let j = campaign::close_job(reg.store(), one.id).unwrap().unwrap();
        assert_eq!(j.id, next, "{name}");
        let done = nils_registry::job::show(reg.store(), first)
            .unwrap()
            .unwrap();
        let shown = campaign::close_job_json(&done);
        assert_eq!(shown["running"], false, "{name}");
        assert_eq!(shown["state"], "done", "{name}");
        assert_eq!(shown["result"]["decisions"], json!([]), "{name}");
    }
}

/// 2026-11-05: a release of an assignment that holds nothing already (its
/// lease ran out and a claim or an expiry wrote it so, or it was given
/// back) answers it as it is, free, rather than refusing it, whoever asks;
/// an answered one is refused in words that say so; and an adjudicator the
/// campaign names gives back a rater's live claim.
#[test]
fn a_release_of_an_ended_lease_says_it_is_free_and_an_adjudicator_gives_back() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 4);
        let q = body_part();
        let adj = json!({"when": "never"});
        let mut n = new("free", &q, &adj, Items::Stacks(ids), 1, "none");
        n.adjudicators = vec!["ada@lab".to_string()];
        let c = campaign::create(reg, &n).unwrap();

        // anna's lease runs out and an expiry writes it so
        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        campaign::expire(reg, &at(20)).unwrap();
        for who in ["anna@lab", "bo@lab"] {
            let (r, free) =
                campaign::release_said(reg, a.assignment.id, who, false, &at(21)).unwrap();
            assert_eq!(r.state, "expired", "{name}: {who}");
            assert!(free && campaign::already_free(&r), "{name}");
        }
        // nothing was audited for a release that had nothing to do
        assert_eq!(
            count(reg, "audit", " WHERE action = 'campaign.release'"),
            0,
            "{name}"
        );

        // a claim given back, then given back again
        let b = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(22))
            .unwrap()
            .unwrap();
        let (_, free) =
            campaign::release_said(reg, b.assignment.id, "bo@lab", false, &at(23)).unwrap();
        assert!(!free, "{name}");
        let (again, free) =
            campaign::release_said(reg, b.assignment.id, "bo@lab", false, &at(24)).unwrap();
        assert_eq!(again.state, "released", "{name}");
        assert!(free, "{name}");

        // an answered one is refused, and says why
        let d = campaign::claim(reg, c.id, "dan@lab", Role::Rater, &at(25))
            .unwrap()
            .unwrap();
        campaign::answer(reg, &give(d.assignment.id, "dan@lab", "brain"), &at(26)).unwrap();
        match campaign::release(reg, d.assignment.id, "dan@lab", &at(27)) {
            Err(campaign::Error::Refused(why)) => {
                assert!(why.contains("answered"), "{name}: {why}")
            }
            other => panic!("{name}: {other:?}"),
        }

        // the named adjudicator gives back a rater's live claim, audited
        // with its holder; another rater may not
        let e = campaign::claim(reg, c.id, "eve@lab", Role::Rater, &at(28))
            .unwrap()
            .unwrap();
        assert!(
            campaign::release(reg, e.assignment.id, "fay@lab", &at(29)).is_err(),
            "{name}"
        );
        let r = campaign::release(reg, e.assignment.id, "ada@lab", &at(29)).unwrap();
        assert_eq!(r.state, "released", "{name}");
        assert_eq!(
            count(reg, "audit", " WHERE action = 'campaign.release'"),
            2,
            "{name}"
        );
    }
}

/// Record 48: an exclusion between axes refuses an answer that holds both
/// sides, a hint refuses nothing, and constraints frozen before either
/// existed read as they did.
#[test]
fn an_exclusion_refuses_both_sides_and_a_hint_refuses_nothing() {
    let axes = vec![
        "technique".to_string(),
        "construct".to_string(),
        "base".to_string(),
    ];
    let mut c = json!({
        "pack": "test@1",
        "values": {
            "technique": ["TSE", "GRE"],
            "construct": ["SWI", "ADC"],
            "base": ["T2w", "T2starw", "SWI"]
        },
        "multi": ["construct"],
        "groups": {},
        "implications": [],
        "excludes": [{
            "id": "swi-construct-not-spin-echo",
            "when": {"axis": "construct", "is": "SWI"},
            "axis": "technique",
            "values": ["TSE"],
            "why": "SWI needs gradient-echo phase"
        }],
        "hints": [{
            "id": "tse-usually-t2w",
            "when": {"axis": "technique", "is": "TSE"},
            "axis": "base",
            "value": "T2w",
            "why": "usually"
        }]
    });
    let read = |c: &serde_json::Value, text: &str| {
        let joint = campaign::answer_joint_of(&axes, c, text).unwrap();
        campaign::legal(c, &joint)
    };
    let refused = read(
        &c,
        r#"{"technique": "TSE", "construct": ["SWI"], "base": "SWI"}"#,
    )
    .unwrap_err();
    assert!(refused.contains("rules technique TSE out"), "{refused}");
    assert!(refused.contains("gradient-echo"), "{refused}");
    // the other side alone, or can't tell on one side, is no conflict
    read(
        &c,
        r#"{"technique": "GRE", "construct": ["SWI"], "base": "SWI"}"#,
    )
    .unwrap();
    read(
        &c,
        r#"{"technique": "TSE", "construct": ["ADC"], "base": "T2w"}"#,
    )
    .unwrap();
    read(
        &c,
        r#"{"technique": "cant_tell", "construct": ["SWI"], "base": "SWI"}"#,
    )
    .unwrap();
    // against the hint is still an answer
    read(
        &c,
        r#"{"technique": "TSE", "construct": [], "base": "T2starw"}"#,
    )
    .unwrap();
    // a campaign frozen before record 48 carries neither
    c.as_object_mut().unwrap().remove("excludes");
    c.as_object_mut().unwrap().remove("hints");
    read(
        &c,
        r#"{"technique": "TSE", "construct": ["SWI"], "base": "SWI"}"#,
    )
    .unwrap();
}

/// An open axes campaign moves to another version of its pack: the
/// constraints are frozen again, every answer is kept as given, one the
/// new pack forbids is reported and marked for a second look and never
/// closes into a decision, one that names a renamed value reads through
/// the alias, and one whose value the pack dropped refuses the move. A
/// dry run and a live lease write nothing.
#[test]
fn a_repack_refreezes_the_constraints_and_keeps_every_answer() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let q = axes_question();
        let adj = json!({"when": "never", "metric": "exact"});
        let c = campaign::create(
            reg,
            &new("repack", &q, &adj, Items::Stacks(ids), 1, "decision"),
        )
        .unwrap();
        let given = [
            r#"{"base": "T2w", "technique": "TSE", "modifier": ["FLAIR"]}"#,
            r#"{"base": "T1w", "technique": "SE", "modifier": []}"#,
        ];
        let mut answered = Vec::new();
        for (i, v) in given.iter().enumerate() {
            let cl = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(i as u32))
                .unwrap()
                .unwrap();
            campaign::answer(
                reg,
                &give(cl.assignment.id, "anna@lab", v),
                &at(i as u32 + 1),
            )
            .unwrap();
            answered.push(cl.item.id);
        }
        let kept: Vec<Option<String>> = campaign::answers(reg.store(), c.id)
            .unwrap()
            .into_iter()
            .map(|a| a.value)
            .collect();

        // the pack's next version: SE renamed SE2D, and FLAIR rules TSE out
        let mut next = axes_question();
        let cons = &mut next["constraints"];
        cons["pack"] = json!("mri@0.4.0");
        cons["values"]["technique"] = json!(["MPRAGE", "TSE", "SE2D", "GRE"]);
        cons["aliases"] = json!({"technique": {"SE": "SE2D"}});
        cons["excludes"] = json!([{
            "id": "flair-not-tse", "when": {"axis": "modifier", "is": "FLAIR"},
            "axis": "technique", "values": ["TSE"], "why": "a test rule"
        }]);
        cons["hints"] = json!([]);
        let repack = |dry_run| campaign::Repack {
            question: &next,
            pack_version: "mri@0.4.0",
            dry_run,
        };
        let audits = |reg: &mut Registry| count(reg, "audit", " WHERE action = 'campaign.repack'");

        // a live lease stands in the way; a dry run counts it and writes
        // nothing
        let held = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(5))
            .unwrap()
            .unwrap();
        let err = campaign::repack(reg, "repack", &repack(false), "cleo@lab", &at(6)).unwrap_err();
        assert!(err.to_string().contains("leased"), "{name}: {err}");
        let dry = campaign::repack(reg, "repack", &repack(true), "cleo@lab", &at(6)).unwrap();
        assert_eq!(dry.leased, 1, "{name}");
        assert_eq!(dry.answers, 2, "{name}");
        assert_eq!(dry.now_refused.len(), 1, "{name}: {:?}", dry.now_refused);
        assert_eq!(dry.now_refused[0]["item"], answered[0], "{name}");
        assert_eq!(dry.aliased.len(), 1, "{name}: {:?}", dry.aliased);
        assert_eq!(dry.aliased[0]["to"], "SE2D", "{name}");
        assert_eq!(dry.values_added["technique"], vec!["SE2D", "GRE"], "{name}");
        assert_eq!(dry.values_dropped["technique"], vec!["SE"], "{name}");
        let same = campaign::find(reg.store(), "repack").unwrap();
        assert_eq!(same.pack_version.as_deref(), Some("mri@0.3.0"), "{name}");
        assert_eq!(same.question, c.question, "{name}");
        assert_eq!(audits(reg), 0, "{name}");
        campaign::release(reg, held.assignment.id, "bo@lab", &at(7)).unwrap();

        // a dropped value no alias maps refuses the move
        let mut lost = next.clone();
        lost["constraints"]["aliases"] = json!({});
        let err = campaign::repack(
            reg,
            "repack",
            &campaign::Repack {
                question: &lost,
                pack_version: "mri@0.4.0",
                dry_run: false,
            },
            "cleo@lab",
            &at(8),
        )
        .unwrap_err();
        assert!(err.to_string().contains("do not read"), "{name}: {err}");
        // another pack, or other axes, is no repack
        for (q, v) in [(&next, "ct@1.0.0"), (&q, "mri@0.4.0")] {
            let mut other = q.clone();
            if v.starts_with("mri") {
                other["axes"] = json!(["base", "technique"]);
            }
            assert!(
                campaign::repack(
                    reg,
                    "repack",
                    &campaign::Repack {
                        question: &other,
                        pack_version: v,
                        dry_run: false
                    },
                    "cleo@lab",
                    &at(8),
                )
                .is_err(),
                "{name}: {v}"
            );
        }

        let done = campaign::repack(reg, "repack", &repack(false), "cleo@lab", &at(9)).unwrap();
        assert_eq!(done.now_refused.len(), 1, "{name}");
        let moved = campaign::find(reg.store(), "repack").unwrap();
        assert_eq!(moved.pack_version.as_deref(), Some("mri@0.4.0"), "{name}");
        assert_eq!(
            moved.question["constraints"]["excludes"][0]["id"], "flair-not-tse",
            "{name}"
        );
        assert_eq!(moved.question["values"]["technique"][2], "SE2D", "{name}");
        // every answer as given
        let after: Vec<Option<String>> = campaign::answers(reg.store(), c.id)
            .unwrap()
            .into_iter()
            .map(|a| a.value)
            .collect();
        assert_eq!(after, kept, "{name}");
        // the refused answer's item is marked for a second look
        let items = campaign::items(reg.store(), c.id).unwrap();
        let first = items.iter().find(|i| i.id == answered[0]).unwrap();
        let ri = nils_registry::review::item(reg.store(), first.review_item_id)
            .unwrap()
            .unwrap();
        assert_eq!(ri.evidence["second_look"][0]["pack"], "mri@0.4.0", "{name}");
        assert_eq!(audits(reg), 1, "{name}");
        // the same version again is refused
        assert!(
            campaign::repack(reg, "repack", &repack(false), "cleo@lab", &at(10)).is_err(),
            "{name}"
        );
        // a new answer is held to the new constraints and names the value
        // as the pack does now
        let cl = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(11))
            .unwrap()
            .unwrap();
        campaign::answer(
            reg,
            &give(
                cl.assignment.id,
                "bo@lab",
                r#"{"base": "T1w", "technique": "SE", "modifier": []}"#,
            ),
            &at(12),
        )
        .unwrap_err();
        campaign::answer(
            reg,
            &give(
                cl.assignment.id,
                "bo@lab",
                r#"{"base": "T2w", "technique": "TSE", "modifier": ["FLAIR"]}"#,
            ),
            &at(12),
        )
        .unwrap_err();
        campaign::release(reg, cl.assignment.id, "bo@lab", &at(13)).unwrap();

        // the close turns the aliased answer into decisions and leaves the
        // refused one for a second look
        let closed = campaign::close(reg, &person_closes(c.id), &at(14)).unwrap();
        assert!(
            closed
                .refused
                .iter()
                .any(|(i, why)| *i == answered[0] && why.contains("refused")),
            "{name}: {:?}",
            closed.refused
        );
        assert!(
            !closed.refused.iter().any(|(i, _)| *i == answered[1]),
            "{name}: {:?}",
            closed.refused
        );
        let techniques = select(reg, |s| {
            format!(
                "SELECT value FROM {} WHERE axis = 'technique' AND value IS NOT NULL",
                s.qualified("decision")
            )
        });
        assert!(
            techniques.iter().any(|r| r.text(0).unwrap() == "SE2D"),
            "{name}"
        );
    }
}

fn amend<'a>(answer: i64, who: &'a str, value: &'a str) -> campaign::Amend<'a> {
    campaign::Amend {
        answer,
        principal: who,
        author_kind: "person",
        model: None,
        value: Some(value),
        form: None,
        derivative_id: None,
        why: None,
        unsure: false,
        derived: None,
        reasons: None,
    }
}

/// Record 48, after the first gold campaign: a rater corrects their own
/// answer while the campaign is open. The correction supersedes it, the
/// earlier is kept and exported beside it, agreement and the close read
/// the correction, and nothing is corrected once the campaign is closed.
#[test]
fn a_rater_corrects_an_answer_and_the_earlier_is_kept() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let q = body_part();
        let adj = json!({"when": "disagree", "metric": "exact"});
        let c = campaign::create(
            reg,
            &new("gold", &q, &adj, Items::Stacks(ids.clone()), 1, "decision"),
        )
        .unwrap();
        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        let first =
            campaign::answer(reg, &give(a.assignment.id, "anna@lab", "brain"), &at(1)).unwrap();
        assert_eq!(first.state, "agreed", "{name}");

        // another's answer is not theirs to correct
        let theirs = campaign::amend(reg, &amend(first.answer, "bo@lab", "spine"), &at(2));
        assert!(
            matches!(theirs, Err(campaign::Error::Forbidden(_))),
            "{name}: {theirs:?}"
        );
        // the same answer again writes nothing
        let same = campaign::amend(reg, &amend(first.answer, "anna@lab", "brain"), &at(2)).unwrap();
        assert!(same.unchanged, "{name}");
        assert_eq!(count(reg, "campaign_answer", ""), 1, "{name}");
        // a value outside the question is refused
        assert!(campaign::amend(reg, &amend(first.answer, "anna@lab", "knee"), &at(2)).is_err());

        let fixed =
            campaign::amend(reg, &amend(first.answer, "anna@lab", "spine"), &at(3)).unwrap();
        assert!(!fixed.unchanged, "{name}");
        assert_eq!(fixed.supersedes, first.answer, "{name}");
        assert_eq!(fixed.state, "agreed", "{name}");
        let it = campaign::item(reg.store(), fixed.item).unwrap().unwrap();
        assert_eq!(
            it.outcome["value"], "spine",
            "{name}: the outcome reads the correction"
        );
        let earlier = campaign::answer_by_id(reg.store(), first.answer)
            .unwrap()
            .unwrap();
        assert_eq!(earlier.superseded_by, Some(fixed.answer), "{name}");
        assert_eq!(
            earlier.value.as_deref(),
            Some("brain"),
            "{name}: kept as given"
        );
        let now = campaign::answer_by_id(reg.store(), fixed.answer)
            .unwrap()
            .unwrap();
        assert_eq!(now.supersedes_id, Some(first.answer), "{name}");
        assert_eq!(now.via.as_deref(), Some("amend"), "{name}");
        assert_eq!(now.assignment_id, a.assignment.id, "{name}");
        assert_eq!(now.seconds, None, "{name}: a correction is never timed");

        // the earlier, once superseded, is not corrected again; the latest is
        let stale = campaign::amend(reg, &amend(first.answer, "anna@lab", "neck"), &at(4));
        assert!(
            matches!(stale, Err(campaign::Error::Refused(_))),
            "{name}: {stale:?}"
        );
        let again =
            campaign::amend(reg, &amend(fixed.answer, "anna@lab", "brain-neck"), &at(5)).unwrap();
        // the rater's answers now: one, the latest correction
        let mine = campaign::mine(reg.store(), c.id, "anna@lab").unwrap();
        assert_eq!(mine.len(), 1, "{name}");
        assert_eq!(mine[0].id, again.answer, "{name}");
        let counts = campaign::counts(reg.store(), c.id).unwrap();
        assert_eq!(counts["answers"], 1, "{name}: {counts}");
        assert_eq!(counts["corrected"], 2, "{name}: {counts}");
        let stats = campaign::stats(reg.store(), c.id).unwrap();
        assert_eq!(stats["all"]["answers"], 1, "{name}: {stats}");
        assert_eq!(stats["all"]["amended"], 1, "{name}: {stats}");
        assert_eq!(stats["all"]["read"], 0, "{name}: {stats}");
        // audited, with the value and the one it replaced
        let rows = select(reg, |s| {
            format!(
                "SELECT details FROM {} WHERE action = 'campaign.amend' ORDER BY id",
                s.qualified("audit")
            )
        });
        assert_eq!(rows.len(), 2, "{name}");
        let d: serde_json::Value = serde_json::from_str(rows[0].text(0).unwrap()).unwrap();
        assert_eq!(d["value"], "spine", "{name}: {d}");
        assert_eq!(d["earlier"], "brain", "{name}: {d}");

        // the export of answers holds all three, each earlier naming what
        // superseded it
        let labels = labels::campaign_labels(reg.store(), c.id, Of::Answers).unwrap();
        assert_eq!(labels.len(), 3, "{name}");
        let chain: Vec<(Option<String>, Option<i64>)> = labels
            .iter()
            .map(|l| (l.value.clone(), l.superseded_by))
            .collect();
        assert_eq!(
            chain,
            [
                (Some("brain".into()), Some(fixed.answer)),
                (Some("spine".into()), Some(again.answer)),
                (Some("brain-neck".into()), None),
            ],
            "{name}"
        );
        assert!(labels::tsv(&labels).starts_with(&labels::COLUMNS.join("\t")));
        assert!(labels::COLUMNS.ends_with(&["derived", "superseded_by"]));

        // the close decides on the correction
        let closed = campaign::close(reg, &person_closes(c.id), &at(6)).unwrap();
        assert_eq!(closed.decisions.len(), 1, "{name}: {closed:?}");
        let v = select(reg, |s| {
            format!(
                "SELECT value FROM {} WHERE withdrawn_at IS NULL",
                s.qualified("decision")
            )
        });
        assert_eq!(v[0].text(0).unwrap(), "brain-neck", "{name}");
        let outcomes = labels::campaign_labels(reg.store(), c.id, Of::Outcomes).unwrap();
        assert_eq!(outcomes.len(), 1, "{name}");
        assert_eq!(outcomes[0].value.as_deref(), Some("brain-neck"), "{name}");
        // closed: nothing is corrected
        let late = campaign::amend(reg, &amend(again.answer, "anna@lab", "brain"), &at(7));
        assert!(
            matches!(late, Err(campaign::Error::Refused(_))),
            "{name}: {late:?}"
        );
    }
}

/// With two raters, a correction that makes them disagree sends the item
/// to an adjudicator, and a rater's answer there is no longer theirs to
/// correct.
#[test]
fn a_correction_that_disagrees_goes_to_an_adjudicator() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 1);
        let q = body_part();
        let adj = json!({"when": "disagree", "metric": "exact"});
        let c = campaign::create(
            reg,
            &new(
                "pair",
                &q,
                &adj,
                Items::Stacks(ids[..1].to_vec()),
                2,
                "decision",
            ),
        )
        .unwrap();
        let a = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        let b = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        let x = campaign::answer(reg, &give(a.assignment.id, "anna@lab", "brain"), &at(1)).unwrap();
        let y = campaign::answer(reg, &give(b.assignment.id, "bo@lab", "brain"), &at(2)).unwrap();
        assert_eq!(y.state, "agreed", "{name}");
        let fixed = campaign::amend(reg, &amend(x.answer, "anna@lab", "spine"), &at(3)).unwrap();
        assert_eq!(fixed.state, "needs_adjudication", "{name}");
        assert!(fixed.adjudication.is_some(), "{name}");
        let it = campaign::item(reg.store(), fixed.item).unwrap().unwrap();
        assert!(it.outcome.is_null(), "{name}: no stale outcome");
        assert!(it.agreement.is_none(), "{name}: no stale agreement");
        let late = campaign::amend(reg, &amend(y.answer, "bo@lab", "spine"), &at(4));
        assert!(
            matches!(late, Err(campaign::Error::Refused(_))),
            "{name}: {late:?}"
        );
        let ag = campaign::agreement(reg.store(), c.id).unwrap();
        assert_eq!(
            ag["exact"], 0.0,
            "{name}: agreement reads the correction: {ag}"
        );
    }
}

/// Record 48, after the first gold campaign: raters join an open campaign
/// that names its raters, or leave it with their claims given back; a
/// rater who read the same stacks elsewhere is warned of; nothing changes
/// on a closed campaign or on one that names none.
#[test]
fn raters_join_and_leave_an_open_campaign() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 2);
        let q = body_part();
        let adj = json!({"when": "never", "metric": "exact"});
        let mut n = new("dan", &q, &adj, Items::Stacks(ids.clone()), 1, "none");
        n.raters = vec!["dan@lab".into()];
        let c = campaign::create(reg, &n).unwrap();
        // eve read the same stacks in a campaign of their own
        let mut n2 = new("eve", &q, &adj, Items::Stacks(ids[..2].to_vec()), 1, "none");
        n2.raters = vec!["eve@lab".into()];
        let c2 = campaign::create(reg, &n2).unwrap();
        let na = campaign::claim(reg, c2.id, "eve@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        campaign::answer(reg, &give(na.assignment.id, "eve@lab", "brain"), &at(1)).unwrap();

        // eve may not rate dan's yet
        assert!(matches!(
            campaign::claim(reg, c.id, "eve@lab", Role::Rater, &at(2)),
            Err(campaign::Error::Forbidden(_))
        ));
        let r = campaign::claim(reg, c.id, "dan@lab", Role::Rater, &at(2))
            .unwrap()
            .unwrap();
        let done = campaign::set_raters(
            reg,
            "dan",
            &["eve@lab".to_string()],
            &["dan@lab".to_string()],
            "cleo@lab",
            &at(3),
        )
        .unwrap();
        assert_eq!(done.raters, ["eve@lab"], "{name}");
        assert_eq!(done.released, 1, "{name}: dan's live claim is given back");
        assert_eq!(done.warnings.len(), 1, "{name}: {:?}", done.warnings);
        assert_eq!(done.warnings[0]["principal"], "eve@lab", "{name}");
        assert_eq!(done.warnings[0]["stacks"], 1, "{name}");
        let released = campaign::assignments(reg.store(), c.id)
            .unwrap()
            .into_iter()
            .find(|a| a.id == r.assignment.id)
            .unwrap();
        assert_eq!(released.state, "released", "{name}");
        // eve claims now, dan no longer
        assert!(
            campaign::claim(reg, c.id, "eve@lab", Role::Rater, &at(4))
                .unwrap()
                .is_some(),
            "{name}"
        );
        assert!(matches!(
            campaign::claim(reg, c.id, "dan@lab", Role::Rater, &at(4)),
            Err(campaign::Error::Forbidden(_))
        ));
        // audited
        assert_eq!(
            count(reg, "audit", " WHERE action = 'campaign.raters'"),
            1,
            "{name}"
        );
        // no one left, or nothing named, is refused
        assert!(
            campaign::set_raters(
                reg,
                "dan",
                &[],
                &["eve@lab".to_string()],
                "cleo@lab",
                &at(5)
            )
            .is_err()
        );
        assert!(campaign::set_raters(reg, "dan", &[], &[], "cleo@lab", &at(5)).is_err());
        // a campaign that names no raters is not narrowed by one
        let open = campaign::create(
            reg,
            &new("anyone", &q, &adj, Items::Stacks(ids.clone()), 1, "none"),
        )
        .unwrap();
        assert!(matches!(
            campaign::set_raters(
                reg,
                &open.name,
                &["eve@lab".to_string()],
                &[],
                "cleo@lab",
                &at(5)
            ),
            Err(campaign::Error::Refused(_))
        ));
        // closed: refused
        campaign::close(reg, &person_closes(c2.id), &at(6)).unwrap();
        assert!(matches!(
            campaign::set_raters(reg, "eve", &["bo@lab".to_string()], &[], "cleo@lab", &at(7)),
            Err(campaign::Error::Refused(_))
        ));
    }
}

/// Record 48, after the first gold campaign: a claim may ask only for the
/// items read one by one (held back from a batch), and every claim names
/// the item the next one would offer, for the reader to fetch ahead.
#[test]
fn a_claim_asks_for_the_held_back_and_names_the_next() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 5);
        let q = body_part();
        let adj = json!({"when": "never", "metric": "exact"});
        let mut n = new("half", &q, &adj, Items::Stacks(ids.clone()), 1, "none");
        n.hold_back = Some(0.5);
        let c = campaign::create(reg, &n).unwrap();
        let seed = campaign::hold_back_seed(reg.store(), c.id).unwrap();
        let items = campaign::items(reg.store(), c.id).unwrap();
        let drawn: Vec<i64> = items
            .iter()
            .map(|it| it.id)
            .filter(|i| campaign::drawn_back(&seed, *i, c.hold_back))
            .collect();
        assert!(!drawn.is_empty() && drawn.len() < items.len(), "{name}");
        // the first by position, naming the second
        let first = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        assert_eq!(first.item.position, 0, "{name}");
        assert_eq!(
            first.next.map(|(i, _)| i),
            Some(items[1].id),
            "{name}: the next is named"
        );
        assert_eq!(first.next.and_then(|(_, s)| s), items[1].stack_id, "{name}");
        campaign::answer(reg, &give(first.assignment.id, "anna@lab", "brain"), &at(1)).unwrap();
        // alone: only what the seed holds back, in order, each naming the next
        let mut seen = Vec::new();
        let mut hinted = None;
        for m in 2..20 {
            let Some(cl) = campaign::claim_with(
                reg,
                c.id,
                "bo@lab",
                Role::Rater,
                campaign::Order::Position,
                true,
                &at(m),
            )
            .unwrap() else {
                break;
            };
            if let Some(h) = hinted {
                assert_eq!(cl.item.id, h, "{name}: the hint was the next claim");
            }
            hinted = cl.next.map(|(i, _)| i);
            seen.push(cl.item.id);
            campaign::answer(reg, &give(cl.assignment.id, "bo@lab", "spine"), &at(m)).unwrap();
        }
        let want: Vec<i64> = drawn.into_iter().filter(|i| *i != items[0].id).collect();
        assert_eq!(seen, want, "{name}");
    }
}

/// Record 48, the post-contrast reading: a claim names the items that
/// come after it, up to five, in the order claims take them, each with its
/// stack, skipping what others hold and what the rater was given before;
/// a lease held already names them as well.
#[test]
fn a_claim_names_the_items_that_come_next() {
    for mut l in labs() {
        let name = l.name;
        let reg = &mut l.registry;
        let ids = stacks(reg, 4);
        let q = body_part();
        let adj = json!({"when": "never", "metric": "exact"});
        let c =
            campaign::create(reg, &new("ahead", &q, &adj, Items::Stacks(ids), 1, "none")).unwrap();
        let items = campaign::items(reg.store(), c.id).unwrap();
        assert_eq!(items.len(), 8, "{name}");
        let named = |cl: &campaign::Claimed| cl.ahead.iter().map(|(i, _)| *i).collect::<Vec<_>>();
        let first = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(0))
            .unwrap()
            .unwrap();
        assert_eq!(first.item.id, items[0].id, "{name}");
        assert_eq!(
            named(&first),
            items[1..6].iter().map(|i| i.id).collect::<Vec<_>>(),
            "{name}: five, in position order"
        );
        assert_eq!(first.next, first.ahead.first().copied(), "{name}");
        assert_eq!(
            first.ahead[0].1, items[1].stack_id,
            "{name}: with its stack"
        );
        // bo takes the second; anna's lease held again names what follows it, without bo's
        let theirs = campaign::claim(reg, c.id, "bo@lab", Role::Rater, &at(1))
            .unwrap()
            .unwrap();
        assert_eq!(theirs.item.id, items[1].id, "{name}");
        campaign::answer(reg, &give(theirs.assignment.id, "bo@lab", "spine"), &at(1)).unwrap();
        let again = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(2))
            .unwrap()
            .unwrap();
        assert!(again.held, "{name}");
        assert_eq!(
            named(&again),
            items[2..7].iter().map(|i| i.id).collect::<Vec<_>>(),
            "{name}: bo's is not anna's to come"
        );
        // answered, the next claim is the first named, and the ones after it follow
        campaign::answer(reg, &give(first.assignment.id, "anna@lab", "brain"), &at(3)).unwrap();
        let second = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(4))
            .unwrap()
            .unwrap();
        assert_eq!(second.item.id, items[2].id, "{name}");
        assert_eq!(
            named(&second),
            items[3..8].iter().map(|i| i.id).collect::<Vec<_>>(),
            "{name}"
        );
        // near the end fewer are named, and the last names none
        for (m, it) in items[2..7].iter().enumerate() {
            let cl = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(10 + m as u32))
                .unwrap()
                .unwrap();
            assert_eq!(cl.item.id, it.id, "{name}");
            campaign::answer(
                reg,
                &give(cl.assignment.id, "anna@lab", "brain"),
                &at(10 + m as u32),
            )
            .unwrap();
        }
        let last = campaign::claim(reg, c.id, "anna@lab", Role::Rater, &at(20))
            .unwrap()
            .unwrap();
        assert_eq!(last.item.id, items[7].id, "{name}");
        assert!(last.ahead.is_empty() && last.next.is_none(), "{name}");
    }
}
