// SPDX-License-Identifier: AGPL-3.0-only

//! The affordances over the store (§10): `options` on a document, `apply`
//! by move id returning a document handle and never a document, `preview`
//! at the answer's level, `draft` (parse with repair, then diagnose), and
//! `describe`. Keyed by (document hash, set, epoch, scheme digest, scope):
//! `apply` refuses a stale options list with `stale_options`.

use std::fmt;

use nils_registry::home::Registry;
use nils_registry::session::Scheme;
use nils_registry::store::{Error as StoreError, Store};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ast::{Ask, Level};
use crate::describe::{Description, describe as describe_pure, set_sentence};
use crate::diagnose::{Diagnosis, diagnose_beside};
use crate::document::{self, Document, DocumentError};
use crate::exec::Bounds;
use crate::handle::cell_json;
use crate::moves::{self, MoveCall, MoveError, Options};
use crate::repair::Repair;
use crate::run::{RunError, Runner};
use crate::validate::{Class, Code, Issue, Names, Scope, validate};
use crate::{Error as AskError, parse_read, prepare};

#[derive(Debug)]
pub enum AffordanceError {
    Ask(AskError),
    Document(DocumentError),
    Move(MoveError),
    Run(RunError),
    Store(StoreError),
    /// The options list the moves came from is not the document's current
    /// one: the document, the epoch or the scope moved.
    StaleOptions(Issue),
    /// The value sampler was asked for a name that is no field of the level
    /// (2026-11-13): the caller's to change, never a fault of the engine,
    /// with what to do next.
    NoField {
        level: String,
        field: String,
        next: String,
    },
    /// The value sampler was asked to search in a way it does not (a text
    /// too short, a field whose values are not listed): the caller's to
    /// change, with what to do next.
    NoSearch {
        message: String,
        next: String,
    },
    Message(String),
}

impl fmt::Display for AffordanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AffordanceError::Ask(e) => write!(f, "{e}"),
            AffordanceError::Document(e) => write!(f, "{e}"),
            AffordanceError::Move(e) => write!(f, "{e}"),
            AffordanceError::Run(e) => write!(f, "{e}"),
            AffordanceError::Store(e) => write!(f, "{e}"),
            AffordanceError::StaleOptions(i) => write!(f, "{i}"),
            AffordanceError::NoField { level, field, .. } => {
                write!(f, "no field {field} at {level} in this scope")
            }
            AffordanceError::NoSearch { message, .. } => f.write_str(message),
            AffordanceError::Message(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for AffordanceError {}

macro_rules! from_error {
    ($($t:ty => $v:ident),* $(,)?) => {
        $(impl From<$t> for AffordanceError {
            fn from(e: $t) -> Self {
                AffordanceError::$v(e)
            }
        })*
    };
}

from_error!(
    AskError => Ask,
    DocumentError => Document,
    MoveError => Move,
    RunError => Run,
    StoreError => Store,
);

/// What every affordance needs beside the document.
pub struct Setting<'a> {
    pub names: &'a dyn Names,
    pub scope: &'a Scope,
    pub scheme: &'a Scheme,
    pub principal: &'a str,
    pub bounds: Bounds,
    /// The cap on values listed as fillers (`options_values`).
    pub values_cap: usize,
}

/// The options of one set of a document. No query: the document and the
/// catalog only.
pub fn options(
    epoch: i64,
    ask: &Ask,
    set: Option<&str>,
    s: &Setting<'_>,
) -> Result<Options, AffordanceError> {
    let prepared = prepare(ask.clone(), s.names, s.scope)?;
    let set = set.unwrap_or(ask.out.set.as_str());
    let digest = s.scheme.digest();
    moves::options(
        &prepared.ask,
        &prepared.validated,
        s.names,
        s.scope,
        &prepared.hash,
        epoch,
        &digest,
        set,
        s.values_cap,
    )
    .map_err(|i| AffordanceError::Ask(AskError::Invalid(vec![i])))
}

/// Store a document and return its handle; stored under a parent, it is that
/// document's next version.
pub fn post(
    registry: &mut Registry,
    ask: &Ask,
    s: &Setting<'_>,
    parent: Option<i64>,
) -> Result<Document, AffordanceError> {
    let prepared = prepare(ask.clone(), s.names, s.scope)?;
    let issues = compile_issues(registry, ask, s);
    if !issues.is_empty() {
        return Err(AffordanceError::Ask(AskError::Invalid(issues)));
    }
    Ok(document::put(
        registry.store(),
        ask,
        &prepared.hash,
        s.principal,
        parent,
    )?)
}

