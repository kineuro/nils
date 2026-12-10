// SPDX-License-Identifier: AGPL-3.0-only

//! The review spine (Wave 4a §10.2, C5 and C15): one shape for every
//! review surface. A question about a rule, an origin or a study is one
//! item with n members and not n items; a decision applied to a group is
//! one row with its scope; a decision may be staged and committed later,
//! and withdrawn either way; and a decision has a rank, person over agent
//! over model, and survives a re-classification, which emits new items and
//! never overwrites what a person said.
//!
//! What is measured first (§10.1) is why: at the pack's thresholds the
//! corpus of study D asks nothing and the mixed corpus asks 77 items in 9
//! groups; with every axis at 0.95 the two ask 10,791 and 10,725 items,
//! which are 34 and 108 questions.

use std::collections::{BTreeMap, BTreeSet};

use crate::Registry;
use crate::audit::{self, Action, Entry};
use crate::schema::{Type, table};
use crate::store::{Error as StoreError, Insert, Param, Store};
use crate::time::now_iso;

#[derive(Debug)]
pub enum Error {
    Store(StoreError),
    Refused(String),
    /// The caller's kind may not do it: an agent or a model where only a
    /// person may.
    Forbidden(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Store(e) => write!(f, "{e}"),
            Error::Refused(m) | Error::Forbidden(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for Error {}

impl From<StoreError> for Error {
    fn from(e: StoreError) -> Error {
        Error::Store(e)
    }
}

fn refused(m: impl Into<String>) -> Error {
    Error::Refused(m.into())
}

/// The rank of an author kind (C15): a person over an agent over a model.
/// A decision of a higher rank on the same key wins whatever was written
/// later; among equals the later one wins.
pub fn rank(author_kind: &str) -> u8 {
    match author_kind {
        "person" => 3,
        "agent" => 2,
        "model" => 1,
        _ => 0,
    }
}

/// A run's per-stack questions, keyed by (kind, value, tier): the evidence
/// of the first, then each member's (item id, stack id, evidence text).
type Groups = BTreeMap<(String, String, String), (serde_json::Value, Vec<(i64, i64, String)>)>;

/// What the classifier's per-stack questions of one run collapse into.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Grouped {
    /// Group items written.
    pub items: i64,
    /// Members under them, which is the per-stack questions there were.
    pub members: i64,
    /// The distinct stacks those members stand on. One stack can carry
    /// several questions, so this is never the membership count and is the
    /// only one of the three that can be held against a count of stacks.
    pub stacks: i64,
}

/// Collapse the open per-stack axis questions a run raised into one item
/// per (kind, value, tier), with the stacks as members (§10.2). The
/// per-stack rows are the run's own, never seen by anyone, and go; what an
/// earlier run asked about the same stacks was superseded by the run
/// itself.
pub fn group_run(store: &mut Store, job_id: i64) -> Result<Grouped, Error> {
    let d = store.dialect();
    let t = table("review_item");
    let sql = format!(
        "SELECT id, kind, {}, {} FROM {} WHERE job_id = {} AND scope = 'stack' AND status = 'open' \
         ORDER BY id",
        d.text_of(t.column("ref").expect("ref")),
        d.text_of(t.column("evidence").expect("evidence")),
        store.qualified("review_item"),
        d.param(1, Type::Int)
    );
    let rows = store.query(&sql, &[Param::Int(job_id)])?;
    if rows.is_empty() {
        return Ok(Grouped::default());
    }
    let mut groups: Groups = BTreeMap::new();
    for r in &rows {
        let id = r.int(0)?;
        let kind = r.text(1)?.to_string();
        let reference: serde_json::Value = r
            .opt_text(2)?
            .and_then(|t| serde_json::from_str(t).ok())
            .unwrap_or(serde_json::Value::Null);
        let evidence_text = r.opt_text(3)?.unwrap_or("{}").to_string();
        let evidence: serde_json::Value =
            serde_json::from_str(&evidence_text).unwrap_or(serde_json::Value::Null);
        let stack = reference["stack_id"].as_i64().unwrap_or(0);
        let value = evidence["value"]
            .as_str()
            .map(str::to_string)
            .or_else(|| evidence["decision"].as_str().map(str::to_string))
            .unwrap_or_default();
        // A disagreement is named by both answers: a body part decided as
        // spine over a brain is not the same question as one decided as
        // spine over a neck, and a group that mixed them would ask one
        // question about two rules.
        let value = match evidence["other"].as_str() {
            Some(other) => format!("{value} over {other}"),
            None => value,
        };
        let tier = evidence["tier"].as_str().unwrap_or("").to_string();
        groups
            .entry((kind, value, tier))
            .or_insert_with(|| (evidence.clone(), Vec::new()))
            .1
            .push((id, stack, evidence_text));
    }
    let now = now_iso();
    let mut out = Grouped::default();
    let mut on: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for ((kind, value, tier), (first, members)) in groups {
        let key = format!("{kind}|{value}|{tier}");
        let mut evidence = first;
        if let serde_json::Value::Object(m) = &mut evidence {
            m.insert("members".into(), serde_json::json!(members.len()));
            m.insert("group".into(), serde_json::json!(key));
        }
        let item = store
            .insert(
                &Insert::new(
                    table("review_item"),
                    &[
                        "kind",
                        "scope",
                        "ref",
                        "evidence",
                        "status",
                        "created_at",
                        "job_id",
                        "members",
                        "group_key",
                    ],
                )
                .returning(&["id"]),
                &[vec![
                    Param::from(kind.as_str()),
                    Param::from("group"),
                    Param::from(serde_json::json!({"group": key}).to_string()),
                    Param::from(evidence.to_string()),
                    Param::from("open"),
                    Param::from(now.as_str()),
                    Param::Int(job_id),
                    Param::Int(members.len() as i64),
                    Param::from(key.as_str()),
                ]],
            )?
            .first()
            .ok_or_else(|| StoreError::Message("the group item was not written back".into()))?
            .int(0)?;
        let rows: Vec<Vec<Param>> = members
            .iter()
            .map(|(_, stack, ev)| {
                vec![
                    Param::Int(item),
                    Param::Int(*stack),
                    Param::from(ev.as_str()),
                ]
            })
            .collect();
        for chunk in rows.chunks(500) {
            store.insert(
                &Insert::new(table("review_member"), &["item_id", "stack_id", "evidence"]),
                chunk,
            )?;
        }
        let ids: Vec<String> = members.iter().map(|(id, _, _)| id.to_string()).collect();
        for chunk in ids.chunks(500) {
            store.execute(
                &format!(
                    "DELETE FROM {} WHERE id IN ({})",
                    store.qualified("review_item"),
                    chunk.join(", ")
                ),
                &[],
            )?;
        }
        out.items += 1;
        out.members += members.len() as i64;
        on.extend(members.iter().map(|(_, stack, _)| *stack));
    }
    out.stacks = on.len() as i64;
    Ok(out)
}

/// Mark superseded the open questions a sort asks again of the stacks it
/// judged (Wave 4a §10.2: a re-classification emits new items and never
/// overwrites). `judged` names the stacks of a re-sort that judges only
/// some (record 56 §6.3, the scans a person just answered): a grouped
/// question with members outside them still waiting is split, so no
/// question about another scan is lost. The group is superseded and its
/// waiting members outside the re-sort are asked again as a group of their
/// own: the same kind, evidence, run, grouping and mode, `split_from`
/// naming the group it came from. A whole sort (`judged` none) supersedes
/// each item whole, as it judges every member. The caller holds the
/// transaction. Answers the groups opened by a split.
pub fn supersede_judged(
    store: &mut Store,
    items: &[i64],
    judged: Option<&dyn Fn(i64) -> bool>,
    now: &str,
) -> Result<Vec<i64>, StoreError> {
    let mut opened = Vec::new();
    if let Some(judged) = judged {
        let d = store.dialect();
        let t = table("review_item");
        for chunk in items.chunks(500) {
            let list = chunk
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let groups = store.query(
                &format!(
                    "SELECT id, kind, {}, {}, job_id, group_key, mode FROM {} \
                     WHERE status = 'open' AND scope = 'group' AND id IN ({list}) ORDER BY id",
                    d.text_of(t.column("ref").expect("ref")),
                    d.text_of(t.column("evidence").expect("evidence")),
                    store.qualified("review_item"),
                ),
                &[],
            )?;
            for g in &groups {
                let id = g.int(0)?;
                let m = table("review_member");
                let waiting = store.query(
                    &format!(
                        "SELECT stack_id, {} FROM {} WHERE item_id = {} AND decided_at IS NULL ORDER BY stack_id",
                        d.text_of(m.column("evidence").expect("evidence")),
                        store.qualified("review_member"),
                        d.param(1, Type::Int)
                    ),
                    &[Param::Int(id)],
                )?;
                let outside: Vec<(i64, Option<String>)> = waiting
                    .iter()
                    .map(|r| Ok((r.int(0)?, r.opt_text(1)?.map(str::to_string))))
                    .collect::<Result<Vec<_>, StoreError>>()?
                    .into_iter()
                    .filter(|(s, _)| !judged(*s))
                    .collect();
                if outside.is_empty() {
                    continue;
                }
                let mut evidence: serde_json::Value = g
                    .opt_text(3)?
                    .and_then(|t| serde_json::from_str(t).ok())
                    .unwrap_or_else(|| serde_json::json!({}));
                if let serde_json::Value::Object(o) = &mut evidence {
                    o.insert("members".into(), serde_json::json!(outside.len()));
                    o.insert("split_from".into(), serde_json::json!(id));
                }
                let new = store
                    .insert(
                        &Insert::new(
                            table("review_item"),
                            &[
                                "kind",
                                "scope",
                                "ref",
                                "evidence",
                                "status",
                                "created_at",
                                "job_id",
                                "members",
                                "group_key",
                                "mode",
                            ],
                        )
                        .returning(&["id"]),
                        &[vec![
                            Param::from(g.text(1)?),
                            Param::from("group"),
                            g.opt_text(2)?.map_or(Param::Null, Param::from),
                            Param::from(evidence.to_string()),
                            Param::from("open"),
                            Param::from(now),
                            g.opt_int(4)?.map_or(Param::Null, Param::Int),
                            Param::Int(outside.len() as i64),
                            g.opt_text(5)?.map_or(Param::Null, Param::from),
                            g.opt_text(6)?.map_or(Param::Null, Param::from),
                        ]],
                    )?
                    .first()
                    .ok_or_else(|| {
                        StoreError::Message("the split group was not written back".into())
                    })?
                    .int(0)?;
                let rows: Vec<Vec<Param>> = outside
                    .iter()
                    .map(|(s, ev)| {
                        vec![
                            Param::Int(new),
                            Param::Int(*s),
                            ev.as_deref().map_or(Param::Null, Param::from),
                        ]
                    })
                    .collect();
                for part in rows.chunks(500) {
                    store.insert(
                        &Insert::new(table("review_member"), &["item_id", "stack_id", "evidence"]),
                        part,
                    )?;
                }
                opened.push(new);
            }
        }
    }
    for chunk in items.chunks(500) {
        store.execute(
            &format!(
                "UPDATE {} SET status = 'superseded' WHERE status = 'open' AND id IN ({})",
                store.qualified("review_item"),
                chunk
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            &[],
        )?;
    }
    Ok(opened)
}

/// Record 56 §5.2 (2026-10-15): note on a decision the rules' answer the
/// person saw when they made it ("" where the rules gave none). A sort
/// that finds the rules still giving that answer does not ask about the
/// decision again; one whose rules moved does.
pub fn note_rules_in_view(store: &mut Store, decision: i64, rules: &str) -> Result<(), StoreError> {
    store.update_by_id(
        table("decision"),
        &[("rules_in_view", Param::from(rules))],
        "id",
        decision,
    )?;
    Ok(())
}

/// One member of a grouped item.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub stack_id: i64,
    pub evidence: serde_json::Value,
    pub decided_at: Option<String>,
}

pub fn members(store: &mut Store, item: i64) -> Result<Vec<Member>, Error> {
    let d = store.dialect();
    let t = table("review_member");
    let sql = format!(
        "SELECT stack_id, {}, {} FROM {} WHERE item_id = {} ORDER BY stack_id",
        d.text_of(t.column("evidence").expect("evidence")),
        d.text_of(t.column("decided_at").expect("decided_at")),
        store.qualified("review_member"),
        d.param(1, Type::Int)
    );
    store
        .query(&sql, &[Param::Int(item)])?
        .iter()
        .map(|r| {
            Ok(Member {
                stack_id: r.int(0)?,
                evidence: r
                    .opt_text(1)?
                    .and_then(|t| serde_json::from_str(t).ok())
                    .unwrap_or(serde_json::Value::Null),
                decided_at: r.opt_text(2)?.map(str::to_string),
            })
        })
        .collect()
}

/// One review item, the fields the spine reads.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: i64,
    pub kind: String,
    pub scope: String,
    pub status: String,
    pub reference: serde_json::Value,
    pub evidence: serde_json::Value,
    pub members: i64,
}

pub fn item(store: &mut Store, id: i64) -> Result<Option<Item>, Error> {
    let d = store.dialect();
    let t = table("review_item");
    let sql = format!(
        "SELECT id, kind, scope, status, {}, {}, members FROM {} WHERE id = {}",
        d.text_of(t.column("ref").expect("ref")),
        d.text_of(t.column("evidence").expect("evidence")),
        store.qualified("review_item"),
        d.param(1, Type::Int)
    );
    let json = |s: Option<&str>| {
        s.and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
            .unwrap_or(serde_json::Value::Null)
    };
    store
        .query_opt(&sql, &[Param::Int(id)])?
        .map(|r| {
            Ok(Item {
                id: r.int(0)?,
                kind: r.text(1)?.to_string(),
                scope: r.text(2)?.to_string(),
                status: r.text(3)?.to_string(),
                reference: json(r.opt_text(4)?),
                evidence: json(r.opt_text(5)?),
                members: r.opt_int(6)?.unwrap_or(0),
            })
        })
        .transpose()
}

/// Who decided.
#[derive(Debug, Clone)]
pub struct Author<'a> {
    pub who: &'a str,
    /// `person`, `agent` or `model`.
    pub kind: &'a str,
    pub version: Option<&'a str>,
    /// The registered model, when the author is a model (record 42, D15).
    pub model: Option<i64>,
}

/// The one verb (§10.2): a decision applied to an item.
#[derive(Debug, Clone)]
pub struct Apply<'a> {
    pub item: i64,
    /// For a grouped item, one member to decide on its own; none means
    /// every member, as one decision with the group's scope.
    pub member: Option<i64>,
    /// How far a member's answer reaches: `stack`, `series`, `subject` or
    /// `origin`. A group decision is scoped to the group.
    pub scope: &'a str,
    /// The value, or none for "the axis has no value here".
    pub value: Option<&'a str>,
    pub author: Author<'a>,
    /// Written but not in force until committed.
    pub stage: bool,
    pub why: Option<&'a str>,
    /// The campaign whose answer this is, when one closed into it (record
    /// 42 S1).
    pub campaign: Option<i64>,
}

/// What an apply did.
#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    /// The registered model that answered, when a model did.
    pub model: Option<crate::model::Model>,
    pub decision: i64,
    pub axis: String,
    /// The scope the decision was written at, and what it names.
    pub scope: String,
    pub reference: String,
    /// The items closed (or staged) by it.
    pub closed: Vec<i64>,
    /// Members decided by it, for a grouped item.
    pub members: i64,
    pub staged: bool,
}

/// Which stack, series, subject or origin a member's answer names.
fn resolve_scope(store: &mut Store, scope: &str, stack: i64) -> Result<(String, String), Error> {
    let d = store.dialect();
    match scope {
        "stack" => Ok(("stack".into(), stack.to_string())),
        "series" | "subject" => {
            let column = if scope == "series" {
                "k.series_id"
            } else {
                "r.subject_id"
            };
            let sql = format!(
                "SELECT {column} FROM {} AS k JOIN {} AS r ON r.id = k.series_id WHERE k.id = {}",
                store.qualified("stack"),
                store.qualified("series"),
                d.param(1, Type::Int)
            );
            let found = store
                .query_opt(&sql, &[Param::Int(stack)])?
                .ok_or_else(|| refused(format!("stack {stack} is not in the registry")))?;
            Ok((scope.to_string(), found.int(0)?.to_string()))
        }
        "origin" => {
            let sql = format!(
                "SELECT manufacturer FROM {} WHERE stack_id = {}",
                store.qualified("stack_fingerprint"),
                d.param(1, Type::Int)
            );
            let key = store
                .query_opt(&sql, &[Param::Int(stack)])?
                .and_then(|r| r.opt_text(0).ok().flatten().and_then(origin_key))
                .ok_or_else(|| {
                    refused(format!(
                        "stack {stack} names no manufacturer, so there is no origin to decide about"
                    ))
                })?;
            Ok(("origin".to_string(), key))
        }
        other => Err(refused(format!(
            "{other} is not a scope: stack, series, subject or origin"
        ))),
    }
}

