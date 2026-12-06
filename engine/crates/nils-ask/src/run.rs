// SPDX-License-Identifier: AGPL-3.0-only

//! The pipeline end to end (§11.1): parse and desugar, pin, validate,
//! inline the selections, re-evaluate a drifted handle, compile, execute,
//! the post pass, the identifiers, the handle and the kept sets. One
//! function the CLI and the doors both call, so the same document leaves
//! the same handle either way.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use nils_registry::dialect::Dialect;
use nils_registry::home::{HomeError, Registry};
use nils_registry::linkage::{self, Subkeys};
use nils_registry::session::Scheme;
use nils_registry::store::{Cell, Error as StoreError, Row, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ast::{Ask, Level, Out, Src};

use crate::compile::{CompileError, Compiled, Context, compile};
use crate::exec::{Answer, Bounds, ExecError, run as execute};
use crate::handle::{self, Handle, HandleError, Provenance, Spec};
use crate::measure::{self, MeasureError, Measured};
use crate::selection::{self, Inlined, SelectionError};
use crate::validate::{Issue, Names, Scope, Validated, validate};
use crate::{Error as AskError, prepare};

#[derive(Debug)]
pub enum RunError {
    Ask(AskError),
    /// What only the compiler refuses of a document the validator passed, a
    /// parameter without a value for one: a refusal at the path it names,
    /// as a validation refusal is, never a fault of the engine (2026-10-12).
    Compile(CompileError),
    Store(StoreError),
    Home(HomeError),
    Exec(ExecError),
    Handle(HandleError),
    Selection(SelectionError),
    Measure(MeasureError),
    /// The principal may not project identifiers.
    Forbidden(String),
    /// A kept handle of the name asked for exists already.
    NameTaken(String),
    Message(String),
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunError::Ask(e) => write!(f, "{e}"),
            // read as a validation refusal reads (crate::Error::Invalid)
            RunError::Compile(e) => {
                write!(f, "the ask is refused:")?;
                for i in e.issues() {
                    write!(f, "\n  {i}")?;
                }
                Ok(())
            }
            RunError::Store(e) => write!(f, "{e}"),
            RunError::Home(e) => write!(f, "{e}"),
            RunError::Exec(e) => write!(f, "{e}"),
            RunError::Handle(e) => write!(f, "{e}"),
            RunError::Selection(e) => write!(f, "{e}"),
            RunError::Measure(e) => write!(f, "{e}"),
            RunError::NameTaken(name) => write!(
                f,
                "a kept handle named {name} exists; name this run otherwise, or run it without a name"
            ),
            RunError::Forbidden(m) | RunError::Message(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for RunError {}

macro_rules! from_error {
    ($($t:ty => $v:ident),* $(,)?) => {
        $(impl From<$t> for RunError {
            fn from(e: $t) -> Self {
                RunError::$v(e)
            }
        })*
    };
}

from_error!(
    AskError => Ask,
    CompileError => Compile,
    StoreError => Store,
    HomeError => Home,
    ExecError => Exec,
    HandleError => Handle,
    SelectionError => Selection,
    MeasureError => Measure,
);

/// One run's request.
pub struct Request<'a> {
    pub ask: Ask,
    pub names: &'a dyn Names,
    pub scope: &'a Scope,
    pub principal: &'a str,
    pub node: &'a str,
    pub pack_version: Option<&'a str>,
    /// The session scheme the ask is read under; the caller resolves the
    /// document's `scheme` to it.
    pub scheme: &'a Scheme,
    pub bounds: Bounds,
    pub page_rows: usize,
    /// A name for the answer's handle; a named handle stores its ask.
    pub name: Option<&'a str>,
    /// Honour the document's `keep`.
    pub keep: bool,
    pub after: Option<i64>,
    pub limit: Option<u64>,
    /// The door's decision for `out.identifiers` (§9).
    pub may_project_raw: bool,
    pub purpose: Option<&'a str>,
    /// The store the compiled statement runs on when it is not the
    /// registry's own: the door's read only reader (§12.4). The handle and
    /// the audit are written through the registry either way.
    pub reader: Option<&'a mut Store>,
}

/// A handle source read at another epoch than it was made, or expired:
/// the stored ask was re-evaluated and the keys compared (§8.4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Drift {
    pub set: String,
    pub handle: i64,
    pub replaced_by: i64,
    pub expired: bool,
    pub added: usize,
    pub removed: usize,
    pub epoch_then: i64,
    pub epoch_now: i64,
}

/// What a run produced.
#[derive(Debug)]
pub struct Outcome {
    /// The content hash of the ask's core, as stored and pinned.
    pub hash: String,
    pub compiled: Compiled,
    /// The answer as returned: measures and identifiers appended.
    pub answer: Answer,
    /// The handle saved, from the answer before the identifiers.
    pub handle: Handle,
    pub kept: Vec<Handle>,
    pub drift: Vec<Drift>,
    pub measured: Measured,
    pub identifiers: Vec<String>,
    pub inlined: Vec<Inlined>,
    /// Who is under a grouped answer ([`people_under`]); none where the
    /// answer is no group of rows with subjects.
    pub subjects: Option<Subjects>,
}

/// The people under a grouped answer (2026-12-06): `distinct` the subjects
/// of all its groups, each once; `in_groups` each group's distinct subjects
/// summed; `overlap` whether a subject is under more than one group, so the
/// groups' counts add up to more people than there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subjects {
    pub distinct: i64,
    pub in_groups: i64,
    pub overlap: bool,
}

