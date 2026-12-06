// SPDX-License-Identifier: AGPL-3.0-only

//! `diagnose` (§10): taxonomy errors with their paths and the next call,
//! the repairs applied, the warnings, a one line zero row explanation in
//! domain words, per clause and per null drop counts, ties per pick,
//! unresolved values rows, rows coarser than a clause's unit, the cost
//! class, and the funnel (Q1): the subjects surviving each stage of each
//! named set, so an author sees where subjects fall out. The leave one out
//! variant is a job's.
//!
//! A count of nothing is explained first (`explain_first`): the stack sets
//! the answer cannot do without are counted before the funnel, by the
//! passes the funnel would run for them, and where one holds no row the
//! zero row explanation and the clause that emptied it are worked out at
//! once. They are served with a funnel the time cut short.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::{Duration, Instant};

use nils_registry::home::Registry;
use nils_registry::session::Scheme;
use nils_registry::store::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ast::{Arg, Ask, Clause, Grain, GroupSpec, Level, Out, Set, Src};
use crate::compile::Compiled;
use crate::describe::clause_text;
use crate::exec::{Answer, Bounds, ExecError};
use crate::repair::Repair;
use crate::run::{RunError, Runner, count_level, inline_selections, keys_level};
use crate::validate::{Class, Code, Issue, MEASURE_K, Names, Scope, Validated, validate};
use crate::{Error as AskError, prepare};

/// One stage of the funnel. Record 55 K7, small counts at plain (the
/// ruling of 2026-10-12): below detail quasi, the rows and the subjects of
/// a stage a quasi identifying field chose are null (held back) for fewer
/// than 5 subjects, and where the stage dropped fewer than 5 subjects from
/// the stage before it, which the two counts would say by subtraction.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stage {
    pub set: String,
    pub grain: String,
    pub stage: String,
    pub rows: Option<i64>,
    pub subjects: Option<i64>,
    /// Whether the set lies on the subject's path from the cohort down (a
    /// cohort, subject or session set); a stack or event set is a helper a
    /// partner relation reads, and a subject absent from it has not fallen
    /// out.
    pub on_path: bool,
    /// The subject keys surviving, when asked for; bounded by the row cap.
    /// None where the stage's counts are held back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<i64>,
    /// Why the stage's counts are held back, where they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_back: Option<String>,
}

/// A where clause of the answer's set, or of a set the answer reads its
/// rows through (the set it is drawn `from` or is `of`, and each set a
/// `has` reads, and theirs in turn), and what it dropped there, in rows of
/// `set`; the answer's own clauses come first. A count held back is null
/// (record 55 K7, small counts at plain).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Drop {
    pub set: String,
    pub clause: String,
    pub before: Option<i64>,
    pub after: Option<i64>,
    /// Rows the clause could not judge: its first field was null.
    pub nulls: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    pub sets: usize,
    pub near: usize,
    pub groups: usize,
    pub algebra: usize,
    pub class: String,
}

/// One clause group of one set (Wave 5 section 12.3): the funnel keyed by
/// set and group in the language's own order (source, near, attach, has,
/// where, pick, out), so a step's own counts are computable without the
/// document being rewritten. `kept` is the rows after the group's last
/// clause; `lost` is what the group took from the rows before it, so a
/// set's source rows less the sum of its groups' losses is its answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClauseGroup {
    pub set: String,
    pub grain: String,
    pub group: String,
    pub clauses: usize,
    pub kept: Option<i64>,
    pub subjects: Option<i64>,
    pub lost: Option<i64>,
}

pub const GROUPS: [&str; 7] = ["source", "near", "attach", "has", "where", "pick", "out"];

/// The parts of a diagnosis that are counted, in the order they are: what
/// [`Unavailable::parts`] names.
pub const PARTS: [&str; 4] = ["funnel", "drops", "ties", "coarse"];

/// What a diagnosis did not count because the time it was given ran out
/// (2026-11-13). The document is valid all the same: validity and the cost
/// class come from the document alone, and only the counts are missing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Unavailable {
    /// Why, for a caller that reads no words: `timeout`.
    pub code: String,
    /// The parts not counted whole, of [`PARTS`]. The funnel keeps the
    /// stages counted before the time ran out; any other part named here is
    /// left empty rather than half counted.
    pub parts: Vec<String>,
    /// The time the counts were given as a whole, in milliseconds.
    pub budget_ms: u64,
    pub why: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Diagnosis {
    pub valid: bool,
    pub issues: Vec<Issue>,
    pub repairs: Vec<Repair>,
    /// The warnings. `emptied_by` is worked out before the funnel where a
    /// set the answer cannot do without holds no row, and is served with a
    /// funnel the time cut short (`unavailable`).
    pub warnings: Vec<Issue>,
    /// Why the answer holds no row, in a line: the first stage that kept
    /// none. Worked out before the funnel where a set the answer cannot do
    /// without holds no row, so it may come with a funnel the time cut
    /// short; from the whole funnel otherwise.
    pub zero_rows: Option<String>,
    pub drops: Vec<Drop>,
    /// A picked set and how many of its rows tied; null where held back.
    pub ties: Vec<(String, Option<i64>)>,
    pub unresolved: Vec<Value>,
    /// A dated set and how many of its rows are coarser than a day; null
    /// where held back.
    pub coarse: Vec<(String, Option<i64>)>,
    pub cost: Cost,
    pub funnel: Vec<Stage>,
    /// How the funnel is keyed: `set` (the stages) or `clause` (the groups
    /// below are filled).
    #[serde(default = "by_set")]
    pub by: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ClauseGroup>,
    pub next: Vec<String>,
    /// What was not counted because the counts ran past their time; absent
    /// where everything was counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<Unavailable>,
}

fn by_set() -> String {
    "set".to_string()
}

impl Diagnosis {
    /// A document refused before anything runs: its issues and their next
    /// calls, the repairs made, its cost class, and no counts.
    pub fn refused(issues: Vec<Issue>, repairs: Vec<Repair>, cost: Cost) -> Diagnosis {
        let next: Vec<String> = issues.iter().map(|i| i.next.clone()).collect();
        Diagnosis {
            valid: false,
            issues,
            repairs,
            warnings: Vec::new(),
            zero_rows: None,
            drops: Vec::new(),
            ties: Vec::new(),
            unresolved: Vec::new(),
            coarse: Vec::new(),
            cost,
            funnel: Vec::new(),
            by: by_set(),
            groups: Vec::new(),
            next,
            unavailable: None,
        }
    }

    /// Key the funnel by clause group (Wave 5 section 12.3): the stages of
    /// each set folded into the language's groups, in order; a group a set
    /// has no clause of is not a row; the answer's set ends with `out`.
    pub fn by_clause(mut self, out_set: &str) -> Diagnosis {
        let mut groups: Vec<ClauseGroup> = Vec::new();
        let mut sets: Vec<&str> = Vec::new();
        for st in &self.funnel {
            if !sets.contains(&st.set.as_str()) {
                sets.push(&st.set);
            }
        }
        for set in sets {
            let stages: Vec<&Stage> = self.funnel.iter().filter(|s| s.set == set).collect();
            let mut before: Option<Option<i64>> = None;
            for group in GROUPS.iter().take(6) {
                let mine: Vec<&&Stage> = stages
                    .iter()
                    .filter(|s| s.stage == *group || s.stage.starts_with(&format!("{group} ")))
                    .collect();
                let Some(last) = mine.last() else {
                    continue;
                };
                let kept = last.rows;
                // a count held back holds what it lost with it
                let lost = match before {
                    None => Some(0),
                    Some(b) => b.zip(kept).map(|(b, k)| (b - k).max(0)),
                };
                groups.push(ClauseGroup {
                    set: set.to_string(),
                    grain: last.grain.clone(),
                    group: group.to_string(),
                    clauses: mine.len(),
                    kept,
                    subjects: last.subjects,
                    lost,
                });
                before = Some(kept);
            }
            if set == out_set
                && let Some(last) = stages.last()
            {
                groups.push(ClauseGroup {
                    set: set.to_string(),
                    grain: last.grain.clone(),
                    group: "out".to_string(),
                    clauses: 1,
                    kept: last.rows,
                    subjects: last.subjects,
                    lost: Some(0),
                });
            }
        }
        self.by = "clause".to_string();
        self.groups = groups;
        self
    }

    /// The first stage on the subject's path a subject is missing from, in
    /// funnel order (Q1's layered reading).
    pub fn falls_out(&self, subject: i64) -> Option<&Stage> {
        self.funnel
            .iter()
            .find(|s| s.on_path && !s.keys.is_empty() && !s.keys.contains(&subject))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Source,
    Near(usize),
    Attach(usize),
    Has(usize),
    Where(usize),
    Pick,
}

fn steps(set: &Set) -> Vec<(Step, String)> {
    let mut out = vec![(Step::Source, "source".to_string())];
    for (i, n) in set.near.iter().enumerate() {
        out.push((Step::Near(i), format!("near {}", n.as_)));
    }
    for (i, a) in set.attach.iter().enumerate() {
        out.push((Step::Attach(i), format!("attach {}", a.as_)));
    }
    for (i, h) in set.has.iter().enumerate() {
        out.push((Step::Has(i), format!("has {}", h.set)));
    }
    for (i, c) in set.where_.iter().enumerate() {
        out.push((Step::Where(i), format!("where {}", clause_text(c))));
    }
    if set.pick.is_some() {
        out.push((Step::Pick, "pick".to_string()));
    }
    out
}

fn paths_in(c: &Clause, out: &mut BTreeSet<String>) {
    let mut all = Vec::new();
    c.walk(&mut all);
    for x in all {
        if x.op == "field"
            && let Some(p) = x.ref_name()
        {
            out.insert(p.to_string());
        }
    }
}

/// The set cut after one step: later relations gone, the where clauses
/// past the step gone, the bindings that read a dropped partner or count
/// gone, the pick gone unless the step is the pick.
fn truncate(set: &mut Set, step: &Step) {
    let (near, attach, has, wheres, pick) = match step {
        Step::Source => (0, 0, 0, 0, false),
        Step::Near(i) => (i + 1, 0, 0, 0, false),
        Step::Attach(i) => (set.near.len(), i + 1, 0, 0, false),
        Step::Has(i) => (set.near.len(), set.attach.len(), i + 1, 0, false),
        Step::Where(i) => (
            set.near.len(),
            set.attach.len(),
            set.has.len(),
            i + 1,
            false,
        ),
        Step::Pick => (
            set.near.len(),
            set.attach.len(),
            set.has.len(),
            set.where_.len(),
            true,
        ),
    };
    let dropped_as: BTreeSet<String> = set
        .near
        .iter()
        .skip(near)
        .map(|n| n.as_.clone())
        .chain(set.attach.iter().skip(attach).map(|a| a.as_.clone()))
        .chain(set.has.iter().skip(has).filter_map(|h| h.as_.clone()))
        .collect();
    set.near.truncate(near);
    set.attach.truncate(attach);
    set.has.truncate(has);
    set.where_.truncate(wheres);
    if !pick {
        set.pick = None;
    }
    if !dropped_as.is_empty() {
        set.bind.0.retain(|(_, c)| {
            let mut paths = BTreeSet::new();
            paths_in(c, &mut paths);
            !paths.iter().any(|p| {
                dropped_as.contains(p) || dropped_as.iter().any(|d| p.starts_with(&format!("{d}.")))
            })
        });
        // a where clause kept may read a dropped binding: none are kept
        // past a dropped relation, since where comes after every relation
    }
}

/// Every set that reads `target`, transitively.
fn readers_of(ask: &Ask, target: &str) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = BTreeSet::new();
    loop {
        let mut grew = false;
        for (name, s) in &ask.sets {
            if name == target || out.contains(name) {
                continue;
            }
            if s.reads().iter().any(|r| *r == target || out.contains(*r)) {
                out.insert(name.clone());
                grew = true;
            }
        }
        if !grew {
            return out;
        }
    }
}

/// The document with `target` cut after `step`, its readers gone, and
/// `target` as the answer.
fn variant(ask: &Ask, target: &str, step: &Step, level: Level) -> Ask {
    let mut a = ask.clone();
    for r in readers_of(ask, target) {
        a.sets.remove(&r);
    }
    if let Some(s) = a.sets.get_mut(target) {
        truncate(s, step);
    }
    a.keep = Vec::new();
    a.out = Out {
        set: target.to_string(),
        level,
        columns: Vec::new(),
        measures: Vec::new(),
        identifiers: Vec::new(),
        order: Vec::new(),
        limit: None,
    };
    a
}

/// The sets the answer reads its rows through, the answer's set first:
/// the set it is drawn `from`, the set it is `of`, and each set a `has` of
/// it reads, and theirs in turn. A `where` clause of any of them cuts the
/// answer as one of the answer's own does, so the drops count them all. A
/// partner a `near` or an `attach` reads adds to a row and takes none
/// away, and a group or an algebra is not followed.
fn answer_path(ask: &Ask) -> Vec<String> {
    let mut out = vec![ask.out.set.clone()];
    let mut at = 0;
    while at < out.len() {
        if let Some(set) = ask.sets.get(&out[at]) {
            let from = match &set.from {
                Some(Src::Set(s)) => Some(s.clone()),
                _ => None,
            };
            let read = from
                .into_iter()
                .chain(set.of.clone())
                .chain(set.has.iter().map(|h| h.set.clone()));
            for r in read {
                if !out.contains(&r) && ask.sets.contains_key(&r) {
                    out.push(r);
                }
            }
        }
        at += 1;
    }
    out
}

/// The step a set stands at before its first `where`: its last relation,
/// or its source.
fn before_where(set: &Set) -> Step {
    if !set.has.is_empty() {
        Step::Has(set.has.len() - 1)
    } else if !set.attach.is_empty() {
        Step::Attach(set.attach.len() - 1)
    } else if !set.near.is_empty() {
        Step::Near(set.near.len() - 1)
    } else {
        Step::Source
    }
}

/// Where a step is among the stages one pass counts: 0 for the step before
/// the first `where`, then one more for each `where` clause.
fn stage_of(set: &Set, step: &Step) -> Option<usize> {
    match step {
        Step::Where(i) => Some(i + 1),
        other if *other == before_where(set) => Some(0),
        _ => None,
    }
}

/// Whether a set's `where` stages can be counted in one pass: a set with a
/// base relation of its own (not a group, not the result of an algebra)
/// that has a `where`, none of whose clauses reads the rows around its own
/// (`ordinal`, `prev`, `next`) or a subject's history (`change`), which a
/// `where` may not hold and a binding may.
fn one_pass(set: &Set) -> bool {
    let based = matches!(
        set.grain,
        Grain::Cohort
            | Grain::Subject
            | Grain::Session
            | Grain::Stack
            | Grain::Instance
            | Grain::Event
    );
    based
        && set.algebra.is_none()
        && set.group.is_none()
        && !set.where_.is_empty()
        && !set.where_.iter().any(|c| {
            let mut all = Vec::new();
            c.walk(&mut all);
            all.iter()
                .any(|x| matches!(x.op.as_str(), "ordinal" | "prev" | "next" | "change"))
        })
}

/// Whether a set reads the rows of its grain as they are, so that every
/// such set of one grain reads the same rows before its `where`, and one
/// pass can count them together: no source of its own, no relation, no
/// binding.
fn plain(set: &Set) -> bool {
    set.from.is_none()
        && set.of.is_none()
        && set.near.is_empty()
        && set.attach.is_empty()
        && set.has.is_empty()
        && set.same.is_empty()
        && set.every.is_empty()
        && set.pairs.is_none()
        && set.bind.0.is_empty()
        && set.pick.is_none()
        && !set.where_.iter().any(|c| {
            let mut all = Vec::new();
            c.walk(&mut all);
            all.iter()
                .any(|x| x.opts.contains_key("set") || x.opts.contains_key("over"))
        })
}

/// The most mixes of depths the sets counted together may have: the rows
/// of the pass's answer at most.
const TOGETHER: usize = 512;