/// Apply a decision (§10.2). One row at its scope, the earlier decision on
/// the same key withdrawn rather than overwritten, the item closed with
/// the same words (or staged), and the audit row with the epoch, all in one
/// transaction.
pub fn apply(registry: &mut Registry, a: &Apply<'_>) -> Result<Applied, Error> {
    registry.store().begin()?;
    match apply_within(registry, a) {
        Ok(applied) => {
            registry.store().commit()?;
            Ok(applied)
        }
        Err(e) => {
            registry.store().rollback().ok();
            registry.refresh_meta().ok();
            Err(e)
        }
    }
}

/// [`apply`] inside a transaction the caller holds, so that many decisions
/// are written as one act or none (an import); the caller commits, or
/// rolls back and re-reads the registry's epoch.
pub fn apply_within(registry: &mut Registry, a: &Apply<'_>) -> Result<Applied, Error> {
    apply_as(registry, a, None, None)
}

/// The origin key a stack's manufacturer gives, as a decision at origin
/// scope names it: one rule for writing a decision and for finding what
/// reaches a stack.
pub fn origin_key(made_by: &str) -> Option<String> {
    (!made_by.trim().is_empty()).then(|| format!("manufacturer={}", made_by.to_lowercase()))
}

/// A review item's group key, where it has one.
fn item_group_key(store: &mut Store, id: i64) -> Result<Option<String>, Error> {
    let sql = format!(
        "SELECT group_key FROM {} WHERE id = {}",
        store.qualified("review_item"),
        store.dialect().param(1, Type::Int)
    );
    Ok(store
        .query_opt(&sql, &[Param::Int(id)])?
        .and_then(|r| r.opt_text(0).ok().flatten().map(str::to_string)))
}

/// The keys wider than the stack itself that a decision reaches it by:
/// its series, its subject, its origin and the groups holding it, by stack.
pub fn keys_reaching(
    store: &mut Store,
    stacks: &[i64],
) -> Result<BTreeMap<i64, Vec<(String, String)>>, Error> {
    let mut out: BTreeMap<i64, Vec<(String, String)>> = BTreeMap::new();
    for chunk in stacks.chunks(500) {
        if chunk.is_empty() {
            continue;
        }
        let list = id_list(chunk);
        let sql = format!(
            "SELECT k.id, k.series_id, r.subject_id, f.manufacturer FROM {} k JOIN {} r ON r.id = k.series_id \
             LEFT JOIN {} f ON f.stack_id = k.id WHERE k.id IN ({list})",
            store.qualified("stack"),
            store.qualified("series"),
            store.qualified("stack_fingerprint"),
        );
        for r in store.query(&sql, &[])? {
            let e = out.entry(r.int(0)?).or_default();
            e.push(("series".into(), r.int(1)?.to_string()));
            if let Some(subject) = r.opt_int(2)? {
                e.push(("subject".into(), subject.to_string()));
            }
            if let Some(key) = r.opt_text(3)?.and_then(origin_key) {
                e.push(("origin".into(), key));
            }
        }
        let sql = format!(
            "SELECT stack_id, item_id FROM {} WHERE stack_id IN ({list})",
            store.qualified("review_member"),
        );
        for r in store.query(&sql, &[])? {
            out.entry(r.int(0)?)
                .or_default()
                .push(("group".into(), r.int(1)?.to_string()));
        }
    }
    Ok(out)
}

/// A decision in force that reaches a stack by a wider key: its axis, its
/// author kind, who made it and where.
pub type Wider = (String, String, String, String);

/// The decisions in force on an axis that reach these stacks by a wider
/// key than their own (see [`keys_reaching`]): by stack, each one's author
/// kind, who made it and where.
pub fn wider_decisions(
    store: &mut Store,
    stacks: &[i64],
    axis: Option<&str>,
) -> Result<BTreeMap<i64, Vec<Wider>>, Error> {
    let keys = keys_reaching(store, stacks)?;
    let mut by_key: BTreeMap<(String, String), Vec<i64>> = BTreeMap::new();
    for (stack, ks) in &keys {
        for k in ks {
            by_key.entry(k.clone()).or_default().push(*stack);
        }
    }
    let mut out: BTreeMap<i64, Vec<Wider>> = BTreeMap::new();
    let refs: Vec<String> = by_key
        .keys()
        .map(|(_, r)| r.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let d = store.dialect();
    for chunk in refs.chunks(500) {
        let quoted = chunk
            .iter()
            .map(|r| format!("'{}'", r.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(", ");
        let by_axis = match axis {
            Some(_) => format!(" AND axis = {}", d.param(1, Type::Text)),
            None => String::new(),
        };
        let sql = format!(
            "SELECT scope, ref, axis, author_kind, actor FROM {} WHERE scope IN ('series', 'subject', 'origin', 'group') \
             AND ref IN ({quoted}) AND withdrawn_at IS NULL AND (staged_at IS NULL OR committed_at IS NOT NULL){by_axis}",
            store.qualified("decision"),
        );
        let params: Vec<Param> = axis.map(Param::from).into_iter().collect();
        for r in store.query(&sql, &params)? {
            let key = (r.text(0)?.to_string(), r.text(1)?.to_string());
            let Some(stacks) = by_key.get(&key) else {
                continue;
            };
            let found = (
                r.text(2)?.to_string(),
                r.opt_text(3)?.unwrap_or("person").to_string(),
                r.opt_text(4)?.unwrap_or("").to_string(),
                format!("{} {}", key.0, key.1),
            );
            for s in stacks {
                out.entry(*s).or_default().push(found.clone());
            }
        }
    }
    Ok(out)
}

/// The decisions in force on one stack's axis at a wider key: author
/// kind, who made it, and where.
fn wider_in_force(
    store: &mut Store,
    stack: i64,
    axis: &str,
) -> Result<Vec<(String, String, String)>, Error> {
    Ok(wider_decisions(store, &[stack], Some(axis))?
        .remove(&stack)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, kind, by, at)| (kind, by, at))
        .collect())
}

/// The scopes a check's decisions are written at (record 55 H3, section
/// 6.4): a result, by its id, and one part of it, as `<result>:<set>:<label>`.
pub const CHECK_SCOPES: [&str; 2] = ["derivative", "derivative_part"];

/// The axis a check decides.
pub const CHECK_AXIS: &str = "check";

/// [`apply_within`] on an item about a result (job type 3, record 55 H3):
/// a review item of scope `derivative` or `derivative_part`, whose `ref`
/// names the result (`derivative_id`) and, for a part, its set and label.
/// `a.scope` says where the decision is written: `derivative` on the
/// result, or `derivative_part` on the part `part` names (or the item's own
/// part). The item is closed by the decision written at its own scope; a
/// part's decision on a result's item leaves it as it is. No stack is
/// reached, so a sealed sample holds none of them back.
pub fn apply_check_within(
    registry: &mut Registry,
    a: &Apply<'_>,
    part: Option<(&str, i64)>,
) -> Result<Applied, Error> {
    if !CHECK_SCOPES.contains(&a.scope) {
        return Err(refused(format!(
            "a check is written on a derivative or a derivative_part, not {}",
            a.scope
        )));
    }
    apply_as(registry, a, None, Some(part))
}

/// [`apply_within`] on one axis of an item that asks several (record 45):
/// a campaign's `axes` item, or System 1's `classify.asked`, whose evidence
/// names them in `axes`. The decision is the axis's, at the stack's scope,
/// and it answers every open question about that axis on the stack; the
/// item itself stays as it was, since its other axes are answered by their
/// own decisions, and whoever writes the last closes it.
pub fn apply_axis_within(
    registry: &mut Registry,
    a: &Apply<'_>,
    axis: &str,
) -> Result<Applied, Error> {
    apply_as(registry, a, Some(axis), None)
}

/// One answer to an item that asks several axes, a decision per axis, in
/// one transaction with the item closed (record 45 R5: choosing one of
/// System 1's candidates answers every axis at once). `values` names each
/// axis with its value, none for "no value here"; the whole is refused and
/// nothing written when any axis is.
pub fn apply_values(
    registry: &mut Registry,
    a: &Apply<'_>,
    values: &[(String, Option<String>)],
) -> Result<Vec<Applied>, Error> {
    if values.is_empty() {
        return Err(refused("name a value for each axis the item asks"));
    }
    registry.store().begin()?;
    let written = (|| -> Result<Vec<Applied>, Error> {
        let mut out = Vec::new();
        for (axis, value) in values {
            let one = Apply {
                value: value.as_deref(),
                ..a.clone()
            };
            out.push(apply_as(registry, &one, Some(axis), None)?);
        }
        let staged = out.iter().any(|x| x.staged);
        let decisions: serde_json::Map<String, serde_json::Value> = out
            .iter()
            .map(|x| (x.axis.clone(), serde_json::json!(x.decision)))
            .collect();
        let answer = serde_json::json!({
            "decisions": decisions, "actor": a.author.who, "author_kind": a.author.kind,
            "model_id": a.author.model, "why": a.why, "staged": staged,
        });
        let first = out.first().map(|x| x.decision).unwrap_or_default();
        close_item(
            registry.store(),
            a.item,
            if staged { "staged" } else { "accepted" },
            a.author.who,
            &answer,
            first,
            &now_iso(),
        )?;
        Ok(out)
    })();
    match written {
        Ok(out) => {
            registry.store().commit()?;
            Ok(out)
        }
        Err(e) => {
            registry.store().rollback().ok();
            registry.refresh_meta().ok();
            Err(e)
        }
    }
}

/// `check` is set for a check's decision (record 55 H3): the part it
/// names, or none for the result or the item's own part.
fn apply_as(
    registry: &mut Registry,
    a: &Apply<'_>,
    one_of: Option<&str>,
    check: Option<Option<(&str, i64)>>,
) -> Result<Applied, Error> {
    if !["person", "agent", "model"].contains(&a.author.kind) {
        return Err(refused(format!(
            "an author is a person, an agent or a model, not {}",
            a.author.kind
        )));
    }
    // Record 42 S2 (D15): a model's answer names a registered model that is
    // admitted or promoted, and carries that model's version, not one the
    // caller typed. Record 42 R6: it is evidence until a person commits it,
    // so it is always staged.
    let model = match (a.author.kind, a.author.model) {
        ("model", Some(id)) => Some(crate::model::author(registry.store(), id).map_err(
            |e| match e {
                crate::model::Error::Store(s) => Error::Store(s),
                other => refused(other.to_string()),
            },
        )?),
        ("model", None) => {
            return Err(refused(
                "a model's decision names the registered model that answered (D15): nils model list",
            ));
        }
        (_, Some(_)) => {
            return Err(refused(format!(
                "{} is not a model; only a model's decision names a model",
                crate::a_or_an(a.author.kind)
            )));
        }
        _ => None,
    };
    if let (Some(m), Some(v)) = (&model, a.author.version)
        && v != m.version
    {
        return Err(refused(format!(
            "model {} is {} at version {}, not {v}",
            m.id, m.name, m.version
        )));
    }
    let version = model
        .as_ref()
        .map(|m| m.version.as_str())
        .or(a.author.version);
    // R6, which the wave's ruling extends to agents: a model's or an
    // agent's answer is evidence until a person commits it.
    let stage = a.stage || model.is_some() || a.author.kind != "person";
    let epoch = registry.meta().epoch;
    let store = registry.store();
    let Some(it) = item(store, a.item)? else {
        return Err(refused(format!("no review item {}", a.item)));
    };
    let axis = match one_of {
        // an item that asks several axes is answered one axis at a time
        Some(want) => {
            let asks = it.evidence["axes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str())
                .any(|x| x == want)
                || it.evidence["axis"].as_str() == Some(want);
            if !asks {
                return Err(refused(format!(
                    "review item {} does not ask about {want}",
                    it.id
                )));
            }
            if it.scope == "group" {
                return Err(refused(format!(
                    "review item {} is a group; one of its axes is answered on a stack",
                    it.id
                )));
            }
            want.to_string()
        }
        None => it.evidence["axis"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| {
                refused(format!(
                    "review item {} is a {}, which is not a question about an axis",
                    it.id, it.kind
                ))
            })?,
    };
    // A model answers the task it was registered for, and no other; System
    // 1 (task `system1`) answers an axis its card's gate covers on the
    // gate's own questions only, where its answer is staged for a person to
    // confirm (record 55, ruling 20), never in a campaign or another queue.
    let gate_answer = |store: &mut Store, m: &crate::model::Model| -> Result<bool, Error> {
        if m.task != crate::opinion::TASK
            || a.campaign.is_some()
            || !crate::opinion::thresholds(m).contains_key(&axis)
            || !crate::round::is_gate_kind(&it.kind, &axis)
        {
            return Ok(false);
        }
        Ok(item_group_key(store, it.id)?.is_some_and(|k| k.starts_with(crate::round::GATE_KEY)))
    };
    if let Some(m) = &model
        && m.task != format!("axis:{axis}")
        && !gate_answer(store, m)?
    {
        return Err(refused(format!(
            "model {} ({}) answers {}, and review item {} asks about the axis {axis}",
            m.id,
            m.label(),
            m.task,
            it.id
        )));
    }
    // record 55 H3: an item about a result, closed by the decision at its
    // own scope, still takes the check's decisions at the other: a
    // result's item its parts', a part's item its result's
    let other_scope = CHECK_SCOPES.contains(&it.scope.as_str()) && a.scope != it.scope;
    if it.status != "open" && it.status != "staged" && !other_scope {
        return Err(refused(format!(
            "review item {} is already {}; decide the axis again with a new run",
            it.id, it.status
        )));
    }
    // record 55 H3: a check is about a result, and only a check's apply
    // writes on one
    let about_result = CHECK_SCOPES.contains(&it.scope.as_str());
    if about_result != check.is_some() {
        return Err(refused(format!(
            "review item {} is about a {}; {}",
            it.id,
            it.scope,
            if about_result {
                "a result is checked through its check"
            } else {
                "a check is written on an item about a result"
            }
        )));
    }
    // Where the decision is written.
    let (scope, reference, member_stack): (String, String, Option<i64>) = match it.scope.as_str() {
        "derivative" | "derivative_part" => {
            let id = it.reference["derivative_id"]
                .as_i64()
                .ok_or_else(|| refused(format!("review item {} names no derivative", it.id)))?;
            match a.scope {
                "derivative" => ("derivative".to_string(), id.to_string(), None),
                _ => {
                    let own = it.reference["part_set"]
                        .as_str()
                        .zip(it.reference["label"].as_i64());
                    let (set, label) = check.flatten().or(own).ok_or_else(|| {
                        refused(format!(
                            "a part's check names the part; review item {} is about a whole result",
                            it.id
                        ))
                    })?;
                    (
                        "derivative_part".to_string(),
                        format!("{id}:{set}:{label}"),
                        None,
                    )
                }
            }
        }
        "group" => match a.member {
            None => {
                if a.scope != "stack" {
                    return Err(refused(
                        "a decision on a whole group is scoped to the group; name --member to reach wider from one stack",
                    ));
                }
                ("group".to_string(), it.id.to_string(), None)
            }
            Some(stack) => {
                let known = members(store, it.id)?.iter().any(|m| m.stack_id == stack);
                if !known {
                    return Err(refused(format!(
                        "stack {stack} is not a member of review item {}",
                        it.id
                    )));
                }
                let (s, r) = resolve_scope(store, a.scope, stack)?;
                (s, r, Some(stack))
            }
        },
        _ => {
            let stack = it.reference["stack_id"]
                .as_i64()
                .ok_or_else(|| refused(format!("review item {} names no stack", it.id)))?;
            let (s, r) = resolve_scope(store, a.scope, stack)?;
            (s, r, None)
        }
    };
    // record 48, D1 of the move: no decision is written on a stack of a
    // sample sealed now, wherever it would reach
    let reach = reached_keys(store, &[(0, scope.as_str(), reference.as_str())])?
        .remove(&0)
        .unwrap_or_default();
    let sealed = sealed_writes(store, &reach)?;
    if !sealed.is_empty() {
        return Err(sealed_refusal(
            &format!("a decision on review item {}", it.id),
            &sealed,
        ));
    }
    let now = now_iso();
    let d = store.dialect();
    // C15 on a stack: a decision in force by a higher rank at a wider scope
    // that reaches the stack (its series, its subject, its origin, a group
    // holding it) is not overridden from below either
    if scope == "stack"
        && let Ok(stack) = reference.parse::<i64>()
    {
        for (held_kind, held_by, at) in wider_in_force(store, stack, &axis)? {
            if rank(&held_kind) > rank(a.author.kind) {
                return Err(refused(format!(
                    "{axis} of stack {stack} was decided by {} ({held_by}) at {at}; {} does not override that (C15). Withdraw it first if it was wrong.",
                    crate::a_or_an(&held_kind),
                    crate::a_or_an(a.author.kind)
                )));
            }
        }
    }
    // C15: a person over an agent over a model. A decision in force on this
    // key by a higher rank is not overridden by a lower one; it is refused,
    // and the lower author is told who decided.
    let standing = format!(
        "SELECT author_kind, actor FROM {} WHERE scope = {} AND ref = {} AND axis = {} \
         AND withdrawn_at IS NULL AND (staged_at IS NULL OR committed_at IS NOT NULL) \
         ORDER BY id DESC LIMIT 1",
        store.qualified("decision"),
        d.param(1, Type::Text),
        d.param(2, Type::Text),
        d.param(3, Type::Text),
    );
    if let Some(r) = store.query_opt(
        &standing,
        &[
            Param::from(scope.as_str()),
            Param::from(reference.as_str()),
            Param::from(axis.as_str()),
        ],
    )? {
        let held_kind = r.opt_text(0)?.unwrap_or("person").to_string();
        let held_by = r.opt_text(1)?.unwrap_or("").to_string();
        if rank(&held_kind) > rank(a.author.kind) {
            return Err(refused(format!(
                "{} at {scope} {reference} was decided by {} ({held_by}); {} does not override that (C15). Withdraw it first if it was wrong.",
                axis,
                crate::a_or_an(&held_kind),
                crate::a_or_an(a.author.kind)
            )));
        }
    }
    // One spelling of a value in a row: the text is written in the stored
    // form of the value it names, whoever gave it and whichever of the
    // value's names they used (`crate::spelling`). A text that names no
    // value is written as it was given.
    let value: Option<String> = a.value.map(|v| registry.spellings().stored(&axis, v));
    let value = value.as_deref();
    let store = registry.store();
    let written = (|| -> Result<(i64, Vec<i64>, i64), Error> {
        // The earlier decision on the same key gives way to this one; it is
        // withdrawn, never deleted. A staged one replaces only staged ones.
        let withdraw = format!(
            "UPDATE {} SET withdrawn_at = {} WHERE scope = {} AND ref = {} AND axis = {} \
             AND withdrawn_at IS NULL AND {}",
            store.qualified("decision"),
            d.param(1, Type::Timestamp),
            d.param(2, Type::Text),
            d.param(3, Type::Text),
            d.param(4, Type::Text),
            if stage {
                "staged_at IS NOT NULL AND committed_at IS NULL"
            } else {
                "1 = 1"
            }
        );
        store.execute(
            &withdraw,
            &[
                Param::from(now.as_str()),
                Param::from(scope.as_str()),
                Param::from(reference.as_str()),
                Param::from(axis.as_str()),
            ],
        )?;
        // Wave 4c §5.5: the actor object beside the author, absent being its own value.
        let actor_detail = crate::actor::current();
        let decision = store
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
                        "author_version",
                        "actor_detail",
                        "why",
                        "decided_at",
                        "staged_at",
                        "committed_at",
                        "epoch_staged",
                        "model_id",
                        "campaign_id",
                        "committed_by",
                    ],
                )
                .returning(&["id"]),
                &[vec![
                    Param::from(scope.as_str()),
                    Param::from(reference.as_str()),
                    Param::from(axis.as_str()),
                    value.map_or(Param::Null, Param::from),
                    Param::from(a.author.who),
                    Param::from(a.author.kind),
                    version.map_or(Param::Null, Param::from),
                    Param::from(actor_detail.to_string()),
                    a.why.map_or(Param::Null, Param::from),
                    Param::from(now.as_str()),
                    if stage {
                        Param::from(now.as_str())
                    } else {
                        Param::Null
                    },
                    if stage {
                        Param::Null
                    } else {
                        Param::from(now.as_str())
                    },
                    if stage {
                        Param::Int(epoch)
                    } else {
                        Param::Null
                    },
                    a.author.model.map_or(Param::Null, Param::Int),
                    a.campaign.map_or(Param::Null, Param::Int),
                    // Written in force, it is in force by its own author.
                    if stage {
                        Param::Null
                    } else {
                        Param::from(a.author.who)
                    },
                ]],
            )?
            .first()
            .ok_or_else(|| StoreError::Message("the decision was not written back".into()))?
            .int(0)?;
        let answer = serde_json::json!({
            "axis": axis,
            "value": value,
            "actor": a.author.who,
            "author_kind": a.author.kind,
            "model_version": version,
            "model_id": a.author.model,
            "campaign_id": a.campaign,
            "actor_detail": actor_detail,
            "why": a.why,
            "decision": decision,
            "staged": stage,
        });
        let status = if stage { "staged" } else { "accepted" };
        let mut closed = Vec::new();
        let mut decided_members = 0i64;
        match member_stack {
            Some(stack) => {
                // One member: mark it, and close the item when the last
                // member is decided.
                store.execute(
                    &format!(
                        "UPDATE {} SET decided_at = {} WHERE item_id = {} AND stack_id = {}",
                        store.qualified("review_member"),
                        d.param(1, Type::Timestamp),
                        d.param(2, Type::Int),
                        d.param(3, Type::Int)
                    ),
                    &[
                        Param::from(now.as_str()),
                        Param::Int(it.id),
                        Param::Int(stack),
                    ],
                )?;
                decided_members = 1;
                let left = store
                    .query_opt(
                        &format!(
                            "SELECT COUNT(*) FROM {} WHERE item_id = {} AND decided_at IS NULL",
                            store.qualified("review_member"),
                            d.param(1, Type::Int)
                        ),
                        &[Param::Int(it.id)],
                    )?
                    .map(|r| r.int(0))
                    .transpose()?
                    .unwrap_or(0);
                if left == 0 {
                    close_item(store, it.id, status, a.author.who, &answer, decision, &now)?;
                    closed.push(it.id);
                }
            }
            // record 55 H3: the item about a result is closed by the
            // decision at its own scope, and by no other question's
            None if about_result => {
                if scope == it.scope {
                    close_item(store, it.id, status, a.author.who, &answer, decision, &now)?;
                    closed.push(it.id);
                }
            }
            None => {
                if it.scope == "group" {
                    decided_members = it.members;
                    store.execute(
                        &format!(
                            "UPDATE {} SET decided_at = {} WHERE item_id = {} AND decided_at IS NULL",
                            store.qualified("review_member"),
                            d.param(1, Type::Timestamp),
                            d.param(2, Type::Int)
                        ),
                        &[Param::from(now.as_str()), Param::Int(it.id)],
                    )?;
                    close_item(store, it.id, status, a.author.who, &answer, decision, &now)?;
                    closed.push(it.id);
                } else {
                    // A per-stack item: every open question about this axis
                    // on this stack is answered by the one decision.
                    let t = table("review_item");
                    let same = format!(
                        "SELECT id, {} FROM {} WHERE status = 'open' AND scope = 'stack' AND kind LIKE {}",
                        d.text_of(t.column("ref").expect("ref")),
                        store.qualified("review_item"),
                        d.param(1, Type::Text),
                    );
                    let found = store.query(&same, &[Param::from(format!("{axis}:%"))])?;
                    for r in &found {
                        let its: serde_json::Value = r
                            .opt_text(1)?
                            .and_then(|t| serde_json::from_str(t).ok())
                            .unwrap_or(serde_json::Value::Null);
                        if its == it.reference {
                            let id = r.int(0)?;
                            close_item(store, id, status, a.author.who, &answer, decision, &now)?;
                            closed.push(id);
                        }
                    }
                }
            }
        }
        Ok((decision, closed, decided_members))
    })();
    let (decision, closed, decided_members) = written?;
    audit::record_judging(
        registry,
        &Entry {
            principal: a.author.who,
            action: Action::Decision,
            scope: serde_json::json!({
                "review_item": a.item, "scope": scope, "ref": reference, "axis": axis,
                "closed": closed.len(), "members": decided_members, "decision": decision,
            }),
            policy: None,
            job_id: None,
            details: Some(serde_json::json!({
                "value": value, "author_kind": a.author.kind,
                "model_version": version, "model_id": a.author.model,
                "campaign_id": a.campaign, "why": a.why, "staged": stage,
            })),
        },
        !stage,
    )?;
    Ok(Applied {
        model,
        decision,
        axis,
        scope,
        reference,
        closed,
        members: decided_members,
        staged: stage,
    })
}