/// Who is under a grouped answer: where the answer's set is a group at
/// level record or aggregate whose groups hold subjects, one count of the
/// set (the subjects under all its groups, as a count of it says them) with
/// each group's own beside it ([`Validated::counting_people`]). None for
/// any other answer, a group over rows with no subject (a group of cohorts
/// by name), and a count held back.
pub(crate) fn people_under(
    registry: &mut Registry,
    runner: &mut Runner<'_>,
    ask: &Ask,
    names: &dyn Names,
    scope: &Scope,
) -> Result<Option<Subjects>, RunError> {
    let grouped = ask
        .sets
        .get(&ask.out.set)
        .is_some_and(|s| s.group.is_some());
    if !grouped || !matches!(ask.out.level, Level::Record | Level::Aggregate) {
        return Ok(None);
    }
    let counted = count_level(ask, &ask.out.set);
    let v = validate(&counted, names, scope)
        .map_err(AskError::Invalid)?
        .counting_people();
    let (_, a) = runner.answer(registry, &counted, &v, None, None)?;
    let Some(r) = a.rows.first() else {
        return Ok(None);
    };
    Ok(match (r.opt_int(1)?, r.opt_int(2)?) {
        (Some(distinct), Some(in_groups)) => Some(Subjects {
            distinct,
            in_groups,
            overlap: in_groups > distinct,
        }),
        _ => None,
    })
}

/// Both SQL texts of an ask, for `explain`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Explained {
    pub hash: String,
    pub sqlite: String,
    pub postgres: String,
    pub params: usize,
    pub columns: Vec<String>,
    pub inlined: Vec<Inlined>,
}

const MAX_DEPTH: usize = 4;

/// What a handle records of the scope it was answered under: the classes
/// it may project, and (record 48, D1 of the move) whether it read the
/// stacks of a sample sealed now, `withheld` or `read`, so a cached answer
/// is never one another scope made, and a handle that read sealed stacks
/// is opened only by a scope that reads them. Record 55 K7: `quasi` says
/// whether a quasi identifying column was answered `raw` or as its `shape`,
/// so no cached answer from before the rule held at every door is answered
/// again below detail quasi. Wave 7a: `axis_values` says a value of an axis
/// was found by every name a row may hold it under, so no answer cached
/// while a document's identity missed the rows that store the label is
/// answered again. Record 55 K7, 2026-10-12: `shaped` says the handle's
/// columns name the ones answered as shapes, so a cached answer always says
/// which they are; and `quasi_totals` says a group's mean, spread and count
/// of distinct values of a quasi identifying field were answered for
/// `MEASURE_K` subjects or more and held back below (the ruling of that
/// day), with the columns held back named, so no answer cached while they
/// were shapes is answered again. `quasi_counts` says a count of rows a
/// quasi identifying field chose or grouped was answered for none or
/// `MEASURE_K` subjects and more, and held back between and beside (small
/// counts at plain, the ruling of that day), so no answer cached while such
/// counts were numbers is answered again. `quasi_lists` says a list of the
/// rows such a field chose was answered for none or `MEASURE_K` subjects
/// and more, and held back whole between (small lists at plain, the ruling
/// of 2026-10-13), so no answer cached while such a list held its rows is
/// answered again.
pub fn suppression_of(scope: &Scope) -> Value {
    let raw = crate::validate::may_project_raw(crate::validate::Class::QuasiIdentifying, scope);
    json!({
        "classes": scope.classes,
        "sealed": if scope.unsealed { "read" } else { "withheld" },
        "quasi": if raw { "raw" } else { "shape" },
        "axis_values": "any_name",
        "shaped": "named",
        "quasi_totals": "held_to_k",
        "quasi_counts": "held_below_k",
        "quasi_lists": "held_below_k",
        "subjects": "counted",
    })
}

pub(crate) fn inline_selections(
    registry: &mut Registry,
    ask: &mut Ask,
) -> Result<Vec<Inlined>, RunError> {
    let store = registry.store();
    let mut load = |name: &str, version: u64| -> Result<Option<Ask>, SelectionError> {
        Ok(selection::get(store, name, Some(version))?.map(|v| v.ask))
    };
    Ok(selection::inline(ask, &mut load)?)
}

pub(crate) fn count_level(ask: &Ask, set: &str) -> Ask {
    let mut a = ask.clone();
    a.out = Out {
        set: set.to_string(),
        level: Level::Count,
        columns: Vec::new(),
        measures: Vec::new(),
        identifiers: Vec::new(),
        order: Vec::new(),
        limit: None,
    };
    a.keep = Vec::new();
    a
}

pub(crate) fn keys_level(ask: &Ask, set: &str) -> Ask {
    let mut a = ask.clone();
    a.out = Out {
        set: set.to_string(),
        level: Level::Record,
        columns: Vec::new(),
        measures: Vec::new(),
        identifiers: Vec::new(),
        order: Vec::new(),
        limit: None,
    };
    a.keep = Vec::new();
    a
}

pub(crate) struct Runner<'a> {
    pub(crate) names: &'a dyn Names,
    pub(crate) scheme: &'a Scheme,
    pub(crate) bounds: Bounds,
    /// The door's reader, when the statement runs elsewhere than the
    /// registry's own connection.
    pub(crate) reader: Option<&'a mut Store>,
    /// Record 48, D1 of the move: the scope reads sealed stacks.
    pub(crate) unsealed: bool,
    /// What has been brought up to date for this question: each done
    /// once, before its first statement that reads it. Cells, so that the
    /// runners one question makes one after another (a funnel lists its
    /// statements, then counts them) share them.
    pub(crate) sessions_fresh: &'a Fresh,
}