thread_local! {
    /// The sets a pass counted on this thread, and those of them counted
    /// together with another.
    static PASSED: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

/// How many sets a pass has counted on this thread, and how many of them
/// together with another set: what a test reads to know that it held a
/// pass against the stages, and not the stages against themselves.
#[doc(hidden)]
pub fn sets_passed() -> (usize, usize) {
    PASSED.get()
}

/// A count level document without what its count does not read: the
/// bindings no clause of any of its sets names, by themselves or through
/// another binding, and then the sets nothing reads. A binding is kept
/// where its name is written anywhere else in the document, as a path, the
/// end of one or the start of one, which keeps more than are read and
/// never drops one that is. None where there is nothing to drop.
fn lean(ask: &Ask) -> Option<Ask> {
    let mut doc = ask.clone();
    let mut dropped = false;
    loop {
        let mut again = false;
        let names: Vec<(String, String)> = doc
            .sets
            .iter()
            .flat_map(|(s, set)| set.bind.names().map(move |b| (s.clone(), b.to_string())))
            .collect();
        for (s, b) in names {
            let mut without = doc.clone();
            if let Some(set) = without.sets.get_mut(&s) {
                set.bind.0.retain(|(n, _)| *n != b);
            }
            let Ok(text) = serde_json::to_string(&without) else {
                return None;
            };
            let read = [
                format!("\"{b}\""),
                format!(".{b}\""),
                format!("\"{b}."),
                format!(".{b}."),
            ]
            .iter()
            .any(|form| text.contains(form.as_str()));
            if !read {
                doc = without;
                dropped = true;
                again = true;
            }
        }
        if !again {
            break;
        }
    }
    if !dropped {
        return None;
    }
    // the sets nothing reads now
    loop {
        let read: BTreeSet<String> = doc
            .sets
            .values()
            .flat_map(|s| {
                s.reads()
                    .into_iter()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .chain([doc.out.set.clone()])
            .collect();
        let before = doc.sets.len();
        doc.sets.retain(|name, _| read.contains(name));
        if doc.sets.len() == before {
            break;
        }
    }
    Some(doc)
}

/// What one pass counted of a set: the stage before its first `where` and
/// the stage after each clause, and, for the answer's set, the rows each
/// clause's field is unknown on among the rows the clause met.
#[derive(Clone)]
struct Pass {
    stages: Vec<Count>,
    /// By `where` clause: none where the pass did not count it.
    nulls: Vec<Option<Option<i64>>>,
}

/// A count as a count level statement shows it (record 55 K7): none where a
/// measure's rule holds fewer than [`MEASURE_K`] rows back, and none where
/// a quasi identifying field chose fewer than [`MEASURE_K`] of `who`, the
/// set's subjects, or its rows where it has no subjects.
fn shown(rows: i64, who: i64, quasi: bool, small: bool) -> Count {
    let held = (small && rows != 0 && rows < MEASURE_K) || (quasi && who != 0 && who < MEASURE_K);
    Count {
        rows: (!held).then_some(rows),
        subjects: (!held).then_some(who),
        quasi,
    }
}

fn case(when: Clause, then: Arg, otherwise: Arg) -> Clause {
    Clause::new("case")
        .arg(Arg::Clause(when))
        .arg(then)
        .arg(otherwise)
}

fn over(op: &str, set: &str, inner: Clause) -> Clause {
    Clause::new(op)
        .opt("set", Value::String(set.to_string()))
        .arg(Arg::Clause(inner))
}

struct Counter<'a> {
    runner: Runner<'a>,
    names: &'a dyn Names,
    scope: &'a Scope,
    /// The time the counts have as a whole, where the caller gave one.
    budget: Option<Budget>,
    /// Whether a stage's own statement is counted lean ([`lean`]); the
    /// reference path counts each as it is written.
    lean: bool,
    /// The statements listed and not run, or the answers already had
    /// ([`Ahead`]).
    ahead: &'a mut Ahead,
}

/// How the funnel's statements are had where a diagnosis may count several
/// at the same time ([`diagnose_beside`]). The diagnosis is gone through
/// twice. The first time nothing is run: every statement asked for is
/// listed, and answered with noughts, which takes the diagnosis down the
/// path it takes when every statement answers. The statements listed are
/// then run at the same time, each on a connection of its own. The second
/// time is the diagnosis as it always was, which finds the answer of a
/// statement it asks for among those already had, and runs any it does not
/// find: a statement the first time did not foresee is run where it was
/// always run, so what is shown is what a diagnosis one statement at a
/// time shows.
#[derive(Default)]
enum Ahead {
    /// One statement at a time, as before.
    #[default]
    None,
    /// The first time: the statements asked for, in the order asked.
    Listed(Vec<Compiled>),
    /// The second time: what the statements run ahead answered, by their
    /// text and parameters.
    Had(HashMap<(String, String), Had>),
}

/// What a statement run ahead came to.
enum Had {
    Answered(Box<Answer>),
    /// It ran past the time left for the counts.
    TimedOut,
}

fn key_of(c: &Compiled) -> (String, String) {
    (c.sql.clone(), format!("{:?}", c.params))
}

/// The answer of a statement that is listed and not run: one row of
/// noughts, wide enough for any count or pass to read.
fn noughts() -> Answer {
    Answer {
        columns: Vec::new(),
        rows: vec![nils_registry::store::Row(vec![
            nils_registry::store::Cell::Int(0);
            1024
        ])],
        truncated: false,
        content_hash: None,
        elapsed_ms: 0,
        shaped: Vec::new(),
        held_back: Vec::new(),
        held_counts: Vec::new(),
        rows_held: false,
    }
}

/// Run the statements listed, each on one of the connections, until all
/// are run or the time for the counts is spent. The reader's own
/// connection takes them from the first listed on, so that the stages
/// shown when the time runs out are the first ones; the connections
/// beside take them from the last listed back, since the last stages of a
/// funnel read every set before them and are the long ones, and a long
/// one started late is the one that does not end in time. A statement
/// that fails otherwise is not had, and the diagnosis runs it itself and
/// says what it says.
fn run_ahead(
    jobs: Vec<Compiled>,
    own: &mut Store,
    beside: &mut [Store],
    bounds: Bounds,
    budget: Option<(Instant, u64)>,
) -> HashMap<(String, String), Had> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    let mut seen = BTreeSet::new();
    let jobs: Vec<Compiled> = jobs
        .into_iter()
        .filter(|c| seen.insert(key_of(c)))
        .collect();
    // the statements not yet taken: from `left.0` up to `left.1`
    let left: Mutex<(usize, usize)> = Mutex::new((0, jobs.len()));
    let spent = AtomicBool::new(false);
    let had: Mutex<HashMap<(String, String), Had>> = Mutex::new(HashMap::new());
    let work = |store: &mut Store, from_first: bool| {
        loop {
            let i = {
                let Ok(mut left) = left.lock() else { return };
                if left.0 >= left.1 || spent.load(Ordering::SeqCst) {
                    return;
                }
                if from_first {
                    left.0 += 1;
                    left.0 - 1
                } else {
                    left.1 -= 1;
                    left.1
                }
            };
            let mut b = bounds;
            if let Some((started, ms)) = budget {
                let left = ms.saturating_sub(started.elapsed().as_millis() as u64);
                if left == 0 {
                    spent.store(true, Ordering::SeqCst);
                    return;
                }
                b.timeout_ms = left.min(bounds.timeout_ms);
            }
            let came = match crate::exec::run(store, &jobs[i], b) {
                Ok(a) => Some(Had::Answered(Box::new(a))),
                Err(ExecError::Timeout(_)) if budget.is_some() => {
                    spent.store(true, Ordering::SeqCst);
                    Some(Had::TimedOut)
                }
                Err(_) => None,
            };
            if let (Some(came), Ok(mut had)) = (came, had.lock()) {
                had.insert(key_of(&jobs[i]), came);
            }
        }
    };
    std::thread::scope(|threads| {
        for store in beside.iter_mut() {
            threads.spawn(|| work(store, false));
        }
        work(own, true);
    });
    had.into_inner().unwrap_or_default()
}

/// The time a diagnosis has for all its counts together: each statement runs
/// under what is left of it, and once it is spent nothing more is counted.
struct Budget {
    started: Instant,
    ms: u64,
    /// The bound of one statement, which the time left never raises.
    statement_ms: u64,
    /// The part being counted, of [`PARTS`].
    part: usize,
    /// The part the time ran out in.
    spent_in: Option<usize>,
    /// A time of its own, beside the counts' ([`Counter::on_own_time`]):
    /// the clock a test holds over the counts does not end it.
    own: bool,
}

/// A count the diagnosis read: its rows and subjects, null where held back
/// (record 55 K7, small counts at plain), and whether a quasi identifying
/// field chose the rows it counts below detail quasi.
#[derive(Debug, Clone, Copy, Default)]
struct Count {
    rows: Option<i64>,
    subjects: Option<i64>,
    quasi: bool,
}

thread_local! {
    /// The statements a diagnosis under a time may still run on this
    /// thread before its time counts as run out ([`time_ends_after`]).
    static STATEMENTS_LEFT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    /// The statements diagnoses under a time ran on this thread.
    static STATEMENTS_RUN: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// A clock a test can hold. A diagnosis under a time ([`diagnose_within`])
/// run on this thread from now on finds its time run out when it comes to
/// its statement number `statements` (counted from nought), whatever the
/// wall clock says; `None` gives the wall clock back. Answers how many
/// statements such diagnoses ran on this thread since the last call. What
/// happens once the time is spent between two parts of a diagnosis cannot
/// be tested by waiting for it, and this is how it is: no door calls it.
#[doc(hidden)]
pub fn time_ends_after(statements: Option<u32>) -> u32 {
    STATEMENTS_LEFT.with(|c| c.set(statements));
    STATEMENTS_RUN.with(|c| c.replace(0))
}

impl Counter<'_> {
    /// One statement of the diagnosis, under what is left of its time: none
    /// once the time is spent, and none where the statement ran past it,
    /// which spends it. Without a time for the whole, the statement runs
    /// under its own bound and a timeout is the error it always was.
    fn answer(
        &mut self,
        registry: &mut Registry,
        ask: &Ask,
        validated: &Validated,
    ) -> Result<Option<(Compiled, Answer)>, RunError> {
        if let Some(b) = &mut self.budget {
            let left = b.ms.saturating_sub(b.started.elapsed().as_millis() as u64);
            // a test's clock: the counts' time ends at a statement it
            // names; a statement on a time of its own is not the counts'
            let ended = !b.own
                && STATEMENTS_LEFT.with(|c| match c.get() {
                    Some(0) => true,
                    Some(n) => {
                        c.set(Some(n - 1));
                        false
                    }
                    None => false,
                });
            if b.spent_in.is_some() || left == 0 || ended {
                b.spent_in.get_or_insert(b.part);
                return Ok(None);
            }
            STATEMENTS_RUN.with(|c| c.set(c.get() + 1));
            self.runner.bounds.timeout_ms = left.min(b.statement_ms);
        }
        let compiled = self.runner.compiled(registry, ask, validated, None, None)?;
        let had = match &mut *self.ahead {
            Ahead::None => None,
            Ahead::Listed(jobs) => {
                jobs.push(compiled.clone());
                return Ok(Some((compiled, noughts())));
            }
            Ahead::Had(had) => match had.get(&key_of(&compiled)) {
                Some(Had::Answered(a)) => Some(Ok((**a).clone())),
                Some(Had::TimedOut) => Some(Err(RunError::Exec(ExecError::Timeout(0)))),
                None => None,
            },
        };
        let answered = match had {
            Some(answered) => answered,
            None => self.runner.execute(registry, &compiled),
        };
        match answered.map(|a| (compiled, a)) {
            Ok(answered) => Ok(Some(answered)),
            Err(RunError::Exec(ExecError::Timeout(_))) if self.budget.is_some() => {
                if let Some(b) = &mut self.budget {
                    b.spent_in.get_or_insert(b.part);
                }
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Give the next statements a time of their own, `ms` at most and no
    /// more than a statement's own bound, in place of what is left of the
    /// counts': answers what was in force, for [`Counter::on_the_counts_time`]
    /// to put back. A statement that runs past it is cut as one past the
    /// counts' time is, and `spent` says so until the counts' time is back.
    fn on_own_time(&mut self, ms: u64) -> (Option<Budget>, u64) {
        let bound = self
            .budget
            .as_ref()
            .map_or(self.runner.bounds.timeout_ms, |b| b.statement_ms);
        let ms = ms.min(bound);
        let own = Budget {
            started: Instant::now(),
            ms,
            statement_ms: ms,
            part: 0,
            spent_in: None,
            own: true,
        };
        (self.budget.replace(own), self.runner.bounds.timeout_ms)
    }

    /// Put the counts' time back as it was before [`Counter::on_own_time`].
    fn on_the_counts_time(&mut self, was: (Option<Budget>, u64)) {
        self.budget = was.0;
        self.runner.bounds.timeout_ms = was.1;
    }

    /// Whether the time for the counts is spent: what is read after it is
    /// not a count and is not shown as one.
    fn spent(&self) -> bool {
        self.budget.as_ref().is_some_and(|b| b.spent_in.is_some())
    }

    /// The next part of [`PARTS`] is being counted.
    fn enter(&mut self, part: &str) {
        if let Some(b) = &mut self.budget {
            b.part = PARTS.iter().position(|p| *p == part).unwrap_or(b.part);
        }
    }

    /// What the time left uncounted: the part it ran out in and every part
    /// after it.
    fn unavailable(&self) -> Option<Unavailable> {
        let b = self.budget.as_ref()?;
        let from = b.spent_in?;
        Some(Unavailable {
            code: "timeout".to_string(),
            parts: PARTS[from..].iter().map(|p| p.to_string()).collect(),
            budget_ms: b.ms,
            why: format!(
                "the counts ran past {} ms and were stopped; the document is valid, and a job runs it under a job's time",
                b.ms
            ),
        })
    }

    /// The stages of a set from its last relation through every `where`
    /// clause, counted in one statement (2026-11-13). Counted a stage at a
    /// time, each stage is the whole set read again under one clause more,
    /// so a set of four clauses cost its question five times over. Here
    /// the set is read once without its `where`: a binding says how many
    /// of the clauses, in their order, each row meets (its depth), the rows
    /// are grouped by subject and the subjects by the deepest of their
    /// rows, and the stage after clause `i` is the rows of depth `i` or
    /// more and the subjects with such a row. For the answer's set the
    /// same pass counts, per clause, the rows its field is unknown on
    /// among the rows the clause stopped.
    ///
    /// `names` is the set, and after it the other sets the same read
    /// counts: sets of the same rows ([`plain`] sets of one grain), each
    /// with a depth of its own, so a document of three such sets reads
    /// the rows once and not three times.
    ///
    /// Every stage is the count its own statement gives: a row reaches a
    /// stage exactly where it meets every clause up to it, a clause it
    /// does not meet (false or unknown) ends its depth, and the bindings
    /// come before `where` in a set, so none of them reads fewer rows
    /// here. What a count level statement holds back is held back the
    /// same way, from each stage's own document as the caller's scope
    /// validates it ([`shown`]); the pass itself reads under a scope that
    /// holds nothing back and returns only the counts.
    ///
    /// None where the set is not one a pass can count ([`one_pass`]),
    /// where the pass's document does not validate or its statement fails
    /// (the stages are then counted one at a time, as before, which
    /// answers or fails as it always did), and where the time for the
    /// counts ran out, which the counter then says. A set after the first
    /// whose own stages do not validate is left out, to be refused in its
    /// own turn.
    fn pass(
        &mut self,
        registry: &mut Registry,
        ask: &Ask,
        names: &[String],
    ) -> Result<Option<Vec<(String, Pass)>>, RunError> {
        // The answer's set: the rows a clause's field is unknown on, among
        // the rows of the stage before the clause, as the drops count them.
        // Counted here where the clause holds the field itself against a
        // value (`=`, `in`, `has` or an order): a row whose field is
        // unknown never meets such a clause, so the unknown rows are among
        // those the clause stopped, and a row's depth says which those
        // are. Any other clause keeps its own count.
        struct Unknown {
            stage: usize,
            path: String,
            /// What its own document holds back; none where that document
            /// is refused, which the drops answer as no rows.
            flags: Option<(bool, bool)>,
        }
        struct Member {
            name: String,
            wheres: Vec<Clause>,
            /// What each stage's own document holds back.
            flags: Vec<(bool, bool)>,
            unknown: Vec<Unknown>,
            /// By clause, which of `unknown` counts it.
            asked: Vec<Option<usize>>,
            /// The binding that holds a row's depth in this set.
            depth: String,
        }
        let Some(host) = names.first() else {
            return Ok(None);
        };
        let Some(set) = ask.sets.get(host).filter(|s| one_pass(s)) else {
            return Ok(None);
        };
        let path = answer_path(ask);
        let subjects = set.grain != Grain::Cohort;
        let mut taken: BTreeSet<String> = set
            .bind
            .names()
            .map(str::to_string)
            .chain(set.near.iter().map(|n| n.as_.clone()))
            .chain(set.attach.iter().map(|a| a.as_.clone()))
            .chain(set.has.iter().filter_map(|h| h.as_.clone()))
            .collect();
        let mut members: Vec<Member> = Vec::new();
        for (m, name) in names.iter().enumerate() {
            let Some(one) = ask.sets.get(name).filter(|s| one_pass(s)) else {
                return Ok(None);
            };
            let clauses = one.where_.len();
            // each stage's own document says what is held back of its count
            let mut flags: Vec<(bool, bool)> = Vec::with_capacity(clauses + 1);
            let mut refused = None;
            for step in std::iter::once(before_where(one)).chain((0..clauses).map(Step::Where)) {
                let v = variant(ask, name, &step, Level::Count);
                match validate(&v, self.names, self.scope) {
                    Ok(vv) => {
                        flags.push((vv.quasi_sets.contains(name), vv.small_cells.contains(name)));
                    }
                    Err(e) => {
                        refused = Some(e);
                        break;
                    }
                }
            }
            match refused {
                Some(e) if m == 0 => return Err(AskError::Invalid(e).into()),
                Some(_) => continue,
                None => {}
            }
            let mut unknown: Vec<Unknown> = Vec::new();
            let mut asked: Vec<Option<usize>> = vec![None; clauses];
            if path.contains(name) {
                let all = steps(one);
                for (w, c) in one.where_.iter().enumerate() {
                    let this = format!("where {}", clause_text(c));
                    let position = all.iter().position(|(_, l)| *l == this).unwrap_or(0);
                    let previous = position
                        .checked_sub(1)
                        .map(|q| all[q].0.clone())
                        .unwrap_or(Step::Source);
                    let mut paths = BTreeSet::new();
                    paths_in(c, &mut paths);
                    let (Some(p), Some(stage)) = (paths.iter().next(), stage_of(one, &previous))
                    else {
                        continue;
                    };
                    let stops = matches!(
                        c.op.as_str(),
                        "=" | "in" | "has" | ">" | ">=" | "<" | "<="
                    ) && matches!(c.args.first(), Some(Arg::Clause(f)) if f.op == "field" && f.ref_name() == Some(p.as_str()));
                    if !stops || stage >= clauses {
                        continue;
                    }
                    if let Some(k) = unknown.iter().position(|u| u.stage == stage) {
                        // the same clause written twice is counted once
                        asked[w] = (unknown[k].path == *p).then_some(k);
                        continue;
                    }
                    let mut v = variant(ask, name, &previous, Level::Count);
                    if let Some(s) = v.sets.get_mut(name) {
                        s.where_
                            .push(Clause::new("is_null").arg(Arg::Clause(Clause::field(p))));
                    }
                    let flags = validate(&v, self.names, self.scope)
                        .ok()
                        .map(|vv| (vv.quasi_sets.contains(name), vv.small_cells.contains(name)));
                    asked[w] = Some(unknown.len());
                    unknown.push(Unknown {
                        stage,
                        path: p.clone(),
                        flags,
                    });
                }
            }
            let mut depth = if m == 0 {
                "stage_depth".to_string()
            } else {
                format!("stage_depth_{m}")
            };
            while taken.contains(&depth) {
                depth.push('_');
            }
            taken.insert(depth.clone());
            members.push(Member {
                name: name.clone(),
                wheres: one.where_.clone(),
                flags,
                unknown,
                asked,
                depth,
            });
        }
        // The set without its `where`, each row with one number for each
        // set counted: its depth, the clauses it meets in their order
        // before the first it does not; or, where that clause's field is
        // unknown on the row and the drops ask, the depth written below
        // zero (`-depth - 1`). One binding read once, so each clause is
        // held against a row once.
        let mut doc = variant(ask, host, &Step::Where(set.where_.len() - 1), Level::Record);
        let (by_row, by_subject, by_depth) = (
            format!("{host}__rows"),
            format!("{host}__subjects"),
            format!("{host}__depths"),
        );
        if [&by_row, &by_subject, &by_depth]
            .iter()
            .any(|n| doc.sets.contains_key(*n))
        {
            return Ok(None);
        }
        {
            let s = doc.sets.get_mut(host).expect("the set of the pass");
            s.where_.clear();
            // only the bindings a clause reads, by itself or through
            // another: no binding chooses a row, so the rest count nothing
            let mut read: BTreeSet<String> = BTreeSet::new();
            for c in &members[0].wheres {
                paths_in(c, &mut read);
            }
            let reads = |read: &BTreeSet<String>, b: &str| {
                read.iter()
                    .any(|p| p == b || p.strip_prefix(b).is_some_and(|r| r.starts_with('.')))
            };
            loop {
                let before = read.len();
                for (b, c) in &s.bind.0 {
                    if reads(&read, b) {
                        paths_in(c, &mut read);
                    }
                }
                if read.len() == before {
                    break;
                }
            }
            s.bind.0.retain(|(b, _)| reads(&read, b));
            for member in &members {
                let mut met = Arg::Int(member.wheres.len() as i64);
                for (i, c) in member.wheres.iter().enumerate().rev() {
                    let stopped = match member.unknown.iter().find(|u| u.stage == i) {
                        Some(u) => {
                            let is_null =
                                Clause::new("is_null").arg(Arg::Clause(Clause::field(&u.path)));
                            Arg::Clause(case(
                                is_null,
                                Arg::Int(-(i as i64) - 1),
                                Arg::Int(i as i64),
                            ))
                        }
                        None => Arg::Int(i as i64),
                    };
                    met = Arg::Clause(case(c.clone(), met, stopped));
                }
                let Arg::Clause(met) = met else {
                    return Ok(None);
                };
                s.bind.0.push((member.depth.clone(), met));
            }
        }
        // the rows of each number, per subject; for a set with no subjects
        // that is the whole of the pass
        let depths = || members.iter().map(|m| Clause::field(&m.depth));
        let mut rows_of = Set::at(Grain::Group);
        rows_of.group = Some(GroupSpec {
            of: host.clone(),
            by: subjects
                .then(|| Clause::field("subject.id"))
                .into_iter()
                .chain(depths())
                .collect(),
        });
        doc.sets.insert(by_row.clone(), rows_of);
        let mut columns: Vec<Clause> = depths().collect();
        columns.push(Clause::field("_rows"));
        doc.out.set.clone_from(&by_row);
        if subjects {
            // per subject and set: its deepest row, its rows of each depth
            // or more, and its rows a clause's field is unknown on
            let real = |depth: &str| {
                let number = || Arg::Clause(Clause::field(depth));
                let below = Clause::new("-")
                    .arg(Arg::Clause(Clause::new("-").arg(Arg::Int(0)).arg(number())))
                    .arg(Arg::Int(1));
                case(
                    Clause::new(">=").arg(number()).arg(Arg::Int(0)),
                    number(),
                    Arg::Clause(below),
                )
            };
            let rows = || Arg::Clause(Clause::field("_rows"));
            let mut per = Set::at(Grain::Group);
            per.group = Some(GroupSpec {
                of: by_row.clone(),
                by: vec![Clause::field("subject.id")],
            });
            // and the subjects by the deepest of their rows in each set
            let mut outer = Set::at(Grain::Group);
            let sum = |of: &str| over("sum", &by_subject, Clause::field(of));
            columns = Vec::new();
            let mut counts: Vec<Clause> = Vec::new();
            let mut tops: Vec<Clause> = Vec::new();
            for (m, member) in members.iter().enumerate() {
                let top = format!("top{m}");
                per.bind
                    .0
                    .push((top.clone(), over("max", &by_row, real(&member.depth))));
                tops.push(Clause::field(&top));
                for j in 0..=member.wheres.len() {
                    let reached = Clause::new(">=")
                        .arg(Arg::Clause(real(&member.depth)))
                        .arg(Arg::Int(j as i64));
                    let n = format!("n{m}_{j}");
                    per.bind.0.push((
                        n.clone(),
                        over("sum", &by_row, case(reached, rows(), Arg::Int(0))),
                    ));
                    let total = format!("s{m}_{j}");
                    outer.bind.0.push((total.clone(), sum(&n)));
                    counts.push(Clause::field(&total));
                }
                for (k, u) in member.unknown.iter().enumerate() {
                    let is = Clause::new("=")
                        .arg(Arg::Clause(Clause::field(&member.depth)))
                        .arg(Arg::Int(-(u.stage as i64) - 1));
                    let z = format!("z{m}_{k}");
                    per.bind.0.push((
                        z.clone(),
                        over("sum", &by_row, case(is, rows(), Arg::Int(0))),
                    ));
                    let y = format!("y{m}_{k}");
                    outer.bind.0.push((y.clone(), sum(&z)));
                    counts.push(Clause::field(&y));
                    let any = Clause::new(">")
                        .arg(Arg::Clause(Clause::field(&z)))
                        .arg(Arg::Int(0));
                    let u = format!("u{m}_{k}");
                    outer.bind.0.push((
                        u.clone(),
                        over("sum", &by_subject, case(any, Arg::Int(1), Arg::Int(0))),
                    ));
                    counts.push(Clause::field(&u));
                }
            }
            outer.group = Some(GroupSpec {
                of: by_subject.clone(),
                by: tops.clone(),
            });
            columns.extend(tops);
            columns.push(Clause::field("_rows"));
            columns.extend(counts);
            doc.sets.insert(by_subject, per);
            doc.sets.insert(by_depth.clone(), outer);
            doc.out.set = by_depth;
        }
        doc.out.columns = columns;
        // the pass reads under a scope that holds nothing back; what each
        // stage shows is decided above, from its own document
        let whole = Scope {
            federated: false,
            classes: self
                .scope
                .classes
                .iter()
                .copied()
                .chain([Class::QuasiIdentifying, Class::Sensitive])
                .collect(),
            unsealed: self.scope.unsealed,
        };
        let Ok(vv) = validate(&doc, self.names, &whole) else {
            return Ok(None);
        };
        let answered = match self.answer(registry, &doc, &vv) {
            Ok(Some((_, a))) if !a.truncated && !a.rows_held => a,
            // the time ran out (the counter says so), or the statement
            // failed: nothing of the pass is a count
            _ => return Ok(None),
        };
        // by set: rows of depth `j` or more, and the subjects with such a
        // row; and the rows and subjects of each unknown field
        struct Sums {
            rows: Vec<i64>,
            who: Vec<i64>,
            null_rows: Vec<i64>,
            null_who: Vec<i64>,
        }
        let mut sums: Vec<Sums> = members
            .iter()
            .map(|m| Sums {
                rows: vec![0; m.wheres.len() + 1],
                who: vec![0; m.wheres.len() + 1],
                null_rows: vec![0; m.unknown.len()],
                null_who: vec![0; m.unknown.len()],
            })
            .collect();
        for r in &answered.rows {
            let cell = |i: usize| r.opt_int(2 + i).ok().flatten();
            let Some(n) = cell(members.len()) else {
                return Ok(None);
            };
            // the counts follow the depths and the rows, set by set
            let mut at = members.len() + 1;
            for (m, member) in members.iter().enumerate() {
                let Some(top) = cell(m) else {
                    return Ok(None);
                };
                let of = &mut sums[m];
                if subjects {
                    for j in 0..=member.wheres.len() {
                        let Some(reached) = cell(at) else {
                            return Ok(None);
                        };
                        at += 1;
                        of.rows[j] += reached;
                        if top >= j as i64 {
                            of.who[j] += n;
                        }
                    }
                    for k in 0..member.unknown.len() {
                        let (Some(y), Some(u)) = (cell(at), cell(at + 1)) else {
                            return Ok(None);
                        };
                        at += 2;
                        of.null_rows[k] += y;
                        of.null_who[k] += u;
                    }
                } else {
                    // a set with no subjects: each number with its rows
                    let real = if top >= 0 { top } else { -top - 1 };
                    for j in 0..=member.wheres.len() {
                        if real >= j as i64 {
                            of.rows[j] += n;
                            of.who[j] += n;
                        }
                    }
                    if let Some(k) = member
                        .unknown
                        .iter()
                        .position(|u| top == -(u.stage as i64) - 1)
                    {
                        of.null_rows[k] += n;
                        of.null_who[k] += n;
                    }
                }
            }
        }
        Ok(Some(
            members
                .iter()
                .zip(&sums)
                .map(|(member, of)| {
                    let nulls = member
                        .asked
                        .iter()
                        .map(|k| {
                            k.map(|k| match member.unknown[k].flags {
                                Some((quasi, small)) => {
                                    shown(of.null_rows[k], of.null_who[k], quasi, small).rows
                                }
                                None => Some(0),
                            })
                        })
                        .collect();
                    let stages = member
                        .flags
                        .iter()
                        .enumerate()
                        .map(|(j, (quasi, small))| shown(of.rows[j], of.who[j], *quasi, *small))
                        .collect();
                    (member.name.clone(), Pass { stages, nulls })
                })
                .collect(),
        ))
    }

    /// A count level variant's rows and subjects, as the ask answers them
    /// under the caller's scope.
    ///
    /// The statement that counts them is the variant without the bindings
    /// nothing in it reads, and without the sets nothing reads then
    /// ([`lean`]): no binding chooses a row, so the count is the same, and
    /// a stage that stops before the clause a binding was written for does
    /// not make it (a signature for every candidate of a pick, a hidden
    /// group for a `same` the stage has not reached). As in a pass, what
    /// the count shows is decided from the variant as it was written,
    /// validated under the caller's scope; the lean one is read under a
    /// scope that holds nothing back and the hold-back applied to what it
    /// counts ([`shown`]'s rule).
    fn count(&mut self, registry: &mut Registry, ask: &Ask) -> Result<Count, RunError> {
        let v = validate(ask, self.names, self.scope).map_err(AskError::Invalid)?;
        let quasi = v.quasi_sets.contains(&ask.out.set);
        if self.lean
            && let Some(count) = self.count_lean(registry, ask, &v)?
        {
            return Ok(count);
        }
        if self.spent() {
            return Ok(Count::default());
        }
        let Some((_, a)) = self.answer(registry, ask, &v)? else {
            return Ok(Count::default());
        };
        let row = a.rows.first();
        let cell = |i: usize| -> Result<Option<i64>, RunError> {
            Ok(match row {
                Some(r) => r.opt_int(i)?,
                None => Some(0),
            })
        };
        Ok(Count {
            rows: cell(0)?,
            subjects: cell(1)?,
            quasi,
        })
    }

    /// [`Counter::count`] by the lean statement; none where the variant
    /// has nothing to drop, is of a set whose count is not a plain count
    /// of rows and subjects, or where the lean one does not validate or
    /// answer, and then the variant is counted as it is written.
    fn count_lean(
        &mut self,
        registry: &mut Registry,
        ask: &Ask,
        written: &Validated,
    ) -> Result<Option<Count>, RunError> {
        let Some(set) = ask.sets.get(&ask.out.set) else {
            return Ok(None);
        };
        let plain = matches!(
            set.grain,
            Grain::Cohort
                | Grain::Subject
                | Grain::Session
                | Grain::Stack
                | Grain::Instance
                | Grain::Event
        ) && set.algebra.is_none();
        let Some(doc) = lean(ask).filter(|_| plain) else {
            return Ok(None);
        };
        let whole = Scope {
            federated: false,
            classes: self
                .scope
                .classes
                .iter()
                .copied()
                .chain([Class::QuasiIdentifying, Class::Sensitive])
                .collect(),
            unsealed: self.scope.unsealed,
        };
        let Ok(vv) = validate(&doc, self.names, &whole) else {
            return Ok(None);
        };
        let answered = match self.answer(registry, &doc, &vv) {
            Ok(Some((_, a))) if !a.truncated && !a.rows_held => a,
            _ => return Ok(None),
        };
        let Some(row) = answered.rows.first() else {
            return Ok(None);
        };
        let (Some(rows), Some(subjects)) = (row.opt_int(0)?, row.opt_int(1)?) else {
            return Ok(None);
        };
        let quasi = written.quasi_sets.contains(&ask.out.set);
        let small = written.small_cells.contains(&ask.out.set);
        let who = if set.grain == Grain::Cohort {
            rows
        } else {
            subjects
        };
        let held =
            (small && rows != 0 && rows < MEASURE_K) || (quasi && who != 0 && who < MEASURE_K);
        Ok(Some(Count {
            rows: (!held).then_some(rows),
            subjects: (!held).then_some(subjects),
            quasi,
        }))
    }

    /// The subject keys of a record level variant, bounded by the cap,
    /// none where a quasi identifying field chose fewer than
    /// [`crate::validate::MEASURE_K`] subjects below detail quasi, whose
    /// count is then held back as a count level variant's is.
    fn keys(&mut self, registry: &mut Registry, ask: &Ask) -> Result<(Count, Vec<i64>), RunError> {
        let v = validate(ask, self.names, self.scope).map_err(AskError::Invalid)?;
        let quasi = v.quasi_sets.contains(&ask.out.set);
        let Some((_, a)) = self.answer(registry, ask, &v)? else {
            return Ok((Count::default(), Vec::new()));
        };
        let mut keys: Vec<i64> = a
            .rows
            .iter()
            .filter_map(|r| {
                r.opt_int(1)
                    .ok()
                    .flatten()
                    .or_else(|| r.opt_int(0).ok().flatten())
            })
            .collect();
        keys.sort_unstable();
        keys.dedup();
        let (rows, subjects) = (a.rows.len() as i64, keys.len() as i64);
        // a list held back whole (small lists at plain, the ruling of
        // 2026-10-13) read no row: its count is held, never none
        if a.rows_held || (quasi && subjects > 0 && subjects < crate::validate::MEASURE_K) {
            return Ok((
                Count {
                    rows: None,
                    subjects: None,
                    quasi,
                },
                Vec::new(),
            ));
        }
        Ok((
            Count {
                rows: Some(rows),
                subjects: Some(subjects),
                quasi,
            },
            keys,
        ))
    }
}

/// Diagnose a document: its issues when invalid or when the compiler
/// refuses it (no query), else the funnel and the counts.
#[allow(clippy::too_many_arguments)]
pub fn diagnose(
    registry: &mut Registry,
    ask: Ask,
    repairs: Vec<Repair>,
    names: &dyn Names,
    scope: &Scope,
    scheme: &Scheme,
    bounds: Bounds,
    with_keys: bool,
    reader: Option<&mut Store>,
) -> Result<Diagnosis, RunError> {
    diagnose_within(
        registry, ask, repairs, names, scope, scheme, bounds, with_keys, reader, None,
    )
}

/// [`diagnose`] with a time for all its counts together, `budget_ms`
/// (2026-11-13). A funnel is a count for each stage of each set, and each
/// had the whole of `bounds.timeout_ms`, so a document whose statement is
/// slow took that time once per stage and then failed as a whole, valid or
/// not. With a budget, each statement runs under what is left of it, nothing
/// more is counted once it is spent, and the diagnosis says so in
/// `unavailable` rather than failing: whether a document is valid never
/// waits for a slow statement.
#[allow(clippy::too_many_arguments)]
pub fn diagnose_within(
    registry: &mut Registry,
    ask: Ask,
    repairs: Vec<Repair>,
    names: &dyn Names,
    scope: &Scope,
    scheme: &Scheme,
    bounds: Bounds,
    with_keys: bool,
    reader: Option<&mut Store>,
    budget_ms: Option<u64>,
) -> Result<Diagnosis, RunError> {
    diagnose_as(
        registry,
        ask,
        repairs,
        names,
        scope,
        scheme,
        bounds,
        with_keys,
        reader,
        budget_ms,
        true,
        &mut [],
    )
}

/// [`diagnose_within`] with connections to count beside the reader's own
/// (2026-11-14). The stages of a set through its `where` are one
/// statement, and every stage after them is a statement of its own that
/// makes the sets it reads again: a question of two picks, two attaches,
/// a `has` and a `same` is a dozen statements that each make the picks,
/// 15 s one after another where the question itself takes 3. They do not
/// depend on each other, so here they are run at the same time, one on
/// each of `beside` and one on the reader, and the diagnosis reads what
/// they answered ([`Ahead`]): the same statements, the same numbers. The
/// time for the counts is the time on the clock. With no connection
/// beside it is [`diagnose_within`].
#[allow(clippy::too_many_arguments)]
pub fn diagnose_beside(
    registry: &mut Registry,
    ask: Ask,
    repairs: Vec<Repair>,
    names: &dyn Names,
    scope: &Scope,
    scheme: &Scheme,
    bounds: Bounds,
    with_keys: bool,
    reader: Option<&mut Store>,
    budget_ms: Option<u64>,
    beside: &mut [Store],
) -> Result<Diagnosis, RunError> {
    diagnose_as(
        registry, ask, repairs, names, scope, scheme, bounds, with_keys, reader, budget_ms, true,
        beside,
    )
}

/// [`diagnose_within`] with every stage counted by a statement of its own,
/// as all were before a set's `where` stages were counted in one pass
/// (`Counter::pass`): what the pass is held to, stage for stage, by the
/// tests and by the scale fixture.
#[allow(clippy::too_many_arguments)]
pub fn diagnose_by_stage(
    registry: &mut Registry,
    ask: Ask,
    repairs: Vec<Repair>,
    names: &dyn Names,
    scope: &Scope,
    scheme: &Scheme,
    bounds: Bounds,
    with_keys: bool,
    reader: Option<&mut Store>,
    budget_ms: Option<u64>,
) -> Result<Diagnosis, RunError> {
    diagnose_as(
        registry,
        ask,
        repairs,
        names,
        scope,
        scheme,
        bounds,
        with_keys,
        reader,
        budget_ms,
        false,
        &mut [],
    )
}

#[allow(clippy::too_many_arguments)]
fn diagnose_as(
    registry: &mut Registry,
    ask: Ask,
    repairs: Vec<Repair>,
    names: &dyn Names,
    scope: &Scope,
    scheme: &Scheme,
    bounds: Bounds,
    with_keys: bool,
    mut reader: Option<&mut Store>,
    budget_ms: Option<u64>,
    in_one_pass: bool,
    beside: &mut [Store],
) -> Result<Diagnosis, RunError> {
    let cost = cost_of(&ask);
    // the diagnosis compiles what it counts, so what the compiler refuses
    // is refused before anything is counted, as what the validator refuses
    // is: a clause the validator passed and the compiler refused, a
    // `bucket` bound without its unit, failed a count, and the draft door
    // answered a bare 500 (2026-10-12)
    let unreadable = crate::run::not_compilable(registry, &ask, names, scope, scheme);
    let prepared = match prepare(ask, names, scope) {
        Ok(p) => p,
        Err(AskError::Invalid(issues)) => return Ok(Diagnosis::refused(issues, repairs, cost)),
        Err(e) => return Err(e.into()),
    };
    if !unreadable.is_empty() {
        return Ok(Diagnosis::refused(unreadable, repairs, cost));
    }
    let mut ask = prepared.ask;
    let warnings = prepared.validated.warnings.clone();
    let inlined = inline_selections(registry, &mut ask)?;
    let validated = if inlined.is_empty() {
        prepared.validated
    } else {
        validate(&ask, names, scope).map_err(AskError::Invalid)?
    };
    // Where there are connections to count beside this one, the statements
    // are listed first, run at the same time, and the diagnosis then reads
    // what they answered ([`Ahead`]). A diagnosis that lists keys counts
    // one statement at a time, and so does the reference path.
    let mut started = Instant::now();
    // the session cache is brought up to date once for the question, by
    // whichever pass first compiles a statement that reads it
    let sessions_fresh = crate::run::Fresh::default();
    // A count of nothing is explained first ([`explain_first`]): the stack
    // sets the answer cannot do without are counted before the funnel, by
    // the passes the funnel would run for them, which it then does not run
    // again. With connections beside the reader's own those passes are
    // listed and run at the same time, as the funnel's statements are.
    let mut early = Early::default();
    if in_one_pass && !with_keys {
        let mut ahead = Ahead::None;
        if !beside.is_empty() {
            let mut listed = Ahead::Listed(Vec::new());
            // what the listing comes to is not the early pass: it read
            // noughts
            let _ = explain_first(
                registry,
                &ask,
                &validated,
                names,
                scope,
                scheme,
                bounds,
                lend(&mut reader),
                None,
                &mut listed,
                &sessions_fresh,
                &mut Early::default(),
            );
            if let Ahead::Listed(jobs) = listed
                && !jobs.is_empty()
            {
                let own: &mut Store = match lend(&mut reader) {
                    Some(r) => r,
                    None => registry.store(),
                };
                ahead = Ahead::Had(run_ahead(
                    jobs,
                    own,
                    beside,
                    bounds,
                    budget_ms.map(|ms| (started, ms)),
                ));
            }
        }
        let took = explain_first(
            registry,
            &ask,
            &validated,
            names,
            scope,
            scheme,
            bounds,
            lend(&mut reader),
            budget_ms.map(|ms| (started, ms)),
            &mut ahead,
            &sessions_fresh,
            &mut early,
        )?;
        // the clauses left out to explain a count of nothing ran on a time
        // of their own: the counts have theirs as if those had not run
        started += took;
    }
    let mut ahead = Ahead::None;
    if in_one_pass && !with_keys && !beside.is_empty() {
        let mut listed = Ahead::Listed(Vec::new());
        // what the listing comes to is not the diagnosis: it read noughts
        let _ = counted(
            registry,
            &ask,
            &validated,
            repairs.clone(),
            warnings.clone(),
            cost.clone(),
            names,
            scope,
            scheme,
            bounds,
            with_keys,
            lend(&mut reader),
            None,
            in_one_pass,
            &mut listed,
            &sessions_fresh,
            &early,
        );
        if let Ahead::Listed(jobs) = listed {
            let own: &mut Store = match lend(&mut reader) {
                Some(r) => r,
                None => registry.store(),
            };
            ahead = Ahead::Had(run_ahead(
                jobs,
                own,
                beside,
                bounds,
                budget_ms.map(|ms| (started, ms)),
            ));
        }
    }
    counted(
        registry,
        &ask,
        &validated,
        repairs,
        warnings,
        cost,
        names,
        scope,
        scheme,
        bounds,
        with_keys,
        reader,
        budget_ms.map(|ms| (started, ms)),
        in_one_pass,
        &mut ahead,
        &sessions_fresh,
        &early,
    )
}

/// What the passes counted of the sets of a document.
#[derive(Clone, Default)]
struct Passes {
    /// By set: what a pass counted of it, none where it counted nothing.
    passed: BTreeMap<String, Option<Pass>>,
    /// Whether sets of the same rows are no longer counted together: a
    /// pass over several did not answer.
    alone: bool,
    /// By set the answer reads its rows through: the rows each of its
    /// clauses' fields is unknown on.
    path_nulls: BTreeMap<String, Vec<Option<Option<i64>>>>,
}

/// The rows a set holds with one clause left out, as [`emptied_by`]
/// counted them: by the set, the set the clause is written in and the
/// clause's place there. None is a count held back, of a set with rows.
type LeftOut = BTreeMap<(String, String, usize), Option<i64>>;

/// What a diagnosis found out before its funnel ([`explain_first`]).
#[derive(Default)]
struct Early {
    /// The passes of the stack sets the answer cannot do without, which
    /// the funnel reads and does not run again.
    passes: Passes,
    /// The zero row explanation, where one of those sets holds no row.
    zero_rows: Option<String>,
    /// The clause that emptied it, where one did.
    warnings: Vec<Issue>,
    /// The counts those warnings came from.
    left_out: LeftOut,
}

/// The sets one pass counts with `name`: itself, and, where it reads the
/// rows of its grain as they are ([`plain`]), every other set of the same
/// rows that no pass has counted and none of `taken` holds. The pass
/// answers a row for each mix of depths its subjects have, at most the
/// product of the sets' stages: sets are added while that stays a short
/// answer, and the rest are counted by a later pass.
fn counted_together(
    ask: &Ask,
    order: &[String],
    name: &str,
    set: &Set,
    passes: &Passes,
    taken: &BTreeSet<String>,
) -> Vec<String> {
    let mut together = vec![name.to_string()];
    if !passes.alone && plain(set) {
        let mut mixes = set.where_.len() + 1;
        for other in order {
            let Some(o) = ask.sets.get(other) else {
                continue;
            };
            if other == name
                || other.contains("__")
                || passes.passed.contains_key(other)
                || taken.contains(other)
                || o.grain != set.grain
                || !plain(o)
                || !one_pass(o)
                || mixes * (o.where_.len() + 1) > TOGETHER
            {
                continue;
            }
            mixes *= o.where_.len() + 1;
            together.push(other.clone());
        }
    }
    together
}

/// One pass over the sets given, the first of them the set it is run for,
/// and what it counted kept by set. Sets that do not count together are
/// counted each by itself from then on.
fn run_pass(
    counter: &mut Counter<'_>,
    registry: &mut Registry,
    ask: &Ask,
    path: &[String],
    mut together: Vec<String>,
    passes: &mut Passes,
) -> Result<(), RunError> {
    let Some(name) = together.first().cloned() else {
        return Ok(());
    };
    let mut counted = counter.pass(registry, ask, &together)?;
    if counted.is_none() && together.len() > 1 && !counter.spent() {
        // the sets do not count together: each by itself
        passes.alone = true;
        together.truncate(1);
        counted = counter.pass(registry, ask, &together)?;
    }
    passes.passed.insert(name, None);
    let counted = counted.unwrap_or_default();
    let (sets, shared) = PASSED.get();
    PASSED.set((
        sets + counted.len(),
        shared + if counted.len() > 1 { counted.len() } else { 0 },
    ));
    for (of, pass) in counted {
        if path.contains(&of) {
            passes.path_nulls.insert(of.clone(), pass.nulls.clone());
        }
        passes.passed.insert(of, Some(pass));
    }
    Ok(())
}

/// The stack sets the answer cannot do without: where one of them holds
/// no row, the answer holds none. They are the stack sets among the
/// answer's set, the sets it is drawn `from` or is `of`, each set one of
/// those reads through `has` with a least of one or more, and theirs in
/// turn. A `has` with a most alone, with a least of nought or with a
/// least no number says, or one that only counts (`as`), asks for no row,
/// and a group or the result of an algebra is not followed: of those
/// nothing is said.
fn needed_sets(ask: &Ask) -> BTreeSet<String> {
    let mut seen = vec![ask.out.set.clone()];
    let mut at = 0;
    while at < seen.len() {
        if let Some(set) = ask
            .sets
            .get(&seen[at])
            .filter(|s| s.algebra.is_none() && s.group.is_none())
        {
            let from = match &set.from {
                Some(Src::Set(s)) => Some(s.clone()),
                _ => None,
            };
            let asked = set.has.iter().filter(|h| {
                let least = match &h.min {
                    Some(crate::ast::IntSpec::Literal(n)) => Some(*n),
                    Some(crate::ast::IntSpec::Param(p)) => p
                        .ref_name()
                        .and_then(|n| ask.params.get(n))
                        .and_then(|d| d.value.as_ref())
                        .and_then(Value::as_i64),
                    None => None,
                };
                least.is_some_and(|n| n >= 1)
            });
            let read = from
                .into_iter()
                .chain(set.of.clone())
                .chain(asked.map(|h| h.set.clone()));
            for r in read {
                if !seen.contains(&r) && ask.sets.contains_key(&r) {
                    seen.push(r);
                }
            }
        }
        at += 1;
    }
    seen.into_iter()
        .filter(|n| !n.contains("__") && ask.sets.get(n).is_some_and(|s| s.grain == Grain::Stack))
        .collect()
}

/// A count of nothing, explained before the funnel.
///
/// The zero row explanation and [`emptied_by`] were worked out last, from
/// a funnel counted whole, and the funnel of a session set that reads
/// several stack sets through `has` makes those sets again for every one
/// of its stages: at the size of a real registry it does not end in the
/// time a draft has, and the two things a count of nothing most needs
/// never came.
///
/// So the stack sets the answer cannot do without ([`needed_sets`]) are
/// counted first, by the passes the funnel runs for them: each pass is the
/// one the funnel would run, for the sets it would count together, in the
/// order it would reach them, and what it counted is kept
/// ([`Early::passes`]), so the funnel reads it and runs no statement for
/// those sets. A diagnosis that has the time for everything runs the
/// statements it always ran, these first.
///
/// Where one of those sets holds rows before its `where` and none after
/// it, the answer is known to hold none: the zero row explanation names
/// the first of its clauses that kept no row, in the sentence the funnel
/// gives, and [`emptied_by`] is run for it at once, on the counts of the
/// pass and on a time of its own, which the caller gives back to the
/// counts. Both are served whether or not the funnel ends in time, and
/// whether or not the passes left any of it: the funnel is cut as it
/// always was, and says so. Where the time ran out in one of the passes,
/// the sets counted before it are read all the same.
///
/// Nothing is said where the pass cannot say it as the funnel would: of a
/// set no pass counts (one with no `where`, or one whose `where` reads
/// the rows around its own), of a set that is empty before its `where`
/// and has a relation of its own (the stage that emptied it is one the
/// pass does not count), and of a set a quasi identifying field chose the
/// rows of, whose counts the funnel may hold back. The funnel goes on as
/// before for those, and so it does where keys are asked or every stage
/// is counted by its own statement, which have no pass to read.
#[allow(clippy::too_many_arguments)]
fn explain_first(
    registry: &mut Registry,
    ask: &Ask,
    validated: &Validated,
    names: &dyn Names,
    scope: &Scope,
    scheme: &Scheme,
    bounds: Bounds,
    reader: Option<&mut Store>,
    budget: Option<(Instant, u64)>,
    ahead: &mut Ahead,
    sessions_fresh: &crate::run::Fresh,
    early: &mut Early,
) -> Result<Duration, RunError> {
    let needed = needed_sets(ask);
    if needed.is_empty() {
        return Ok(Duration::ZERO);
    }
    let mut counter = Counter {
        runner: Runner {
            names,
            scheme,
            bounds,
            reader,
            unsealed: scope.unsealed,
            sessions_fresh,
        },
        names,
        scope,
        lean: true,
        ahead,
        budget: budget.map(|(started, ms)| Budget {
            started,
            ms,
            statement_ms: bounds.timeout_ms,
            part: 0,
            spent_in: None,
            own: false,
        }),
    };
    let path = answer_path(ask);
    // The passes, in the order the funnel reaches them. A pass that counts
    // none of the sets needed is left to the funnel, and the sets it will
    // count there are kept out of the passes run here (`later`), so every
    // pass counts the sets it would have counted.
    let mut later: BTreeSet<String> = BTreeSet::new();
    for name in &validated.order {
        if needed
            .iter()
            .all(|n| early.passes.passed.contains_key(n) || later.contains(n))
        {
            break;
        }
        let Some(set) = ask.sets.get(name) else {
            continue;
        };
        if name.contains("__")
            || set.grain != Grain::Stack
            || early.passes.passed.contains_key(name)
            || later.contains(name)
        {
            continue;
        }
        let together = counted_together(ask, &validated.order, name, set, &early.passes, &later);
        if !together.iter().any(|n| needed.contains(n)) {
            later.extend(together);
            continue;
        }
        run_pass(
            &mut counter,
            registry,
            ask,
            &path,
            together,
            &mut early.passes,
        )?;
        // the time ran out in this pass: the sets counted before it are
        // still read, since a set found empty is empty whatever the rest
        if counter.spent() {
            break;
        }
    }
    if matches!(counter.ahead, Ahead::Listed(_)) {
        return Ok(Duration::ZERO);
    }
    // the stages the passes counted, as the funnel keys them, of the sets
    // needed whose counts the funnel shows as the pass has them
    let mut stage_counts = StageCounts::new();
    let mut empty: Vec<&String> = Vec::new();
    for name in &validated.order {
        let (Some(set), Some(Some(pass))) = (ask.sets.get(name), early.passes.passed.get(name))
        else {
            continue;
        };
        if !needed.contains(name)
            || pass.stages.len() != set.where_.len() + 1
            || pass.stages.iter().any(|c| c.quasi || c.rows.is_none())
        {
            continue;
        }
        let Some((_, before)) = steps(set)
            .into_iter()
            .find(|(s, _)| *s == before_where(set))
        else {
            continue;
        };
        let labels = std::iter::once(before).chain(
            set.where_
                .iter()
                .map(|c| format!("where {}", clause_text(c))),
        );
        let stages: Vec<(String, Count)> = labels.zip(pass.stages.iter().copied()).collect();
        for (label, count) in &stages {
            stage_counts.insert((name.clone(), label.clone()), (count.rows, count.subjects));
        }
        // the first stage that kept no row
        let Some(at) = stages
            .iter()
            .position(|(_, c)| c.rows == Some(0) && c.subjects == Some(0))
        else {
            continue;
        };
        // a set empty before its `where` came to nothing somewhere the
        // pass did not count: at a relation of its own, or in the set it
        // is drawn from or is of, which says so itself where it can. Only
        // a set that reads the rows of its grain as they are is empty at
        // its source, the stage the funnel names too
        if at == 0
            && (before_where(set) != Step::Source
                || matches!(&set.from, Some(Src::Set(_)))
                || set.of.is_some())
        {
            continue;
        }
        empty.push(name);
        if early.zero_rows.is_none() {
            early.zero_rows = Some(format!(
                "no {} of {} survives {}; everything after it is empty",
                set.grain.name(),
                name,
                stages[at].0
            ));
        }
    }
    // the clause that emptied a set, for the sets found empty, in the
    // order the answer reads them
    //
    // On a time of their own. The passes above may have taken all the time
    // the counts had, and at the size of a real registry they do: the
    // clauses were then never left out, and a count of nothing came with
    // the step that emptied the set and without the clause that did. Each
    // clause left out has [`EMPTIED_STATEMENT_MS`], whatever is left of
    // the counts' time, and the time they take is given back to the counts
    // by the caller. A diagnosis with no time for its counts has none here
    // either: its statements run under their own bound, as they did.
    let mut took = Duration::ZERO;
    if !empty.is_empty() {
        let sets: Vec<String> = path.iter().filter(|p| empty.contains(p)).cloned().collect();
        let own_time = counter.budget.is_some();
        let began = Instant::now();
        early.warnings = emptied_by(
            &mut counter,
            registry,
            ask,
            &sets,
            &stage_counts,
            &mut early.left_out,
            own_time,
        );
        if own_time {
            took = began.elapsed();
        }
    }
    Ok(took)
}

/// A reborrow of the door's reader for one more use.
#[allow(clippy::needless_option_as_deref)]
fn lend<'b>(reader: &'b mut Option<&mut Store>) -> Option<&'b mut Store> {
    reader.as_deref_mut()
}

/// The counts of a diagnosis whose document is valid: the funnel, the
/// drops, the ties and the coarse dates.
#[allow(clippy::too_many_arguments)]
fn counted(
    registry: &mut Registry,
    ask: &Ask,
    validated: &Validated,
    repairs: Vec<Repair>,
    warnings: Vec<Issue>,
    cost: Cost,
    names: &dyn Names,
    scope: &Scope,
    scheme: &Scheme,
    bounds: Bounds,
    with_keys: bool,
    reader: Option<&mut Store>,
    budget: Option<(Instant, u64)>,
    in_one_pass: bool,
    ahead: &mut Ahead,
    sessions_fresh: &crate::run::Fresh,
    early: &Early,
) -> Result<Diagnosis, RunError> {
    let mut counter = Counter {
        runner: Runner {
            names,
            scheme,
            bounds,
            reader,
            unsealed: scope.unsealed,
            sessions_fresh,
        },
        names,
        scope,
        lean: in_one_pass,
        ahead,
        budget: budget.map(|(started, ms)| Budget {
            started,
            ms,
            statement_ms: bounds.timeout_ms,
            part: 0,
            spent_in: None,
            own: false,
        }),
    };
    // the funnel, set by set in topological order, stage by stage
    let mut funnel = Vec::new();
    let mut stage_counts: BTreeMap<(String, String), (Option<i64>, Option<i64>)> = BTreeMap::new();
    // the sets whose last stage is held back: a set that narrows one, or
    // reads below it, starts from the same rows and holds its source too
    let mut last_held: BTreeSet<String> = BTreeSet::new();
    // what a pass over a set the answer reads its rows through counted of
    // the rows each of its clauses' fields is unknown on, by set and clause
    let path = answer_path(ask);
    // what a pass counted of each set: to begin with, the sets counted
    // ahead of the funnel ([`explain_first`]), which are not counted again
    let mut passes = early.passes.clone();
    for name in &validated.order {
        if name.contains("__") {
            continue;
        }
        let Some(set) = ask.sets.get(name) else {
            continue;
        };
        if set.grain == Grain::Group {
            continue;
        }
        // the subjects of the stage before, as shown
        let mut before: Option<i64> = None;
        let from_held = matches!(&set.from, Some(Src::Set(x)) if last_held.contains(x))
            || set.of.as_ref().is_some_and(|o| last_held.contains(o));
        let mut held_last = false;
        for (step, label) in steps(set) {
            // the stages one pass counts, counted when the first of them
            // is reached, so the stages before it are counted first; with
            // them the stages of every later set of the same rows
            let stage = stage_of(set, &step).filter(|_| in_one_pass && !with_keys);
            if stage.is_some() && !passes.passed.contains_key(name) {
                let together =
                    counted_together(ask, &validated.order, name, set, &passes, &BTreeSet::new());
                run_pass(&mut counter, registry, ask, &path, together, &mut passes)?;
            }
            let counted =
                stage.and_then(|j| passes.passed.get(name)?.as_ref()?.stages.get(j).copied());
            let (mut count, mut keys) = if let Some(count) = counted {
                (count, Vec::new())
            } else if with_keys {
                let v = variant(ask, name, &step, Level::Record);
                counter.keys(registry, &v)?
            } else {
                let v = variant(ask, name, &step, Level::Count);
                (counter.count(registry, &v)?, Vec::new())
            };
            // the time for the counts is spent: this stage and every one
            // after it is not counted, and is not a stage of the funnel
            if counter.spent() {
                break;
            }
            // record 55 K7, small counts at plain (the ruling of
            // 2026-10-12): a stage a quasi identifying field chose that
            // drops fewer than MEASURE_K subjects from the stage before it
            // is held back, since the two counts would say the few dropped
            let k = crate::validate::MEASURE_K;
            let dropped = before.zip(count.subjects).map(|(b, s)| b - s);
            let source_held = step == Step::Source && from_held;
            if count.quasi && (source_held || dropped.is_some_and(|d| d > 0 && d < k)) {
                count.rows = None;
                count.subjects = None;
                keys = Vec::new();
            }
            let held_back =
                (count.quasi && count.subjects.is_none()).then(crate::validate::held_count_why);
            before = count.subjects;
            held_last = held_back.is_some();
            stage_counts.insert((name.clone(), label.clone()), (count.rows, count.subjects));
            funnel.push(Stage {
                set: name.clone(),
                grain: set.grain.name().to_string(),
                stage: label,
                rows: count.rows,
                subjects: count.subjects,
                on_path: matches!(set.grain, Grain::Cohort | Grain::Subject | Grain::Session),
                keys,
                held_back,
            });
        }
        if held_last {
            last_held.insert(name.clone());
        }
    }
    // the where clauses of the answer's set, and of each set it reads its
    // rows through: before, after and the nulls
    counter.enter("drops");
    let mut drops = Vec::new();
    for on in &path {
        let Some(set) = ask.sets.get(on) else {
            continue;
        };
        if on.contains("__") || set.grain == Grain::Group {
            continue;
        }
        let no_nulls = Vec::new();
        let nulls_of = passes.path_nulls.get(on).unwrap_or(&no_nulls);
        let all = steps(set);
        for (w, c) in set.where_.iter().enumerate() {
            let this = format!("where {}", clause_text(c));
            let position = all.iter().position(|(_, l)| *l == this).unwrap_or(0);
            let before_label = position
                .checked_sub(1)
                .map(|p| all[p].1.clone())
                .unwrap_or_else(|| "source".into());
            let before = stage_counts
                .get(&(on.clone(), before_label))
                .map_or(Some(0), |c| c.0);
            let after = stage_counts
                .get(&(on.clone(), this.clone()))
                .map_or(Some(0), |c| c.0);
            let mut paths = BTreeSet::new();
            paths_in(c, &mut paths);
            let nulls = match paths.iter().next() {
                Some(_) if nulls_of.get(w).is_some_and(Option::is_some) => {
                    nulls_of[w].unwrap_or(Some(0))
                }
                Some(p) => {
                    // the set as it stands before this clause, plus "the
                    // field is unknown"
                    let previous = position
                        .checked_sub(1)
                        .map(|q| all[q].0.clone())
                        .unwrap_or(Step::Source);
                    let mut v = variant(ask, on, &previous, Level::Count);
                    if let Some(s) = v.sets.get_mut(on) {
                        s.where_.push(
                            Clause::new("is_null").arg(crate::ast::Arg::Clause(Clause::field(p))),
                        );
                    }
                    counter.count(registry, &v).map_or(Some(0), |c| c.rows)
                }
                None => Some(0),
            };
            drops.push(Drop {
                set: on.clone(),
                clause: this,
                before,
                after,
                nulls,
            });
        }
    }
    // ties per pick
    counter.enter("ties");
    let mut ties = Vec::new();
    for (name, set) in &ask.sets {
        if name.contains("__") || set.pick.is_none() {
            continue;
        }
        let mut v = keys_level(ask, name);
        for r in readers_of(ask, name) {
            v.sets.remove(&r);
        }
        v.out.columns = vec![Clause::field("pick.tied")];
        let vv = validate(&v, names, scope).map_err(AskError::Invalid)?;
        let quasi = vv.quasi_sets.contains(name);
        let Some((_, a)) = counter.answer(registry, &v, &vv)? else {
            break;
        };
        let tied = a
            .rows
            .iter()
            .filter(|r| r.opt_int(2).ok().flatten() == Some(1))
            .count() as i64;
        // record 55 K7, small counts at plain: a count of the rows a quasi
        // identifying field chose
        let small = a.rows_held || (quasi && tied > 0 && tied < crate::validate::MEASURE_K);
        ties.push((name.clone(), (!small).then_some(tied)));
    }
    // rows coarser than a day, per dated set with a precision
    counter.enter("coarse");
    let mut coarse = Vec::new();
    for name in &validated.order {
        let Some(set) = ask.sets.get(name) else {
            continue;
        };
        if name.contains("__") || set.grain != Grain::Event {
            continue;
        }
        let mut v = count_level(ask, name);
        for r in readers_of(ask, name) {
            v.sets.remove(&r);
        }
        if let Some(s) = v.sets.get_mut(name) {
            s.where_.push(
                Clause::new("<>")
                    .arg(crate::ast::Arg::Clause(Clause::field("precision")))
                    .arg(crate::ast::Arg::Text("day".into())),
            );
        }
        let rows = counter.count(registry, &v)?.rows;
        if rows != Some(0) {
            coarse.push((name.clone(), rows));
        }
    }
    // a filter on a date difference written the wrong way round
    let mut warnings = warnings;
    warnings.extend(reversed_dates(&mut counter, registry, ask, &stage_counts)?);
    // a filter on one value of an axis that left most rows with its
    // siblings. Not where the caller asked for keys: a stage's rows are
    // then the keys listed, cut at the cap of a list, and the warning would
    // hold a capped count against the whole count of each sibling.
    if !with_keys {
        warnings.extend(narrow_values(
            &mut counter,
            registry,
            ask,
            &validated.order,
            &stage_counts,
        ));
        // a stack set two of its clauses emptied, one of them often
        // written in a set it is drawn from. The counts the early pass
        // made for it are read and not made again; and what the early
        // pass found is served where the time did not reach this far
        let mut left_out = early.left_out.clone();
        let found = emptied_by(
            &mut counter,
            registry,
            ask,
            &path,
            &stage_counts,
            &mut left_out,
            false,
        );
        let first: Vec<Issue> = early
            .warnings
            .iter()
            .filter(|w| !found.contains(w))
            .cloned()
            .collect();
        warnings.extend(found);
        warnings.extend(first);
        // people a default clause left out of a group or a count of them
        warnings.extend(people_dropped(ask, &repairs, &stage_counts));
    }
    // unresolved values
    let mut unresolved = Vec::new();
    for (name, decl) in &ask.values {
        if let Some(shape) = crate::values::shape(registry.store(), &decl.upload)
            .map_err(|e| RunError::Message(e.to_string()))?
        {
            unresolved.push(json!({"values": name, "upload": decl.upload, "shape": shape}));
        }
    }
    // the zero row explanation, in domain words. The answer's rows are
    // those of the last stage the funnel counted of its set, in the order
    // of the stages: read from the counts keyed by a stage's name, the last
    // was the name that sorts last, and `source` sorts after every `has`,
    // so a session set that came to nothing at a `has` read the rows it
    // started from and a count of nothing explained nothing.
    let answer_rows = funnel
        .iter()
        .rfind(|s| s.set == ask.out.set)
        .map(|s| s.rows);
    let zero_rows = match answer_rows {
        Some(Some(0)) => funnel
            .iter()
            .find(|s| s.subjects == Some(0) && s.rows == Some(0))
            .map(|s| {
                format!(
                    "no {} of {} survives {}; everything after it is empty",
                    s.grain, s.set, s.stage
                )
            })
            .or_else(|| Some(format!("{} answers with no rows", ask.out.set))),
        // the answer has rows, and nothing is said of a zero
        Some(Some(_)) => None,
        // the funnel did not reach the answer's set, or its count is held:
        // what the early pass found is what is known
        _ => early.zero_rows.clone(),
    };
    let mut next = Vec::new();
    if zero_rows.is_some() {
        next.push("POST /api/ask/options on the set named, for a move that widens it".into());
    }
    if !warnings.is_empty() {
        next.push("read the warnings; a selection_outdated warning carries an update move".into());
    }
    // what the time left uncounted is said, and a part it cut is left empty
    // rather than shown half counted; the funnel keeps its counted stages
    let unavailable = counter.unavailable();
    if let Some(u) = &unavailable {
        let cut = |part: &str| u.parts.iter().any(|p| p == part);
        if cut("drops") {
            drops.clear();
        }
        if cut("ties") {
            ties.clear();
        }
        if cut("coarse") {
            coarse.clear();
        }
        next.push(job_next(None));
    }
    Ok(Diagnosis {
        valid: true,
        issues: Vec::new(),
        repairs,
        warnings,
        zero_rows,
        drops,
        ties,
        unresolved,
        coarse,
        cost,
        funnel,
        by: by_set(),
        groups: Vec::new(),
        next,
        unavailable,
    })
}

/// The rows and the subjects each stage of the funnel kept, by set and
/// stage.
type StageCounts = BTreeMap<(String, String), (Option<i64>, Option<i64>)>;

/// What the warning `people_dropped_by_default` says to do (2026-12-06).
pub const PEOPLE_DROPPED_NEXT: &str = "count the people at the subject grain (data_tier tells who holds usable images), or name every kind of image in the stack set";

/// The sets an answer reaches its rows through: its own, the child of each
/// group, the sets each is drawn from or is of, each set one reads through
/// `has`, and an algebra's operands, and theirs in turn.
fn reached(ask: &Ask) -> Vec<String> {
    let mut out = vec![ask.out.set.clone()];
    let mut at = 0;
    while at < out.len() {
        if let Some(set) = ask.sets.get(&out[at]) {
            let mut read: Vec<String> = Vec::new();
            if let Some(Src::Set(s)) = &set.from {
                read.push(s.clone());
            }
            read.extend(set.of.clone());
            read.extend(set.group.as_ref().map(|g| g.of.clone()));
            read.extend(set.has.iter().map(|h| h.set.clone()));
            read.extend(set.algebra.iter().flat_map(|a| a.sets.clone()));
            for r in read {
                if !out.contains(&r) && ask.sets.contains_key(&r) {
                    out.push(r);
                }
            }
        }
        at += 1;
    }
    out
}

/// The set and the place in its `where` of a clause a repair added, from
/// the repair's path: `sets.<set>.where[i]`, or a pipeline's stage, which
/// desugar names `p<n>` where it has no name of its own.
fn added_at(path: &str) -> Option<(String, usize)> {
    let (set, place) = path.rsplit_once(".where[")?;
    let place: usize = place.strip_suffix(']')?.parse().ok()?;
    let set = match set.strip_prefix("sets.") {
        Some(name) => name.to_string(),
        None => {
            let i: usize = set
                .strip_prefix("pipeline[")?
                .strip_suffix(']')?
                .parse()
                .ok()?;
            format!("p{}", i + 1)
        }
    };
    Some((set, place))
}

/// 2026-12-06 (Nima: "It is important we do not double count subject"):
/// a group or a count that reaches its people through a stack set whose
/// clause on an axis the reading added by default (a repair of kind
/// `default`), where that clause left out people: those whose stacks in
/// the set are all of kinds the default does not count (reformats, scouts,
/// working scans), so a whole site whose members hold only reformats
/// shows no row. The people are the set's subjects at the stage before the
/// clause less those after it, as the funnel counted them; nothing is said
/// where it dropped none, where either count is held back, or where the
/// funnel did not reach the clause.
fn people_dropped(ask: &Ask, repairs: &[Repair], stage_counts: &StageCounts) -> Vec<Issue> {
    let grouped = ask
        .sets
        .get(&ask.out.set)
        .is_some_and(|s| s.group.is_some());
    if !grouped && ask.out.level != Level::Count {
        return Vec::new();
    }
    let reach = reached(ask);
    let mut out: Vec<Issue> = Vec::new();
    for r in repairs {
        let Some(read) = r.read.as_ref().filter(|read| read.kind == "default") else {
            continue;
        };
        let Some((name, place)) = added_at(&r.path) else {
            continue;
        };
        let Some(set) = ask.sets.get(&name) else {
            continue;
        };
        if set.grain != Grain::Stack || !reach.contains(&name) {
            continue;
        }
        let all = steps(set);
        // the clause as the repair wrote it, at its place, or wherever the
        // set holds it now
        let wanted = |c: &Clause| {
            c.op == "in"
                && matches!(c.args.first(), Some(Arg::Clause(a)) if a.op == "axis" && a.ref_name() == Some(read.axis.as_str()))
        };
        let Some(clause) = set
            .where_
            .get(place)
            .filter(|c| wanted(c))
            .or_else(|| set.where_.iter().find(|c| wanted(c)))
        else {
            continue;
        };
        let label = format!("where {}", clause_text(clause));
        let Some(at) = all.iter().position(|(_, l)| *l == label) else {
            continue;
        };
        let Some((_, before_label)) = at.checked_sub(1).and_then(|b| all.get(b)) else {
            continue;
        };
        let subjects = |stage: &str| {
            stage_counts
                .get(&(name.clone(), stage.to_string()))
                .and_then(|c| c.1)
        };
        let (Some(before), Some(after)) = (subjects(before_label), subjects(&label)) else {
            continue;
        };
        if after >= before {
            continue;
        }
        let dropped = before - after;
        let kinds = read
            .as_values
            .as_ref()
            .map(|v| v.join(" and "))
            .unwrap_or_else(|| read.as_value.clone());
        out.push(Issue {
            code: Code::PeopleDroppedByDefault,
            path: format!("sets.{name}"),
            message: format!(
                "{name} keeps only the images a question counts by default ({} {kinds}), \
                 which no clause of the question named: {dropped} of the {before} people with \
                 stacks in it hold only other kinds of image (a reformat, a scout, a working scan) \
                 and are left out of this answer",
                read.axis
            ),
            next: PEOPLE_DROPPED_NEXT.to_string(),
            dropped: Some(dropped),
        });
    }
    out
}

/// The functions that answer how far apart two dates are, the first less
/// the second.
const GAPS: [&str; 3] = ["days_between", "months_between", "years_between"];

/// Where the date difference a `where` clause holds to a bound is written.
enum Gap {
    /// In the clause itself, as its argument at this place.
    Here(usize),
    /// In a binding the clause reads by name: of this set, or of the set
    /// named, which this one is drawn from.
    Bound(String, String),
}

/// A `where` clause that keeps the rows whose date difference is at least,
/// or more than, a positive bound: where the difference is written, and
/// the function that makes it. None for any other clause.
fn gap_filter(ask: &Ask, set_name: &str, set: &Set, c: &Clause) -> Option<(Gap, String)> {
    let (value, bound) = match c.op.as_str() {
        ">" | ">=" => (0, 1),
        "<" | "<=" => (1, 0),
        _ => return None,
    };
    let positive = match c.args.get(bound)? {
        Arg::Int(n) => *n > 0,
        Arg::Number(n) => *n > 0.0,
        Arg::Clause(p) if p.op == "param" => ask
            .params
            .get(p.ref_name()?)
            .and_then(|d| d.value.as_ref())
            .and_then(Value::as_f64)
            .is_some_and(|n| n > 0.0),
        _ => false,
    };
    let Arg::Clause(x) = c.args.get(value)? else {
        return None;
    };
    if !positive || c.args.len() != 2 {
        return None;
    }
    if GAPS.contains(&x.op.as_str()) {
        return Some((Gap::Here(value), x.op.clone()));
    }
    let name = x.ref_name().filter(|_| x.op == "field")?;
    // the binding is this set's, or passed on by the set it is drawn from;
    // one a `where` of that set reads is left, since the other way round
    // would change the rows that set keeps as well
    let (mut owner, mut of) = (set_name, set);
    for _ in 0..8 {
        if let Some(made) = of.bind.get(name) {
            let read_there = owner != set_name
                && of.where_.iter().any(|w| {
                    let mut paths = BTreeSet::new();
                    paths_in(w, &mut paths);
                    paths.contains(name)
                });
            return (GAPS.contains(&made.op.as_str()) && !read_there).then(|| {
                (
                    Gap::Bound(owner.to_string(), name.to_string()),
                    made.op.clone(),
                )
            });
        }
        let Some(Src::Set(from)) = &of.from else {
            return None;
        };
        owner = from;
        of = ask.sets.get(from)?;
    }
    None
}

/// A date difference written the wrong way round. `days_between(a, b)` is
/// `a` less `b`, so with the earlier date first every difference is
/// nought or less, a filter for at least so many days keeps nothing, and
/// nothing in the counts says why. For each `where` clause that holds a
/// date difference (`days_between`, `months_between`, `years_between`,
/// written in the clause, bound in the same set, or bound in a set this
/// one is drawn from) above a positive bound
/// and keeps no row, the same stage is counted once more with the two
/// dates the other way round, and where that keeps rows the clause is
/// warned about, with the order to write.
///
/// The second count is run only for a stage that kept nothing. A stage of
/// a set the funnel counts is known from the funnel; a group set has no
/// stages there, so a group set with such a clause costs one count of the
/// stage. While the statements are being listed to run ahead every count
/// reads nought, so nothing but a group's stage is asked for then, and the
/// second count is run in its turn. A count held back warns of nothing,
/// and the time these counts run past is not taken from the parts counted
/// before them.
fn reversed_dates(
    counter: &mut Counter<'_>,
    registry: &mut Registry,
    ask: &Ask,
    stage_counts: &StageCounts,
) -> Result<Vec<Issue>, RunError> {
    let mut found = Vec::new();
    if counter.spent() {
        return Ok(found);
    }
    let listing = matches!(counter.ahead, Ahead::Listed(_));
    for (name, set) in &ask.sets {
        if name.contains("__") {
            continue;
        }
        for (i, c) in set.where_.iter().enumerate() {
            let Some((gap, function)) = gap_filter(ask, name, set, c) else {
                continue;
            };
            let step = Step::Where(i);
            let kept = if set.grain == Grain::Group {
                let v = variant(ask, name, &step, Level::Count);
                counter.count(registry, &v)?.rows
            } else {
                stage_counts
                    .get(&(name.clone(), format!("where {}", clause_text(c))))
                    .and_then(|c| c.0)
            };
            if listing || kept != Some(0) || counter.spent() {
                continue;
            }
            let mut v = variant(ask, name, &step, Level::Count);
            let swapped = match &gap {
                Gap::Here(at) => v.sets.get_mut(name).and_then(|s| {
                    match s.where_.get_mut(i)?.args.get_mut(*at)? {
                        Arg::Clause(x) => Some(x),
                        _ => None,
                    }
                }),
                Gap::Bound(owner, b) => v
                    .sets
                    .get_mut(owner)
                    .and_then(|s| s.bind.0.iter_mut().find(|(n, _)| n == b).map(|(_, x)| x)),
            };
            match swapped {
                Some(x) if x.args.len() == 2 => x.args.swap(0, 1),
                _ => continue,
            }
            if counter.count(registry, &v)?.rows.is_some_and(|n| n > 0) {
                let at = match &gap {
                    Gap::Here(_) => format!("sets.{name}.where[{i}]"),
                    Gap::Bound(owner, b) => format!("sets.{owner}.bind.{b}"),
                };
                found.push(Issue {
                    code: Code::ReversedDates,
                    path: format!("sets.{name}.where[{i}]"),
                    message: format!(
                        "this filter keeps no rows, and with the two dates the other way round it keeps some: {function}(a, b) is a minus b: put the later date first"
                    ),
                    next: format!("swap the two dates of the {function} at {at}"),
                    dropped: None,
                });
            }
        }
    }
    // these counts are a hint: the time they ran past is not the counts'
    if let Some(b) = &mut counter.budget {
        b.spent_in = None;
    }
    Ok(found)
}

/// A value filter is warned about where it keeps less than one row in
/// this many of the rows its set holds without it.
pub const NARROW_KEPT_ONE_IN: i64 = 5;

/// How many times the rows a value filter kept its siblings must hold for
/// the filter to be warned about.
pub const NARROW_FACTOR: i64 = 3;

/// The most value filters of one document that are measured: one
/// statement each.
pub const NARROW_CLAUSES: usize = 3;

/// The most sibling values a warning names, the largest first.
pub const NARROW_NAMED: usize = 3;

/// The most clauses of one document that are left out, one at a time, to
/// find the clause that emptied a set ([`emptied_by`]): one statement each.
pub const EMPTIED_CLAUSES: usize = 4;

/// The time one clause left out has to be counted in, in milliseconds,
/// where the clauses are left out on a time of their own
/// ([`explain_first`]): a count of one stack set, which is short beside a
/// funnel. [`EMPTIED_CLAUSES`] of them are the most a diagnosis waits for.
pub const EMPTIED_STATEMENT_MS: u64 = 3_000;

thread_local! {
    /// The clauses left out that run past their cap on this thread, where
    /// a test names some ([`emptied_past_cap`]), and how many were left
    /// out on a time of their own since it did.
    static EMPTIED_PAST: std::cell::Cell<(u32, u32)> = const { std::cell::Cell::new((0, 0)) };
}

/// A cap a test can hold: of the clauses left out on a time of their own
/// on this thread from now on, the ones `past` names run past their cap
/// before they start, the first by its lowest bit, the second by the next,
/// and so on. Nought names none. No door calls it.
#[doc(hidden)]
pub fn emptied_past_cap(past: u32) {
    EMPTIED_PAST.with(|c| c.set((past, 0)));
}

/// The time the next clause left out on a time of its own has, in
/// milliseconds: [`EMPTIED_STATEMENT_MS`], or none where a test said this
/// one runs past its cap.
fn emptied_statement_ms() -> u64 {
    let (past, seen) = EMPTIED_PAST.get();
    EMPTIED_PAST.set((past, seen + 1));
    if seen < u32::BITS && past & (1 << seen) != 0 {
        0
    } else {
        EMPTIED_STATEMENT_MS
    }
}

/// A `where` clause that keeps the stacks holding one of the values of an
/// axis it writes out (`=`, `has`, or `in` with a list): the axis, its
/// names, and the identities of the values kept. None for any other
/// clause, and where a value is a parameter or no value of the axis.
pub(crate) fn value_filter(
    c: &Clause,
    names: &dyn Names,
) -> Option<(String, crate::validate::AxisNames, Vec<String>)> {
    if !matches!(c.op.as_str(), "=" | "has" | "in") || c.args.len() != 2 {
        return None;
    }
    let Some(Arg::Clause(l)) = c.args.first() else {
        return None;
    };
    if l.op != "axis" || !l.opts.is_empty() {
        return None;
    }
    let axis = l.ref_name()?;
    let literal = |a: &Arg| match a {
        Arg::Text(t) => Some(t.clone()),
        Arg::Int(n) => Some(n.to_string()),
        Arg::Number(n) => Some(n.to_string()),
        _ => None,
    };
    let written: Vec<String> = match c.args.get(1)? {
        Arg::List(items) => items.iter().map(literal).collect::<Option<_>>()?,
        other => vec![literal(other)?],
    };
    let of = names.axis_names(axis)?;
    let mut kept: Vec<String> = Vec::new();
    for w in &written {
        let id = of.named(w)?.id.clone();
        if !kept.contains(&id) {
            kept.push(id);
        }
    }
    (!kept.is_empty()).then(|| (axis.to_string(), of, kept))
}

/// Whether a set, or a set it is drawn from, holds a `where` clause that
/// keeps values of a coarse axis which between them cover every one of
/// `kept`, the values of the finer axis another clause keeps.
pub(crate) fn narrowed_on_purpose(
    ask: &Ask,
    name: &str,
    kin: &crate::validate::AxisKin,
    kept: &[String],
    names: &dyn Names,
) -> bool {
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut at = Some(name);
    while let Some(n) = at {
        if !seen.insert(n) {
            break;
        }
        let Some(set) = ask.sets.get(n) else {
            break;
        };
        for c in &set.where_ {
            let Some((axis, _, coarse)) = value_filter(c, names) else {
                continue;
            };
            let covered = kin.wider.iter().any(|w| {
                w.axis == axis
                    && kept.iter().all(|k| {
                        w.values
                            .iter()
                            .any(|(v, covers)| coarse.contains(v) && covers.contains(k))
                    })
            });
            if covered {
                return true;
            }
        }
        at = match &set.from {
            Some(Src::Set(from)) => Some(from.as_str()),
            _ => None,
        };
    }
    false
}

/// A count as a person reads it: 4210 as 4,210.
fn grouped_digits(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    if n < 0 { format!("-{out}") } else { out }
}

/// Words joined as a list is said: a, b and c.
fn listed(words: &[String], last: &str) -> String {
    match words {
        [] => String::new(),
        [one] => one.clone(),
        [most @ .., end] => format!("{} {last} {end}", most.join(", ")),
    }
}

/// The rows of a stack set as it stands after `step`, by the value each
/// holds on `axis`: one statement, a group of the set keyed by the axis,
/// read under the caller's own scope, so a count the engine holds back of
/// a group's answer is held back here as well and comes as none. A key is
/// the value's identity, the text a row holds where no value of the axis
/// stores it, and none for the stacks with no value. None where the
/// statement was not run or did not answer: the counts are a hint, and a
/// hint that cannot be counted is not given.
fn rows_by_value(
    counter: &mut Counter<'_>,
    registry: &mut Registry,
    ask: &Ask,
    set: &str,
    step: &Step,
    axis: &str,
    of: &crate::validate::AxisNames,
) -> Option<Vec<(Option<String>, Option<i64>)>> {
    let mut v = variant(ask, set, step, Level::Count);
    let by = format!("{set}__values");
    if v.sets.contains_key(&by) {
        return None;
    }
    let mut group = Set::at(Grain::Group);
    group.group = Some(GroupSpec {
        of: set.to_string(),
        by: vec![Clause::new("axis").arg(Arg::Text(axis.to_string()))],
    });
    v.sets.insert(by.clone(), group);
    v.out.set = by;
    v.out.level = Level::Aggregate;
    v.out.columns = vec![Clause::field(axis), Clause::field("_rows")];
    let vv = validate(&v, counter.names, counter.scope).ok()?;
    let (_, a) = counter.answer(registry, &v, &vv).ok()??;
    if a.rows_held || a.truncated {
        return None;
    }
    // the answer's own columns come after the ones every list carries
    let value_at = a.columns.iter().position(|c| c == axis)?;
    let rows_at = a.columns.iter().position(|c| c == "_rows")?;
    let mut out: Vec<(Option<String>, Option<i64>)> = Vec::new();
    for r in &a.rows {
        let key = match r.0.get(value_at)? {
            nils_registry::store::Cell::Null => None,
            nils_registry::store::Cell::Text(t) => Some(t.clone()),
            other => Some(crate::exec::render(other)),
        };
        let key = key.map(|k| {
            of.values
                .iter()
                .find(|x| of.stored(x) == k)
                .or_else(|| of.named(&k))
                .map_or(k.clone(), |x| x.id.clone())
        });
        // A count held back in the group answer ends it: the kept value is
        // small where this warning is raised, so it is often the group the
        // answer holds, with the smallest group shown beside it, and a
        // message that put the counts shown next to the funnel's would say
        // by subtraction what the answer kept apart.
        let rows = r.opt_int(rows_at).ok()??;
        match out.iter_mut().find(|(k, _)| *k == key) {
            // two spellings of one value
            Some((_, n)) => *n = n.map(|a| a + rows),
            None => out.push((key, Some(rows))),
        }
    }
    Some(out)
}

/// A filter on a value of an axis that throws away what the value's
/// siblings hold. "All brain scans" written as `body_part = brain` keeps
/// the stacks that end above the neck and drops the many a model labelled
/// brain and neck, the answer is a small share of what was meant, and
/// nothing in the counts says why. For a `where` clause of a stack set of
/// the document that keeps the stacks holding a value of an axis it
/// writes out ([`value_filter`]), the clause is measured against the set
/// it stands in: the rows the set holds with that one clause left out and
/// every other condition of the set applied, by their value of the axis.
/// What the clause kept at its own place in the list says nothing of that
/// (a clause written first is counted over everything, one written last
/// over what the others left), so the measure does not depend on where
/// the clause stands. The warning is raised where all of this holds:
///
/// - the pack declares a coarse form of the axis (`coarse_of`), and a
///   value of it covers every value the clause keeps: the siblings the
///   kept value could be mistaken for are the other values that coarse
///   value covers, and no others;
/// - of the rows the set holds without the clause, the clause keeps less
///   than one in [`NARROW_KEPT_ONE_IN`];
/// - other values of the axis hold more than half of the rows it drops
///   (the stacks with no value on the axis are no siblings);
/// - the covered siblings together hold [`NARROW_FACTOR`] times the kept
///   rows or more.
///
/// The warning names the coarse axis and value as the wider choice. An
/// axis the pack declares no coarse form of is never warned about: a
/// count alone cannot tell a value mistaken for its sibling from a value
/// that is rare, and on an axis one value dominates every filter on
/// another value would be warned about (a perfusion series beside the
/// anatomical ones). A sibling under another coarse value is another
/// thing, a spine beside a brain; the coarse axis itself has nothing
/// wider; an axis that holds several values a stack has no siblings.
///
/// A clause is measured where it bites. A set several others are drawn
/// from (`from`) often holds the value clause they share, and there the
/// fine value may keep most rows while in one of the sets drawn from it,
/// with that set's own conditions, it drops nearly all: a kind of scan the
/// fine split put under the sibling. So a clause is measured in its own
/// set and in each stack set on the answer's path that is drawn from it,
/// in one step or several: that set with the one clause left out and
/// every other condition of it applied, by the value of the axis. The
/// warning is raised for the first of them the rule holds in, once a
/// clause, at the clause's own path; the message names the set the rule
/// held in, and says where the clause is written when that is another.
///
/// A clause that carries `exact: true` says its value is meant as
/// written, and is never measured.
///
/// It costs one statement a measure, the set without the clause grouped by
/// the axis, for [`NARROW_CLAUSES`] measures of a document at most: those
/// in the sets the answer reads its rows through first, and among them
/// the sets that hold the fewest rows first, since a set that came out
/// small is the one a narrow value explains; a set drawn from another
/// holds no more rows than it, so a clause is measured in the sets drawn
/// from its own before its own. The statement is read under
/// the caller's scope: a set whose own count the funnel holds back warns
/// of nothing, and neither does a statement any of whose counts came back
/// held, so the message names no count the caller could not see. A
/// clause on a value its own set already keeps the coarse value of is a
/// narrowing written on purpose, and is left alone; and nothing is warned
/// of where the caller asked for keys, since a stage's rows are then cut
/// at the cap of a list. Nothing is counted once the time for the counts
/// is spent or while the statements are listed to run ahead, and, as for
/// [`reversed_dates`], the time these counts run past is not taken from
/// the parts counted before them. A statement that does not answer warns
/// of nothing: the document is valid either way.
fn narrow_values(
    counter: &mut Counter<'_>,
    registry: &mut Registry,
    ask: &Ask,
    order: &[String],
    stage_counts: &StageCounts,
) -> Vec<Issue> {
    let mut found = Vec::new();
    if counter.spent() || matches!(counter.ahead, Ahead::Listed(_)) {
        return found;
    }
    // The clauses to measure, each in a set it cuts: its own, and each
    // stack set on the answer's path that is drawn from its own (`from`,
    // in one step or several). With each, the rows that set holds as the
    // funnel counted them, before any pick: the count the clause's kept
    // rows must be there, and one the caller saw.
    struct Candidate<'a> {
        /// The set the clause is written in, and its place there.
        set: &'a str,
        at: usize,
        /// The set it is measured in.
        target: &'a str,
        axis: String,
        of: crate::validate::AxisNames,
        kept: Vec<String>,
        kin: crate::validate::AxisKin,
        rows: i64,
        on_path: bool,
    }
    let path = answer_path(ask);
    let mut candidates: Vec<Candidate<'_>> = Vec::new();
    for target in order {
        let target = target.as_str();
        let Some(measured) = ask.sets.get(target) else {
            continue;
        };
        if target.contains("__") || measured.grain != Grain::Stack {
            continue;
        }
        // held back, or not counted: nothing is said of the set
        let Some(rows) = rows_kept(target, measured, stage_counts) else {
            continue;
        };
        let on_path = path.iter().any(|p| p == target);
        for name in drawn_from(ask, target) {
            // a set drawn from the clause's own is measured where the
            // answer reads its rows through it, and nowhere else
            if name != target && !on_path {
                continue;
            }
            let Some(set) = ask.sets.get(name) else {
                continue;
            };
            if name.contains("__") || set.grain != Grain::Stack {
                continue;
            }
            // a set drawn from the clause's own that holds the same rows
            // adds no condition: the measure there is the one in its own
            if name != target && rows_kept(name, set, stage_counts) == Some(rows) {
                continue;
            }
            for (i, c) in set.where_.iter().enumerate() {
                // a value written as meant (`exact: true`) is on purpose
                if crate::reading::is_exact(c) {
                    continue;
                }
                let Some((axis, of, kept)) = value_filter(c, counter.names) else {
                    continue;
                };
                let kin = counter.names.axis_kin(&axis);
                // a coarse value that covers every value kept, and some
                // other value beside them: without one there is no sibling
                // to count
                let siblings_possible = kin.wider.iter().any(|w| {
                    kept.iter()
                        .all(|k| w.values.iter().any(|(_, covers)| covers.contains(k)))
                        && w.values.iter().any(|(_, covers)| {
                            covers.iter().any(|k| kept.contains(k))
                                && covers.iter().any(|k| !kept.contains(k))
                        })
                });
                if kin.multi || !siblings_possible {
                    continue;
                }
                // A set that already keeps the coarse value that covers the
                // values kept here, in a clause of its own or of a set it
                // is drawn from, narrows on purpose: "the heads, and of
                // those the brains" is what was written, and the wider
                // clause to suggest is one the set already has. Read from
                // the set measured, so a set drawn from the clause's own
                // that keeps the coarse value itself is left alone too.
                if narrowed_on_purpose(ask, target, &kin, &kept, counter.names) {
                    continue;
                }
                candidates.push(Candidate {
                    set: name,
                    at: i,
                    target,
                    axis,
                    of,
                    kept,
                    kin,
                    rows,
                    on_path,
                });
            }
        }
    }
    // the sets the answer reads its rows through first, and among them the
    // sets that hold the fewest rows; a stable sort, so the document's own
    // order decides between equals
    candidates.sort_by_key(|c| (!c.on_path, c.rows));
    // the clauses already warned of, each once, in the set where the rule
    // first held; and the statements run
    let mut warned: BTreeSet<(&str, usize)> = BTreeSet::new();
    let mut measured = 0;
    for c in &candidates {
        if measured >= NARROW_CLAUSES || counter.spent() {
            break;
        }
        let (name, i, target) = (c.set, c.at, c.target);
        if warned.contains(&(name, i)) {
            continue;
        }
        let (Some(owner), Some(set)) = (ask.sets.get(name), ask.sets.get(target)) else {
            continue;
        };
        let clause_here = &owner.where_[i];
        // the set measured with this one clause left out, every other
        // condition applied, before any pick: by the value each row holds
        let mut without = ask.clone();
        if let Some(lean) = without.sets.get_mut(name) {
            lean.where_.remove(i);
        }
        let Some(lean) = without.sets.get(target) else {
            continue;
        };
        let Some(step) = steps(lean)
            .into_iter()
            .map(|(s, _)| s)
            .rfind(|s| *s != Step::Pick)
        else {
            continue;
        };
        let other_conditions = step != Step::Source || lean.from.is_some();
        measured += 1;
        let Some(by_value) =
            rows_by_value(counter, registry, &without, target, &step, &c.axis, &c.of)
        else {
            continue;
        };
        let rows_of = |keep: &dyn Fn(Option<&String>) -> bool| -> i64 {
            by_value
                .iter()
                .filter(|(k, _)| keep(k.as_ref()))
                .filter_map(|(_, n)| *n)
                .sum()
        };
        let all = rows_of(&|_| true);
        let kept = rows_of(&|k| k.is_some_and(|k| c.kept.contains(k)));
        // the kept rows are the set's own, which the funnel showed: a
        // count that is not that one is not said
        if kept != c.rows || kept * NARROW_KEPT_ONE_IN >= all {
            continue;
        }
        let dropped = all - kept;
        let mut siblings: Vec<(String, i64)> = by_value
            .iter()
            .filter_map(|(k, n)| k.clone().zip(*n))
            .filter(|(k, n)| !c.kept.contains(k) && *n > 0)
            .collect();
        siblings.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let held: i64 = siblings.iter().map(|s| s.1).sum();
        if held * 2 <= dropped {
            continue;
        }
        let floor = NARROW_FACTOR * kept.max(1);
        // the wider choice: a coarse axis whose values cover every
        // value kept, and the siblings those values cover as well
        let wider = c.kin.wider.iter().find_map(|w| {
            let mut coarse: Vec<&(String, Vec<String>)> = Vec::new();
            for k in &c.kept {
                let covering = w.values.iter().find(|(_, covers)| covers.contains(k))?;
                if !coarse.iter().any(|c| c.0 == covering.0) {
                    coarse.push(covering);
                }
            }
            let covered: Vec<(String, i64)> = siblings
                .iter()
                .filter(|(k, _)| coarse.iter().any(|c| c.1.contains(k)))
                .cloned()
                .collect();
            (covered.iter().map(|s| s.1).sum::<i64>() >= floor).then(|| {
                (
                    w.axis.clone(),
                    coarse.iter().map(|c| c.0.clone()).collect::<Vec<_>>(),
                    coarse
                        .iter()
                        .flat_map(|c| c.1.iter().cloned())
                        .collect::<Vec<_>>(),
                    covered,
                )
            })
        });
        let Some((coarse_axis, coarse, covers, covered)) = wider else {
            continue;
        };
        let holds: Vec<String> = covered
            .iter()
            .take(NARROW_NAMED)
            .enumerate()
            .map(|(j, (k, n))| {
                let n = grouped_digits(*n);
                if j == 0 {
                    format!("{k} holds {n}")
                } else {
                    format!("{k} {n}")
                }
            })
            .collect();
        let axis_ref = Arg::Clause(Clause::new("axis").arg(Arg::Text(coarse_axis.clone())));
        let (words, clause) = match coarse.as_slice() {
            [one] => (
                format!("{coarse_axis} = {one}"),
                Clause::new("=").arg(axis_ref).arg(Arg::Text(one.clone())),
            ),
            several => (
                format!("{coarse_axis} among [{}]", several.join(", ")),
                Clause::new("in")
                    .arg(axis_ref)
                    .arg(Arg::List(several.iter().cloned().map(Arg::Text).collect())),
            ),
        };
        // never a clause the set already holds
        if owner.where_.contains(&clause) {
            continue;
        }
        // where the rule holds in a set drawn from the clause's own, the
        // message names that set and says where the clause is written
        let drawn = name != target;
        let message = format!(
            "{target}: {}{}{} keeps {} of {} {}s; {} of the rest. If any {} of {coarse_axis} is meant, write {words}, which covers {}.",
            if other_conditions {
                "with the set's other conditions, "
            } else {
                ""
            },
            clause_text(clause_here),
            if drawn {
                format!(" (written in {name}, which {target} is drawn from)")
            } else {
                String::new()
            },
            grouped_digits(kept),
            grouped_digits(all),
            set.grain.name(),
            listed(&holds, "and"),
            listed(&coarse, "or"),
            listed(&covers, "and"),
        );
        let next = format!(
            "to keep them all, write {} at sets.{name}.where[{i}]{}; where only {} is meant, change nothing",
            serde_json::to_string(&clause).unwrap_or_default(),
            if drawn {
                format!(", which {target} and every other set drawn from {name} reads")
            } else {
                String::new()
            },
            listed(&c.kept, "or"),
        );
        warned.insert((name, i));
        found.push(Issue {
            code: Code::NarrowValue,
            path: format!("sets.{name}.where[{i}]"),
            message,
            next,
            dropped: None,
        });
    }
    // these counts are a hint: the time they ran past is not the counts'
    if let Some(b) = &mut counter.budget {
        b.spent_in = None;
    }
    found
}

/// The rows a set holds before any pick, as the funnel counted them: the
/// count of its last stage that is no pick. None where that count is held
/// back or was not counted.
fn rows_kept(name: &str, set: &Set, stage_counts: &StageCounts) -> Option<i64> {
    let (_, label) = steps(set).into_iter().rfind(|(s, _)| *s != Step::Pick)?;
    stage_counts.get(&(name.to_string(), label))?.0
}

/// A set and the sets it is drawn from (`from`), nearest first: the sets
/// whose `where` clauses cut its rows.
fn drawn_from<'a>(ask: &'a Ask, name: &'a str) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    let mut at = Some(name);
    while let Some(n) = at {
        if out.contains(&n) {
            break;
        }
        let Some(set) = ask.sets.get(n) else {
            break;
        };
        out.push(n);
        at = match &set.from {
            Some(Src::Set(from)) => Some(from.as_str()),
            _ => None,
        };
    }
    out
}