fn close_item(
    store: &mut Store,
    id: i64,
    status: &str,
    who: &str,
    answer: &serde_json::Value,
    decision: i64,
    now: &str,
) -> Result<(), StoreError> {
    let d = store.dialect();
    let close = format!(
        "UPDATE {} SET status = {}, decided_at = {}, actor = {}, decision = {}, decision_id = {} \
         WHERE id = {}",
        store.qualified("review_item"),
        d.param(1, Type::Text),
        d.param(2, Type::Timestamp),
        d.param(3, Type::Text),
        d.param(4, Type::Json),
        d.param(5, Type::Int),
        d.param(6, Type::Int),
    );
    store.execute(
        &close,
        &[
            Param::from(status),
            Param::from(now),
            Param::from(who),
            Param::from(answer.to_string()),
            Param::Int(decision),
            Param::Int(id),
        ],
    )?;
    Ok(())
}

/// What a commit did.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Committed {
    pub decisions: Vec<i64>,
    pub items: i64,
    /// Record 48, D1 of the move: staged decisions left staged because they
    /// reach a stack of a sample sealed now.
    pub left_out_sealed: i64,
    /// Record 51 R3: staged decisions left staged because an open campaign
    /// asks the axis on a stack they reach.
    pub left_held: i64,
}

/// Commit staged decisions: the one named, or every one. A staged
/// decision carries the epoch it was staged at; if the registry moved on
/// since, the commit is refused unless `anyway`, because what the person
/// looked at is not what is there now (v0's drift signature).
pub fn commit(
    registry: &mut Registry,
    decision: Option<i64>,
    anyway: bool,
    who: &str,
) -> Result<Committed, Error> {
    commit_as(registry, decision, anyway, who, "person")
}

/// [`commit`], by a committer of a kind: a person, an agent or a model.
/// Record 42 R6: a model's answer is put in force only by a person, so an
/// agent or a model that would commit one is refused.
pub fn commit_as(
    registry: &mut Registry,
    decision: Option<i64>,
    anyway: bool,
    who: &str,
    kind: &str,
) -> Result<Committed, Error> {
    let epoch = registry.meta().epoch;
    let store = registry.store();
    let d = store.dialect();
    let mut sql = format!(
        "SELECT id, epoch_staged, author_kind FROM {} WHERE staged_at IS NOT NULL AND committed_at IS NULL \
         AND withdrawn_at IS NULL",
        store.qualified("decision")
    );
    let mut params = Vec::new();
    if let Some(id) = decision {
        params.push(Param::Int(id));
        sql.push_str(&format!(" AND id = {}", d.param(1, Type::Int)));
    }
    let rows: Vec<(i64, Option<i64>, String)> = store
        .query(&sql, &params)?
        .iter()
        .map(|r| {
            Ok((
                r.int(0)?,
                r.opt_int(1)?,
                r.opt_text(2)?.unwrap_or("").to_string(),
            ))
        })
        .collect::<Result<_, StoreError>>()?;
    // record 48, D1 of the move: a staged decision that reaches a stack of
    // a sample sealed now is not put in force: one named is refused, and
    // commit --all leaves it staged and says how many
    let keys = decision_keys(
        store,
        &rows.iter().map(|(id, _, _)| *id).collect::<Vec<_>>(),
    )?;
    let keyed: Vec<(i64, &str, &str)> = keys
        .iter()
        .map(|(id, s, r)| (*id, s.as_str(), r.as_str()))
        .collect();
    let reach = reached_keys(store, &keyed)?;
    let every: Vec<i64> = reach.values().flatten().copied().collect();
    let sealed = sealed_writes(store, &every)?;
    let mut left_out_sealed = 0i64;
    let rows: Vec<(i64, Option<i64>, String)> = rows
        .into_iter()
        .filter(|(id, _, _)| {
            let hits = reach
                .get(id)
                .is_some_and(|k| k.iter().any(|s| sealed.contains(s)));
            if hits {
                left_out_sealed += 1;
            }
            !hits
        })
        .collect();
    if left_out_sealed > 0
        && let Some(id) = decision
    {
        return Err(sealed_refusal(&format!("decision {id}"), &sealed));
    }
    // record 51 R3: a staged decision on an axis an open campaign asks on
    // a stack it reaches waits for the campaign: one named is refused, and
    // commit --all leaves it staged and says how many
    let held = held_decisions(
        store,
        &rows.iter().map(|(id, _, _)| *id).collect::<Vec<_>>(),
    )?;
    if let (Some(id), Some((_, name))) = (decision, held.iter().next()) {
        return Err(refused(format!(
            "decision {id} is on an axis campaign {name} asks of a stack it reaches; the campaign answers it, and the decision waits until it closes"
        )));
    }
    let left_held = held.len() as i64;
    let rows: Vec<(i64, Option<i64>, String)> = rows
        .into_iter()
        .filter(|(id, _, _)| !held.contains_key(id))
        .collect();
    let ids: Vec<i64> = rows.iter().map(|(id, _, _)| *id).collect();
    only_a_person_commits(store, &ids, kind)?;
    let staged: Vec<(i64, Option<i64>)> = rows.into_iter().map(|(id, e, _)| (id, e)).collect();
    if staged.is_empty() {
        return Err(refused(match decision {
            Some(id) => format!("decision {id} is not staged"),
            None if left_held > 0 => format!(
                "nothing is staged that no open campaign asks; {left_held} decision(s) wait for their campaign to close"
            ),
            None => "nothing is staged".to_string(),
        }));
    }
    let drifted: Vec<i64> = staged
        .iter()
        .filter(|(_, e)| e.is_some_and(|e| e != epoch))
        .map(|(id, _)| *id)
        .collect();
    if !drifted.is_empty() && !anyway {
        return Err(refused(format!(
            "the registry moved on since decision(s) {} were staged (epoch {} now); look again, or commit --anyway",
            drifted
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            epoch
        )));
    }
    let now = now_iso();
    let mut out = Committed {
        left_out_sealed,
        left_held,
        ..Committed::default()
    };
    let ids: Vec<i64> = staged.iter().map(|(id, _)| *id).collect();
    store.begin()?;
    match put_in_force(store, &ids, who, &now) {
        Ok(items) => out.items = items,
        Err(e) => {
            store.rollback().ok();
            return Err(e.into());
        }
    }
    store.commit()?;
    out.decisions = ids;
    audit::record(
        registry,
        &Entry {
            principal: who,
            action: Action::Decision,
            scope: serde_json::json!({ "committed": out.decisions, "items": out.items }),
            policy: None,
            job_id: None,
            details: Some(serde_json::json!({ "anyway": anyway })),
        },
    )?;
    Ok(out)
}

/// Put staged decisions in force, by who commits them, in a few statements
/// whatever their number: the decisions, then the items they staged, which
/// are accepted now (the item's decision JSON names the decision). Answers
/// how many items were accepted. The caller holds the transaction.
fn put_in_force(store: &mut Store, ids: &[i64], who: &str, now: &str) -> Result<i64, StoreError> {
    store.update_by_ids(
        table("decision"),
        &[
            ("committed_at", Param::from(now)),
            ("committed_by", Param::from(who)),
        ],
        "id",
        ids,
    )?;
    let mut items = 0i64;
    for chunk in ids.chunks(500) {
        let sql = format!(
            "UPDATE {} SET status = 'accepted' WHERE status = 'staged' AND decision_id IN ({})",
            store.qualified("review_item"),
            id_list(chunk)
        );
        items += store.execute(&sql, &[])? as i64;
    }
    Ok(items)
}

/// The scope and ref of each of these decisions.
fn decision_keys(store: &mut Store, ids: &[i64]) -> Result<Vec<(i64, String, String)>, StoreError> {
    let mut out = Vec::new();
    for chunk in ids.chunks(500) {
        let sql = format!(
            "SELECT id, scope, ref FROM {} WHERE id IN ({})",
            store.qualified("decision"),
            id_list(chunk)
        );
        for r in store.query(&sql, &[])? {
            out.push((r.int(0)?, r.text(1)?.to_string(), r.text(2)?.to_string()));
        }
    }
    Ok(out)
}