/// What a question brought up to date before its statements read it: the
/// session cache, and the stacks' kept acquisition families.
#[derive(Debug, Default)]
pub(crate) struct Fresh {
    sessions: std::cell::Cell<bool>,
    families: std::cell::Cell<bool>,
}

impl Fresh {
    /// Whether the session cache has been brought up to date.
    pub(crate) fn get(&self) -> bool {
        self.sessions.get()
    }

    fn set(&self, fresh: bool) {
        self.sessions.set(fresh);
    }
}

/// Whether a statement reads the stacks' kept acquisition families: every
/// read of one goes through `stack_family`, by that name on either
/// backend.
fn reads_families(compiled: &Compiled) -> bool {
    compiled.sql.contains("stack_family")
        || compiled
            .list_guard
            .as_deref()
            .is_some_and(|g| g.contains("stack_family"))
}

/// Whether a statement reads the session cache: every read of a session,
/// its studies or its label goes through `session_cache` or
/// `session_cache_study`, by those names on either backend.
fn reads_sessions(compiled: &Compiled) -> bool {
    compiled.sql.contains("session_cache")
        || compiled
            .list_guard
            .as_deref()
            .is_some_and(|g| g.contains("session_cache"))
}

impl Runner<'_> {
    /// Compile and execute one document as it stands, no handle.
    pub(crate) fn answer(
        &mut self,
        registry: &mut Registry,
        ask: &Ask,
        validated: &Validated,
        after: Option<i64>,
        limit: Option<u64>,
    ) -> Result<(Compiled, Answer), RunError> {
        let compiled = self.compiled(registry, ask, validated, after, limit)?;
        let answer = self.execute(registry, &compiled)?;
        Ok((compiled, answer))
    }

    /// The statement of a document as it stands, for the connection it
    /// would run on.
    pub(crate) fn compiled(
        &mut self,
        registry: &mut Registry,
        ask: &Ask,
        validated: &Validated,
        after: Option<i64>,
        limit: Option<u64>,
    ) -> Result<Compiled, RunError> {
        // record 55 K7, small lists at plain (the ruling of 2026-10-13): a
        // handle whose list was held back holds no row, and a set read from
        // it would answer none where there were some, on every door
        for s in ask.sets.values() {
            if let Some(Src::Handle { id, .. }) = &s.from
                && let Ok(hid) = id.parse::<i64>()
                && handle::get(registry.store(), hid)?.is_some_and(|h| h.rows_held())
            {
                return Err(HandleError::Held(hid).into());
            }
        }
        let store: &mut Store = match self.reader.as_deref_mut() {
            Some(r) => r,
            None => registry.store(),
        };
        let ctx = Context {
            names: self.names,
            dialect: store.dialect(),
            schema: store.schema().map(str::to_string),
            window_days: self.scheme.window_days,
            scheme_digest: self.scheme.digest(),
            after,
            limit,
            withhold_sealed: !self.unsealed,
        };
        let compiled = compile(ask, validated, &ctx)?;
        // The sessions are a cache, and a question reads them as they
        // stand: a subject whose timeline changed since the last build (a
        // merge drops both subjects' rows; a digest adds studies) had no
        // session, or old ones, in every answer until another reader built
        // them. So the cache is brought up to date before the first
        // statement that reads it, under the scheme the question names, on
        // the registry's own connection: committed before the statement
        // runs, wherever it runs. A cache that is up to date costs a few
        // reads (`nils_session::refresh`). A cache that cannot be brought
        // up to date fails the question, which is never answered from
        // sessions known to be missing.
        self.freshen(registry, &compiled)?;
        Ok(compiled)
    }

    /// The session cache brought up to date for a statement that reads it,
    /// once a question.
    fn freshen(&mut self, registry: &mut Registry, compiled: &Compiled) -> Result<(), RunError> {
        if !self.sessions_fresh.get() && reads_sessions(compiled) {
            nils_session::refresh(registry, self.scheme).map_err(|e| {
                RunError::Message(format!(
                    "the sessions are out of date and could not be built: {e}; \
                     nils session rebuild builds them"
                ))
            })?;
            self.sessions_fresh.set(true);
        }
        // The same for the stacks' acquisition families, which a decision
        // or a sort moves: brought up to date by whoever serves the names,
        // once a question, before its first statement that reads them.
        if !self.sessions_fresh.families.get() && reads_families(compiled) {
            self.names.freshen_families(registry).map_err(|e| {
                RunError::Message(format!(
                    "the acquisition families are out of date and could not be read again: {e}"
                ))
            })?;
            self.sessions_fresh.families.set(true);
        }
        Ok(())
    }

    /// The sessions brought up to date for a question before anything of
    /// it is judged against the epoch: a build that wrote a session moves
    /// the epoch, and an answer kept before it (the question's own, or a
    /// handle one of its sets is read from) is then no longer this epoch's.
    /// The statements are the ones a run compiles first, the answer's and
    /// the count under each share; one that does not compile yet is left to
    /// the run, which says why.
    pub(crate) fn sessions_first(
        &mut self,
        registry: &mut Registry,
        ask: &Ask,
        validated: &Validated,
        scope: &Scope,
    ) -> Result<(), RunError> {
        let (dialect, schema) = match self.reader.as_deref_mut() {
            Some(r) => (r.dialect(), r.schema().map(str::to_string)),
            None => (
                registry.store().dialect(),
                registry.store().schema().map(str::to_string),
            ),
        };
        let ctx = Context {
            names: self.names,
            dialect,
            schema,
            window_days: self.scheme.window_days,
            scheme_digest: self.scheme.digest(),
            after: None,
            limit: None,
            withhold_sealed: !self.unsealed,
        };
        if let Ok(compiled) = compile(ask, validated, &ctx) {
            self.freshen(registry, &compiled)?;
        }
        for m in &ask.out.measures {
            for (kind, spec) in &m.0 {
                if self.sessions_fresh.get() {
                    return Ok(());
                }
                if kind == "share"
                    && let Some(set) = spec.get("over").and_then(Value::as_str)
                {
                    let counted = count_level(ask, set);
                    if let Ok(v) = validate(&counted, self.names, scope)
                        && let Ok(compiled) = compile(&counted, &v.counting_all(), &ctx)
                    {
                        self.freshen(registry, &compiled)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Run a statement on the door's reader, or the registry's own
    /// connection.
    pub(crate) fn execute(
        &mut self,
        registry: &mut Registry,
        compiled: &Compiled,
    ) -> Result<Answer, RunError> {
        let store: &mut Store = match self.reader.as_deref_mut() {
            Some(r) => r,
            None => registry.store(),
        };
        Ok(execute(store, compiled, self.bounds)?)
    }
}

/// A reborrow of the door's reader for one more run; clippy reads the
/// reborrow as needless, but the reader is used again after it.
#[allow(clippy::needless_option_as_deref)]
fn lend<'b>(reader: &'b mut Option<&mut Store>) -> Option<&'b mut Store> {
    reader.as_deref_mut()
}

/// Run an ask to a handle.
pub fn run(registry: &mut Registry, req: Request<'_>) -> Result<Outcome, RunError> {
    run_at(registry, req, 0)
}

/// Wave 5 §12.8: the content hash as a cache key. The ask is prepared and
/// its selections inlined exactly as a run would, and when no handle source
/// has drifted, the newest kept handle of the same core at this epoch,
/// pack version and scheme is the answer a run would produce again.
/// `None` when the core has not run, or its answer no longer holds.
pub fn cached(
    registry: &mut Registry,
    ask: Ask,
    names: &dyn Names,
    scope: &Scope,
    pack_version: Option<&str>,
    scheme: &Scheme,
) -> Result<Option<(Handle, String)>, RunError> {
    let prepared = prepare(ask, names, scope)?;
    let hash = prepared.hash.clone();
    let mut ask = prepared.ask;
    let inlined = inline_selections(registry, &mut ask)?;
    // one place of truth for the main scans (2026-10-11): a pick run moves
    // no epoch, so an answer that reads picks is never the cache's
    if reads_picks(&ask) {
        return Ok(None);
    }
    // An answer kept while a subject had no sessions is not the answer a
    // run would give now. A run brings the sessions up to date before it
    // reads them, and so does the look for its kept answer: a build that
    // wrote a session moves the epoch, and the answer kept before it is
    // not found below.
    {
        let validated = if inlined.is_empty() {
            prepared.validated
        } else {
            validate(&ask, names, scope).map_err(AskError::Invalid)?
        };
        let sessions_fresh = Fresh::default();
        let mut runner = Runner {
            names,
            scheme,
            bounds: Bounds {
                timeout_ms: 0,
                max_rows: 0,
                max_bytes: 0,
            },
            reader: None,
            unsealed: scope.unsealed,
            sessions_fresh: &sessions_fresh,
        };
        runner.sessions_first(registry, &ask, &validated, scope)?;
    }
    let epoch_now = registry.meta().epoch;
    for s in ask.sets.values() {
        if let Some(Src::Handle { id, .. }) = &s.from {
            let hid: i64 = id
                .parse()
                .map_err(|_| RunError::Message(format!("handle {id} is not a number")))?;
            let h = handle::get(registry.store(), hid)?.ok_or(HandleError::NotFound(hid))?;
            if h.withdrawn_at.is_some() || !h.has_rows() || h.rows_held() || h.epoch != epoch_now {
                return Ok(None);
            }
        }
    }
    // the values bound in: a run of the same question over other values is
    // another answer (record 43)
    let core = crate::hash::bound_hash(&ask);
    let digest = scheme.digest();
    // the same scope: a handle written under another suppression is not
    // this caller's answer
    let suppression = suppression_of(scope);
    Ok(handle::find_cached(
        registry.store(),
        &core,
        epoch_now,
        pack_version,
        Some(&digest),
        &suppression,
    )?
    .map(|h| (h, hash)))
}

/// Whether an ask reads the main scans: a `picked` clause, or a set from a
/// role (`from: role:t1w`), anywhere in it.
fn reads_picks(ask: &Ask) -> bool {
    fn walk(v: &Value) -> bool {
        match v {
            Value::Array(items) => {
                items.first().and_then(Value::as_str) == Some("picked") || items.iter().any(walk)
            }
            Value::Object(m) => m.iter().any(|(k, v)| {
                (k == "from" && v.as_str().is_some_and(|f| f.starts_with("role:"))) || walk(v)
            }),
            _ => false,
        }
    }
    serde_json::to_value(ask).is_ok_and(|v| walk(&v))
}

fn run_at(registry: &mut Registry, req: Request<'_>, depth: usize) -> Result<Outcome, RunError> {
    if depth > MAX_DEPTH {
        return Err(RunError::Message(
            "handles reading handles more than four deep, or in a cycle".into(),
        ));
    }
    let mut reader = req.reader;
    let prepared = prepare(req.ask.clone(), req.names, req.scope)?;
    let hash = prepared.hash.clone();
    let mut ask = prepared.ask;
    let inlined = inline_selections(registry, &mut ask)?;
    let validated = if inlined.is_empty() {
        prepared.validated
    } else {
        validate(&ask, req.names, req.scope).map_err(AskError::Invalid)?
    };
    // the sessions first: a build that writes one moves the epoch, and a
    // handle source kept before it is then at another epoch
    let sessions_fresh = Fresh::default();
    Runner {
        names: req.names,
        scheme: req.scheme,
        bounds: req.bounds,
        reader: lend(&mut reader),
        unsealed: req.scope.unsealed,
        sessions_fresh: &sessions_fresh,
    }
    .sessions_first(registry, &ask, &validated, req.scope)?;
    // a handle source at another epoch, or expired, is re-evaluated
    let epoch_now = registry.meta().epoch;
    let mut drift = Vec::new();
    let handle_sources: Vec<(String, String, bool)> = ask
        .sets
        .iter()
        .filter_map(|(n, s)| match &s.from {
            Some(Src::Handle { id, pin }) => Some((n.clone(), id.clone(), *pin)),
            _ => None,
        })
        .collect();
    for (set_name, id, pin) in handle_sources {
        let hid: i64 = id
            .parse()
            .map_err(|_| RunError::Message(format!("handle {id} is not a number")))?;
        let h = handle::get(registry.store(), hid)?.ok_or(HandleError::NotFound(hid))?;
        if h.withdrawn_at.is_some() {
            return Err(HandleError::Withdrawn(hid).into());
        }
        let expired = !h.has_rows();
        let stale = h.epoch != epoch_now;
        if pin && expired {
            return Err(HandleError::Expired(hid).into());
        }
        if pin || (!stale && !expired) {
            // record 55 K7, small lists at plain (the ruling of 2026-10-13):
            // a handle whose list was held back holds no row, and a set read
            // from it would answer none as if it were empty
            if h.rows_held() {
                return Err(HandleError::Held(hid).into());
            }
            handle::touch(registry.store(), hid)?;
            continue;
        }
        let stored = h.ask.clone().ok_or_else(|| {
            RunError::Message(format!("handle {hid} stores no ask to re-evaluate"))
        })?;
        let fresh = run_at(
            registry,
            Request {
                ask: stored,
                names: req.names,
                scope: req.scope,
                principal: req.principal,
                node: req.node,
                pack_version: req.pack_version,
                scheme: req.scheme,
                bounds: req.bounds,
                page_rows: req.page_rows,
                name: None,
                keep: false,
                after: None,
                limit: None,
                may_project_raw: false,
                purpose: None,
                reader: lend(&mut reader),
            },
            depth + 1,
        )?;
        // a fresh answer held back whole is no source either, and its keys
        // compared with the handle's would say how many it holds
        if fresh.answer.rows_held {
            return Err(HandleError::Held(hid).into());
        }
        let (added, removed) = if expired {
            (0, 0)
        } else {
            let before: std::collections::BTreeSet<i64> = handle::keys(registry.store(), hid)?
                .into_iter()
                .map(|(k, _)| k)
                .collect();
            let after: std::collections::BTreeSet<i64> =
                handle::keys(registry.store(), fresh.handle.id)?
                    .into_iter()
                    .map(|(k, _)| k)
                    .collect();
            (
                after.difference(&before).count(),
                before.difference(&after).count(),
            )
        };
        drift.push(Drift {
            set: set_name.clone(),
            handle: hid,
            replaced_by: fresh.handle.id,
            expired,
            added,
            removed,
            epoch_then: h.epoch,
            epoch_now,
        });
        if let Some(s) = ask.sets.get_mut(&set_name) {
            s.from = Some(Src::Handle {
                id: fresh.handle.id.to_string(),
                pin: true,
            });
        }
    }
    // the answer
    let mut runner = Runner {
        names: req.names,
        scheme: req.scheme,
        bounds: req.bounds,
        reader: lend(&mut reader),
        unsealed: req.scope.unsealed,
        sessions_fresh: &sessions_fresh,
    };
    let (compiled, mut answer) = runner.answer(registry, &ask, &validated, req.after, req.limit)?;
    // the post pass
    let mut over: BTreeMap<String, f64> = BTreeMap::new();
    // record 55 K7, small counts at plain (the ruling of 2026-10-12): a
    // share's denominator is read as it is, and where it is a count of
    // fewer than MEASURE_K subjects a quasi identifying field chose, every
    // share over it is held back, since a share shown and its count say it
    let mut small_over: BTreeSet<String> = BTreeSet::new();
    for m in &ask.out.measures {
        for (kind, spec) in &m.0 {
            if kind == "share"
                && let Some(set) = spec.get("over").and_then(Value::as_str)
                && !over.contains_key(set)
            {
                let counted = count_level(&ask, set);
                let v = validate(&counted, req.names, req.scope).map_err(AskError::Invalid)?;
                let small = v.quasi_sets.contains(set);
                let (_, a) = runner.answer(registry, &counted, &v.counting_all(), None, None)?;
                // the distinct subjects of the set named; for a group set
                // the subjects under its groups, where it was the number of
                // groups. A set whose rows have no subject (the groups of
                // cohorts) counts none, and a share over it is of its rows.
                let subjects = match a.rows.first() {
                    Some(r) => match r.opt_int(1)? {
                        Some(n) => n,
                        None => r.int(0)?,
                    },
                    None => 0,
                };
                if small && subjects > 0 && subjects < crate::validate::MEASURE_K {
                    small_over.insert(set.to_string());
                    over.insert(set.to_string(), 0.0);
                } else {
                    over.insert(set.to_string(), subjects as f64);
                }
            }
        }
    }
    let stored_answer = answer.clone();
    // who is under a grouped answer, each once (2026-12-06)
    let subjects = people_under(registry, &mut runner, &ask, req.names, req.scope)?;
    // a scalar the answer lacks but a group's child exposes: per group
    let mut group_columns = group_scalars(
        registry,
        &mut runner,
        &ask,
        &validated,
        req.names,
        req.scope,
        &mut answer,
    )?;
    let remaining: Vec<(usize, &crate::ast::Measure)> = ask
        .out
        .measures
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            m.0.iter().all(|(kind, spec)| {
                !measure::is_scalar(kind)
                    || spec
                        .get("of")
                        .and_then(Value::as_str)
                        .is_some_and(|of| stored_answer.columns.iter().any(|c| c == of))
            })
        })
        .collect();
    let mut measured = measure::apply(&mut answer, &remaining, &over)?;
    // record 55 K7: a share of a column with values held back holds them
    // back too, in the same rows; a share of a count is held as the count
    // is, and a share over a small count of rows a quasi identifying field
    // chose is held in every row (null, as a share over none is)
    let over_of = |of: &str| -> Option<&str> {
        ask.out.measures.iter().find_map(|m| {
            let spec = m.0.get("share")?;
            (spec.get("of").and_then(Value::as_str) == Some(of))
                .then(|| spec.get("over").and_then(Value::as_str))
                .flatten()
        })
    };
    let mut shares_held: Vec<(usize, bool)> = Vec::new();
    for name in &measured.columns {
        let Some(of) = name.strip_prefix("share.") else {
            continue;
        };
        let Some(at) = answer.columns.iter().position(|c| c == name) else {
            continue;
        };
        let from = answer.columns.iter().position(|c| c == of);
        let small = over_of(of).is_some_and(|s| small_over.contains(s));
        if small && !answer.rows.is_empty() {
            shares_held.push((at, true));
        } else if let Some(from) = from
            && answer.held_back.contains(&from)
        {
            shares_held.push((at, answer.held_counts.contains(&from)));
        }
    }
    for (at, count) in shares_held {
        answer.held_back.push(at);
        if count {
            answer.held_counts.push(at);
        }
    }
    // the columns in the answer's order: the group's scalars, then the shares
    group_columns.append(&mut measured.columns);
    measured.columns = group_columns;
    // the handle, from the answer before any identifier
    let grain = ask
        .sets
        .get(&ask.out.set)
        .map(|s| s.grain)
        .ok_or_else(|| RunError::Message(format!("no set {}", ask.out.set)))?;
    let params: Value = ask
        .params
        .iter()
        .map(|(k, d)| (k.clone(), d.value.clone().unwrap_or(Value::Null)))
        .collect::<serde_json::Map<String, Value>>()
        .into();
    // every selection read, pinned at validate or already pinned in the
    // document, once per set
    let mut pinned: Vec<Value> = inlined
        .iter()
        .map(|i| json!({"set": i.set, "selection": i.name, "version": i.version}))
        .collect();
    for (set, name, v) in &prepared.pinned {
        if !inlined.iter().any(|i| i.set == *set) {
            pinned.push(json!({"set": set, "selection": name, "version": v}));
        }
    }
    let mut unresolved = serde_json::Map::new();
    for decl in ask.values.values() {
        if let Some(shape) = crate::values::shape(registry.store(), &decl.upload)
            .map_err(|e| RunError::Message(e.to_string()))?
        {
            unresolved.insert(decl.upload.clone(), shape);
        }
    }
    let disclosure = if req.scope.federated {
        "federated"
    } else {
        "local"
    };
    let suppression = suppression_of(req.scope);
    let scheme_digest = req.scheme.digest();
    let provenance = Provenance {
        principal: req.principal,
        node: req.node,
        pack_version: req.pack_version,
        // as it stands now: a statement of the post pass may have been the
        // first to read a session and built some
        epoch: registry.meta().epoch,
        scheme_digest: Some(&scheme_digest),
        disclosure,
        suppression,
    };
    let store = registry.store();
    // a handle's name is its own: a name in use is refused in words before
    // anything is written, never as the store's constraint (lab 26, defect 18)
    if let Some(name) = req.name
        && !handle::by_name(store, name)?.is_empty()
    {
        return Err(RunError::NameTaken(name.to_string()));
    }
    store.begin()?;
    let saved = (|| -> Result<(Handle, Vec<Handle>), RunError> {
        let spec = Spec {
            name: req.name,
            grain,
            ask: Some(&ask),
            params: params.clone(),
            selection_versions: Value::Array(pinned.clone()),
            values_unresolved: Value::Object(unresolved.clone()),
            provenance: provenance.clone(),
            page_rows: req.page_rows,
        };
        let mut h = handle::save(store, &spec, &stored_answer)?;
        if let Some(subjects) = &subjects {
            handle::set_subjects(store, &mut h, subjects)?;
        }
        Ok((h, Vec::new()))
    })();
    let (h, mut kept) = match saved {
        Ok(v) => v,
        Err(e) => {
            registry.store().rollback().ok();
            return Err(e);
        }
    };
    registry.store().commit()?;
    // the kept sets, each its own handle of keys
    if req.keep {
        let keeps: Vec<String> = ask
            .keep
            .iter()
            .filter(|k| **k != ask.out.set && ask.sets.contains_key(*k))
            .cloned()
            .collect();
        for set in keeps {
            let variant = keys_level(&ask, &set);
            let v = validate(&variant, req.names, req.scope).map_err(AskError::Invalid)?;
            let (_, a) = runner.answer(registry, &variant, &v, None, None)?;
            let name = req.name.map(|n| format!("{n}/{set}"));
            let spec = Spec {
                name: name.as_deref(),
                grain: variant.sets[&set].grain,
                ask: Some(&variant),
                params: params.clone(),
                selection_versions: Value::Array(pinned.clone()),
                values_unresolved: Value::Object(unresolved.clone()),
                provenance: provenance.clone(),
                page_rows: req.page_rows,
            };
            let store = registry.store();
            store.begin()?;
            match handle::save(store, &spec, &a) {
                Ok(k) => {
                    store.commit()?;
                    kept.push(k);
                }
                Err(e) => {
                    store.rollback().ok();
                    return Err(e.into());
                }
            }
        }
    }
    // the identifiers, gated by the caller's detail, with an audit row
    let identifiers = ask.out.identifiers.clone();
    if !identifiers.is_empty() {
        if !req.may_project_raw {
            return Err(RunError::Forbidden(
                "identifiers are projected only at detail sensitive".into(),
            ));
        }
        reveal_into(
            registry,
            &mut answer,
            &identifiers,
            req.principal,
            req.purpose,
        )?;
        handle::read_audit(
            registry.store(),
            req.principal,
            h.id,
            &identifiers,
            answer.rows.len(),
            req.purpose,
            epoch_now,
        )?;
    }
    Ok(Outcome {
        hash,
        compiled,
        answer,
        handle: h,
        kept,
        drift,
        measured,
        identifiers,
        inlined,
        subjects,
    })
}