/// What `apply` returns: a handle, never a document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Applied {
    pub document: i64,
    pub parent: i64,
    pub hash: String,
    pub epoch: i64,
    /// The sets touched, each with its new sentence.
    pub changed: Vec<(String, String)>,
    pub options: Options,
}

/// Apply moves to a document by handle, atomically, under the options
/// list they came from.
pub fn apply(
    registry: &mut Registry,
    document_id: i64,
    epoch: i64,
    token: &str,
    set: &str,
    calls: &[MoveCall],
    s: &Setting<'_>,
) -> Result<Applied, AffordanceError> {
    let doc = document::get(registry.store(), document_id)?
        .ok_or(DocumentError::NotFound(document_id))?;
    let current = registry.meta().epoch;
    let stale = |why: String| {
        AffordanceError::StaleOptions(Issue {
            code: Code::StaleOptions,
            path: "moves".into(),
            message: why,
            next: format!(
                "POST /api/ask/options for document {document_id} and apply against its token"
            ),
            dropped: None,
        })
    };
    if epoch != current {
        return Err(stale(format!(
            "the options were taken at epoch {epoch}; the registry is at {current}"
        )));
    }
    let opts = options(current, &doc.ask, Some(set), s)?;
    if opts.token != token {
        return Err(stale(format!(
            "the token names another document, set or scope than {document_id}, {set}"
        )));
    }
    let mut ask = doc.ask.clone();
    let changed = moves::apply_moves(&mut ask, &opts, calls)?;
    // A move writes for a person what a draft writes from their words, so
    // the kinds of scan a question counts unless it says are the same in
    // both: a stack set a move added gets the default clause, and a set
    // given a clause that names its own kinds loses it. The sets touched
    // are answered with their new sentences, which say the clause.
    crate::reading::after_moves(&doc.ask, &mut ask, s.names);
    // strict validation of the result; an invalid document is not stored
    let prepared = prepare(ask.clone(), s.names, s.scope)?;
    let stored = document::put(
        registry.store(),
        &ask,
        &prepared.hash,
        s.principal,
        Some(doc.id),
    )?;
    let set_after = if ask.sets.contains_key(set) {
        set.to_string()
    } else {
        ask.out.set.clone()
    };
    let fresh = options(current, &ask, Some(&set_after), s)?;
    let sentences: Vec<(String, String)> = changed
        .iter()
        .filter_map(|c| ask.sets.get(c).map(|x| (c.clone(), set_sentence(c, x))))
        .collect();
    Ok(Applied {
        document: stored.id,
        parent: doc.id,
        hash: prepared.hash,
        epoch: current,
        changed: sentences,
        options: fresh,
    })
}

/// Ten rows or the count, by level.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preview {
    pub level: Level,
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub truncated: bool,
    /// Record 55 K7: the columns answered as their shapes, by name, so the
    /// chat can say which values this detail does not show (2026-10-12).
    #[serde(default)]
    pub shaped: Vec<String>,
    /// Record 55 K7, the ruling of 2026-10-12: the columns with values held
    /// back (null), a group's mean or count of distinct values of a quasi
    /// identifying field where the group holds too few subjects, and why.
    #[serde(default)]
    pub held_back: Vec<crate::exec::HeldBack>,
    /// 2026-12-06: who is under a grouped answer, each once, beside each
    /// group's own summed ([`crate::run::Subjects`]); absent on any other
    /// answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subjects: Option<crate::run::Subjects>,
}