/// Record 51 R3: of these staged decisions, the ones on an axis an open
/// campaign asks of a stack they reach, each with that campaign's name.
pub(crate) fn held_decisions(
    store: &mut Store,
    ids: &[i64],
) -> Result<BTreeMap<i64, String>, Error> {
    let mut out = BTreeMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let pairs = crate::campaign::held_pairs(store).map_err(|e| match e {
        crate::campaign::Error::Store(s) => Error::Store(s),
        other => refused(other.to_string()),
    })?;
    if pairs.is_empty() {
        return Ok(out);
    }
    let mut keys: Vec<(i64, String, String, String)> = Vec::new();
    for chunk in ids.chunks(500) {
        let sql = format!(
            "SELECT id, scope, ref, axis FROM {} WHERE id IN ({})",
            store.qualified("decision"),
            id_list(chunk)
        );
        for r in store.query(&sql, &[])? {
            keys.push((
                r.int(0)?,
                r.text(1)?.to_string(),
                r.text(2)?.to_string(),
                r.text(3)?.to_string(),
            ));
        }
    }
    let keyed: Vec<(i64, &str, &str)> = keys
        .iter()
        .map(|(id, s, r, _)| (*id, s.as_str(), r.as_str()))
        .collect();
    let reach = reached_keys(store, &keyed)?;
    for (id, _, _, axis) in &keys {
        let by = reach.get(id).and_then(|stacks| {
            stacks
                .iter()
                .find_map(|s| pairs.get(&(*s, axis.clone())).cloned())
        });
        if let Some(name) = by {
            out.insert(*id, name);
        }
    }
    Ok(out)
}