/// The scalar measures over a group answer's child (gold C's `stddev {of:
/// age}` over `people`, per cohort): the child's rows are read with the
/// group's by tuple, grouped in Rust, and one column per measure joins
/// the answer by its key. Record 55 K7, the ruling of 2026-10-12: the rows
/// are read inside the engine as they are, never shaped, since the answer
/// carries none of them, and below detail quasi a group's spread of a quasi
/// identifying field is answered where the group holds `MEASURE_K`
/// subjects with a value and held back (null) where it holds fewer; the
/// validator refuses its median and percentiles there.
fn group_scalars(
    registry: &mut Registry,
    runner: &mut Runner<'_>,
    ask: &Ask,
    validated: &Validated,
    names: &dyn Names,
    scope: &Scope,
    answer: &mut Answer,
) -> Result<Vec<String>, RunError> {
    let set = &ask.sets[&ask.out.set];
    let Some(g) = &set.group else {
        return Ok(Vec::new());
    };
    let wanted: Vec<(String, String, Option<f64>)> = ask
        .out
        .measures
        .iter()
        .flat_map(|m| m.0.iter())
        .filter(|(kind, _)| measure::is_scalar(kind))
        .filter_map(|(kind, spec)| {
            let of = spec.get("of").and_then(Value::as_str)?;
            let p = spec.get("p").and_then(Value::as_f64);
            (!answer.columns.iter().any(|c| c == of)).then(|| (kind.clone(), of.to_string(), p))
        })
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let tuple = |row: &Row, from: usize, n: usize| -> String {
        row.0[from..from + n]
            .iter()
            .map(crate::exec::render)
            .collect::<Vec<_>>()
            .join("\t")
    };
    // the group's by tuple per answer key
    let mut gv = ask.clone();
    gv.out = Out {
        set: ask.out.set.clone(),
        level: Level::Record,
        columns: g.by.clone(),
        measures: Vec::new(),
        identifiers: Vec::new(),
        order: Vec::new(),
        limit: None,
    };
    gv.keep = Vec::new();
    let v = inside(validate(&gv, names, scope).map_err(AskError::Invalid)?);
    let (_, groups) = runner.answer(registry, &gv, &v, None, None)?;
    let by_n = g.by.len();
    let key_of: BTreeMap<String, i64> = groups
        .rows
        .iter()
        .filter_map(|r| Some((tuple(r, 2, by_n), r.opt_int(0).ok().flatten()?)))
        .collect();
    // the child's rows with the by tuple and every measured field
    let ofs: Vec<String> = {
        let mut o: Vec<String> = wanted.iter().map(|(_, of, _)| of.clone()).collect();
        o.sort();
        o.dedup();
        o
    };
    let mut cv = ask.clone();
    let mut columns = g.by.clone();
    columns.extend(ofs.iter().map(|o| crate::ast::Clause::field(o)));
    cv.out = Out {
        set: g.of.clone(),
        level: Level::Record,
        columns,
        measures: Vec::new(),
        identifiers: Vec::new(),
        order: Vec::new(),
        limit: None,
    };
    cv.keep = Vec::new();
    let v = inside(validate(&cv, names, scope).map_err(AskError::Invalid)?);
    let (_, child) = runner.answer(registry, &cv, &v, None, None)?;
    if child.truncated {
        return Err(MeasureError::Truncated.into());
    }
    // per measured field and group: its values, and whose they are (the
    // subject, or the row where the child has none)
    let mut values: BTreeMap<(String, i64), (Vec<f64>, BTreeSet<String>)> = BTreeMap::new();
    for r in &child.rows {
        let Some(k) = key_of.get(&tuple(r, 2, by_n)) else {
            continue;
        };
        let whose = match r.0.get(1) {
            Some(Cell::Int(subject)) => format!("subject {subject}"),
            _ => format!(
                "row {}",
                r.0.first().map(crate::exec::render).unwrap_or_default()
            ),
        };
        for (i, of) in ofs.iter().enumerate() {
            if let Some(x) = r.0.get(2 + by_n + i).and_then(measure::number) {
                let (xs, who) = values.entry((of.clone(), *k)).or_default();
                xs.push(x);
                who.insert(whose.clone());
            }
        }
    }
    let k_subjects = crate::validate::MEASURE_K;
    let mut added = Vec::new();
    for (kind, of, p) in &wanted {
        let name = measure::name_of(kind, of, *p);
        // the group's spread of a quasi identifying field, held to its
        // subjects below detail quasi (record 55 K7, 2026-10-12)
        let held = validated.held_measures.contains(&name);
        let mut held_back = false;
        for row in answer.rows.iter_mut() {
            let k = row.opt_int(0).ok().flatten();
            let cell = match k.and_then(|k| values.get(&(of.clone(), k)).cloned()) {
                Some((_, who)) if held && (who.len() as i64) < k_subjects => {
                    held_back = true;
                    Cell::Null
                }
                Some((mut xs, _)) => {
                    measure::scalar(kind, &mut xs, *p)?.map_or(Cell::Null, Cell::Double)
                }
                None => {
                    held_back |= held;
                    Cell::Null
                }
            };
            row.0.push(cell);
        }
        if held_back {
            answer.held_back.push(answer.columns.len());
        }
        answer.columns.push(name.clone());
        added.push(name);
    }
    Ok(added)
}