/// A preview of the answer: `rows` rows at record or aggregate level, the
/// one row at count or boolean level.
pub fn preview(
    registry: &mut Registry,
    ask: &Ask,
    rows: u64,
    s: &Setting<'_>,
    reader: Option<&mut Store>,
) -> Result<Preview, AffordanceError> {
    let prepared = prepare(ask.clone(), s.names, s.scope)?;
    let mut ask = prepared.ask;
    let inlined = crate::run::inline_selections(registry, &mut ask)?;
    let validated = if inlined.is_empty() {
        prepared.validated
    } else {
        validate(&ask, s.names, s.scope).map_err(AskError::Invalid)?
    };
    let sessions_fresh = crate::run::Fresh::default();
    let mut runner = Runner {
        names: s.names,
        scheme: s.scheme,
        bounds: s.bounds,
        reader,
        unsealed: s.scope.unsealed,
        sessions_fresh: &sessions_fresh,
    };
    let limit = match ask.out.level {
        Level::Boolean | Level::Count => None,
        _ => Some(rows.max(1)),
    };
    let (_, answer) = runner.answer(registry, &ask, &validated, None, limit)?;
    let subjects = crate::run::people_under(registry, &mut runner, &ask, s.names, s.scope)?;
    Ok(Preview {
        subjects,
        level: ask.out.level,
        columns: answer.columns.clone(),
        rows: answer
            .rows
            .iter()
            .map(|r| r.0.iter().map(cell_json).collect())
            .collect(),
        truncated: answer.truncated,
        shaped: answer.shaped_names(),
        held_back: answer.held_back_named(),
    })
}

/// How many rows the document's answer holds, for a count the engine makes
/// for itself: the members of a set, each once, as the groups of it by its
/// key. Null where the ask holds the count back, as [`preview`] answers it.
/// Nothing else is counted: the subjects under the groups of a group set
/// cost a pass over its rows this count has no use for.
pub fn count_rows(
    registry: &mut Registry,
    ask: &Ask,
    s: &Setting<'_>,
    reader: Option<&mut Store>,
) -> Result<Option<i64>, AffordanceError> {
    let prepared = prepare(ask.clone(), s.names, s.scope)?;
    let mut ask = prepared.ask;
    let inlined = crate::run::inline_selections(registry, &mut ask)?;
    let validated = if inlined.is_empty() {
        prepared.validated
    } else {
        validate(&ask, s.names, s.scope).map_err(AskError::Invalid)?
    };
    let sessions_fresh = crate::run::Fresh::default();
    let mut runner = Runner {
        names: s.names,
        scheme: s.scheme,
        bounds: s.bounds,
        reader,
        unsealed: s.scope.unsealed,
        sessions_fresh: &sessions_fresh,
    };
    let (_, answer) = runner.answer(registry, &ask, &validated.counting_rows(), None, None)?;
    Ok(match answer.rows.first() {
        Some(r) => r.opt_int(0).map_err(RunError::from)?,
        None => None,
    })
}

/// What `draft` returns: the repairs, the diagnosis, and the document's
/// handle when it validated. A repair that read a value carries `read`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Drafted {
    pub repairs: Vec<Repair>,
    pub diagnosis: Diagnosis,
    pub document: Option<i64>,
    pub hash: Option<String>,
}

/// What the compiler would refuse, as issues, before a document is stored
/// or called valid (Wave 4c, kineuro/nils#93): validate and run agree.
pub fn compile_issues(registry: &mut Registry, ask: &Ask, s: &Setting<'_>) -> Vec<Issue> {
    crate::run::not_compilable(registry, ask, s.names, s.scope, s.scheme)
}

/// Parse an authored text with add only repair, read its values from the
/// vocabulary, diagnose it, and store it when it validates.
pub fn draft(
    registry: &mut Registry,
    text: &str,
    s: &Setting<'_>,
    reader: Option<&mut Store>,
) -> Result<Drafted, AffordanceError> {
    draft_within(registry, text, s, reader, None)
}

/// [`draft`] with a time for the diagnosis's counts together, `budget_ms`
/// (2026-11-13). A document that validates is stored and answered by its
/// handle whether or not its counts came in time: where they did not, the
/// diagnosis is valid, carries its cost class and the stages counted so
/// far, and says in `unavailable` that the rest ran out of time, with the
/// job path as the next call. Before, a slow statement failed the whole
/// draft and stored nothing, so a caller could not tell a document that is
/// wrong from one that is right and slow, and had no id to queue.
pub fn draft_within(
    registry: &mut Registry,
    text: &str,
    s: &Setting<'_>,
    reader: Option<&mut Store>,
    budget_ms: Option<u64>,
) -> Result<Drafted, AffordanceError> {
    draft_beside(registry, text, s, reader, budget_ms, &mut [])
}