/// Ids as a list inside `IN (...)`: integers only, so nothing a caller said
/// reaches the statement.
fn id_list(ids: &[i64]) -> String {
    ids.iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Record 42 R6, which the ruling on wave 42 extends to agents: a model's
/// or an agent's answer is put in force by a person, so a committer who is
/// an agent or a model is refused when any of the staged decisions it would
/// commit carries one. Nothing is committed then.
fn only_a_person_commits(store: &mut Store, ids: &[i64], kind: &str) -> Result<(), Error> {
    if kind == "person" || ids.is_empty() {
        return Ok(());
    }
    let by_model = needs_a_person(store, ids)?;
    if by_model.is_empty() {
        return Ok(());
    }
    Err(refused(format!(
        "decision(s) {} carry a model's or an agent's answer, which a person puts in force (record 42 R6); {} does not",
        by_model
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        if kind == "agent" {
            "an agent"
        } else {
            "a model"
        }
    )))
}

/// The decisions among `ids` that carry a model's or an agent's answer: a
/// model or an agent is their author, they name a registered model, or a
/// campaign closed an item into them that a model or an agent answered (a
/// person and a model or an agent who agreed, record 42 R6), found by the
/// campaign item's link to the decision or by the review item the decision
/// answered, so the rule holds even where the first is missing.
pub fn needs_a_person(store: &mut Store, ids: &[i64]) -> Result<Vec<i64>, StoreError> {
    let mut out = Vec::new();
    for chunk in ids.chunks(500) {
        let list = chunk
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id FROM {} WHERE id IN ({list}) AND (author_kind IN ('model', 'agent') OR model_id IS NOT NULL) \
             UNION SELECT i.decision_id FROM {} i JOIN {} a ON a.item_id = i.id \
             WHERE i.decision_id IN ({list}) AND a.author_kind IN ('model', 'agent') \
             UNION SELECT r.decision_id FROM {} r JOIN {} i ON i.review_item_id = r.id \
             JOIN {} a ON a.item_id = i.id \
             WHERE r.decision_id IN ({list}) AND a.author_kind IN ('model', 'agent')",
            store.qualified("decision"),
            store.qualified("campaign_item"),
            store.qualified("campaign_answer"),
            store.qualified("review_item"),
            store.qualified("campaign_item"),
            store.qualified("campaign_answer"),
        );
        for r in store.query(&sql, &[])? {
            out.push(r.int(0)?);
        }
        // record 45: an axes item closes into a decision per axis and links
        // one of them; the others name their campaign and their stack, and
        // the item of that campaign on that stack says who answered it
        let sql = format!(
            "SELECT id, campaign_id, ref FROM {} WHERE id IN ({list}) AND campaign_id IS NOT NULL AND scope = 'stack'",
            store.qualified("decision"),
        );
        let mut by_item: BTreeMap<(i64, i64), Vec<i64>> = BTreeMap::new();
        for r in store.query(&sql, &[])? {
            if let Ok(stack) = r.text(2)?.parse::<i64>() {
                by_item
                    .entry((r.int(1)?, stack))
                    .or_default()
                    .push(r.int(0)?);
            }
        }
        let campaigns: BTreeSet<i64> = by_item.keys().map(|(c, _)| *c).collect();
        if !campaigns.is_empty() {
            let sql = format!(
                "SELECT DISTINCT i.campaign_id, i.stack_id FROM {} i JOIN {} a ON a.item_id = i.id \
                 WHERE i.campaign_id IN ({}) AND i.stack_id IS NOT NULL AND a.author_kind IN ('model', 'agent')",
                store.qualified("campaign_item"),
                store.qualified("campaign_answer"),
                campaigns
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            for r in store.query(&sql, &[])? {
                if let Some(ids) = by_item.get(&(r.int(0)?, r.int(1)?)) {
                    out.extend(ids);
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// Which staged decisions a commit by filter takes (record 42 S6, v0's
/// commit by minimum confidence; record 45 E3, v0's "Commit all N
/// matching" of a change matrix).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CommitFilter {
    /// Only decisions whose confidence is at least this: the agreement of
    /// the campaign item that closed into it, else the `confidence` its
    /// review item's evidence names. A decision with no confidence is left.
    pub min_confidence: Option<f64>,
    /// Only decisions a campaign's close staged.
    pub campaign: Option<i64>,
    /// Only decisions a registered model authored, named by its id, its
    /// digest or `name@version`.
    pub model: Option<String>,
    /// Only decisions on this axis; `from` and `to` are values of it.
    pub axis: Option<String>,
    /// Only where the axis holds this value now, on each stack the decision
    /// reaches: the decision in force there, else the classifier's value. A
    /// multi-valued axis is its values joined by commas; empty for none.
    pub from: Option<String>,
    /// Only decisions that set this value; empty for "no value here".
    pub to: Option<String>,
    /// Only on these stacks.
    pub stacks: Option<Vec<i64>>,
    /// Only decisions on the review items this pipeline run made, as its
    /// proposals card commits them (review round, 2026-12-10): items whose
    /// group key starts `run:<id>|`, one a later run carried included.
    pub run: Option<i64>,
    /// Only on the stacks this dataset holds, held against every stack a
    /// decision reaches as `stacks` is; a stack of a sealed sample it
    /// reaches is left out, not refused, since the dataset names none.
    pub dataset: Option<crate::place::DatasetSources>,
    /// Each name a value of the axis goes by, its label or the form the
    /// classifier stores, to its identity, from the served pack: `from`,
    /// `to`, what a decision says and what a stack holds are compared as
    /// identities, so `T2*w` and `T2starw` are one value. Empty compares
    /// them as written.
    pub names: BTreeMap<String, String>,
}

impl CommitFilter {
    /// A value as a set of identities.
    fn set_of(&self, v: Option<&str>) -> Vec<String> {
        let mut out: Vec<String> = value_set(v)
            .into_iter()
            .map(|x| self.names.get(&x).cloned().unwrap_or(x))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn names_nothing(&self) -> bool {
        self.min_confidence.is_none()
            && self.campaign.is_none()
            && self.model.is_none()
            && self.axis.is_none()
            && self.from.is_none()
            && self.to.is_none()
            && self.stacks.is_none()
            && self.run.is_none()
            && self.dataset.is_none()
    }
}

/// What a commit by filter did, and what it left staged.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommittedPart {
    pub decisions: Vec<i64>,
    pub items: i64,
    /// Staged decisions the filter left as they were.
    pub left: i64,
    /// Group decisions only part of whose stacks the filter names: the part
    /// was written as decisions of those stacks by the same author and put
    /// in force, and the group's decision stays staged for the rest.
    pub split: Vec<i64>,
    /// Record 48, D1 of the move: the stacks of a sample sealed now the
    /// filter reached and left out; nothing is put in force on them.
    pub left_out_sealed: i64,
    /// Record 51 R3: the staged decisions the filter named and left staged,
    /// because an open campaign asks the axis on a stack they reach.
    pub left_held: i64,
}

/// A value as a set of values: a multi-valued axis is stored joined by
/// commas, and none is the empty set.
pub fn value_set(v: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = v
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// One staged decision as a commit by filter reads it.
struct Staged {
    id: i64,
    epoch: Option<i64>,
    scope: String,
    reference: String,
    axis: String,
    value: Option<String>,
    model_id: Option<i64>,
    campaign_id: Option<i64>,
    actor: String,
    author_kind: String,
    author_version: Option<String>,
    actor_detail: Option<String>,
    why: Option<String>,
}

/// The stacks each decision reaches: its own, its group's members, its
/// series' or its subject's; none for a decision about a machine.
fn reached(store: &mut Store, staged: &[&Staged]) -> Result<BTreeMap<i64, Vec<i64>>, StoreError> {
    let keys: Vec<(i64, &str, &str)> = staged
        .iter()
        .map(|s| (s.id, s.scope.as_str(), s.reference.as_str()))
        .collect();
    reached_keys(store, &keys)
}

/// [`reached`], by (decision id, scope, ref).
pub(crate) fn reached_keys(
    store: &mut Store,
    staged: &[(i64, &str, &str)],
) -> Result<BTreeMap<i64, Vec<i64>>, StoreError> {
    let mut out: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let groups: Vec<i64> = staged
        .iter()
        .filter(|s| s.1 == "group")
        .filter_map(|s| s.2.parse().ok())
        .collect();
    let mut members: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    for chunk in groups.chunks(500) {
        let sql = format!(
            "SELECT item_id, stack_id FROM {} WHERE item_id IN ({}) ORDER BY stack_id",
            store.qualified("review_member"),
            id_list(chunk)
        );
        for r in store.query(&sql, &[])? {
            members.entry(r.int(0)?).or_default().push(r.int(1)?);
        }
    }
    let wide = staged.iter().any(|s| s.1 == "series" || s.1 == "subject");
    let mut by_series: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut by_subject: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    if wide {
        let sql = format!(
            "SELECT k.id, k.series_id, r.subject_id FROM {} k JOIN {} r ON r.id = k.series_id",
            store.qualified("stack"),
            store.qualified("series")
        );
        for r in store.query(&sql, &[])? {
            by_series.entry(r.int(1)?).or_default().push(r.int(0)?);
            by_subject.entry(r.int(2)?).or_default().push(r.int(0)?);
        }
    }
    for &(decision, scope, reference) in staged {
        let id: Option<i64> = reference.parse().ok();
        let stacks = match scope {
            "stack" => id.into_iter().collect(),
            "group" => id
                .and_then(|i| members.get(&i).cloned())
                .unwrap_or_default(),
            "series" => id
                .and_then(|i| by_series.get(&i).cloned())
                .unwrap_or_default(),
            "subject" => id
                .and_then(|i| by_subject.get(&i).cloned())
                .unwrap_or_default(),
            _ => Vec::new(),
        };
        out.insert(decision, stacks);
    }
    Ok(out)
}

/// Record 48, D1 of the move: of these stacks, the ones no decision may be
/// written on now, being of a sample sealed now.
fn sealed_writes(store: &mut Store, stacks: &[i64]) -> Result<BTreeSet<i64>, Error> {
    crate::labels::sealed_for_writes(store, stacks).map_err(|e| match e {
        crate::labels::Error::Store(s) => Error::Store(s),
        other => refused(other.to_string()),
    })
}

/// The refusal of a decision that would reach a sealed stack.
fn sealed_refusal(what: &str, sealed: &BTreeSet<i64>) -> Error {
    refused(format!(
        "{what} reaches {} stack(s) of a sample sealed for certification ({}); no decision is written on a sealed stack until a certificate unseals it (record 48)",
        sealed.len(),
        sealed
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// What an axis holds now on each of `stacks`: the decision in force,
/// resolved as the classifier resolves them, else the classifier's value,
/// each as its set of values (none for nothing).
pub fn holds_now(
    store: &mut Store,
    axis: &str,
    stacks: &[i64],
) -> Result<BTreeMap<i64, Vec<String>>, Error> {
    let mut out: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    let decided = crate::labels::decision_labels(
        store,
        &crate::labels::DecisionQuery {
            axis,
            stacks: Some(stacks),
            ..Default::default()
        },
    )
    .map_err(|e| match e {
        crate::labels::Error::Store(s) => Error::Store(s),
        other => refused(other.to_string()),
    })?;
    // a decision that is not a person's may have given way, at the stack's
    // last sort, to a person's on the other of two axes that say one thing
    // at two grains ([`crate::coarse`]): the axis then holds what the sort
    // wrote, the value folded from the person's answer or nothing
    let mut lower: Vec<i64> = Vec::new();
    for l in decided {
        if let Some(stack) = l.stack_id {
            out.insert(stack, value_set(l.value.as_deref()));
            if l.author_kind != "person" {
                lower.push(stack);
            }
        }
    }
    let aside = crate::coarse::set_aside(store, &lower)?;
    for chunk in lower.chunks(500) {
        let sql = format!(
            "SELECT stack_id, value FROM {} WHERE axis = {} AND tier = '{}' AND stack_id IN ({})",
            store.qualified("classification_axis"),
            store.dialect().param(1, Type::Text),
            crate::coarse::FOLDED,
            id_list(chunk)
        );
        let mut folded: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        for r in store.query(&sql, &[Param::from(axis)])? {
            folded
                .entry(r.int(0)?)
                .or_default()
                .extend(value_set(r.opt_text(1)?));
        }
        for s in chunk {
            if let Some(v) = folded.remove(s) {
                out.insert(*s, v);
            } else if aside.get(s).is_some_and(|a| a.contains(axis)) {
                out.insert(*s, Vec::new());
            }
        }
    }
    let rest: Vec<i64> = stacks
        .iter()
        .copied()
        .filter(|s| !out.contains_key(s))
        .collect();
    let d = store.dialect();
    for chunk in rest.chunks(500) {
        let sql = format!(
            "SELECT stack_id, value FROM {} WHERE axis = {} AND stack_id IN ({})",
            store.qualified("classification_axis"),
            d.param(1, Type::Text),
            id_list(chunk)
        );
        let mut rows: BTreeMap<i64, Vec<String>> = BTreeMap::new();
        for r in store.query(&sql, &[Param::from(axis)])? {
            let e = rows.entry(r.int(0)?).or_default();
            e.extend(value_set(r.opt_text(1)?));
        }
        for s in chunk {
            let mut v = rows.remove(s).unwrap_or_default();
            v.sort();
            v.dedup();
            out.insert(*s, v);
        }
    }
    Ok(out)
}

/// One stack's part of a staged group decision, written as a staged
/// decision of that stack by the group's author, with its model, campaign
/// and actor, so the commit that follows puts it in force (record 45 E3).
/// The rules of the spine hold (C15): a decision in force there by a higher
/// rank leaves the stack with the group, and the earlier one on the same key
/// gives way, withdrawn and never deleted. The group's item and its own
/// decision stay as they are, staged for the rest.
fn split_off(
    store: &mut Store,
    s: &Staged,
    stack: i64,
    why: &str,
    epoch: i64,
    now: &str,
) -> Result<Option<i64>, Error> {
    let d = store.dialect();
    let key = [
        Param::from("stack"),
        Param::from(stack.to_string()),
        Param::from(s.axis.as_str()),
    ];
    let standing = format!(
        "SELECT author_kind FROM {} WHERE scope = {} AND ref = {} AND axis = {} \
         AND withdrawn_at IS NULL AND (staged_at IS NULL OR committed_at IS NOT NULL) \
         ORDER BY id DESC LIMIT 1",
        store.qualified("decision"),
        d.param(1, Type::Text),
        d.param(2, Type::Text),
        d.param(3, Type::Text),
    );
    if let Some(r) = store.query_opt(&standing, &key)?
        && rank(r.opt_text(0)?.unwrap_or("person")) > rank(&s.author_kind)
    {
        return Ok(None);
    }
    let withdraw = format!(
        "UPDATE {} SET withdrawn_at = {} WHERE scope = {} AND ref = {} AND axis = {} AND withdrawn_at IS NULL",
        store.qualified("decision"),
        d.param(1, Type::Timestamp),
        d.param(2, Type::Text),
        d.param(3, Type::Text),
        d.param(4, Type::Text),
    );
    store.execute(
        &withdraw,
        &[
            Param::from(now),
            key[0].clone(),
            key[1].clone(),
            key[2].clone(),
        ],
    )?;
    let id = store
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
                    "author_version",
                    "actor_detail",
                    "why",
                    "decided_at",
                    "staged_at",
                    "epoch_staged",
                    "model_id",
                    "campaign_id",
                ],
            )
            .returning(&["id"]),
            &[vec![
                Param::from("stack"),
                Param::from(stack.to_string()),
                Param::from(s.axis.as_str()),
                s.value.as_deref().map_or(Param::Null, Param::from),
                Param::from(s.actor.as_str()),
                Param::from(s.author_kind.as_str()),
                s.author_version.as_deref().map_or(Param::Null, Param::from),
                s.actor_detail.as_deref().map_or(Param::Null, Param::from),
                Param::from(why),
                Param::from(now),
                Param::from(now),
                Param::Int(epoch),
                s.model_id.map_or(Param::Null, Param::Int),
                s.campaign_id.map_or(Param::Null, Param::Int),
            ]],
        )?
        .first()
        .ok_or_else(|| StoreError::Message("the decision was not written back".into()))?
        .int(0)?;
    Ok(Some(id))
}

/// Commit the part of the staged decisions a filter names, in one
/// transaction, with the drift check [`commit`] makes: the rest stay
/// staged. A filter that names nothing is refused, so that a commit of
/// everything is always said as such. The committer is of a kind, as in
/// [`commit_as`]: an agent or a model is refused when the part holds a
/// model's answer (record 42 R6), and then nothing is committed.
///
/// Record 45 E3: `model`, `axis`, `from`, `to` and `stacks`. `from` and
/// `stacks` are held against every stack a decision reaches. A decision all
/// of whose stacks pass is committed whole; a group's decision only some of
/// whose members pass is split, its passing members each written as a
/// decision of that stack by the group's author through [`apply_within`]
/// and put in force, the group's own decision left staged for the rest; a
/// series' or a subject's that reaches past the filter is left.
pub fn commit_where(
    registry: &mut Registry,
    filter: &CommitFilter,
    anyway: bool,
    who: &str,
    kind: &str,
) -> Result<CommittedPart, Error> {
    if filter.names_nothing() {
        return Err(refused(
            "a commit by filter names a minimum confidence, a campaign, a model, an axis, from, to, stacks, a run or a dataset; commit --all commits everything",
        ));
    }
    if (filter.from.is_some() || filter.to.is_some()) && filter.axis.is_none() {
        return Err(refused(
            "from and to are values of an axis; name the axis beside them",
        ));
    }
    if filter.stacks.as_ref().is_some_and(Vec::is_empty) {
        return Err(refused("stacks names no stack"));
    }
    let model_id = match &filter.model {
        Some(r) => Some(
            crate::model::resolve(registry.store(), r)?
                .ok_or_else(|| refused(format!("no registered model answers to {r}")))?
                .id,
        ),
        None => None,
    };
    let epoch = registry.meta().epoch;
    let store = registry.store();
    let staged: Vec<Staged> = store
        .query(
            &format!(
                "SELECT id, epoch_staged, scope, ref, axis, value, model_id, campaign_id, actor, author_kind, why, \
                 author_version, {} FROM {} WHERE staged_at IS NOT NULL AND committed_at IS NULL \
                 AND withdrawn_at IS NULL ORDER BY id",
                store
                    .dialect()
                    .text_of(table("decision").column("actor_detail").expect("actor_detail")),
                store.qualified("decision")
            ),
            &[],
        )?
        .iter()
        .map(|r| {
            Ok(Staged {
                id: r.int(0)?,
                epoch: r.opt_int(1)?,
                scope: r.text(2)?.to_string(),
                reference: r.text(3)?.to_string(),
                axis: r.text(4)?.to_string(),
                value: r.opt_text(5)?.map(str::to_string),
                model_id: r.opt_int(6)?,
                campaign_id: r.opt_int(7)?,
                actor: r.text(8)?.to_string(),
                author_kind: r.text(9)?.to_string(),
                why: r.opt_text(10)?.map(str::to_string),
                author_version: r.opt_text(11)?.map(str::to_string),
                actor_detail: r.opt_text(12)?.map(str::to_string),
            })
        })
        .collect::<Result<_, StoreError>>()?;
    // what each staged decision's confidence and campaign are, read for
    // all of them at once: the confidence its first review item names,
    // and the agreement and campaign of the last campaign item closed into
    // it, which wins; a decision a campaign's close wrote names its
    // campaign itself too (an axes item closes into several)
    let t = table("review_item");
    let d = store.dialect();
    let mut confidence: BTreeMap<i64, f64> = BTreeMap::new();
    let mut campaign_of: BTreeMap<i64, i64> = staged
        .iter()
        .filter_map(|s| s.campaign_id.map(|c| (s.id, c)))
        .collect();
    let all: Vec<i64> = staged.iter().map(|s| s.id).collect();
    for chunk in all.chunks(500) {
        let sql = format!(
            "SELECT decision_id, {} FROM {} WHERE decision_id IN ({}) ORDER BY id DESC",
            d.text_of(t.column("evidence").expect("evidence")),
            store.qualified("review_item"),
            id_list(chunk)
        );
        // the lowest id is read last, so it is the one kept
        for r in store.query(&sql, &[])? {
            let evidence: serde_json::Value = r
                .opt_text(1)?
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or(serde_json::Value::Null);
            match evidence["confidence"].as_f64() {
                Some(c) => confidence.insert(r.int(0)?, c),
                None => confidence.remove(&r.int(0)?),
            };
        }
        let sql = format!(
            "SELECT decision_id, campaign_id, agreement FROM {} WHERE decision_id IN ({}) ORDER BY id",
            store.qualified("campaign_item"),
            id_list(chunk)
        );
        // the highest id is read last, so it is the one kept
        let mut agreement: BTreeMap<i64, Option<f64>> = BTreeMap::new();
        for r in store.query(&sql, &[])? {
            let id = r.int(0)?;
            campaign_of.insert(id, r.int(1)?);
            agreement.insert(id, r.opt_double(2)?);
        }
        for (id, a) in agreement {
            if let Some(a) = a {
                confidence.insert(id, a);
            }
        }
    }
    let to = filter.to.as_deref().map(|v| filter.set_of(Some(v)));
    let from = filter.from.as_deref().map(|v| filter.set_of(Some(v)));
    let wanted: Option<BTreeSet<i64>> = filter.stacks.as_ref().map(|s| s.iter().copied().collect());
    // the decisions of the run's items, read in the query by their key
    let of_run: Option<BTreeSet<i64>> = match filter.run {
        Some(run) => {
            let sql = format!(
                "SELECT decision_id FROM {} WHERE decision_id IS NOT NULL AND group_key LIKE 'run:{run}|%'",
                store.qualified("review_item"),
            );
            let mut out = BTreeSet::new();
            for r in store.query(&sql, &[])? {
                out.insert(r.int(0)?);
            }
            Some(out)
        }
        None => None,
    };
    // the decisions the filter names as decisions, before their stacks
    let named: Vec<&Staged> = staged
        .iter()
        .filter(|s| {
            of_run.as_ref().is_none_or(|r| r.contains(&s.id))
                && filter
                    .min_confidence
                    .is_none_or(|min| confidence.get(&s.id).is_some_and(|c| *c >= min))
                && filter
                    .campaign
                    .is_none_or(|want| campaign_of.get(&s.id) == Some(&want))
                && model_id.is_none_or(|m| s.model_id == Some(m))
                && filter.axis.as_deref().is_none_or(|a| s.axis == a)
                && to
                    .as_ref()
                    .is_none_or(|t| filter.set_of(s.value.as_deref()) == *t)
        })
        .collect();
    // record 48, D1 of the move: a stack of a sample sealed now takes no
    // decision; one the filter names is refused, one it reaches is left out
    if let Some(w) = &wanted {
        let named_sealed = sealed_writes(store, &w.iter().copied().collect::<Vec<_>>())?;
        if !named_sealed.is_empty() {
            return Err(sealed_refusal("the filter's stacks", &named_sealed));
        }
    }
    let all_reach = reached(store, &named)?;
    let reached_stacks: Vec<i64> = all_reach
        .values()
        .flatten()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let sealed = sealed_writes(store, &reached_stacks)?;
    // of the stacks the decisions reach, the ones the dataset holds
    let in_dataset: Option<BTreeSet<i64>> = match &filter.dataset {
        Some(d) => {
            let mut out = BTreeSet::new();
            for chunk in reached_stacks.chunks(500) {
                let sql = format!(
                    "SELECT s.id FROM {} s WHERE s.id IN ({}) AND {}",
                    store.qualified("stack"),
                    id_list(chunk),
                    d.holds_sql(store, "s.id"),
                );
                for r in store.query(&sql, &[])? {
                    out.insert(r.int(0)?);
                }
            }
            Some(out)
        }
        None => None,
    };
    let per_stack =
        from.is_some() || wanted.is_some() || in_dataset.is_some() || !sealed.is_empty();
    let reach = if per_stack {
        all_reach
    } else {
        BTreeMap::new()
    };
    let now_holds = match (&from, filter.axis.as_deref()) {
        (Some(_), Some(axis)) => {
            let every: Vec<i64> = reach
                .values()
                .flatten()
                .copied()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            holds_now(store, axis, &every)?
        }
        _ => BTreeMap::new(),
    };
    let passes = |stack: &i64| -> bool {
        !sealed.contains(stack)
            && wanted.as_ref().is_none_or(|w| w.contains(stack))
            && in_dataset.as_ref().is_none_or(|d| d.contains(stack))
            && from.as_ref().is_none_or(|f| {
                now_holds
                    .get(stack)
                    .is_some_and(|v| filter.set_of(Some(&v.join(","))) == *f)
            })
    };
    let mut whole: Vec<&Staged> = Vec::new();
    let mut parts: Vec<(&Staged, Vec<i64>)> = Vec::new();
    for s in &named {
        if !per_stack {
            whole.push(s);
            continue;
        }
        let stacks = reach.get(&s.id).cloned().unwrap_or_default();
        let taking: Vec<i64> = stacks.iter().filter(|x| passes(x)).copied().collect();
        if !stacks.is_empty() && taking.len() == stacks.len() {
            whole.push(s);
        } else if !taking.is_empty() && s.scope == "group" {
            parts.push((s, taking));
        }
    }
    // record 51 R3: of what the filter would take, what an open campaign
    // asks is left staged until it closes
    let taken: Vec<i64> = whole
        .iter()
        .map(|s| s.id)
        .chain(parts.iter().map(|(s, _)| s.id))
        .collect();
    let held = held_decisions(store, &taken)?;
    whole.retain(|s| !held.contains_key(&s.id));
    parts.retain(|(s, _)| !held.contains_key(&s.id));
    let mut out = CommittedPart {
        left_out_sealed: sealed.len() as i64,
        left_held: held.len() as i64,
        ..CommittedPart::default()
    };
    let touched: Vec<i64> = whole
        .iter()
        .map(|s| s.id)
        .chain(parts.iter().map(|(s, _)| s.id))
        .collect();
    only_a_person_commits(store, &touched, kind)?;
    let drifted: Vec<i64> = whole
        .iter()
        .copied()
        .chain(parts.iter().map(|(s, _)| *s))
        .filter(|s| s.epoch.is_some_and(|e| e != epoch))
        .map(|s| s.id)
        .collect();
    if !drifted.is_empty() && !anyway {
        return Err(refused(format!(
            "the registry moved on since decision(s) {} were staged (epoch {} now); look again, or commit --anyway",
            drifted
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            epoch
        )));
    }
    if touched.is_empty() {
        out.left = staged.len() as i64;
        return Ok(out);
    }
    let now = now_iso();
    registry.store().begin()?;
    let written = (|| -> Result<(Vec<i64>, Vec<i64>, i64), Error> {
        let mut ids: Vec<i64> = whole.iter().map(|s| s.id).collect();
        let mut split = Vec::new();
        for (s, stacks) in &parts {
            let why = format!(
                "part of staged decision {} (group), committed by a filter{}",
                s.id,
                s.why
                    .as_deref()
                    .map(|w| format!("; {w}"))
                    .unwrap_or_default()
            );
            let mut took = false;
            for stack in stacks {
                if let Some(id) = split_off(registry.store(), s, *stack, &why, epoch, &now)? {
                    ids.push(id);
                    took = true;
                }
            }
            if took {
                split.push(s.id);
            }
        }
        let items = put_in_force(registry.store(), &ids, who, &now)?;
        Ok((ids, split, items))
    })();
    let (ids, split, items) = match written {
        Ok(w) => w,
        Err(e) => {
            registry.store().rollback().ok();
            registry.refresh_meta().ok();
            return Err(e);
        }
    };
    registry.store().commit()?;
    out.items = items;
    out.left = staged.len() as i64 - whole.len() as i64;
    out.decisions = ids;
    out.split = split;
    audit::record(
        registry,
        &Entry {
            principal: who,
            action: Action::Decision,
            scope: serde_json::json!({
                "committed": out.decisions, "items": out.items, "left": out.left, "split": out.split,
                "left_out_sealed": out.left_out_sealed, "left_held": out.left_held,
            }),
            policy: None,
            job_id: None,
            details: Some(serde_json::json!({
                "anyway": anyway, "min_confidence": filter.min_confidence, "campaign": filter.campaign,
                "model": model_id, "axis": filter.axis, "from": filter.from, "to": filter.to,
                "stacks": filter.stacks.as_ref().map(Vec::len), "run": filter.run,
                "dataset": filter.dataset.as_ref().map(|d| d.name.as_str()),
            })),
        },
    )?;
    Ok(out)
}

/// Withdraw a decision, staged or committed: it stops being in force, the
/// items it closed open again, and nothing is deleted.
pub fn withdraw(registry: &mut Registry, decision: i64, who: &str) -> Result<i64, Error> {
    withdraw_as(registry, decision, who, "person")
}

/// [`withdraw`], by a withdrawer of a kind. A person withdraws any
/// decision; an agent or a model only one its own principal staged as that
/// kind and nobody put in force, since a decision in force is a person's
/// to take back (record 42 R6).
pub fn withdraw_as(
    registry: &mut Registry,
    decision: i64,
    who: &str,
    kind: &str,
) -> Result<i64, Error> {
    let store = registry.store();
    let d = store.dialect();
    let sql = format!(
        "SELECT withdrawn_at IS NOT NULL, author_kind, actor, \
         CASE WHEN staged_at IS NOT NULL AND committed_at IS NULL THEN 1 ELSE 0 END \
         FROM {} WHERE id = {}",
        store.qualified("decision"),
        d.param(1, Type::Int)
    );
    let Some(row) = store.query_opt(&sql, &[Param::Int(decision)])? else {
        return Err(refused(format!("no decision {decision}")));
    };
    // record 55 H3: a check's decision is withdrawn as a check is, its
    // status cleared and nothing asked again
    if let Some(found) = check_decision(store, decision)? {
        return withdraw_check(registry, decision, found, who, kind);
    }
    if kind != "person" {
        let own = row.opt_text(1)? == Some(kind) && row.opt_text(2)? == Some(who);
        if !own || row.int(3)? != 1 {
            return Err(Error::Forbidden(format!(
                "decision {decision} is withdrawn by a person; {} withdraws only a decision it staged itself and nobody put in force",
                if kind == "agent" {
                    "an agent"
                } else {
                    "a model"
                }
            )));
        }
    }
    if row.int(0)? != 0 {
        return Err(refused(format!("decision {decision} is already withdrawn")));
    }
    let now = now_iso();
    store.begin()?;
    let written = (|| -> Result<i64, StoreError> {
        store.update_by_id(
            table("decision"),
            &[("withdrawn_at", Param::from(now.as_str()))],
            "id",
            decision,
        )?;
        let sql = format!(
            "UPDATE {} SET status = 'open', decided_at = NULL, decision = NULL, decision_id = NULL \
             WHERE status IN ('accepted', 'staged') AND decision_id = {}",
            store.qualified("review_item"),
            d.param(1, Type::Int)
        );
        let reopened = store.execute(&sql, &[Param::Int(decision)])?;
        // Members decided by it are undecided again.
        let sql = format!(
            "UPDATE {} SET decided_at = NULL WHERE item_id IN (SELECT id FROM {} WHERE status = 'open' AND scope = 'group')",
            store.qualified("review_member"),
            store.qualified("review_item")
        );
        store.execute(&sql, &[])?;
        Ok(reopened as i64)
    })();
    let reopened = match written {
        Ok(n) => n,
        Err(e) => {
            store.rollback().ok();
            return Err(e.into());
        }
    };
    store.commit()?;
    audit::record(
        registry,
        &Entry {
            principal: who,
            action: Action::Decision,
            scope: serde_json::json!({ "withdrawn": decision, "reopened": reopened }),
            policy: None,
            job_id: None,
            details: None,
        },
    )?;
    Ok(reopened)
}

/// The result a check's decision is about, where it is one: its scope is
/// `derivative` or `derivative_part` and its axis `check`.
fn check_decision(store: &mut Store, decision: i64) -> Result<Option<i64>, Error> {
    let d = store.dialect();
    let sql = format!(
        "SELECT scope, ref, axis FROM {} WHERE id = {}",
        store.qualified("decision"),
        d.param(1, Type::Int)
    );
    let Some(r) = store.query_opt(&sql, &[Param::Int(decision)])? else {
        return Ok(None);
    };
    if !CHECK_SCOPES.contains(&r.text(0)?) || r.text(2)? != CHECK_AXIS {
        return Ok(None);
    }
    Ok(r.text(1)?.split(':').next().and_then(|id| id.parse().ok()))
}

/// Withdraw one decision of a check (record 55 H3): a person's act, refused
/// while an open check holds the result. It stops being in force, the
/// status it wrote on the result or the part is cleared, and the review
/// item it closed stays closed, so nothing is asked that no one can answer.
fn withdraw_check(
    registry: &mut Registry,
    decision: i64,
    derivative: i64,
    who: &str,
    kind: &str,
) -> Result<i64, Error> {
    if kind != "person" {
        return Err(Error::Forbidden(format!(
            "decision {decision} is a check, a person's decision, and is withdrawn by a person"
        )));
    }
    let store = registry.store();
    if let Some((c, name)) = crate::check::held_by_open(store, derivative).map_err(|e| match e {
        crate::campaign::Error::Store(s) => Error::Store(s),
        other => refused(other.to_string()),
    })? {
        return Err(refused(format!(
            "result {derivative} is held by the open check {name} (campaign {c}); the campaign decides it"
        )));
    }
    let d = store.dialect();
    let withdrawn = store.query_opt(
        &format!(
            "SELECT withdrawn_at IS NOT NULL FROM {} WHERE id = {}",
            store.qualified("decision"),
            d.param(1, Type::Int)
        ),
        &[Param::Int(decision)],
    )?;
    if withdrawn.map(|r| r.int(0)).transpose()? == Some(1) {
        return Err(refused(format!("decision {decision} is already withdrawn")));
    }
    let now = now_iso();
    store.begin()?;
    let written = (|| -> Result<(), Error> {
        // the hold read again under the lock (the review of E2, item 8)
        let held = crate::check::held_locked(store, &[derivative]).map_err(|e| match e {
            crate::campaign::Error::Store(s) => Error::Store(s),
            other => refused(other.to_string()),
        })?;
        if !held.is_empty() {
            return Err(refused(format!(
                "result {derivative} is held by an open check; the campaign decides it"
            )));
        }
        store.update_by_id(
            table("decision"),
            &[("withdrawn_at", Param::from(now.as_str()))],
            "id",
            decision,
        )?;
        store.execute(
            &format!(
                "UPDATE {} SET check_status = NULL, check_reasons = NULL, check_decision_id = NULL, checked_at = NULL \
                 WHERE check_decision_id = {}",
                store.qualified("derivative"),
                d.param(1, Type::Int)
            ),
            &[Param::Int(decision)],
        )?;
        store.execute(
            &format!(
                "UPDATE {} SET check_status = NULL, check_reason = NULL, check_decision_id = NULL \
                 WHERE check_decision_id = {}",
                store.qualified("derivative_part"),
                d.param(1, Type::Int)
            ),
            &[Param::Int(decision)],
        )?;
        Ok(())
    })();
    if let Err(e) = written {
        store.rollback().ok();
        return Err(e);
    }
    store.commit()?;
    audit::record(
        registry,
        &Entry {
            principal: who,
            action: Action::Decision,
            scope: serde_json::json!({ "withdrawn": decision, "reopened": 0, "derivative": derivative, "axis": CHECK_AXIS }),
            policy: None,
            job_id: None,
            details: None,
        },
    )?;
    Ok(0)
}

// ------------------------------------------------------------ identity items

/// Record 26 §4: the pseudonymiser holds the files of an identifier the
/// linkage store does not know, and asks once per dataset and shape of
/// identifier (digits as 9, letters as A), with the files held and when the
/// first was seen as the evidence; never a value. The item is keyed
/// `place:<id>|shape:<shape>` so a later run finds it, and a run that finds
/// nothing held under the shape closes it.
pub const UNMAPPED_KIND: &str = "identity.unmapped";

/// Record 26 §4: a subject the pseudonymiser made from an identifier no
/// map named, coded anyway under the key: one open item per subject, the
/// files written under it as evidence, so a person knows the subject is
/// provisional until a map names it. A merge of the subject closes it.
pub const PROVISIONAL_KIND: &str = "identity.provisional";

/// The status a run gives an item it answers itself: a later run asked
/// again and found nothing held under the shape, so there is nothing left
/// to decide. The review-item contract's word for that is superseded.
pub const RESOLVED: &str = "superseded";

/// What groups the open `identity.unmapped` item of a dataset and shape,
/// so a later run finds it by an exact text and not by matching JSON.
pub fn unmapped_key(place_id: i64, shape: &str) -> String {
    format!("place:{place_id}|shape:{shape}")
}

/// What groups the open `identity.provisional` item of a subject.
pub fn provisional_key(subject_id: i64) -> String {
    format!("subject:{subject_id}")
}

/// The open item of a kind under a group key, if there is one: its id and
/// its evidence as written.
pub(crate) fn open_item(
    store: &mut Store,
    kind: &str,
    key: &str,
) -> Result<Option<(i64, serde_json::Value)>, StoreError> {
    let d = store.dialect();
    let t = table("review_item");
    let sql = format!(
        "SELECT id, {} FROM {} WHERE kind = {} AND group_key = {} AND status = 'open' ORDER BY id DESC LIMIT 1",
        d.text_of(t.column("evidence").expect("evidence")),
        store.qualified("review_item"),
        d.param(1, Type::Text),
        d.param(2, Type::Text),
    );
    let Some(r) = store.query_opt(&sql, &[Param::from(kind), Param::from(key)])? else {
        return Ok(None);
    };
    let id = r.int(0)?;
    let evidence = r
        .opt_text(1)?
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    Ok(Some((id, evidence)))
}

/// Bring an open item up to date: its evidence, its members and the job
/// that last asked.
pub(crate) fn refresh_item(
    store: &mut Store,
    id: i64,
    evidence: &serde_json::Value,
    members: i64,
    job_id: Option<i64>,
) -> Result<(), StoreError> {
    store.update_by_id(
        table("review_item"),
        &[
            ("evidence", Param::from(evidence.to_string())),
            ("members", Param::Int(members)),
            ("job_id", job_id.map_or(Param::Null, Param::Int)),
        ],
        "id",
        id,
    )?;
    Ok(())
}

/// Open one item of a kind under a group key. Answers its id.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_new(
    store: &mut Store,
    kind: &str,
    scope: &str,
    key: &str,
    reference: &serde_json::Value,
    evidence: &serde_json::Value,
    members: i64,
    job_id: Option<i64>,
    now: &str,
) -> Result<i64, StoreError> {
    let rows = store.insert(
        &Insert::new(
            table("review_item"),
            &[
                "kind",
                "scope",
                "ref",
                "evidence",
                "status",
                "created_at",
                "job_id",
                "members",
                "group_key",
            ],
        )
        .returning(&["id"]),
        &[vec![
            Param::from(kind),
            Param::from(scope),
            Param::from(reference.to_string()),
            Param::from(evidence.to_string()),
            Param::from("open"),
            Param::from(now),
            job_id.map_or(Param::Null, Param::Int),
            Param::Int(members),
            Param::from(key),
        ]],
    )?;
    rows.first()
        .ok_or_else(|| StoreError::Message("the review item was not written back".into()))?
        .int(0)
}

/// The held files of one dataset and shape, as the pseudonymiser counts them.
#[derive(Debug, Clone)]
pub struct Unmapped<'a> {
    pub place_id: i64,
    pub place: &'a str,
    pub shape: &'a str,
    pub id_type: &'a str,
    pub files: i64,
    /// When the first file under the shape was held.
    pub first_seen: &'a str,
    pub batch_id: Option<i64>,
    pub job_id: Option<i64>,
}

/// Open, or bring up to date, the one `identity.unmapped` item of a dataset
/// and shape: an open one gets the new count, batch and job, else one is
/// opened at batch scope with `{place_id, place, shape, id_type}` as its
/// reference and `{files, first_seen, batch_id, shape, id_type}` as its
/// evidence. Answers the item's id.
pub fn raise_unmapped(store: &mut Store, u: &Unmapped<'_>, now: &str) -> Result<i64, StoreError> {
    let key = unmapped_key(u.place_id, u.shape);
    let reference = serde_json::json!({
        "place_id": u.place_id, "place": u.place, "shape": u.shape, "id_type": u.id_type,
    });
    let evidence = serde_json::json!({
        "files": u.files,
        "first_seen": u.first_seen,
        "batch_id": u.batch_id,
        "shape": u.shape,
        "id_type": u.id_type,
    });
    if let Some((id, _)) = open_item(store, UNMAPPED_KIND, &key)? {
        refresh_item(store, id, &evidence, u.files, u.job_id)?;
        return Ok(id);
    }
    open_new(
        store,
        UNMAPPED_KIND,
        "batch",
        &key,
        &reference,
        &evidence,
        u.files,
        u.job_id,
        now,
    )
}

/// Close the item of a dataset and shape, once a run holds nothing under
/// it: the run answered the question itself. Answers whether one was open.
pub fn close_unmapped(
    store: &mut Store,
    place_id: i64,
    shape: &str,
    now: &str,
) -> Result<bool, StoreError> {
    let key = unmapped_key(place_id, shape);
    let Some((id, _)) = open_item(store, UNMAPPED_KIND, &key)? else {
        return Ok(false);
    };
    store.update_by_id(
        table("review_item"),
        &[
            ("status", Param::from(RESOLVED)),
            ("decided_at", Param::from(now)),
        ],
        "id",
        id,
    )?;
    Ok(true)
}

/// The shapes a dataset has an open `identity.unmapped` item for.
pub fn open_unmapped_shapes(store: &mut Store, place_id: i64) -> Result<Vec<String>, StoreError> {
    let d = store.dialect();
    let t = table("review_item");
    let sql = format!(
        "SELECT {} FROM {} WHERE kind = {} AND status = 'open' AND group_key LIKE {}",
        d.text_of(t.column("ref").expect("ref")),
        store.qualified("review_item"),
        d.param(1, Type::Text),
        d.param(2, Type::Text),
    );
    let prefix = format!("place:{place_id}|shape:%");
    store
        .query(&sql, &[Param::from(UNMAPPED_KIND), Param::from(prefix)])?
        .iter()
        .filter_map(|r| {
            r.opt_text(0)
                .ok()
                .flatten()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
                .and_then(|v| v["shape"].as_str().map(str::to_string))
        })
        .map(Ok)
        .collect()
}

/// A subject coded from an identifier the map did not know.
#[derive(Debug, Clone)]
pub struct Provisional<'a> {
    pub subject_id: i64,
    pub code: &'a str,
    pub id_type: &'a str,
    pub shape: &'a str,
    pub place_id: i64,
    pub place: &'a str,
    /// The files written under the subject by this run, counted up on an
    /// item already open.
    pub files: i64,
    pub batch_id: Option<i64>,
    pub job_id: Option<i64>,
}

/// One `identity.provisional` item per subject: opened when the
/// pseudonymiser makes the subject, with `{subject_id, code}` as its
/// reference and `{files, id_type, shape, place_id, place, batch_id}` as
/// its evidence, the files counted up by a later run; never an identifier.
/// Answers the item's id.
pub fn raise_provisional(
    store: &mut Store,
    p: &Provisional<'_>,
    now: &str,
) -> Result<i64, StoreError> {
    let key = provisional_key(p.subject_id);
    let reference = serde_json::json!({ "subject_id": p.subject_id, "code": p.code });
    if let Some((id, mut evidence)) = open_item(store, PROVISIONAL_KIND, &key)? {
        let before = evidence["files"].as_i64().unwrap_or(0);
        evidence["files"] = serde_json::json!(before + p.files);
        evidence["batch_id"] = serde_json::json!(p.batch_id);
        refresh_item(store, id, &evidence, 1, p.job_id)?;
        return Ok(id);
    }
    let evidence = serde_json::json!({
        "files": p.files,
        "id_type": p.id_type,
        "shape": p.shape,
        "place_id": p.place_id,
        "place": p.place,
        "batch_id": p.batch_id,
    });
    open_new(
        store,
        PROVISIONAL_KIND,
        "subject",
        &key,
        &reference,
        &evidence,
        1,
        p.job_id,
        now,
    )
}

/// Close the open `identity.provisional` item of a subject, when the
/// subject was merged: the person is now known under the canonical code.
/// Returns how many closed (one, or none).
pub fn close_provisional(
    store: &mut Store,
    subject_id: i64,
    actor: &str,
    decision: &serde_json::Value,
) -> Result<u64, StoreError> {
    let d = store.dialect();
    let sql = format!(
        "UPDATE {} SET status = 'superseded', decided_at = {}, actor = {}, decision = {} \
         WHERE kind = {} AND status = 'open' AND group_key = {}",
        store.qualified("review_item"),
        d.param(1, Type::Timestamp),
        d.param(2, Type::Text),
        d.param(3, Type::Json),
        d.param(4, Type::Text),
        d.param(5, Type::Text)
    );
    store.execute(
        &sql,
        &[
            Param::from(now_iso()),
            Param::from(actor),
            Param::from(decision.to_string()),
            Param::from(PROVISIONAL_KIND),
            Param::from(provisional_key(subject_id)),
        ],
    )
}

/// Record 55 (Nima's duplicate policy, 2026-10-10): a file whose instance
/// UID the registry holds under another subject, study or series is neither
/// a copy of that instance nor a new one. The digest holds it, quarantined
/// under this reason, reads it again on every run, and asks once per source
/// and pair of subjects: `ref` is `{subject_id, code, holder_id,
/// holder_code}`, the subject the file names and the one the registry holds
/// the instance under, and `evidence` `{files, differs, first_seen,
/// batch_id, place_id, place}`, the files by what differs (`subject`,
/// `study`, `series`), never an identifier. A merge of the two subjects
/// answers it: the next read files the held files as copies, finds nothing
/// held under the pair and closes the item as `superseded`.
pub const SAME_INSTANCE_KIND: &str = "identity.same_instance";

/// What groups the open `identity.same_instance` item of a source and pair.
pub fn same_instance_key(source_id: i64, subject_id: i64, holder_id: i64) -> String {
    format!("source:{source_id}|subject:{subject_id}|holder:{holder_id}")
}

/// The files of one source held under one pair of subjects.
#[derive(Debug, Clone)]
pub struct SameInstance<'a> {
    pub source_id: i64,
    pub subject_id: i64,
    pub code: &'a str,
    pub holder_id: i64,
    pub holder_code: &'a str,
    pub files: i64,
    /// The files by what differs: `{subject: n, study: n, series: n}`.
    pub differs: &'a serde_json::Value,
    /// When the first of them was held.
    pub first_seen: &'a str,
    pub place_id: Option<i64>,
    pub place: Option<&'a str>,
    pub batch_id: Option<i64>,
    pub job_id: Option<i64>,
}

/// Open, or bring up to date, the one `identity.same_instance` item of a
/// source and pair of subjects. Answers the item's id.
pub fn raise_same_instance(
    store: &mut Store,
    s: &SameInstance<'_>,
    now: &str,
) -> Result<i64, StoreError> {
    let key = same_instance_key(s.source_id, s.subject_id, s.holder_id);
    let reference = serde_json::json!({
        "subject_id": s.subject_id, "code": s.code,
        "holder_id": s.holder_id, "holder_code": s.holder_code,
    });
    let evidence = serde_json::json!({
        "files": s.files,
        "differs": s.differs,
        "first_seen": s.first_seen,
        "batch_id": s.batch_id,
        "place_id": s.place_id,
        "place": s.place,
    });
    if let Some((id, _)) = open_item(store, SAME_INSTANCE_KIND, &key)? {
        refresh_item(store, id, &evidence, s.files, s.job_id)?;
        return Ok(id);
    }
    open_new(
        store,
        SAME_INSTANCE_KIND,
        "subject",
        &key,
        &reference,
        &evidence,
        s.files,
        s.job_id,
        now,
    )
}

/// The group keys of the open `identity.same_instance` items of a source.
pub fn open_same_instance_keys(
    store: &mut Store,
    source_id: i64,
) -> Result<Vec<String>, StoreError> {
    let d = store.dialect();
    let sql = format!(
        "SELECT group_key FROM {} WHERE kind = {} AND status = 'open' AND group_key LIKE {}",
        store.qualified("review_item"),
        d.param(1, Type::Text),
        d.param(2, Type::Text),
    );
    store
        .query(
            &sql,
            &[
                Param::from(SAME_INSTANCE_KIND),
                Param::from(format!("source:{source_id}|%")),
            ],
        )?
        .iter()
        .map(|r| r.text(0).map(str::to_string))
        .collect()
}

/// Close the open `identity.same_instance` item under a group key, once a
/// run of its source holds nothing under the pair: a merge, or files that
/// changed, answered it. Answers whether one was open.
pub fn close_same_instance(store: &mut Store, key: &str, now: &str) -> Result<bool, StoreError> {
    let Some((id, _)) = open_item(store, SAME_INSTANCE_KIND, key)? else {
        return Ok(false);
    };
    store.update_by_id(
        table("review_item"),
        &[
            ("status", Param::from(RESOLVED)),
            ("decided_at", Param::from(now)),
        ],
        "id",
        id,
    )?;
    Ok(true)
}

/// The reason a held file carries once a person let it go as another
/// location of its instance: the next read files it as a copy.
pub const SAME_INSTANCE_KEEP: &str = "identity.same_instance.keep";

/// The reason a held file carries once a person let it go out of the read:
/// it stays quarantined, and no run reads it again unless the file changes.
pub const SAME_INSTANCE_DROP: &str = "identity.same_instance.drop";

/// Why a let-go was refused.
#[derive(Debug)]
pub enum LetGoError {
    /// No such item.
    Missing(String),
    /// The item is not one a let-go answers.
    Refused(String),
    Store(StoreError),
}

impl From<StoreError> for LetGoError {
    fn from(e: StoreError) -> Self {
        LetGoError::Store(e)
    }
}

/// What a let-go did: the item it closed and the files it let go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LetGo {
    pub item: i64,
    pub files: i64,
    pub keep: bool,
}

/// The subject a merge left `id` as: the one its `merged_into` leads to.
fn canonical_subject(store: &mut Store, mut id: i64) -> Result<i64, StoreError> {
    let t = table("subject");
    let cols = [
        t.column("id").expect("subject.id"),
        t.column("merged_into").expect("subject.merged_into"),
    ];
    for _ in 0..8 {
        let rows = store.select_by_ids(t, &cols, "id", &[id])?;
        match rows.first().map(|r| r.opt_int(1)).transpose()?.flatten() {
            Some(into) => id = into,
            None => break,
        }
    }
    Ok(id)
}

/// Record 55, the duplicate policy's defaults (Nima, 2026-10-10, "agreed"):
/// the files of one subject held because the registry files their instance
/// UID under another study or series of that subject are let go by a person,
/// kept as another location of their instance or left out of the read. A
/// merge cannot answer that question, so this does: the held files' rows say
/// the choice ([`SAME_INSTANCE_KEEP`], [`SAME_INSTANCE_DROP`]), the next read
/// honours it, and the item closes as accepted with the choice in its
/// evidence. Refused for an item whose two subjects differ, which a merge of
/// the two answers. The caller holds no transaction and writes the audit row.
pub fn let_go(
    store: &mut Store,
    id: i64,
    keep: bool,
    who: &str,
    now: &str,
) -> Result<LetGo, LetGoError> {
    let d = store.dialect();
    let t = table("review_item");
    let sql = format!(
        "SELECT kind, status, group_key, {}, {} FROM {} WHERE id = {}",
        d.text_of(t.column("ref").expect("ref")),
        d.text_of(t.column("evidence").expect("evidence")),
        store.qualified("review_item"),
        d.param(1, Type::Int),
    );
    let Some(row) = store.query_opt(&sql, &[Param::Int(id)])? else {
        return Err(LetGoError::Missing(format!("no review item {id}")));
    };
    let kind = row.text(0)?.to_string();
    let status = row.text(1)?.to_string();
    let key = row.opt_text(2)?.unwrap_or_default().to_string();
    let reference: serde_json::Value = row
        .opt_text(3)?
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or(serde_json::Value::Null);
    let mut evidence: serde_json::Value = row
        .opt_text(4)?
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if kind != SAME_INSTANCE_KIND {
        return Err(LetGoError::Refused(format!(
            "review item {id} is a {kind}; only a question about a scan read under another study or series is let go"
        )));
    }
    if status != "open" {
        return Err(LetGoError::Refused(format!(
            "review item {id} is already {status}"
        )));
    }
    let field = |name: &str| {
        key.split('|')
            .find_map(|part| part.strip_prefix(name))
            .and_then(|v| v.parse::<i64>().ok())
    };
    let (Some(source_id), Some(subject), Some(holder)) =
        (field("source:"), field("subject:"), field("holder:"))
    else {
        return Err(LetGoError::Refused(format!(
            "review item {id} names no source and pair of subjects"
        )));
    };
    if canonical_subject(store, subject)? != canonical_subject(store, holder)? {
        let (a, b) = (
            reference["code"].as_str().unwrap_or("one subject"),
            reference["holder_code"].as_str().unwrap_or("another"),
        );
        return Err(LetGoError::Refused(format!(
            "review item {id} is a scan of subject {b} read under subject {a}; a merge of the two subjects answers it, not a let-go"
        )));
    }
    let reason = if keep {
        SAME_INSTANCE_KEEP
    } else {
        SAME_INSTANCE_DROP
    };
    let files = store.execute(
        &format!(
            "UPDATE {} SET reason = {} WHERE source_id = {} AND status = 'quarantined' \
             AND reason = {} AND detail LIKE {}",
            store.qualified("source_file"),
            d.param(1, Type::Text),
            d.param(2, Type::Int),
            d.param(3, Type::Text),
            d.param(4, Type::Text),
        ),
        &[
            Param::from(reason),
            Param::Int(source_id),
            Param::from(SAME_INSTANCE_KIND),
            Param::from(format!("subject:{subject}|holder:{holder}|%")),
        ],
    )? as i64;
    evidence["let_go"] = serde_json::json!({ "keep": keep, "files": files });
    let close = format!(
        "UPDATE {} SET status = 'accepted', accepted_by = {}, accepted_at = {}, decided_at = {}, evidence = {} WHERE id = {}",
        store.qualified("review_item"),
        d.param(1, Type::Text),
        d.param(2, Type::Timestamp),
        d.param(3, Type::Timestamp),
        d.param(4, Type::Json),
        d.param(5, Type::Int),
    );
    store.execute(
        &close,
        &[
            Param::from(who),
            Param::from(now),
            Param::from(now),
            Param::from(evidence.to_string()),
            Param::Int(id),
        ],
    )?;
    Ok(LetGo {
        item: id,
        files,
        keep,
    })
}

/// A study row that holds no series. The row is a fact in a file, so it
/// stays; what stops is the session made from it, and this says that the
/// row is there and empty. v0 kept an ingest-conflict table and v1 kept the
/// conflict itself, in silence: this is the silence ending.
pub const EMPTY_STUDY_KIND: &str = "identity.empty_study";

/// A subject that owns series and no study of its own, so it is on no
/// timeline: it gets no session, no `sub-` path and appears in no ask. It
/// happens where the files of one series name a patient their study does
/// not, which the digest counts as `series_multi_study` and nothing else
/// says.
pub const NO_STUDY_KIND: &str = "identity.no_study";

/// What groups the open `identity.empty_study` item of a study.
pub fn empty_study_key(study_id: i64) -> String {
    format!("study:{study_id}")
}

/// What groups the open `identity.no_study` item of a subject.
pub fn no_study_key(subject_id: i64) -> String {
    format!("subject:{subject_id}")
}

/// One open `identity.empty_study` item per study, brought up to date by a
/// later run. `ref` is `{study_id, subject_id, code}` and the evidence says
/// the day the study carries, so a person can tell an empty row from the
/// study it was meant to be.
pub fn raise_empty_study(
    store: &mut Store,
    study_id: i64,
    subject_id: i64,
    code: &str,
    day: Option<&str>,
    now: &str,
) -> Result<i64, StoreError> {
    let key = empty_study_key(study_id);
    let reference =
        serde_json::json!({ "study_id": study_id, "subject_id": subject_id, "code": code });
    let evidence = serde_json::json!({ "series": 0, "day": day, "session": false });
    if let Some((id, was)) = open_item(store, EMPTY_STUDY_KIND, &key)? {
        // a rebuild runs on a read too, and one that finds the item as it
        // was writes nothing (2026-10-14)
        if was != evidence {
            refresh_item(store, id, &evidence, 1, None)?;
        }
        return Ok(id);
    }
    open_new(
        store,
        EMPTY_STUDY_KIND,
        "study",
        &key,
        &reference,
        &evidence,
        1,
        None,
        now,
    )
}

/// One open `identity.no_study` item per subject, with the series and the
/// instances it owns counted up by a later run.
pub fn raise_no_study(
    store: &mut Store,
    subject_id: i64,
    code: &str,
    series: i64,
    instances: i64,
    now: &str,
) -> Result<i64, StoreError> {
    let key = no_study_key(subject_id);
    let reference = serde_json::json!({ "subject_id": subject_id, "code": code });
    let evidence = serde_json::json!({ "series": series, "instances": instances, "studies": 0 });
    if let Some((id, was)) = open_item(store, NO_STUDY_KIND, &key)? {
        if was != evidence {
            refresh_item(store, id, &evidence, 1, None)?;
        }
        return Ok(id);
    }
    open_new(
        store,
        NO_STUDY_KIND,
        "subject",
        &key,
        &reference,
        &evidence,
        1,
        None,
        now,
    )
}

/// Close every open item of a kind whose group key this run did not find
/// again: the row it spoke about has series now, or the subject has a study,
/// so there is nothing left to decide. `keep` is every key still true.
pub fn close_resolved(
    store: &mut Store,
    kind: &str,
    keep: &[String],
    actor: &str,
    decision: &serde_json::Value,
) -> Result<u64, StoreError> {
    let d = store.dialect();
    let mut params: Vec<Param> = vec![
        Param::from(now_iso()),
        Param::from(actor),
        Param::from(decision.to_string()),
        Param::from(kind),
    ];
    let mut held = String::new();
    if !keep.is_empty() {
        let holes: Vec<String> = keep
            .iter()
            .enumerate()
            .map(|(i, _)| d.param(params.len() + i + 1, Type::Text))
            .collect();
        held = format!(" AND group_key NOT IN ({})", holes.join(", "));
        params.extend(keep.iter().map(|k| Param::from(k.as_str())));
    }
    let sql = format!(
        "UPDATE {} SET status = '{RESOLVED}', decided_at = {}, actor = {}, decision = {} \
         WHERE kind = {} AND status = 'open'{held}",
        store.qualified("review_item"),
        d.param(1, Type::Timestamp),
        d.param(2, Type::Text),
        d.param(3, Type::Json),
        d.param(4, Type::Text),
    );
    store.execute(&sql, &params)
}

// ---------------------------------------------------------------- pick items

/// Record 42 S3: a session whose pick is not to be trusted without a look,
/// because its two best candidates are too close, the winner is rare in its
/// population, or nothing was eligible (v0's `needs_check`, study 1.4). One
/// open item per pick model, role and occasion; a later run brings it up to
/// date or closes it, and a person's pick answers it.
pub const PICK_BORDER_KIND: &str = "pick.border";

/// What groups the open `pick.border` item of one role on one occasion.
pub fn pick_border_key(model: &str, role: &str, subject_id: i64, day: &str) -> String {
    format!("pick:{model}|role:{role}|subject:{subject_id}|day:{day}")
}

/// One occasion a pick run thought worth a person's eye.
#[derive(Debug, Clone)]
pub struct PickBorder<'a> {
    pub model: &'a str,
    pub role: &'a str,
    pub subject_id: i64,
    pub day: &'a str,
    /// The run's reasons, by name (`too_close`, `rare`, `nothing_eligible`,
    /// and since record 51 v0's other six: `retake`, `unknown_dim`,
    /// `slice_count_outlier`, `pre_post_twin`, `epimix_fallback`,
    /// `dixon_vs_plain`).
    pub borders: &'a [&'a str],
    /// What the run wrote, when it wrote anything.
    pub pick_id: Option<i64>,
    pub score: Option<f64>,
    pub margin: Option<f64>,
    pub runner_up_score: Option<f64>,
    /// Every candidate's stacks and score, best first.
    pub considered: &'a serde_json::Value,
    /// Record 51: what each border found, by the border's name (the variant
    /// of a retake, a twin's or a plain candidate's stacks, a slice count
    /// and its bounds). An empty object where none has anything to add.
    pub notes: &'a serde_json::Value,
    pub job_id: Option<i64>,
    /// Record 51 R2: where the run looked, `{name, digest, definition}` of
    /// the session scheme, and the pack and its version, so that Keep on an
    /// occasion the run picked nothing on can write a person's pick of no
    /// stack under the same scheme.
    pub scheme: &'a serde_json::Value,
    pub pack: &'a str,
    pub pack_version: &'a str,
}