/// A stack set that came to nothing because two of its clauses hold
/// together on no stack. An item of a question is often drawn from a set
/// several items share, and a clause of the shared set (`disposition =
/// acquisition`) can rule out every stack the item's own value is on (a
/// base contrast only scanner-derived stacks hold). The count is nought,
/// the zero row explanation names the clause the set came to nothing at,
/// and nothing said that the other clause, written somewhere else, is why.
///
/// For each of the sets given (the stack sets on the answer's path, or,
/// before the funnel, the sets the answer cannot do without that a pass
/// found empty, [`explain_first`]) that holds rows before its own
/// `where` and none after it, the clause it came to nothing at is the
/// first of its own clauses whose stage kept no row. The set is then
/// counted with one other clause left out at a time: each clause that
/// keeps values of an axis it writes out ([`value_filter`]), of the sets
/// it is drawn from, nearest first, and then of its own. Where exactly one
/// of the clauses left out leaves the set with rows, that clause is warned
/// of at its own path: with the set's other conditions it and the clause
/// the set came to nothing at hold together on no stack, and the message
/// says both in the document's words and how many rows the set holds
/// without it. Where none does, the set is empty for another reason, and
/// where several do no one clause is to blame: this case says nothing.
///
/// The second case is a condition the words said of every item, which the
/// author wrote on each and which holds on no row of one. Where the first
/// case said nothing of a set, the clause the set came to nothing at keeps
/// values of an axis, the same clause (the same text) is written in at
/// least one other stack set of the document that holds rows after it
/// ([`written_elsewhere`]), and the set holds rows with that clause left
/// out, the clause is warned of at its own path: written on this set as
/// on the others the message names, it holds on none of the rows the
/// set's other conditions keep. Its count is one more clause left out,
/// within [`EMPTIED_CLAUSES`]: in such a set the last statement of the
/// bound is kept for it. Not warned of: a clause written in this set
/// alone (the words put it on this item, and a count of nothing is the
/// answer), a clause whose other copies are in sets that came to nothing
/// too, and the clause a question is read with where it names no value of
/// an axis. A set gets one warning at most.
///
/// A set that is empty before any clause of its own is left: the set it
/// is drawn from came to nothing, and that set is on the answer's path and
/// is looked at itself.
///
/// It costs one statement a clause left out, [`EMPTIED_CLAUSES`] of a
/// document at most, so in a set with more value clauses than that the
/// one clause is found among those left out and the rest are not tried.
/// As for [`narrow_values`]: nothing is counted once the time for the
/// counts is spent or while the statements are listed to run ahead, the
/// time these counts run past is not taken from the parts counted before
/// them, a set whose own count the funnel holds back is not looked at,
/// and a count that comes back held is a set with rows whose number is
/// not said.
///
/// With `own_time` (the look before the funnel, [`explain_first`]) the
/// clauses are left out on a time of their own: each has
/// [`EMPTIED_STATEMENT_MS`] whatever is left of the counts' time, also
/// where that is spent, since the passes before it are what spends it at
/// the size of a real registry. Of a clause whose count runs past its cap,
/// or does not answer, it is not known whether it frees the set: the
/// others are still counted, and nothing is warned of for that set, since
/// the one that frees it may then not be the only one.
///
/// The stages are read from `stage_counts`, the funnel's or a pass's, so
/// the warning does not wait for the funnel to reach the set. Each count
/// made is kept in `counted`, and one found there is read and not made
/// again: the counts made before the funnel are the ones the look over
/// the whole path reads after it, which then costs no statement for them
/// and says what it always said.
fn emptied_by(
    counter: &mut Counter<'_>,
    registry: &mut Registry,
    ask: &Ask,
    sets: &[String],
    stage_counts: &StageCounts,
    counted: &mut LeftOut,
    own_time: bool,
) -> Vec<Issue> {
    let mut found = Vec::new();
    if (counter.spent() && !own_time) || matches!(counter.ahead, Ahead::Listed(_)) {
        return found;
    }
    let mut left_out = 0;
    'sets: for name in sets.iter().cloned() {
        let Some(set) = ask.sets.get(&name) else {
            continue;
        };
        if name.contains("__") || set.grain != Grain::Stack || set.where_.is_empty() {
            continue;
        }
        let rows_at = |label: String| stage_counts.get(&(name.clone(), label)).and_then(|c| c.0);
        // rows before its own clauses, and none after them
        let before = steps(set)
            .into_iter()
            .find(|(s, _)| *s == before_where(set))
            .and_then(|(_, label)| rows_at(label));
        if !before.is_some_and(|n| n > 0) || rows_kept(&name, set, stage_counts) != Some(0) {
            continue;
        }
        // the clause it came to nothing at
        let Some(emptied_at) = set
            .where_
            .iter()
            .position(|c| rows_at(format!("where {}", clause_text(c))) == Some(0))
        else {
            continue;
        };
        let chain = drawn_from(ask, &name);
        // the other clauses that keep values of an axis: those of the sets
        // it is drawn from first, which are not written on the item
        let mut others: Vec<(&str, usize)> = Vec::new();
        for owner in chain.iter().skip(1).chain(chain.first()) {
            let Some(of) = ask.sets.get(*owner) else {
                continue;
            };
            if owner.contains("__") || of.grain != Grain::Stack {
                continue;
            }
            for (i, c) in of.where_.iter().enumerate() {
                if (*owner == name && i == emptied_at) || value_filter(c, counter.names).is_none() {
                    continue;
                }
                others.push((*owner, i));
            }
        }
        // the other stack sets that write the very clause this set came to
        // nothing at and hold rows after it: the ground of the second
        // case below, which costs no statement to know
        let elsewhere = written_elsewhere(
            ask,
            &name,
            &set.where_[emptied_at],
            stage_counts,
            counter.names,
        );
        // each left out in turn: the rows the set then holds, none where
        // they are held back
        let mut unknown = false;
        let mut frees: Vec<(&str, usize, Option<i64>)> = Vec::new();
        for (owner, i) in others {
            if counter.spent() && !own_time {
                break 'sets;
            }
            // the bound: the one clause is looked for among those left out,
            // and where the clause the set came to nothing at is one the
            // other sets hold rows under, one statement is kept for it
            if left_out >= EMPTIED_CLAUSES - usize::from(!elsewhere.is_empty()) {
                break;
            }
            let mut without = ask.clone();
            if let Some(lean) = without.sets.get_mut(owner) {
                lean.where_.remove(i);
            }
            let Some(step) = without.sets.get(&name).and_then(|lean| {
                steps(lean)
                    .into_iter()
                    .map(|(s, _)| s)
                    .rfind(|s| *s != Step::Pick)
            }) else {
                continue;
            };
            left_out += 1;
            let rows = match rows_without(
                counter,
                registry,
                &without,
                &name,
                &step,
                (owner, i),
                counted,
                own_time,
            ) {
                Without::Rows(rows) => rows,
                Without::NotKnown => {
                    unknown = true;
                    continue;
                }
                Without::NotAnswered => continue,
                Without::Spent => break 'sets,
            };
            if rows != Some(0) {
                frees.push((owner, i, rows));
            }
        }
        // the warning names the one clause that frees the set. With a
        // clause not known, another that frees it may not be the only one:
        // nothing is said of this set, and the counts made are kept for
        // the look after the funnel, which tries that clause again where
        // the counts have time left
        if unknown {
            continue;
        }
        let grain = set.grain.name();
        let [(owner, i, rows)] = frees.as_slice() else {
            // The second case. No one other clause frees the set, and the
            // clause it came to nothing at is written on other sets too,
            // where it holds: a condition the words said of every item,
            // which on this one holds on no row. Where the set holds rows
            // without it, that is what emptied the set.
            if elsewhere.is_empty() || left_out >= EMPTIED_CLAUSES {
                continue;
            }
            if counter.spent() && !own_time {
                break 'sets;
            }
            let mut without = ask.clone();
            if let Some(lean) = without.sets.get_mut(&name) {
                lean.where_.remove(emptied_at);
            }
            let Some(step) = without.sets.get(&name).and_then(|lean| {
                steps(lean)
                    .into_iter()
                    .map(|(s, _)| s)
                    .rfind(|s| *s != Step::Pick)
            }) else {
                continue;
            };
            left_out += 1;
            let rows = match rows_without(
                counter,
                registry,
                &without,
                &name,
                &step,
                (&name, emptied_at),
                counted,
                own_time,
            ) {
                Without::Rows(rows) => rows,
                Without::NotKnown | Without::NotAnswered => continue,
                Without::Spent => break 'sets,
            };
            if rows == Some(0) {
                continue;
            }
            let that = clause_text(&set.where_[emptied_at]);
            let on = match elsewhere.as_slice() {
                [first, second, third, fourth, rest @ ..] if !rest.is_empty() => format!(
                    "{first}, {second}, {third}, {fourth} and {} more",
                    rest.len()
                ),
                all => listed(all, "and"),
            };
            let kept = "the set's other conditions keep";
            let holds = match rows {
                Some(1) => format!("does not hold on the 1 {grain} {kept}"),
                Some(n) => format!("holds on none of the {} {grain}s {kept}", grouped_digits(n)),
                None => {
                    format!("holds on none of the {grain}s {kept}, whose number is held back")
                }
            };
            found.push(Issue {
                code: Code::EmptiedBy,
                path: format!("sets.{name}.where[{emptied_at}]"),
                message: format!(
                    "{name} keeps no {grain}: {that}, written on {name} as on {on}, {holds}."
                ),
                next: format!(
                    "a condition the question's words say of all the items does not hold on {name}: leave sets.{name}.where[{emptied_at}] off {name} and say so in the answer; where the words put {that} on {name} itself, no {grain} holds it and none is the answer"
                ),
                dropped: None,
            });
            continue;
        };
        let Some(of) = ask.sets.get(*owner) else {
            continue;
        };
        let this = clause_text(&of.where_[*i]);
        let that = clause_text(&set.where_[emptied_at]);
        let inherited = *owner != name;
        // whether anything but the two clauses chooses the set's rows
        let clauses: usize = chain
            .iter()
            .filter_map(|n| ask.sets.get(*n))
            .map(|s| s.where_.len())
            .sum();
        let other_conditions = clauses > 2
            || chain.iter().filter_map(|n| ask.sets.get(*n)).any(|s| {
                !(s.near.is_empty() && s.attach.is_empty() && s.has.is_empty())
                    || matches!(&s.from, Some(src) if !matches!(src, Src::Set(_)))
            });
        let holds = match rows {
            Some(1) => format!("1 {grain}"),
            Some(n) => format!("{} {grain}s", grouped_digits(*n)),
            None => format!("{grain}s, their number held back"),
        };
        let message = format!(
            "{name} keeps no {grain}: {}{this}{} and {that} hold together on no {grain}. Without {this}, {name} holds {holds}.",
            if other_conditions {
                "with the set's other conditions, "
            } else {
                ""
            },
            if inherited {
                format!(" (written in {owner}, which {name} is drawn from)")
            } else {
                String::new()
            },
        );
        // one of the two is the clause a question is read with where it
        // names no value of the axis: what to do is to write the clause
        // the words ask for
        let by_default = crate::reading::counted_by_default(&of.where_[*i], counter.names)
            .or_else(|| crate::reading::counted_by_default(&set.where_[emptied_at], counter.names));
        let next = if let Some((axis, counted, example)) = by_default {
            format!(
                "a question counts {} of {axis} unless it says: where the words ask for another kind on {name}, write the {axis} clause they ask for in {name}, for example {example}; where they do not, no {grain} holds both and the answer stands",
                listed(&counted, "and")
            )
        } else if inherited {
            let parent = chain.get(1).copied().unwrap_or(*owner);
            format!(
                "where the question's words did not put {this} on {name}, draft {name} on its own instead of from: {parent}, with the clauses it needs and without that one; where they did, no {grain} holds both and the answer stands"
            )
        } else {
            format!(
                "where the question's words did not put {this} on {name}, leave sets.{name}.where[{i}] out; where they did, no {grain} holds both and the answer stands"
            )
        };
        found.push(Issue {
            code: Code::EmptiedBy,
            path: format!("sets.{owner}.where[{i}]"),
            message,
            next,
            dropped: None,
        });
    }
    // these counts are a hint: the time they ran past is not the counts'.
    // On a time of their own they never touched it.
    if !own_time && let Some(b) = &mut counter.budget {
        b.spent_in = None;
    }
    found
}