/// [`draft_within`] with connections to count the funnel's statements on
/// beside the reader (`crate::diagnose::diagnose_beside`).
pub fn draft_beside(
    registry: &mut Registry,
    text: &str,
    s: &Setting<'_>,
    reader: Option<&mut Store>,
    budget_ms: Option<u64>,
    beside: &mut [Store],
) -> Result<Drafted, AffordanceError> {
    // the text's values are read from the vocabulary after the structural
    // repair (`crate::reading`): what is diagnosed and stored is what was
    // read, and each reading is an entry of the repairs
    let (ask, repairs) = parse_read(text, s.names)?;
    // the diagnosis refuses what the validator and the compiler refuse
    // before it counts anything, and stores nothing then
    let diagnosis = diagnose_beside(
        registry,
        ask.clone(),
        repairs.clone(),
        s.names,
        s.scope,
        s.scheme,
        s.bounds,
        false,
        reader,
        budget_ms,
        beside,
    )?;
    let (diagnosis, document, hash) = if diagnosis.valid {
        let prepared = prepare(ask.clone(), s.names, s.scope)?;
        let d = document::put(registry.store(), &ask, &prepared.hash, s.principal, None)?;
        (diagnosis.of_stored(d.id), Some(d.id), Some(prepared.hash))
    } else {
        (diagnosis, None, None)
    };
    Ok(Drafted {
        repairs,
        diagnosis,
        document,
        hash,
    })
}

/// Describe a document: pure over the desugared document.
pub fn describe(ask: &Ask, s: &Setting<'_>) -> Result<Description, AffordanceError> {
    let prepared = prepare(ask.clone(), s.names, s.scope)?;
    Ok(describe_pure(
        &prepared.ask,
        &prepared.validated.order,
        s.names,
        s.scope,
        s.scheme,
    ))
}

/// Wave 4c §6.4: what a field holds, sampled under the caller's scope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sample {
    pub level: String,
    pub field: String,
    /// `values` for a field whose values may be listed, `shapes` for one
    /// whose values may not: free text, a quasi-identifying or a sensitive
    /// field, where digits read 9, lower case a and upper case A.
    pub kind: String,
    pub items: Vec<(String, i64)>,
    /// How many distinct values the field holds in all.
    pub distinct: i64,
    pub truncated: bool,
}

use crate::validate::shape as shape_of;

/// The sampler's refusal of a name that is no field of the level, with the
/// next step. A derived field is worked out for each row and stored
/// nowhere, so it has no list of values, and the step is how a question
/// reads it; for any other name, the door that lists the level's fields,
/// and the levels that do have a field of the name.
fn no_field(names: &dyn Names, level: &str, field: &str) -> AffordanceError {
    let next = match names.derived(field) {
        Some(d) => {
            let levels = names.levels();
            let level_of = d.params.iter().any(|p| p == "level") && !levels.is_empty();
            // the form as a document writes it, the pack's `loose` level
            // where it names one, as the catalog's default is
            let options = if level_of {
                let shown = levels.iter().find(|l| *l == "loose").unwrap_or(&levels[0]);
                format!("{{\"level\": {}}}", serde_json::json!(shown))
            } else {
                "{}".to_string()
            };
            let written = format!("[\"derived\", {options}, {}]", serde_json::json!(field));
            let mut next = format!(
                "{field} is a derived field of a {}: it is worked out for each row and stored nowhere, \
                 so it has no list of values; a question reads it as {written}",
                d.grain
            );
            if level_of {
                next.push_str(&format!(
                    ", with level one of the pack's comparability levels: {}",
                    levels.join(", ")
                ));
            }
            let others: Vec<&str> = d
                .params
                .iter()
                .map(String::as_str)
                .filter(|p| !(level_of && *p == "level"))
                .collect();
            if !others.is_empty() {
                next.push_str(&format!(
                    "; GET /api/ask/catalog names its options ({}) under derived",
                    others.join(", ")
                ));
            }
            next
        }
        None => {
            let mut next =
                format!("GET /api/ask/catalog/{level} lists the fields of {level}, page by page");
            let elsewhere: Vec<&str> = crate::validate::levels()
                .iter()
                .copied()
                .filter(|l| *l != level && names.field(l, field).is_some())
                .collect();
            if !elsewhere.is_empty() {
                next.push_str(&format!(
                    "; {field} is a field of {}",
                    elsewhere.join(" and of ")
                ));
            }
            next
        }
    };
    AffordanceError::NoField {
        level: level.to_string(),
        field: field.to_string(),
        next,
    }
}