/// Raise or refresh the open `pick.border` item of one occasion. Scope
/// `subject`, since an occasion is derived and has no row; `ref` names the
/// subject, the day, the role and the model, and the evidence is the run's
/// numbers, never a value of a person.
pub fn raise_pick_border(
    store: &mut Store,
    b: &PickBorder<'_>,
    now: &str,
) -> Result<i64, StoreError> {
    let key = pick_border_key(b.model, b.role, b.subject_id, b.day);
    let reference = serde_json::json!({
        "subject_id": b.subject_id, "session_day": b.day, "role": b.role, "model": b.model,
    });
    let candidates = b.considered.as_array().map_or(0, Vec::len) as i64;
    let evidence = serde_json::json!({
        "borders": b.borders, "pick_id": b.pick_id, "score": b.score, "margin": b.margin,
        "runner_up_score": b.runner_up_score, "candidates": candidates,
        "considered": b.considered, "notes": b.notes, "scheme": b.scheme, "pack": b.pack,
        "pack_version": b.pack_version,
    });
    if let Some((id, _)) = open_item(store, PICK_BORDER_KIND, &key)? {
        refresh_item(store, id, &evidence, candidates.max(1), b.job_id)?;
        return Ok(id);
    }
    open_new(
        store,
        PICK_BORDER_KIND,
        "subject",
        &key,
        &reference,
        &evidence,
        candidates.max(1),
        b.job_id,
        now,
    )
}