/// A validation for a read the engine makes for itself, whose rows never
/// leave it (record 55 K7): nothing shaped and nothing held, so a group's
/// keys match their rows and a measure reads the values themselves. What
/// leaves is held where the answer's own validation says.
fn inside(mut v: Validated) -> Validated {
    v.shaped.clear();
    v.held.clear();
    v.counting_all()
}

/// Append one column per namespace to every row, the subject's identifier
/// decrypted through the linkage store (which writes its own read audit).
fn reveal_into(
    registry: &mut Registry,
    answer: &mut Answer,
    namespaces: &[String],
    principal: &str,
    purpose: Option<&str>,
) -> Result<(), RunError> {
    let subject_col = answer
        .columns
        .iter()
        .position(|c| c == "_subject")
        .ok_or_else(|| RunError::Message("the answer carries no subject to identify".into()))?;
    let key = registry.pseudonym_key()?;
    let keys = Subkeys::derive(&key);
    let mut lk = registry.open_linkage()?;
    let mut cache: BTreeMap<i64, Vec<(String, String)>> = BTreeMap::new();
    for row in answer.rows.iter_mut() {
        let subject = row.0.get(subject_col).and_then(|c| match c {
            Cell::Int(i) => Some(*i),
            _ => None,
        });
        let none: Vec<(String, String)> = Vec::new();
        let revealed: &Vec<(String, String)> = match subject {
            Some(s) => match cache.entry(s) {
                Entry::Occupied(o) => o.into_mut(),
                Entry::Vacant(v) => {
                    let r = linkage::reveal(&mut lk, &keys, s, principal, purpose)?
                        .into_iter()
                        .map(|r| (r.id_type, r.value))
                        .collect();
                    v.insert(r)
                }
            },
            None => &none,
        };
        for ns in namespaces {
            let values: Vec<&str> = revealed
                .iter()
                .filter(|(t, _)| t == ns)
                .map(|(_, v)| v.as_str())
                .collect();
            row.0.push(if values.is_empty() {
                Cell::Null
            } else {
                Cell::Text(values.join(";"))
            });
        }
    }
    answer.columns.extend(namespaces.iter().cloned());
    Ok(())
}