/// Sample the values of one field at one level, as a grouped count under
/// the caller's own scope and bounds: values for a technical or clinical
/// field, shapes for the rest, the distinct count either way. A stack's
/// classification axis is sampled the same way, by its name (Wave 7a).
pub fn values(
    registry: &mut Registry,
    level: &str,
    field: &str,
    s: &Setting<'_>,
    cap: usize,
    reader: Option<&mut Store>,
) -> Result<Sample, AffordanceError> {
    values_containing(registry, level, field, s, cap, reader, None)
}

/// The fewest characters a search of a field's values takes.
pub const CONTAINS_MIN: usize = 3;

/// [`values`], of the values that contain a text, letter case aside: how a
/// word that is not among a field's most common values is found (a niche
/// product name in a series description). The values that match, with
/// their counts, the most common first, under the same cap; `distinct` is
/// how many values match.
///
/// Only a text field whose values are listed is searched. A field shown
/// as shapes (quasi identifying, sensitive) is not: a search would say
/// whether a value is there that the listing does not show. A stack's
/// axis is not either, since its values are the catalog's own list. The
/// text is [`CONTAINS_MIN`] characters or more, so a search is a word and
/// not a walk through the alphabet.
pub fn values_containing(
    registry: &mut Registry,
    level: &str,
    field: &str,
    s: &Setting<'_>,
    cap: usize,
    reader: Option<&mut Store>,
    contains: Option<&str>,
) -> Result<Sample, AffordanceError> {
    let contains = contains.map(str::trim);
    if let Some(text) = contains {
        let listing =
            format!("GET /api/ask/catalog/{level}/{field}/values lists the most common values");
        if text.chars().count() < CONTAINS_MIN {
            return Err(AffordanceError::NoSearch {
                message: format!(
                    "contains takes at least {CONTAINS_MIN} characters, and {text:?} has {}",
                    text.chars().count()
                ),
                next: format!("search for a longer text; without contains, {listing}"),
            });
        }
        let searched = s.names.field(level, field).filter(|info| {
            !matches!(
                info.class,
                Class::QuasiIdentifying | Class::Sensitive | Class::Identifying
            )
        });
        if s.names.field(level, field).is_some() && searched.is_none() {
            return Err(AffordanceError::NoSearch {
                message: format!(
                    "the values of {level}.{field} are shown as shapes, and a field whose values are not listed is not searched"
                ),
                next: format!("without contains, {listing} as shapes"),
            });
        }
        if s.names.field(level, field).is_none()
            && level == "stack"
            && s.names.axis_names(field).is_some()
        {
            return Err(AffordanceError::NoSearch {
                message: format!(
                    "{field} is an axis, and contains searches a text field: an axis's values are the catalog's own list"
                ),
                next: "GET /api/ask/catalog lists every value of the axis with its terms"
                    .to_string(),
            });
        }
    }
    // Wave 7a: a stack's axis is sampled as a field is, each value once in
    // the form the pack stores, a stack of several values under each
    let axis = level == "stack"
        && s.names.field(level, field).is_none()
        && s.names.axis_names(field).is_some();
    let shapes = if axis {
        false
    } else {
        let info = s
            .names
            .field(level, field)
            .ok_or_else(|| no_field(s.names, level, field))?;
        matches!(
            info.class,
            Class::QuasiIdentifying | Class::Sensitive | Class::Identifying
        )
    };
    let key = if axis {
        serde_json::json!(["axis", {"each": true}, field])
    } else {
        serde_json::json!(["field", {}, field])
    };
    let fetch = if shapes {
        cap.saturating_mul(20).max(cap)
    } else {
        cap.saturating_add(1)
    };
    // the rows searched: every row of the level, or those whose value
    // contains the text
    // 2026-12-06: how a member joined is the membership's, read over the
    // members of every cohort, a member of two under each of its ways in
    let membership = level == "subject"
        && matches!(
            field,
            crate::compile::JOINED_THROUGH | crate::compile::JOINED_REASON
        );
    let rows_of = || {
        let mut v = match contains {
            Some(text) => serde_json::json!({
                "grain": level,
                "where": [["contains", {}, ["field", {}, field], text]]
            }),
            None => serde_json::json!({"grain": level}),
        };
        if membership {
            v["of"] = serde_json::json!("members_of");
        }
        v
    };
    let sets_of = |key: Value| {
        let mut sets = serde_json::json!({
            "v": rows_of(),
            "g": {"grain": "group", "group": {"of": "v", "by": [key]}}
        });
        if membership {
            sets["members_of"] = serde_json::json!({"grain": "cohort"});
        }
        sets
    };
    let text = serde_json::json!({
        "ast_version": 1,
        "name": format!("values of {level}.{field}"),
        "sets": sets_of(key.clone()),
        "keep": ["g"],
        "out": {
            "set": "g",
            "level": "record",
            "columns": [["field", {}, field], ["field", {}, "_rows"]],
            "order": [[["field", {}, "_rows"], "desc"]],
            "limit": fetch
        }
    });
    let ask: Ask = crate::parse(&text.to_string())?;
    let distinct_text = serde_json::json!({
        "ast_version": 1,
        "name": format!("distinct of {level}.{field}"),
        "sets": sets_of(key),
        "keep": ["g"],
        "out": {"set": "g", "level": "count"}
    });
    let distinct_ask: Ask = crate::parse(&distinct_text.to_string())?;
    let mut prepared = prepare(ask, s.names, s.scope)?;
    let mut counted = prepare(distinct_ask, s.names, s.scope)?;
    // the sampler's own rule: a quasi identifying field's values are merged
    // into their shapes before they are counted, so its counts are the
    // shapes', read whole (record 55 K7's small counts are the ask's)
    prepared.validated = prepared.validated.counting_all();
    // how many values there are is how many groups: its rows alone
    counted.validated = counted.validated.counting_all().counting_rows();
    let sessions_fresh = crate::run::Fresh::default();
    let mut runner = Runner {
        names: s.names,
        scheme: s.scheme,
        bounds: s.bounds,
        reader,
        unsealed: s.scope.unsealed,
        sessions_fresh: &sessions_fresh,
    };
    let (_, rows) = runner.answer(
        registry,
        &prepared.ask,
        &prepared.validated,
        None,
        Some(fetch as u64),
    )?;
    let (_, count) = runner.answer(registry, &counted.ask, &counted.validated, None, None)?;
    // the answer carries the grain's own keys first; the field and the
    // count are found by name
    let at = |name: &str| rows.columns.iter().position(|c| c == name);
    let vi = at(field).unwrap_or(rows.columns.len().saturating_sub(2));
    let ni = at("_rows").unwrap_or(rows.columns.len().saturating_sub(1));
    let distinct = count
        .rows
        .first()
        .and_then(|r| r.0.first())
        .map(|c| match cell_json(c) {
            serde_json::Value::Number(n) => n.as_i64().unwrap_or(0),
            _ => 0,
        })
        .unwrap_or(0);
    let mut items: Vec<(String, i64)> = Vec::new();
    if shapes {
        let mut by_shape: std::collections::BTreeMap<String, i64> =
            std::collections::BTreeMap::new();
        for r in &rows.rows {
            let v =
                r.0.get(vi)
                    .map(cell_json)
                    .unwrap_or(serde_json::Value::Null);
            let n =
                r.0.get(ni)
                    .map(cell_json)
                    .and_then(|c| c.as_i64())
                    .unwrap_or(0);
            let text = match v {
                serde_json::Value::Null => "null".to_string(),
                serde_json::Value::String(t) => shape_of(&t),
                other => shape_of(&other.to_string()),
            };
            *by_shape.entry(text).or_insert(0) += n;
        }
        items = by_shape.into_iter().collect();
        items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    } else {
        for r in rows.rows.iter().take(cap) {
            let v =
                r.0.get(vi)
                    .map(cell_json)
                    .unwrap_or(serde_json::Value::Null);
            let n =
                r.0.get(ni)
                    .map(cell_json)
                    .and_then(|c| c.as_i64())
                    .unwrap_or(0);
            let text = match v {
                serde_json::Value::Null => "null".to_string(),
                serde_json::Value::String(t) => t,
                other => other.to_string(),
            };
            items.push((text, n));
        }
    }
    let truncated = items.len() > cap || rows.rows.len() > cap || rows.truncated;
    items.truncate(cap);
    Ok(Sample {
        level: level.to_string(),
        field: field.to_string(),
        kind: if shapes {
            "shapes".into()
        } else {
            "values".into()
        },
        items,
        distinct,
        truncated,
    })
}