/// Record 43 S2: a unit of a pipeline run that failed, or that the run's
/// results did not name (D9's QC hook, its minimal form: thresholds on
/// metrics are Wave 7's). One item per run and unit.
pub const PIPELINE_QC_KIND: &str = "pipeline:qc";

/// What groups the item of one unit of one run.
pub fn pipeline_qc_key(run_id: i64, unit: &str) -> String {
    format!("run:{run_id}|unit:{unit}")
}

/// One unit a run could not vouch for.
#[derive(Debug, Clone)]
pub struct PipelineQc<'a> {
    pub run_id: i64,
    /// `name@version`.
    pub pipeline: &'a str,
    /// `sub-<s>`, `sub-<s>_ses-<t>` or `stack-<id>`, or `run` for the run's
    /// own files.
    pub unit: &'a str,
    pub stack_id: Option<i64>,
    pub subject_id: Option<i64>,
    pub session_day: Option<&'a str>,
    /// `failed`, `unreported` for a unit the results did not name, or
    /// `refused` for a file the engine would not take (record 43 review).
    pub status: &'a str,
    pub error: Option<&'a str>,
    pub metrics: &'a serde_json::Value,
    pub job_id: Option<i64>,
}

/// Raise the `pipeline:qc` item of one unit of a run: scope `run`, `ref`
/// naming the run, the pipeline and the unit with its registry ids, the
/// evidence the unit's status, error and metrics. A second call for the
/// same run and unit brings the open item up to date.
pub fn raise_pipeline_qc(
    store: &mut Store,
    q: &PipelineQc<'_>,
    now: &str,
) -> Result<i64, StoreError> {
    let key = pipeline_qc_key(q.run_id, q.unit);
    let reference = serde_json::json!({
        "run_id": q.run_id, "pipeline": q.pipeline, "unit": q.unit,
        "stack_id": q.stack_id, "subject_id": q.subject_id, "session_day": q.session_day,
    });
    let evidence = serde_json::json!({
        "status": q.status, "error": q.error, "metrics": q.metrics,
    });
    if let Some((id, _)) = open_item(store, PIPELINE_QC_KIND, &key)? {
        refresh_item(store, id, &evidence, 1, q.job_id)?;
        return Ok(id);
    }
    open_new(
        store,
        PIPELINE_QC_KIND,
        "run",
        &key,
        &reference,
        &evidence,
        1,
        q.job_id,
        now,
    )
}

/// The actor a run that retired an item is recorded as, `run:<id>`, so the
/// items a run retired are found by a plain text and not by matching JSON.
pub fn retired_by(run_id: i64) -> String {
    format!("run:{run_id}")
}

/// What retiring an abandoned run's failures came to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Retired {
    /// The items closed, each as `superseded` with the run that retired it.
    pub items: Vec<i64>,
    /// The earlier runs they were raised by.
    pub runs: Vec<i64>,
}