/// Both SQL texts of a document, with its selections inlined: `nils ask
/// explain --dialect`.
pub fn explain(
    registry: &mut Registry,
    ask: Ask,
    names: &dyn Names,
    scope: &Scope,
    scheme: &Scheme,
) -> Result<Explained, RunError> {
    let prepared = prepare(ask, names, scope)?;
    let mut ask = prepared.ask;
    let inlined = inline_selections(registry, &mut ask)?;
    let validated = if inlined.is_empty() {
        prepared.validated
    } else {
        validate(&ask, names, scope).map_err(AskError::Invalid)?
    };
    let schema = registry.store().schema().map(str::to_string);
    let mut texts = Vec::new();
    for dialect in [Dialect::Sqlite, Dialect::Postgres] {
        let ctx = Context {
            names,
            dialect,
            schema: (dialect == Dialect::Postgres)
                .then(|| schema.clone())
                .flatten(),
            window_days: scheme.window_days,
            scheme_digest: scheme.digest(),
            after: None,
            limit: None,
            withhold_sealed: !scope.unsealed,
        };
        texts.push(compile(&ask, &validated, &ctx)?);
    }
    let pg = texts.pop().expect("postgres");
    let lite = texts.pop().expect("sqlite");
    Ok(Explained {
        hash: prepared.hash,
        params: lite.params.len(),
        columns: lite.columns.clone(),
        sqlite: lite.sql,
        postgres: pg.sql,
        inlined,
    })
}

/// What the compiler refuses of a document, as issues at its paths, no
/// statement run (Wave 4c, kineuro/nils#93: validate compiles what run
/// would). None where it compiles, and none where it is refused before it
/// is compiled, which its validation says. Every key of a group it cannot
/// read is here at once, and every column and order key of the answer, so
/// a caller mends them in one turn (2026-11-13).
pub fn not_compilable(
    registry: &mut Registry,
    ask: &Ask,
    names: &dyn Names,
    scope: &Scope,
    scheme: &Scheme,
) -> Vec<Issue> {
    match explain(registry, ask.clone(), names, scope, scheme) {
        Err(RunError::Compile(e)) => e.issues(),
        _ => Vec::new(),
    }
}

/// The first cell of a count level answer, for callers reading a count.
pub fn count_of(row: &Row) -> Result<i64, RunError> {
    Ok(row.int(0)?)
}