/// What a set holds with one clause left out ([`rows_without`]).
enum Without {
    /// The rows, none where their number is held back.
    Rows(Option<i64>),
    /// On a time of its own the count ran past its cap or did not answer:
    /// whether the clause frees the set is not known.
    NotKnown,
    /// On the counts' time the statement did not answer.
    NotAnswered,
    /// The counts' time is spent.
    Spent,
}

/// The rows `name` holds in `without`, the document with the clause `left`
/// (its set and its place there) left out: read from `counted` where the
/// count was made before, and made and kept there otherwise. On a time of
/// its own ([`emptied_by`]) the statement has its cap and nothing of the
/// counts' time, spent or not.
#[allow(clippy::too_many_arguments)]
fn rows_without(
    counter: &mut Counter<'_>,
    registry: &mut Registry,
    without: &Ask,
    name: &str,
    step: &Step,
    left: (&str, usize),
    counted: &mut LeftOut,
    own_time: bool,
) -> Without {
    let key = (name.to_string(), left.0.to_string(), left.1);
    if let Some(rows) = counted.get(&key) {
        return Without::Rows(*rows);
    }
    let v = variant(without, name, step, Level::Count);
    let was = own_time.then(|| counter.on_own_time(emptied_statement_ms()));
    let count = counter.count(registry, &v);
    let cut = counter.spent();
    if let Some(was) = was {
        counter.on_the_counts_time(was);
        let (Ok(count), false) = (count, cut) else {
            return Without::NotKnown;
        };
        counted.insert(key, count.rows);
        return Without::Rows(count.rows);
    }
    let Ok(count) = count else {
        return Without::NotAnswered;
    };
    if cut {
        return Without::Spent;
    }
    counted.insert(key, count.rows);
    Without::Rows(count.rows)
}