/// Retire the failures of earlier runs that a later run did again
/// (2026-11-08, UX round 3): when run `run_id` of pipeline `name` succeeds
/// on units, the open `pipeline:qc` items that earlier runs of the same
/// pipeline name, of any version, raised for those units as failed or not
/// reported stop being open review items. Each is closed as `superseded`,
/// its actor [`retired_by`] the run and its decision saying so; nothing is
/// deleted and the old run keeps its record. The earlier runs are those
/// that failed, were cancelled, were interrupted or completed partial. An
/// item of a run that failed as a whole (unit `run`) is retired once the
/// later run succeeded on every unit that run had. A refused file and a
/// check's breach are kept, since running again does not answer them, and
/// so is an item a campaign holds. The caller holds the transaction.
pub fn retire_pipeline_qc(
    store: &mut Store,
    name: &str,
    run_id: i64,
    succeeded: &BTreeSet<String>,
    now: &str,
) -> Result<Retired, StoreError> {
    let mut out = Retired::default();
    if succeeded.is_empty() {
        return Ok(out);
    }
    let d = store.dialect();
    let sql = format!(
        "SELECT r.id FROM {} r JOIN {} p ON p.id = r.pipeline_id \
         WHERE p.name = {} AND r.id < {} \
         AND r.status IN ('failed', 'cancelled', 'interrupted', 'partial') ORDER BY r.id",
        store.qualified("pipeline_run"),
        store.qualified("pipeline"),
        d.param(1, Type::Text),
        d.param(2, Type::Int),
    );
    let earlier: Vec<i64> = store
        .query(&sql, &[Param::from(name), Param::Int(run_id)])?
        .iter()
        .map(|r| r.int(0))
        .collect::<Result<_, _>>()?;
    let t = table("review_item");
    let mut hit: Vec<(i64, i64)> = Vec::new();
    for run in earlier {
        let rows = store.query(
            &format!(
                "SELECT id, group_key, {} FROM {} WHERE kind = {} AND status = 'open' AND group_key LIKE {}",
                d.text_of(t.column("evidence").expect("evidence")),
                store.qualified("review_item"),
                d.param(1, Type::Text),
                d.param(2, Type::Text),
            ),
            &[
                Param::from(PIPELINE_QC_KIND),
                Param::from(format!("run:{run}|unit:%")),
            ],
        )?;
        let prefix = format!("run:{run}|unit:");
        let mut whole_run: Option<bool> = None;
        for r in &rows {
            let Some(unit) = r.opt_text(1)?.and_then(|k| k.strip_prefix(&prefix)) else {
                continue;
            };
            let evidence: serde_json::Value = r
                .opt_text(2)?
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or_default();
            if !matches!(evidence["status"].as_str(), Some("failed" | "unreported")) {
                continue;
            }
            let again = if unit == "run" {
                match whole_run {
                    Some(b) => b,
                    None => {
                        let units = store.query(
                            &format!(
                                "SELECT unit FROM {} WHERE run_id = {}",
                                store.qualified("pipeline_unit"),
                                d.param(1, Type::Int)
                            ),
                            &[Param::Int(run)],
                        )?;
                        let mut all = !units.is_empty();
                        for u in &units {
                            all &= succeeded.contains(u.text(0)?);
                        }
                        whole_run = Some(all);
                        all
                    }
                }
            } else {
                succeeded.contains(unit)
            };
            if again {
                hit.push((r.int(0)?, run));
            }
        }
    }
    if hit.is_empty() {
        return Ok(out);
    }
    let mut held: BTreeSet<i64> = BTreeSet::new();
    let ids: Vec<i64> = hit.iter().map(|h| h.0).collect();
    for chunk in ids.chunks(500) {
        let sql = format!(
            "SELECT DISTINCT review_item_id FROM {} WHERE review_item_id IN ({})",
            store.qualified("campaign_item"),
            chunk
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        for r in store.query(&sql, &[])? {
            held.insert(r.int(0)?);
        }
    }
    hit.retain(|(id, _)| !held.contains(id));
    let actor = retired_by(run_id);
    let decision = serde_json::json!({
        "retired_by_run": run_id,
        "why": format!("run {run_id} of {name} succeeded on the same unit"),
    })
    .to_string();
    let ids: Vec<i64> = hit.iter().map(|h| h.0).collect();
    for chunk in ids.chunks(500) {
        store.execute(
            &format!(
                "UPDATE {} SET status = {}, decided_at = {}, actor = {}, decision = {} \
                 WHERE status = 'open' AND id IN ({})",
                store.qualified("review_item"),
                d.param(1, Type::Text),
                d.param(2, Type::Timestamp),
                d.param(3, Type::Text),
                d.param(4, Type::Json),
                chunk
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            &[
                Param::from(RESOLVED),
                Param::from(now),
                Param::from(actor.as_str()),
                Param::from(decision.as_str()),
            ],
        )?;
    }
    out.items = ids;
    out.runs = hit
        .iter()
        .map(|h| h.1)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    Ok(out)
}

/// What became of the failures a run raised as review items: how many are
/// still open, and the later runs that retired the others, each with how
/// many (2026-11-08, UX round 3).
pub fn pipeline_qc_fate(
    store: &mut Store,
    run_id: i64,
) -> Result<(i64, Vec<(i64, i64)>), StoreError> {
    let d = store.dialect();
    let rows = store.query(
        &format!(
            "SELECT status, actor, COUNT(*) FROM {} WHERE kind = {} AND group_key LIKE {} \
             GROUP BY status, actor",
            store.qualified("review_item"),
            d.param(1, Type::Text),
            d.param(2, Type::Text),
        ),
        &[
            Param::from(PIPELINE_QC_KIND),
            Param::from(format!("run:{run_id}|unit:%")),
        ],
    )?;
    let mut open = 0;
    let mut by: BTreeMap<i64, i64> = BTreeMap::new();
    for r in &rows {
        let n = r.int(2)?;
        match (r.text(0)?, r.opt_text(1)?) {
            ("open", _) => open += n,
            (s, Some(a)) if s == RESOLVED => {
                if let Some(run) = a.strip_prefix("run:").and_then(|x| x.parse().ok()) {
                    *by.entry(run).or_default() += n;
                }
            }
            _ => {}
        }
    }
    Ok((open, by.into_iter().collect()))
}

/// Close the open `pick.border` item of one occasion, if there is one:
/// `superseded` when a later run found nothing to doubt, `accepted` when a
/// person's pick answered it. Answers how many were closed.
pub fn close_pick_border(
    store: &mut Store,
    key: &str,
    status: &str,
    actor: &str,
    decision: &serde_json::Value,
) -> Result<u64, StoreError> {
    let d = store.dialect();
    let sql = format!(
        "UPDATE {} SET status = {}, decided_at = {}, actor = {}, decision = {} \
         WHERE kind = {} AND status = 'open' AND group_key = {}",
        store.qualified("review_item"),
        d.param(1, Type::Text),
        d.param(2, Type::Timestamp),
        d.param(3, Type::Text),
        d.param(4, Type::Json),
        d.param(5, Type::Text),
        d.param(6, Type::Text),
    );
    store.execute(
        &sql,
        &[
            Param::from(status),
            Param::from(now_iso()),
            Param::from(actor),
            Param::from(decision.to_string()),
            Param::from(PICK_BORDER_KIND),
            Param::from(key),
        ],
    )
}

/// What `nils repair sealed-review` found: the open review items that stand
/// on stacks of a sample sealed now, which record 48 says a sealed stack
/// never becomes, and the ones kept because a reading campaign holds them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SealedSwept {
    /// The items closed as superseded, or that would be on a dry run.
    pub closed: Vec<i64>,
    /// Items on sealed stacks a campaign holds: the campaign is how a
    /// sealed sample is read, so they stay open.
    pub kept_for_campaigns: Vec<i64>,
}

impl SealedSwept {
    pub fn as_json(&self) -> serde_json::Value {
        serde_json::json!({
            "closed": self.closed.len(),
            "closed_ids": self.closed,
            "kept_for_campaigns": self.kept_for_campaigns.len(),
        })
    }
}

/// Record 48, D1 of the move, mended after the fact: every open review item
/// about a stack of a sample sealed now (a stack's own item, or a grouped
/// item whose members are all sealed now) is closed as superseded, which is
/// what a re-classification does with a question it no longer asks. An item
/// a campaign holds is the reading of the sealed sample itself and is kept.
/// The rows stay, as history; nothing is deleted. Running it again finds
/// nothing. Written in the caller's transaction; `dry_run` writes nothing.
pub fn close_sealed_items(store: &mut Store, dry_run: bool) -> Result<SealedSwept, StoreError> {
    let d = store.dialect();
    let t = table("review_item");
    let sql = format!(
        "SELECT id, scope, {} FROM {} WHERE status = 'open' AND scope IN ('stack', 'group') ORDER BY id",
        d.text_of(t.column("ref").expect("ref")),
        store.qualified("review_item"),
    );
    let mut about: Vec<(i64, Vec<i64>)> = Vec::new();
    let mut groups: Vec<i64> = Vec::new();
    for r in store.query(&sql, &[])? {
        let id = r.int(0)?;
        if r.text(1)? == "group" {
            groups.push(id);
            continue;
        }
        let stack = r
            .opt_text(2)?
            .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
            .and_then(|v| v["stack_id"].as_i64());
        if let Some(stack) = stack {
            about.push((id, vec![stack]));
        }
    }
    for chunk in groups.chunks(500) {
        let sql = format!(
            "SELECT item_id, stack_id FROM {} WHERE item_id IN ({}) ORDER BY item_id",
            store.qualified("review_member"),
            chunk
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut members: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
        for r in store.query(&sql, &[])? {
            members.entry(r.int(0)?).or_default().push(r.int(1)?);
        }
        about.extend(members);
    }
    let every: Vec<i64> = about.iter().flat_map(|(_, s)| s.iter().copied()).collect();
    let (sealed, _) = crate::labels::sealed_now(store, &every, &[])
        .map_err(|e| StoreError::Message(e.to_string()))?;
    let mut out = SealedSwept::default();
    if sealed.is_empty() {
        return Ok(out);
    }
    let mut hit: Vec<i64> = about
        .into_iter()
        .filter(|(_, stacks)| !stacks.is_empty() && stacks.iter().all(|s| sealed.contains(s)))
        .map(|(id, _)| id)
        .collect();
    hit.sort_unstable();
    let mut held: BTreeSet<i64> = BTreeSet::new();
    for chunk in hit.chunks(500) {
        let sql = format!(
            "SELECT DISTINCT review_item_id FROM {} WHERE review_item_id IN ({})",
            store.qualified("campaign_item"),
            chunk
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
        for r in store.query(&sql, &[])? {
            held.insert(r.int(0)?);
        }
    }
    for id in hit {
        if held.contains(&id) {
            out.kept_for_campaigns.push(id);
        } else {
            out.closed.push(id);
        }
    }
    if !dry_run {
        for chunk in out.closed.chunks(500) {
            store.execute(
                &format!(
                    "UPDATE {} SET status = 'superseded' WHERE status = 'open' AND id IN ({})",
                    store.qualified("review_item"),
                    chunk
                        .iter()
                        .map(i64::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                &[],
            )?;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod identity_items {
    use super::*;
    use crate::migrate::{self, Kind};

    fn store() -> Store {
        let mut store = Store::sqlite_in_memory().unwrap();
        migrate::migrate(&mut store, Kind::Registry).unwrap();
        store
    }

    fn status_of(store: &mut Store, id: i64) -> String {
        store
            .query_opt(
                &format!("SELECT status FROM review_item WHERE id = {id}"),
                &[],
            )
            .unwrap()
            .unwrap()
            .text(0)
            .unwrap()
            .to_string()
    }

    fn unmapped<'a>(place_id: i64, shape: &'a str, files: i64, batch: Option<i64>) -> Unmapped<'a> {
        Unmapped {
            place_id,
            place: "ward-a",
            shape,
            id_type: "patient-id",
            files,
            first_seen: "t0",
            batch_id: batch,
            job_id: batch,
        }
    }

    fn provisional<'a>(
        subject_id: i64,
        code: &'a str,
        files: i64,
        batch: Option<i64>,
    ) -> Provisional<'a> {
        Provisional {
            subject_id,
            code,
            id_type: "patient-id",
            shape: "AAA-9999",
            place_id: 3,
            place: "ward-a",
            files,
            batch_id: batch,
            job_id: None,
        }
    }

    #[test]
    fn an_unmapped_shape_is_one_item_per_dataset_counted_up_and_closed_by_a_run() {
        let mut store = store();
        let first =
            raise_unmapped(&mut store, &unmapped(7, "999999-9999", 3, Some(1)), "t1").unwrap();
        let again =
            raise_unmapped(&mut store, &unmapped(7, "999999-9999", 5, Some(2)), "t2").unwrap();
        assert_eq!(first, again, "one open item per dataset and shape");
        let other = raise_unmapped(&mut store, &unmapped(7, "AAA-999", 1, Some(2)), "t2").unwrap();
        assert_ne!(first, other);
        let elsewhere =
            raise_unmapped(&mut store, &unmapped(8, "999999-9999", 1, None), "t2").unwrap();
        assert_ne!(first, elsewhere);
        let mut shapes = open_unmapped_shapes(&mut store, 7).unwrap();
        shapes.sort();
        assert_eq!(shapes, ["999999-9999", "AAA-999"]);
        let item = item(&mut store, first).unwrap().unwrap();
        assert_eq!(item.kind, UNMAPPED_KIND);
        assert_eq!(item.scope, "batch");
        assert_eq!(item.reference["place"], "ward-a");
        assert_eq!(item.reference["id_type"], "patient-id");
        assert_eq!(item.evidence["files"], 5);
        assert_eq!(item.evidence["first_seen"], "t0");
        assert_eq!(item.evidence["batch_id"], 2);
        assert_eq!(item.members, 5);
        let key = store
            .query_opt(
                &format!("SELECT group_key, job_id FROM review_item WHERE id = {first}"),
                &[],
            )
            .unwrap()
            .unwrap();
        assert_eq!(key.text(0).unwrap(), "place:7|shape:999999-9999");
        assert_eq!(key.int(1).unwrap(), 2);
        assert!(close_unmapped(&mut store, 7, "999999-9999", "t3").unwrap());
        assert_eq!(status_of(&mut store, first), RESOLVED);
        assert!(!close_unmapped(&mut store, 7, "999999-9999", "t3").unwrap());
        assert_eq!(open_unmapped_shapes(&mut store, 7).unwrap(), ["AAA-999"]);
        // held again after a close: a new item, the old one stays closed
        let later =
            raise_unmapped(&mut store, &unmapped(7, "999999-9999", 2, Some(3)), "t4").unwrap();
        assert_ne!(later, first);
    }

    #[test]
    fn a_provisional_subject_is_one_item_whose_files_count_up_and_a_merge_closes_it() {
        let mut store = store();
        let first =
            raise_provisional(&mut store, &provisional(42, "abc", 10, Some(1)), "t1").unwrap();
        let again =
            raise_provisional(&mut store, &provisional(42, "abc", 4, Some(2)), "t2").unwrap();
        assert_eq!(first, again);
        let item = item(&mut store, first).unwrap().unwrap();
        assert_eq!(item.kind, PROVISIONAL_KIND);
        assert_eq!(item.scope, "subject");
        assert_eq!(item.reference["subject_id"], 42);
        assert_eq!(item.evidence["files"], 14);
        assert_eq!(item.evidence["batch_id"], 2);
        assert_eq!(item.evidence["shape"], "AAA-9999");
        assert_eq!(item.members, 1);
        let rendered = item.evidence.to_string() + &item.reference.to_string();
        assert!(!rendered.contains("199"), "{rendered}");
        let other = raise_provisional(&mut store, &provisional(43, "def", 1, None), "t2").unwrap();
        assert_ne!(first, other);
        assert_eq!(
            close_provisional(
                &mut store,
                42,
                "anna@lab",
                &serde_json::json!({"merged_into": "sub-y"})
            )
            .unwrap(),
            1
        );
        assert_eq!(
            close_provisional(&mut store, 42, "anna@lab", &serde_json::json!({})).unwrap(),
            0
        );
        let row = store
            .query_opt(
                "SELECT status, actor, decision FROM review_item WHERE id = ?",
                &[Param::Int(first)],
            )
            .unwrap()
            .unwrap();
        assert_eq!(row.text(0).unwrap(), "superseded");
        assert_eq!(row.text(1).unwrap(), "anna@lab");
        assert!(row.text(2).unwrap().contains("sub-y"));
        assert_eq!(status_of(&mut store, other), "open");
    }
}

#[cfg(test)]
mod origin_tests {
    #[test]
    fn an_origin_key_is_the_manufacturer_lowercased_and_none_for_blank() {
        assert_eq!(
            super::origin_key("SIEMENS").as_deref(),
            Some("manufacturer=siemens")
        );
        assert_eq!(super::origin_key(""), None);
        assert_eq!(super::origin_key("   "), None);
    }
}