/// The other stack sets of a document that write the very clause `clause`
/// of `name` (the same text) and hold rows after it, by `stage_counts`:
/// none where the clause keeps no values of an axis it writes out
/// ([`value_filter`]), and none for the clause a question is read with
/// where it names no value of the axis, which is one clause at a root and
/// not a condition written on each item.
fn written_elsewhere(
    ask: &Ask,
    name: &str,
    clause: &Clause,
    stage_counts: &StageCounts,
    names: &dyn Names,
) -> Vec<String> {
    if value_filter(clause, names).is_none()
        || crate::reading::counted_by_default(clause, names).is_some()
    {
        return Vec::new();
    }
    let text = clause_text(clause);
    let label = format!("where {text}");
    ask.sets
        .iter()
        .filter(|(other, of)| {
            other.as_str() != name
                && !other.contains("__")
                && of.grain == Grain::Stack
                && of.where_.iter().any(|c| clause_text(c) == text)
                && stage_counts
                    .get(&((*other).clone(), label.clone()))
                    .and_then(|c| c.0)
                    .is_some_and(|n| n > 0)
        })
        .map(|(other, _)| other.clone())
        .collect()
}

/// The next call where the counts ran past their time: the job path, by the
/// document's id where it is stored.
pub fn job_next(document: Option<i64>) -> String {
    match document {
        Some(id) => {
            format!("POST /api/ask/jobs with document_id {id} runs it as a job, under a job's time")
        }
        None => "POST /api/ask/jobs runs the document as a job, under a job's time".to_string(),
    }
}

impl Diagnosis {
    /// The same diagnosis of a document stored as `document`: where the
    /// counts ran past their time, the next call names it.
    pub fn of_stored(mut self, document: i64) -> Diagnosis {
        if self.unavailable.is_some() {
            let unnamed = job_next(None);
            self.next.retain(|n| *n != unnamed);
            self.next.push(job_next(Some(document)));
        }
        self
    }
}

/// The cost class of a document, by its shape.
pub fn cost_of(ask: &Ask) -> Cost {
    let sets = ask.sets.len();
    let near: usize = ask.sets.values().map(|s| s.near.len()).sum();
    let groups = ask.sets.values().filter(|s| s.group.is_some()).count();
    let algebra = ask.sets.values().filter(|s| s.algebra.is_some()).count();
    let class = if sets <= 3 && near == 0 && groups == 0 {
        "small"
    } else if sets <= 8 && near <= 2 {
        "medium"
    } else {
        "large"
    };
    Cost {
        sets,
        near,
        groups,
        algebra,
        class: class.into(),
    }
}
