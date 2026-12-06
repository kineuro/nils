// SPDX-License-Identifier: AGPL-3.0-only

//! Strict validation (§4.4, rule 14): what storage and execution accept.
//! Every refusal carries one code of the fixed taxonomy, the path of the
//! slot it is about (`sets.<name>.<slot>[i]`), and the next call that would
//! settle it. The catalog is reached through [`Names`], which the catalog
//! crate implements over a registry and a test implements over a fixture.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ast::{Arg, Ask, Clause, Grain, Level, ParamType, Policy, SchemeRef, Set, Src};

/// The class of a field (§4.4, rule 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Class {
    Technical,
    QuasiIdentifying,
    Clinical,
    Sensitive,
    Identifying,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldInfo {
    pub class: Class,
    /// Whether the field is a date.
    pub dated: bool,
    /// Whether the field may leave the node in a federated answer.
    pub federated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KindInfo {
    pub precision: String,
    pub sensitive: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DerivedInfo {
    pub grain: Grain,
    pub params: Vec<String>,
}

/// A comparability level's members, for the signature (§6): what compares
/// exactly (axes, the acquisition type, physics to the digit) and what
/// rounds to a step.
#[derive(Debug, Clone, PartialEq)]
pub struct LevelSpec {
    pub exact: Vec<String>,
    pub rounded: Vec<(String, f64)>,
}

/// Where a field lives, for the compiler (§11): the table and column, and
/// the case folded companion of a text column when it has one (§11.3).
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnRef {
    pub table: String,
    pub column: String,
    pub ci: Option<String>,
    /// The value the field reads as where its row holds none, when the
    /// catalog gives one: a stack of no acquisition family has no row of
    /// `stack_family`, and reads `none`, which is a value like the others
    /// (`<> swi` keeps it), not a value nobody knows.
    pub absent: Option<String>,
}

/// A dataset a stack can be in (Wave 7a): its name, and the `source` rows
/// (the roots its digests read) that are its own. Nima, 2026-10-12: a
/// dataset is a folder that holds stacks; a stack is in every dataset
/// whose source holds a file of it, and a subject or a session is counted
/// in every dataset holding one of its stacks. Only a cohort has members.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dataset {
    pub name: String,
    pub sources: Vec<i64>,
    /// Its place's id, which a dataset's own picks name (`picked`).
    pub id: i64,
}

/// The table a `dataset` field names in the catalog (Wave 7a): the name is
/// the place's, read through the sources holding a file of the stack.
pub const DATASET_TABLE: &str = "place";

/// Whether a path reads a `dataset` field: its own (`dataset`) or a carried
/// level's or a named set's (`subject.dataset`, `visits.dataset`). A
/// measure's path is never one.
pub fn is_dataset_path(path: &str) -> bool {
    path == "dataset" || (path.ends_with(".dataset") && !is_measure_path(path))
}

/// One value of a classification axis by its names (Wave 7a): the
/// identity, the label, and the identities it had before a rename.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxisValueNames {
    pub id: String,
    pub label: String,
    pub aliases: Vec<String>,
    /// What a row stores where the axis stores labels and the label changed
    /// after rows were written (record 55, ruling 23); none where a row
    /// stores the label.
    pub stored: Option<String>,
    /// Other words a person knows the value by, as the pack lists them
    /// (`terms`): a vendor's name for a sequence, a spelling, a
    /// radiologist's word. They are no names of the value: a document
    /// that writes one is refused, and only a question authored as text
    /// has one read as the value, where one value of the axis alone has
    /// it ([`AxisNames::read_word`]).
    pub terms: Vec<String>,
}

/// How a text names a value that is not written in the word the pack
/// stores ([`AxisNames::read_word`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spelling {
    /// Another name of the value, written exactly: its identity, an
    /// earlier name, its label or the spelling rows keep.
    Name,
    /// A name of the value but for letter case or the space around it.
    Folded,
    /// A word the pack lists for the value (`terms`), in any letter case.
    Term,
}

/// A text as it is compared where case and surrounding space do not
/// count.
fn folded(text: &str) -> String {
    text.trim().to_lowercase()
}

/// What the pack says of an axis beside the names of its values: whether a
/// stack may hold several of them, and the coarse forms declared around it
/// (`coarse_of` and `covers` in the pack's axis files). A catalog that
/// knows the values alone (a fixture) answers the default: one value a
/// stack, no coarse form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AxisKin {
    /// Whether a stack may hold several values of the axis.
    pub multi: bool,
    /// The axis this one is the coarse form of, where it is one.
    pub coarse_of: Option<String>,
    /// The axes that are this one's coarse form.
    pub wider: Vec<WiderAxis>,
    /// The values of the axis a question counts unless it says otherwise
    /// (the pack's `ask_default`), by identity: a stack set of a question
    /// authored as text that names no value of the axis is read as
    /// keeping these ([`crate::reading`]). Empty where the pack declares
    /// none, and then nothing is added.
    pub ask_default: Vec<String>,
    /// The value the pack's rules give the axis where nothing else says
    /// (`default`), by identity, where it is a value of the axis. A stack
    /// nothing has sorted yet holds no value; where this one is among
    /// `ask_default`, the clause added by default counts such a stack too.
    pub default: Option<String>,
}

/// An axis that is the coarse form of another: each of its values that
/// covers values of the finer axis, with those values, by identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WiderAxis {
    pub axis: String,
    pub values: Vec<(String, Vec<String>)>,
    /// The pack's `read_for`: each value of this axis that a question is
    /// read as where it writes, alone, one of the finer values listed with
    /// it, by identity ([`crate::reading`]). Empty where the pack declares
    /// none, and then nothing is read wider.
    pub read_for: Vec<(String, Vec<String>)>,
}

/// A classification axis as a document names its values (Wave 7a). A
/// document may name a value by its identity, by an identity it had before
/// a rename, or by its label, and a row may hold any of them: the rules
/// write the name the pack stores (with `stores: label`, post_contrast's
/// `given` is `1` and base's `T2starw` is `T2*w`), and a person's decision
/// may hold the identity. Whichever a document writes, it is answered with
/// every row that holds the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxisNames {
    /// Whether a row stores a value's label rather than its identity.
    pub stores_label: bool,
    pub values: Vec<AxisValueNames>,
}

impl AxisNames {
    /// The value a document's text names: by its identity first, then by
    /// an identity it had before a rename, then by its label.
    pub fn named(&self, text: &str) -> Option<&AxisValueNames> {
        self.values
            .iter()
            .find(|v| v.id == text)
            .or_else(|| {
                self.values
                    .iter()
                    .find(|v| v.aliases.iter().any(|a| a == text))
            })
            .or_else(|| self.values.iter().find(|v| v.label == text))
            .or_else(|| {
                self.values
                    .iter()
                    .find(|v| v.stored.as_deref() == Some(text))
            })
    }

    /// The one value a text names by another spelling than the word the
    /// pack stores, with that word: what a question authored as text is
    /// rewritten to ([`crate::reading`]). None where the text is the stored
    /// word already or names no value, and none where the vocabulary does
    /// not name exactly one value by it (a label of one value that is the
    /// identity of another), or where the stored word read back would name
    /// another value first: such a text is left as written and is read as
    /// it always was ([`AxisNames::named`]).
    pub fn other_spelling<'a>(&'a self, text: &str) -> Option<(&'a AxisValueNames, &'a str)> {
        let mut named = self.values.iter().filter(|v| {
            v.id == text
                || v.label == text
                || v.stored.as_deref() == Some(text)
                || v.aliases.iter().any(|a| a == text)
        });
        let v = named.next()?;
        if named.next().is_some() {
            return None;
        }
        let stored = self.stored(v);
        (stored != text && self.named(stored).is_some_and(|back| back.id == v.id))
            .then_some((v, stored))
    }

    /// The values of the axis that have a text among their names or
    /// among the words the pack lists for them (`terms`), letter case and
    /// surrounding space aside, each with whether it is only a listed word
    /// of that value. What a text that names no value exactly may mean.
    pub fn listed(&self, text: &str) -> Vec<(&AxisValueNames, bool)> {
        let text = folded(text);
        if text.is_empty() {
            return Vec::new();
        }
        let is = |name: &str| folded(name) == text;
        self.values
            .iter()
            .filter_map(|v| {
                let name = is(&v.id)
                    || is(&v.label)
                    || v.stored.as_deref().is_some_and(is)
                    || v.aliases.iter().any(|a| is(a));
                (name || v.terms.iter().any(|t| is(t))).then_some((v, !name))
            })
            .collect()
    }

    /// The one value a text of a question authored as text is read as,
    /// with the word the pack stores for it and how the text names it
    /// ([`crate::reading`]). A text that names a value exactly is that
    /// value and nothing else ([`AxisNames::other_spelling`]), so nothing
    /// a document may write today is read differently. A text that names
    /// none exactly is looked up among the names and the listed words of
    /// every value, letter case and surrounding space aside
    /// ([`AxisNames::listed`]), and is read where exactly one value has
    /// it. None where the text is the stored word, where two values share
    /// it, where no value has it, and where the stored word read back
    /// would name another value: the text is left as written, for the
    /// validator to accept or refuse as it always did.
    pub fn read_word<'a>(&'a self, text: &str) -> Option<(&'a AxisValueNames, &'a str, Spelling)> {
        if self.named(text).is_some() {
            return self
                .other_spelling(text)
                .map(|(v, stored)| (v, stored, Spelling::Name));
        }
        let found = self.listed(text);
        let [(v, term)] = found.as_slice() else {
            return None;
        };
        let stored = self.stored(v);
        self.named(stored)
            .is_some_and(|back| back.id == v.id)
            .then_some((
                *v,
                stored,
                if *term {
                    Spelling::Term
                } else {
                    Spelling::Folded
                },
            ))
    }

    /// The name the pack stores for a value: the one form a group's key
    /// and the value sampler answer.
    pub fn stored<'a>(&self, v: &'a AxisValueNames) -> &'a str {
        if self.stores_label {
            v.stored.as_deref().unwrap_or(&v.label)
        } else {
            &v.id
        }
    }

    /// Every text a row may hold for a value: the name the pack stores,
    /// then each other name of it that names no other value of the axis.
    pub fn held(&self, v: &AxisValueNames) -> Vec<String> {
        let mut out = vec![self.stored(v).to_string()];
        let others = std::iter::once(&v.id)
            .chain(std::iter::once(&v.label))
            .chain(v.aliases.iter());
        for name in others {
            let elsewhere = self.values.iter().any(|w| {
                w.id != v.id && (w.id == *name || w.label == *name || w.aliases.contains(name))
            });
            if !elsewhere && !out.contains(name) {
                out.push(name.clone());
            }
        }
        out
    }

    /// The name a person reads for a value: its label where the axis stores
    /// labels, its identity where it stores identities. The name the pack
    /// stores, except where a label changed after rows were written
    /// (`stored`, record 55, ruling 23): `SPGRE` where rows keep `FLASH`.
    pub fn shown<'a>(&self, v: &'a AxisValueNames) -> &'a str {
        if self.stores_label { &v.label } else { &v.id }
    }

    /// Each text a row may hold that is not the name a person reads, with
    /// that name: how a group's key and the value sampler show a value in
    /// one form, the word the pack shows, whichever form its rows hold.
    pub fn shown_synonyms(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for v in &self.values {
            let shown = self.shown(v);
            for name in self.held(v) {
                if name != shown {
                    out.push((name, shown.to_string()));
                }
            }
        }
        out
    }

    /// Each text a row may hold that is not the name the pack stores, with
    /// the name it stores: how a level's signature reads a value in one
    /// form whichever form its rows hold.
    pub fn synonyms(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for v in &self.values {
            let stored = self.stored(v);
            for name in self.held(v) {
                if name != stored {
                    out.push((name, stored.to_string()));
                }
            }
        }
        out
    }
}

/// What validation asks the catalog (§9).
pub trait Names {
    /// A field of a level (`subject`, `study`, `series`, `session`, `stack`,
    /// `instance`, `event`, `cohort`), by its catalog path.
    fn field(&self, level: &str, path: &str) -> Option<FieldInfo>;
    /// The kept acquisition families of the stacks (`stack_family`, the
    /// stack field `acquisition_family`) brought up to date before a
    /// statement reads them, on the registry's own connection: the reading
    /// is the classifier's, which the language does not know, so whoever
    /// serves the names does it. Nothing where the names keep none.
    fn freshen_families(&self, _registry: &mut nils_registry::Registry) -> Result<(), String> {
        Ok(())
    }
    /// The values of a classification axis, by identity; none for an
    /// unknown axis.
    fn axis_values(&self, axis: &str) -> Option<Vec<String>>;
    /// The values of a classification axis by their names, and which name
    /// a row stores (Wave 7a); none for an unknown axis. A catalog that
    /// knows the identities alone (a fixture) answers them, each its own
    /// label.
    fn axis_names(&self, axis: &str) -> Option<AxisNames> {
        self.axis_values(axis).map(|values| AxisNames {
            stores_label: false,
            values: values
                .into_iter()
                .map(|id| AxisValueNames {
                    label: id.clone(),
                    id,
                    aliases: Vec::new(),
                    stored: None,
                    terms: Vec::new(),
                })
                .collect(),
        })
    }
    /// What the pack says of an axis beside its values' names: whether it
    /// holds several values a stack, and its coarse forms. A catalog that
    /// knows neither answers the default.
    fn axis_kin(&self, axis: &str) -> AxisKin {
        let _ = axis;
        AxisKin::default()
    }
    fn kind(&self, name: &str) -> Option<KindInfo>;
    fn level(&self, name: &str) -> bool;
    /// A library set shipped by the pack, and its grain.
    fn role(&self, name: &str) -> Option<Grain>;
    /// A stored scheme's digest.
    fn scheme(&self, name: &str) -> Option<String>;
    fn cohort(&self, name: &str) -> bool;
    /// A saved ask's current version.
    fn selection(&self, name: &str) -> Option<u64>;
    fn handle(&self, id: &str) -> Option<Grain>;
    fn upload(&self, id: &str) -> bool;
    fn derived(&self, name: &str) -> Option<DerivedInfo>;
    /// The registry's reading of dates (Wave 5 section 12.6); a fixture
    /// answers the default.
    fn locale(&self) -> crate::hash::Locale {
        crate::hash::Locale::default()
    }
    /// The column a field reads, for the compiler; a catalog that has no
    /// columns (a fixture) answers none, and compiling refuses the field.
    fn column(&self, level: &str, path: &str) -> Option<ColumnRef> {
        let _ = (level, path);
        None
    }
    /// A comparability level's members, for the compiler.
    fn level_spec(&self, name: &str) -> Option<LevelSpec> {
        let _ = name;
        None
    }
    /// Every field of a level, for the affordances' fillers; identifying
    /// fields have no record, sensitive ones come with their class so the
    /// caller applies the scope.
    fn fields_of(&self, level: &str) -> Vec<(String, FieldInfo)> {
        let _ = level;
        Vec::new()
    }
    /// Every event kind, with its sensitivity.
    fn kinds(&self) -> Vec<(String, KindInfo)> {
        Vec::new()
    }
    /// Every classification axis.
    fn axes(&self) -> Vec<String> {
        Vec::new()
    }
    /// Every comparability level.
    fn levels(&self) -> Vec<String> {
        Vec::new()
    }
    /// Every role the pack ships.
    fn roles(&self) -> Vec<String> {
        Vec::new()
    }
    /// Every cohort.
    fn cohorts(&self) -> Vec<String> {
        Vec::new()
    }
    /// Every derived field.
    fn derived_fields(&self) -> Vec<(String, DerivedInfo)> {
        Vec::new()
    }
    /// The datasets a stack can be of (Wave 7a), for the compiler and for
    /// checking a name a document compares a `dataset` field with. A
    /// fixture knows none.
    fn datasets(&self) -> Vec<Dataset> {
        Vec::new()
    }
    /// The ID types an answer may name (2026-12-06), by name: the subject
    /// field `id_types` lists a subject's among these alone, never a type
    /// whose values the registry never keeps. A fixture knows none.
    fn id_types(&self) -> Vec<String> {
        Vec::new()
    }
}

/// The principal's scope, as the catalog's policy sees it.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    pub federated: bool,
    /// Classes the principal may project raw (§9).
    pub classes: BTreeSet<Class>,
    /// Record 48, D1 of the move: whether the principal reads the stacks of
    /// a sample sealed now. Every one is left out of every answer (and so
    /// of every count, group and measure over stacks) unless it does; only
    /// the certificate's grant, or the keyboard's `--unsealed-access`, and a
    /// selection frozen into a campaign, a seal or a label set, set it.
    pub unsealed: bool,
}

/// The taxonomy (§4.4, rule 14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    UnknownSet,
    UnknownField,
    AmbiguousPath,
    GrainMismatch,
    Cycle,
    NotDated,
    NotFunctional,
    AmbiguousParent,
    UnknownValue,
    UnknownLevel,
    ForbiddenField,
    FederatedScope,
    SchemeMismatch,
    SelectionOutdated,
    BindingDropped,
    MissingOrder,
    NotReleasable,
    Truncated,
    StaleOptions,
    /// What the compiler refuses: validate compiles what run would (Wave 4c).
    NotCompilable,
    /// A diagnosis's warning: a filter on a date difference keeps nothing
    /// and keeps rows with its two dates the other way round.
    ReversedDates,
    /// A set counts its rows in order (`ordinal`, `prev`, `next`) and then
    /// cuts them by a `where` clause that reads nothing of that count.
    SequenceBeforeWhere,
    /// A set filters or orders by a count of rows in order that a set it
    /// is drawn from made, after a set between them kept only some rows.
    SequenceInherited,
    /// A diagnosis's warning: a filter on one value of an axis kept a small
    /// share of its rows, and sibling values of the axis hold most of the
    /// rest.
    NarrowValue,
    /// A diagnosis's warning: a stack set keeps no row, and it keeps rows
    /// with this one clause left out, so this clause and the clause the set
    /// came to nothing at hold together on no stack.
    EmptiedBy,
    /// A diagnosis's warning (2026-12-06): a group or a count reaches its
    /// people through a stack set whose clause on an axis was added by
    /// default, and that clause left out people whose only stacks are of
    /// other kinds.
    PeopleDroppedByDefault,
}

impl Code {
    pub fn name(self) -> &'static str {
        match self {
            Code::UnknownSet => "unknown_set",
            Code::UnknownField => "unknown_field",
            Code::AmbiguousPath => "ambiguous_path",
            Code::GrainMismatch => "grain_mismatch",
            Code::Cycle => "cycle",
            Code::NotDated => "not_dated",
            Code::NotFunctional => "not_functional",
            Code::AmbiguousParent => "ambiguous_parent",
            Code::UnknownValue => "unknown_value",
            Code::UnknownLevel => "unknown_level",
            Code::ForbiddenField => "forbidden_field",
            Code::FederatedScope => "federated_scope",
            Code::SchemeMismatch => "scheme_mismatch",
            Code::SelectionOutdated => "selection_outdated",
            Code::BindingDropped => "binding_dropped",
            Code::MissingOrder => "missing_order",
            Code::NotReleasable => "not_releasable",
            Code::Truncated => "truncated",
            Code::StaleOptions => "stale_options",
            Code::NotCompilable => "not_compilable",
            Code::ReversedDates => "reversed_dates",
            Code::SequenceBeforeWhere => "sequence_before_where",
            Code::SequenceInherited => "sequence_inherited",
            Code::NarrowValue => "narrow_value",
            Code::EmptiedBy => "emptied_by",
            Code::PeopleDroppedByDefault => "people_dropped_by_default",
        }
    }

    /// A warning leaves the document valid; an error refuses it.
    pub fn is_warning(self) -> bool {
        matches!(
            self,
            Code::SelectionOutdated
                | Code::BindingDropped
                | Code::NotReleasable
                | Code::ReversedDates
                | Code::SequenceBeforeWhere
                | Code::SequenceInherited
                | Code::NarrowValue
                | Code::EmptiedBy
                | Code::PeopleDroppedByDefault
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub code: Code,
    pub path: String,
    pub message: String,
    /// What would settle it: a call, a move, a name to change.
    pub next: String,
    /// The people a warning counts as dropped (`people_dropped_by_default`);
    /// absent on every other issue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dropped: Option<i64>,
}

impl std::fmt::Display for Issue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} at {}: {} ({})",
            self.code.name(),
            self.path,
            self.message,
            self.next
        )
    }
}

/// What a set exposes to the sets that read it and to its own clauses.
#[derive(Debug, Clone, Default)]
pub struct Exposed {
    pub grain: Option<Grain>,
    /// Bindings by name, in order.
    pub bindings: Vec<String>,
    /// Partners by `as`, each a set name.
    pub partners: BTreeMap<String, String>,
    /// The `of` ancestor, by set name.
    pub of: Option<String>,
    /// The sources the set narrows (`from` a set), which pass every binding.
    pub from: Option<String>,
    /// `pick` exposes `pick.tied`, `pick.candidates`, `pick.rank`.
    pub picked: bool,
    /// A group exposes its `by` paths, `_rows`, `_subjects` and aggregates.
    pub group_by: Vec<String>,
    /// Bindings that are a `change` pair, which expose `from_date`,
    /// `to_date`, `precision` and `gap_days` under their name.
    pub change_bindings: Vec<String>,
}

/// The result of a validation: every set's exposure, for the compiler, and
/// the warnings that did not refuse the document.
#[derive(Debug, Clone, Default)]
pub struct Validated {
    pub sets: BTreeMap<String, Exposed>,
    /// Topological order of the sets.
    pub order: Vec<String>,
    pub warnings: Vec<Issue>,
    /// The sets whose totals show only for [`MEASURE_K`] scans or more:
    /// below detail quasi, a group set that totals a measure or groups a
    /// set filtered on one, and a set filtered on a measure whose count or
    /// existence is the answer (Nima's ruling after record 49's review).
    pub small_cells: BTreeSet<String>,
    /// Record 55 K7 (spec §7.1): the places in `out.columns` that read a
    /// quasi identifying field this scope may not project raw, and so are
    /// answered as their shapes (see [`may_project_raw`]).
    pub shaped: BTreeSet<usize>,
    /// Record 55 K7, the ruling of 2026-10-12: the places in `out.columns`
    /// that read a group's mean or count of distinct values of such a
    /// field, answered where the group holds [`MEASURE_K`] subjects with a
    /// value and held back (null) where it holds fewer; each with the
    /// bindings of the answer's group set whose subjects hold it.
    pub held: BTreeMap<usize, BTreeSet<String>>,
    /// The `stddev` of a quasi identifying field of a group's child, by the
    /// name of its column: the group's spread, held back for a group under
    /// [`MEASURE_K`] subjects with a value.
    pub held_measures: BTreeSet<String>,
    /// Record 55 K7, small counts at plain (the ruling of 2026-10-12): the
    /// sets whose rows a quasi identifying field the scope may not project
    /// raw chose or grouped, below detail quasi. A count of such a set is
    /// answered for none or [`MEASURE_K`] subjects and more, and held back
    /// between. Empty at detail quasi and above.
    pub quasi_sets: BTreeSet<String>,
    /// The same ruling: the answer's group counts held back below
    /// [`MEASURE_K`] subjects, and those held beside them so that none is
    /// found by subtraction.
    pub counts: CountRule,
    /// A count the engine makes for itself and reads the rows of alone
    /// ([`Validated::counting_rows`]): the count of a group set then counts
    /// no subjects, and answers null for them.
    pub rows_only: bool,
    /// A count of a group set made for the people under a grouped answer
    /// ([`Validated::counting_people`]): beside the groups and their
    /// distinct subjects, the sum over the groups of each one's own.
    pub people: bool,
}

/// Record 55 K7, small counts at plain (the ruling of 2026-10-12): how the
/// counts of the answer's group set are held. Each size is one number a
/// group's row is held by; each column of the answer made from a count
/// names the sizes that hold it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CountRule {
    pub sizes: Vec<CountSize>,
    /// Per place in `out.columns`, the sizes (places in `sizes`) that hold it.
    pub columns: BTreeMap<usize, BTreeSet<usize>>,
}

impl CountRule {
    pub fn is_empty(&self) -> bool {
        self.sizes.is_empty()
    }
}

impl Validated {
    /// The same validation with no count held: for a read the engine makes
    /// for itself and holds as the answer it serves says (a share's
    /// denominator), or that answers its own door's rule (the values
    /// sampler, which merges values into shapes before it counts them).
    pub fn counting_all(mut self) -> Validated {
        self.quasi_sets.clear();
        self.counts = CountRule::default();
        self
    }

    /// The same validation for a count the engine reads the rows of alone:
    /// how many members a set holds, each once, as the groups of it by its
    /// key. The subjects under the groups of a group set cost a pass over
    /// its rows that such a count has no use for; it answers null for them.
    /// What is held back is held as it would be.
    pub fn counting_rows(mut self) -> Validated {
        self.rows_only = true;
        self
    }

    /// The same validation for the count of a group set that says who is
    /// under a grouped answer (2026-12-06): the distinct subjects of all
    /// its groups, and beside them `in_groups`, each group's distinct
    /// subjects summed, so a subject under two groups is seen to be. What
    /// is held back is held as the count would be.
    pub fn counting_people(mut self) -> Validated {
        self.people = true;
        self
    }
}

/// One number a group's counts are held by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CountSize {
    /// The group's subjects, where a quasi identifying field chose or keyed
    /// the group's rows: its `_rows`, `_subjects`, `count` and `distinct`.
    Group,
    /// The subjects a binding of the group counts by a quasi identifying
    /// field of its own: a `count` of a value made from one (the subjects
    /// with a value), or a `sum` or `avg` of one read through a comparison,
    /// such as the women of a group (the subjects whose value is not 0).
    /// The group's other subjects are a count too, its total less this one.
    Own { binding: String, nonzero: bool },
}

/// Why a value of an answer is held back below detail quasi (record 55 K7,
/// the ruling of 2026-10-12).
pub fn held_back_why() -> String {
    format!("a group under {MEASURE_K} subjects")
}

/// Why a count is held back below detail quasi (record 55 K7, small counts
/// at plain, the ruling of 2026-10-12): fewer than [`MEASURE_K`], or held
/// beside such a count so that neither is found by subtracting the counts
/// shown from a total.
pub fn held_count_why() -> String {
    format!(
        "fewer than {MEASURE_K}, or held beside a count of fewer than {MEASURE_K} so that it is not found by subtraction"
    )
}

/// Why a list's rows are held back below detail quasi (record 55 K7, the
/// ruling of 2026-10-13 that completes small counts at plain): the rows a
/// quasi identifying field chose are 1 to 4 subjects, and a list's length
/// is a count, so no row is shown and the length is not given.
pub fn held_list_why() -> String {
    format!(
        "a list of fewer than {MEASURE_K} subjects that a quasi identifying field chose; its length is a count, so no row is shown"
    )
}

/// Record 55 K7, the one place the quasi-identifier rule is decided:
/// whether a scope projects a field of this class raw. An identifier never
/// (it enters through values and leaves through `out.identifiers`); a
/// sensitive or a quasi identifying field with its class; a technical or a
/// clinical field always. Below the rule, a quasi identifying field is
/// answered as its shape and still filters, orders and counts.
pub fn may_project_raw(class: Class, scope: &Scope) -> bool {
    match class {
        Class::Identifying => false,
        Class::Sensitive => scope.classes.contains(&Class::Sensitive),
        Class::QuasiIdentifying => scope.classes.contains(&Class::QuasiIdentifying),
        Class::Technical | Class::Clinical => true,
    }
}

/// A date a document writes as text where it meets a date (2026-10-12): a
/// day, `YYYY-MM-DD`, or an instant in UTC, `YYYY-MM-DDTHH:MM:SSZ`, each a
/// day the calendar has. Postgres compares no date with text, so the
/// compiler reads such a text as a date, and validate refuses any other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WrittenDate {
    Day(String),
    Instant(String),
}

impl WrittenDate {
    /// The day it falls on, `YYYY-MM-DD`.
    pub fn day(&self) -> &str {
        match self {
            WrittenDate::Day(d) => d,
            WrittenDate::Instant(t) => &t[..10],
        }
    }
}

/// A document that reads a session scheme the registry does not keep, at
/// `scheme` (2026-10-12): one stored before the scheme was removed
/// (`stored`, its id) is told the scheme is gone, and each what to do. The
/// doors and the command line refuse it so, never as their own fault.
pub fn scheme_not_kept(name: &str, stored: Option<i64>) -> Issue {
    let kept = "GET /api/ask/catalog and `nils session scheme list` name the schemes kept, and default is always one";
    let (message, next) = match stored {
        Some(id) => (
            format!(
                "document {id} reads the session scheme {name}, which this registry no longer keeps"
            ),
            format!(
                "store the document again with a scheme the registry keeps ({kept}), or keep {name} again with `nils session scheme add {name} FILE`"
            ),
        ),
        None => (
            format!("no session scheme named {name} is kept"),
            format!(
                "name a scheme the registry keeps ({kept}), or keep {name} with `nils session scheme add {name} FILE`"
            ),
        ),
    };
    issue(Code::SchemeMismatch, "scheme", message, next)
}

/// How a date is written, for a refusal's next step.
pub const DATE_FORMS: &str = "a date is written YYYY-MM-DD, or YYYY-MM-DDTHH:MM:SSZ in UTC";

/// The date a text writes, or none where it writes none: only the two
/// forms of [`WrittenDate`], and only a day the calendar has.
pub fn written_date(text: &str) -> Option<WrittenDate> {
    let b = text.as_bytes();
    let num = |from: usize, to: usize| -> Option<u32> {
        let part = b.get(from..to)?;
        if part.iter().all(u8::is_ascii_digit) {
            std::str::from_utf8(part).ok()?.parse().ok()
        } else {
            None
        }
    };
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if year == 0 || day == 0 || day > days {
        return None;
    }
    match b.len() {
        10 => Some(WrittenDate::Day(text.to_string())),
        20 if b[10] == b'T' && b[13] == b':' && b[16] == b':' && b[19] == b'Z' => {
            let (h, m, s) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
            (h < 24 && m < 60 && s < 60).then(|| WrittenDate::Instant(text.to_string()))
        }
        _ => None,
    }
}

/// A value's shape, as the values sampler shows a field no caller may
/// project raw: digits as 9, letters as a or A, everything else kept, the
/// first 40 characters and a `~` when there were more.
pub fn shape(v: &str) -> String {
    let mut out = String::new();
    for c in v.chars().take(40) {
        out.push(match c {
            '0'..='9' => '9',
            'a'..='z' => 'a',
            'A'..='Z' => 'A',
            other => other,
        });
    }
    if v.chars().count() > 40 {
        out.push('~');
    }
    out
}

/// The smallest group of scans whose totals of a measure the ask shows
/// below detail quasi: D27's federation default k, applied to a pipeline's
/// measures alone (D51 stands for everything else). Record 55 K7, the
/// ruling of 2026-10-12: also the smallest group of subjects whose mean,
/// spread or count of distinct values of a quasi identifying field it
/// shows below detail quasi, counting the subjects with a value, never
/// the rows.
pub const MEASURE_K: i64 = 5;

const ARITHMETIC: &[&str] = &["+", "-", "*", "/"];
const COMPARISONS: &[&str] = &["=", "<>", ">", ">=", "<", "<=", "~=", "in", "not_in"];
const PREDICATES: &[&str] = &[
    "has",
    "not_null",
    "is_null",
    "contains",
    "starts_with",
    "and",
    "or",
    "not",
    "picked",
];
const FUNCTIONS: &[&str] = &[
    "abs",
    "round",
    "coalesce",
    "case",
    "concat",
    "days_between",
    "months_between",
    "years_between",
    "shift",
    "age_at",
    "bucket",
    "part",
    "ordinal",
    "prev",
    "next",
    "change",
    "share",
];
const AGGREGATES: &[&str] = &["count", "distinct", "min", "max", "sum", "avg", "list"];
const REFS: &[&str] = &["field", "axis", "derived", "param"];

const LEVELS: &[&str] = &[
    "cohort", "subject", "study", "series", "session", "stack", "instance", "event",
];

/// The clause options that name a binding, a set or a kind.
const NAME_OPTIONS: &[&str] = &["of", "over", "set"];

/// The clause options that are booleans. Under the YAML 1.2 booleans a
/// `yes`, `no`, `on` or `off` is text, so each is checked here rather than
/// read as its default where it is used (`adjacent: no` meant adjacent).
/// An axis's `each` is checked with the axis's other options. `exact` on a
/// clause that keeps a value of an axis says the value is meant as written
/// (`["=", {exact: true}, ["axis", {}, "body_part"], "brain"]`): it changes
/// nothing a clause selects, and tells a reading of authored text
/// ([`crate::reading`]) and the `narrow_value` warning to leave the clause
/// alone. `unset` on `=` or `in` over an axis keeps the stacks that hold
/// no value of the axis as well (`["in", {unset: true}, ["axis", {},
/// "disposition"], ["acquisition", "scanner_derived"]]`): a stack nothing
/// has sorted yet has no row on the axis, and the clause that counts the
/// usual kinds of scan must not leave it out.
const BOOL_OPTIONS: &[&str] = &["adjacent", "strict", "key", "exact", "unset"];

/// A boolean option that holds something else.
fn not_a_boolean(path: impl Into<String>, what: &str, key: &str, v: &Value) -> Issue {
    issue(
        Code::UnknownField,
        path,
        format!(
            "{what}'s {key} is {v}, not a boolean: only a plain true or false is a boolean, and yes, no, on and off are text"
        ),
        format!("write {key}: true or {key}: false"),
    )
}

/// A name the reader took for a boolean (kineuro/nils#98): YAML reads a
/// plain `true` or `false` as one, so the option named nothing, and the
/// refusal says why rather than that the name is missing.
fn read_as_boolean(path: impl Into<String>, what: &str, key: &str, b: bool) -> Issue {
    issue(
        Code::UnknownField,
        path,
        format!(
            "{what}'s {key} was read as the boolean {b}, not a name: a plain true or false is a boolean in YAML"
        ),
        format!("write the name in quotes: {key}: \"{b}\""),
    )
}

fn issue(
    code: Code,
    path: impl Into<String>,
    message: impl Into<String>,
    next: impl Into<String>,
) -> Issue {
    Issue {
        code,
        path: path.into(),
        message: message.into(),
        next: next.into(),
        dropped: None,
    }
}

/// Validate a desugared ask. Errors refuse; warnings ride on the result.
pub fn validate(ask: &Ask, names: &dyn Names, scope: &Scope) -> Result<Validated, Vec<Issue>> {
    let mut issues: Vec<Issue> = Vec::new();
    let mut out = Validated::default();

    // clauses nest at most MAX_CLAUSE_DEPTH deep: what reads a quasi field
    // is traced through every level below it, so a deeper document is
    // refused rather than answered unshaped (record 55 K7, review of
    // 2026-10-10)
    let depth = serde_json::to_value(ask)
        .map(|v| crate::ast::clause_depth(&v))
        .unwrap_or(usize::MAX);
    if depth > MAX_CLAUSE_DEPTH {
        issues.push(issue(
            Code::NotCompilable,
            "sets",
            format!("clauses nest {depth} deep; an ask nests them at most {MAX_CLAUSE_DEPTH} deep"),
            "bind an inner value to a name and use the name",
        ));
        return Err(issues);
    }

    if !ask.pipeline.is_empty() {
        issues.push(issue(
            Code::GrainMismatch,
            "pipeline",
            "the document is not desugared",
            "desugar first",
        ));
    }
    if ask.sets.is_empty() {
        issues.push(issue(
            Code::UnknownSet,
            "sets",
            "an ask names at least one set",
            "add a set",
        ));
        return Err(issues);
    }
    for name in ask.sets.keys() {
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            issues.push(issue(
                Code::UnknownSet,
                format!("sets.{name}"),
                "a set name is letters, digits and underscores",
                "rename the set",
            ));
        }
    }

    // the scheme
    match &ask.scheme {
        None => {}
        Some(SchemeRef::Name(n)) if n == "default" || n == "day" => {}
        Some(SchemeRef::Name(n)) => {
            if names.scheme(n).is_none() {
                issues.push(scheme_not_kept(n, None));
            }
        }
        Some(SchemeRef::Inline(m)) => {
            let text = serde_json::to_string(m).unwrap_or_default();
            if let Err(e) = nils_registry::session::Scheme::from_json(&text) {
                issues.push(issue(
                    Code::SchemeMismatch,
                    "scheme",
                    format!("the inline scheme will not parse: {e}"),
                    "fix the scheme",
                ));
            }
        }
    }

    // a date parameter holds a date (2026-10-12): the compiler binds it as
    // one, and any other text reached Postgres as a date and failed there
    for (name, decl) in &ask.params {
        if matches!(decl.type_, ParamType::Date)
            && let Some(v) = decl.value.as_ref().filter(|v| !v.is_null())
            && !v.as_str().is_some_and(|s| written_date(s).is_some())
        {
            issues.push(issue(
                Code::UnknownValue,
                format!("params.{name}"),
                format!("{} is not a date", option_text(v)),
                format!("{DATE_FORMS}, as 2020-01-31"),
            ));
        }
    }

    // the DAG
    let order = match topological(ask) {
        Ok(o) => o,
        Err(cycle) => {
            issues.push(issue(
                Code::Cycle,
                format!("sets.{}", cycle.first().cloned().unwrap_or_default()),
                format!(
                    "the sets read each other in a cycle: {}",
                    cycle.join(" -> ")
                ),
                "break the cycle",
            ));
            return Err(issues);
        }
    };
    out.order = order.clone();

    // the sets, in topological order, so a reader sees what it reads
    for name in &order {
        let set = &ask.sets[name];
        let exposed = validate_set(ask, name, set, names, scope, &out, &mut issues);
        out.sets.insert(name.clone(), exposed);
    }

    // keep and out
    for (i, k) in ask.keep.iter().enumerate() {
        match ask.sets.get(k) {
            None => issues.push(issue(Code::UnknownSet, format!("keep[{i}]"), format!("no set named {k}"), "name a set of this document")),
            Some(s) if !reaches_release(s.grain) => issues.push(issue(
                Code::NotReleasable,
                format!("keep[{i}]"),
                format!("{k} is at grain {}, which does not reach the release; its handle is a table to read and export, never to release", s.grain),
                "keep a subject, session or stack set for a release",
            )),
            _ => {}
        }
    }
    match ask.sets.get(&ask.out.set) {
        None => issues.push(issue(
            Code::UnknownSet,
            "out.set",
            format!("no set named {}", ask.out.set),
            "name a set of this document",
        )),
        Some(set) => {
            let exposed = out.sets.get(&ask.out.set).cloned().unwrap_or_default();
            for (i, c) in ask.out.columns.iter().enumerate() {
                check_clause(
                    c,
                    &format!("out.columns[{i}]"),
                    set,
                    &ask.out.set,
                    ask,
                    &out,
                    &exposed,
                    names,
                    scope,
                    &mut issues,
                );
            }
            for (i, o) in ask.out.order.iter().enumerate() {
                check_clause(
                    &o.0,
                    &format!("out.order[{i}]"),
                    set,
                    &ask.out.set,
                    ask,
                    &out,
                    &exposed,
                    names,
                    scope,
                    &mut issues,
                );
            }
            for (i, m) in ask.out.measures.iter().enumerate() {
                for (k, v) in &m.0 {
                    for key in ["of", "over"] {
                        if let Some(Value::Bool(b)) = v.get(key) {
                            issues.push(read_as_boolean(format!("out.measures[{i}]"), k, key, *b));
                        }
                    }
                    if !matches!(k.as_str(), "share" | "stddev" | "median" | "percentile") {
                        issues.push(issue(
                            Code::UnknownField,
                            format!("out.measures[{i}]"),
                            format!(
                                "{k} is not a measure; those are share, stddev, median, percentile"
                            ),
                            "rename the measure",
                        ));
                    }
                    // kineuro/nils#99: what run would refuse, refused here
                    // at the measure's path
                    if v.get("of").is_none() {
                        issues.push(issue(
                            Code::UnknownField,
                            format!("out.measures[{i}]"),
                            format!("{k} names the column it measures: {{of: <column>}}"),
                            "add of",
                        ));
                    }
                    if k == "share" && v.get("over").is_none() {
                        issues.push(issue(
                            Code::UnknownSet,
                            format!("out.measures[{i}]"),
                            "share names its denominator: {over: <set>}",
                            "add over",
                        ));
                    }
                    if k == "percentile" && !v.get("p").is_some_and(Value::is_number) {
                        issues.push(issue(
                            Code::UnknownField,
                            format!("out.measures[{i}]"),
                            "percentile names its rank: {p: <0 to 100>}",
                            "add p",
                        ));
                    }
                    if k == "share"
                        && let Some(over) = v.get("over").and_then(Value::as_str)
                        && !ask.sets.contains_key(over)
                    {
                        issues.push(issue(
                            Code::UnknownSet,
                            format!("out.measures[{i}].share.over"),
                            format!("no set named {over}"),
                            "name the denominator's set",
                        ));
                    }
                }
            }
            if !ask.out.identifiers.is_empty() && set.grain != Grain::Subject {
                issues.push(issue(
                    Code::GrainMismatch,
                    "out.identifiers",
                    "identifiers are projected at subject grain",
                    "set out.set to a subject set or drop identifiers",
                ));
            }
        }
    }

    measures_within_detail(ask, scope, &mut issues);
    rows_within_detail(ask, scope, &mut issues);
    sequence_before_where(ask, &mut issues);
    sequence_inherited(ask, &mut issues);
    out.small_cells = small_cells(ask, scope);
    let rule = shapes_of(ask, names, scope, &out);
    out.shaped = rule.shaped;
    out.held = rule.held;
    out.held_measures = rule.held_measures;
    out.quasi_sets = rule.quasi_sets;
    out.counts = rule.counts;
    issues.extend(rule.refused);

    let (warnings, errors): (Vec<Issue>, Vec<Issue>) =
        issues.into_iter().partition(|i| i.code.is_warning());
    out.warnings = warnings;
    if errors.is_empty() {
        Ok(out)
    } else {
        // a total the desugar bound by itself is refused where it was written
        Err(errors
            .into_iter()
            .map(|mut i| {
                i.path = crate::sugar::written_path(ask, &i.path);
                i
            })
            .collect())
    }
}

/// Whether a grain reaches the release (§4.2).
pub fn reaches_release(g: Grain) -> bool {
    matches!(
        g,
        Grain::Cohort | Grain::Subject | Grain::Session | Grain::Stack | Grain::Instance
    )
}

/// Kahn's order over `reads()`, or the cycle.
fn topological(ask: &Ask) -> Result<Vec<String>, Vec<String>> {
    let mut indegree: BTreeMap<&str, usize> = ask.sets.keys().map(|k| (k.as_str(), 0)).collect();
    let mut readers: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, set) in &ask.sets {
        let mut seen = HashSet::new();
        for r in set.reads() {
            if ask.sets.contains_key(r) && seen.insert(r) {
                *indegree.get_mut(name.as_str()).expect("a set") += 1;
                readers.entry(r).or_default().push(name);
            }
        }
    }
    let mut ready: Vec<&str> = indegree
        .iter()
        .filter(|(_, d)| **d == 0)
        .map(|(n, _)| *n)
        .collect();
    ready.sort();
    let mut order = Vec::new();
    while let Some(n) = ready.pop() {
        order.push(n.to_string());
        if let Some(rs) = readers.get(n) {
            for r in rs {
                let d = indegree.get_mut(r).expect("a set");
                *d -= 1;
                if *d == 0 {
                    ready.push(r);
                    ready.sort_by(|a, b| b.cmp(a));
                }
            }
        }
    }
    if order.len() == ask.sets.len() {
        Ok(order)
    } else {
        let stuck: Vec<String> = indegree
            .iter()
            .filter(|(_, d)| **d > 0)
            .map(|(n, _)| n.to_string())
            .collect();
        Err(stuck)
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_set(
    ask: &Ask,
    name: &str,
    set: &Set,
    names: &dyn Names,
    scope: &Scope,
    so_far: &Validated,
    issues: &mut Vec<Issue>,
) -> Exposed {
    let path = |slot: &str| format!("sets.{name}.{slot}");
    let mut exposed = Exposed {
        grain: Some(set.grain),
        ..Exposed::default()
    };
    if set.grain == Grain::Pair {
        issues.push(issue(
            Code::GrainMismatch,
            path("grain"),
            "pair is reserved and staged (§3)",
            "use near best and pick per: subject (Appendix B, gold B)",
        ));
    }
    let grain_of = |s: &str| ask.sets.get(s).map(|x| x.grain);

    // the source
    let sources = [
        set.from.is_some(),
        set.of.is_some(),
        set.algebra.is_some(),
        set.group.is_some(),
    ];
    if set.grain == Grain::Group && set.group.is_none() {
        issues.push(issue(
            Code::GrainMismatch,
            path("group"),
            "a group set needs group: {of, by}",
            "add group",
        ));
    }
    if set.grain != Grain::Group && set.group.is_some() {
        issues.push(issue(
            Code::GrainMismatch,
            path("grain"),
            "group: {of, by} makes a set of grain group",
            "set grain: group",
        ));
    }
    if sources.iter().filter(|b| **b).count() > 1 && !(set.from.is_some() && set.of.is_some()) {
        issues.push(issue(
            Code::AmbiguousParent,
            path("from"),
            "a set starts from one source: from, of, algebra or group",
            "keep one",
        ));
    }
    match &set.from {
        None => {}
        Some(Src::Set(s)) => match grain_of(s) {
            None => issues.push(issue(
                Code::UnknownSet,
                path("from"),
                format!("no set named {s}"),
                "name a set of this document",
            )),
            Some(g) if g != set.grain => issues.push(issue(
                Code::GrainMismatch,
                path("from"),
                format!(
                    "{s} is at grain {g}, this set at {}; from narrows a same grain set",
                    set.grain
                ),
                "use of for an ancestor, has or attach for a descendant",
            )),
            Some(_) => {
                exposed.from = Some(s.clone());
                if let Some(e) = so_far.sets.get(s) {
                    exposed.bindings.extend(e.bindings.iter().cloned());
                    exposed.partners.extend(e.partners.clone());
                    exposed.of.clone_from(&e.of);
                    exposed.picked = e.picked;
                    exposed
                        .change_bindings
                        .extend(e.change_bindings.iter().cloned());
                }
            }
        },
        Some(Src::Role(r)) => match names.role(r) {
            None => issues.push(issue(
                Code::UnknownSet,
                path("from"),
                format!("no role named {r} in the pack"),
                "GET /api/ask/catalog for the roles",
            )),
            Some(g) if g != set.grain => issues.push(issue(
                Code::GrainMismatch,
                path("from"),
                format!("role {r} is a {g} set"),
                "set the grain to match",
            )),
            Some(_) => {}
        },
        Some(Src::Handle { id, .. }) => match names.handle(id) {
            None => issues.push(issue(
                Code::UnknownSet,
                path("from"),
                format!("no handle {id}"),
                "GET /api/ask/handles",
            )),
            Some(g) if g != set.grain => issues.push(issue(
                Code::GrainMismatch,
                path("from"),
                format!("handle {id} is at grain {g}"),
                "set the grain to match",
            )),
            Some(_) => {}
        },
        Some(Src::Selection { name: sel, version }) => match names.selection(sel) {
            None => issues.push(issue(
                Code::UnknownSet,
                path("from"),
                format!("no selection named {sel}"),
                "GET /api/ask/selections",
            )),
            Some(current) => match version {
                None => issues.push(issue(
                    Code::SelectionOutdated,
                    path("from"),
                    format!("selection:{sel} is not pinned to a version"),
                    "validate pins it; run validate before storing",
                )),
                Some(v) if *v > current => issues.push(issue(
                    Code::UnknownSet,
                    path("from"),
                    format!("selection {sel} has no version {v}; the current is {current}"),
                    "pin a version that exists",
                )),
                Some(v) if *v < current => issues.push(issue(
                    Code::SelectionOutdated,
                    path("from"),
                    format!("selection {sel} is at version {current}; this document pins {v}"),
                    format!("apply the move `update {sel} to version {current}`, or keep the pin"),
                )),
                Some(_) => {}
            },
        },
        Some(Src::Values(v)) => {
            if !ask.values.contains_key(v) {
                issues.push(issue(
                    Code::UnknownSet,
                    path("from"),
                    format!("values:{v} is not declared in values"),
                    "declare the upload under values",
                ));
            } else if let Some(decl) = ask.values.get(v)
                && !names.upload(&decl.upload)
            {
                issues.push(issue(
                    Code::UnknownSet,
                    path("from"),
                    format!(
                        "upload {} is not known; uploads live only until resolved",
                        decl.upload
                    ),
                    "POST /api/ask/values again",
                ));
            }
            if set.grain != Grain::Subject {
                issues.push(issue(
                    Code::GrainMismatch,
                    path("from"),
                    "an uploaded list resolves to subjects",
                    "set grain: subject",
                ));
            }
            if scope.federated {
                issues.push(issue(
                    Code::FederatedScope,
                    path("from"),
                    "a values source is refused under a federated run",
                    "run at home",
                ));
            }
        }
    }
    if let Some(o) = &set.of {
        match grain_of(o) {
            None => issues.push(issue(
                Code::UnknownSet,
                path("of"),
                format!("no set named {o}"),
                "name a set of this document",
            )),
            Some(g) if !g.is_ancestor_of(set.grain) => issues.push(issue(
                Code::GrainMismatch,
                path("of"),
                format!(
                    "{o} is at grain {g}, which is not an ancestor of {}",
                    set.grain
                ),
                "of names an ancestor set; has and attach name a descendant",
            )),
            Some(_) => exposed.of = Some(o.clone()),
        }
    }
    if let Some(a) = &set.algebra {
        if a.sets.len() < 2 {
            issues.push(issue(
                Code::GrainMismatch,
                path("algebra.sets"),
                "set algebra takes two or more sets",
                "add an operand",
            ));
        }
        if a.op == crate::ast::AlgOp::Except && a.sets.len() != 2 {
            issues.push(issue(
                Code::GrainMismatch,
                path("algebra.sets"),
                "except takes exactly two sets",
                "left except right",
            ));
        }
        if a.tag.is_some() && a.op != crate::ast::AlgOp::Union {
            issues.push(issue(
                Code::GrainMismatch,
                path("algebra.tag"),
                "tag unpivots a union only",
                "drop tag or use union",
            ));
        }
        for (i, s) in a.sets.iter().enumerate() {
            match grain_of(s) {
                None => issues.push(issue(
                    Code::UnknownSet,
                    format!("{}[{i}]", path("algebra.sets")),
                    format!("no set named {s}"),
                    "name a set of this document",
                )),
                Some(g) if g != set.grain => issues.push(issue(
                    Code::GrainMismatch,
                    format!("{}[{i}]", path("algebra.sets")),
                    format!(
                        "{s} is at grain {g}, this set at {}; algebra stays at one grain",
                        set.grain
                    ),
                    "match the grains",
                )),
                Some(_) => {}
            }
        }
        // the left operand's bindings, the common ones under union
        if let Some(first) = a.sets.first()
            && let Some(e) = so_far.sets.get(first)
        {
            let mut kept: Vec<String> = e.bindings.clone();
            if a.op == crate::ast::AlgOp::Union {
                for other in a.sets.iter().skip(1) {
                    if let Some(oe) = so_far.sets.get(other) {
                        let dropped: Vec<String> = kept
                            .iter()
                            .filter(|b| !oe.bindings.contains(b))
                            .cloned()
                            .collect();
                        if !dropped.is_empty() {
                            issues.push(issue(
                                Code::BindingDropped,
                                path("algebra.sets"),
                                format!(
                                    "the union keeps the common bindings; {} drops {}",
                                    other,
                                    dropped.join(", ")
                                ),
                                "bind it on every operand, or read it before the union",
                            ));
                        }
                        kept.retain(|b| oe.bindings.contains(b));
                    }
                }
            }
            exposed.bindings.extend(kept);
            exposed
                .change_bindings
                .extend(e.change_bindings.iter().cloned());
            if let Some(t) = &a.tag {
                exposed.bindings.push(t.clone());
            }
        }
    }
    if let Some(g) = &set.group {
        match ask.sets.get(&g.of) {
            None => issues.push(issue(
                Code::UnknownSet,
                path("group.of"),
                format!("no set named {}", g.of),
                "name a set of this document",
            )),
            Some(child) => {
                let child_exposed = so_far.sets.get(&g.of).cloned().unwrap_or_default();
                if g.by.is_empty() {
                    issues.push(issue(
                        Code::MissingOrder,
                        path("group.by"),
                        "a group needs at least one by",
                        "add a by",
                    ));
                }
                for (i, c) in g.by.iter().enumerate() {
                    check_clause(
                        c,
                        &format!("{}[{i}]", path("group.by")),
                        child,
                        &g.of,
                        ask,
                        so_far,
                        &child_exposed,
                        names,
                        scope,
                        issues,
                    );
                    if let Some(p) = c.ref_name() {
                        exposed.group_by.push(p.to_string());
                    }
                }
                exposed.bindings.push("_rows".into());
                exposed.bindings.push("_subjects".into());
            }
        }
    }

    // near, attach, has: descendant and sideways relations
    for (i, n) in set.near.iter().enumerate() {
        let p = format!("{}[{i}]", path("near"));
        match grain_of(&n.set) {
            None => issues.push(issue(
                Code::UnknownSet,
                format!("{p}.set"),
                format!("no set named {}", n.set),
                "name a set of this document",
            )),
            Some(g) => {
                if !set.grain.dated() || !g.dated() {
                    issues.push(issue(
                        Code::NotDated,
                        format!("{p}.set"),
                        format!(
                            "near compares days; {} is not a dated grain",
                            if set.grain.dated() { g } else { set.grain }
                        ),
                        "near stays between two dated sets of one subject",
                    ));
                }
                if n.policy == Policy::Best && n.order.is_empty() {
                    issues.push(issue(
                        Code::MissingOrder,
                        format!("{p}.order"),
                        "best needs an explicit order",
                        "add order: [[clause, asc|desc]]",
                    ));
                }
                if n.tie.is_some() && n.policy != Policy::Nearest {
                    issues.push(issue(
                        Code::MissingOrder,
                        format!("{p}.tie"),
                        "tie applies to nearest only",
                        "drop tie",
                    ));
                }
                if let Some(on) = &n.on
                    && !exposed.bindings.iter().any(|b| b == on)
                {
                    issues.push(issue(
                        Code::UnknownField,
                        format!("{p}.on"),
                        format!("{on} is not a binding of this set"),
                        "bind it first",
                    ));
                }
                exposed.partners.insert(n.as_.clone(), n.set.clone());
            }
        }
    }
    for (i, a) in set.attach.iter().enumerate() {
        let p = format!("{}[{i}]", path("attach"));
        match ask.sets.get(&a.set) {
            None => issues.push(issue(
                Code::UnknownSet,
                format!("{p}.set"),
                format!("no set named {}", a.set),
                "name a set of this document",
            )),
            Some(partner) => {
                if !set.grain.is_ancestor_of(partner.grain) {
                    issues.push(issue(
                        Code::GrainMismatch,
                        format!("{p}.set"),
                        format!(
                            "{} is at grain {}, not below {}",
                            a.set, partner.grain, set.grain
                        ),
                        "attach names a descendant set",
                    ));
                } else {
                    let functional = partner.pick.as_ref().is_some_and(|pk| pk.per == set.grain);
                    if !functional {
                        issues.push(issue(
                            Code::NotFunctional,
                            format!("{p}.set"),
                            format!(
                                "{} may hold several rows per {}; attach takes one",
                                a.set, set.grain
                            ),
                            format!("give {} a pick: {{per: {}, by: [...]}}", a.set, set.grain),
                        ));
                    }
                }
                exposed.partners.insert(a.as_.clone(), a.set.clone());
            }
        }
    }
    for (i, h) in set.has.iter().enumerate() {
        let p = format!("{}[{i}]", path("has"));
        match ask.sets.get(&h.set) {
            None => issues.push(issue(
                Code::UnknownSet,
                format!("{p}.set"),
                format!("no set named {}", h.set),
                "name a set of this document",
            )),
            Some(child) => {
                let below = set.grain.is_ancestor_of(child.grain);
                let group_here = child.grain == Grain::Group
                    && so_far.sets.get(&h.set).is_some_and(|e| {
                        e.group_by
                            .iter()
                            .any(|b| b == &format!("{}.id", set.grain.name()))
                    });
                let same = child.grain == set.grain;
                if !(below || group_here || same) {
                    issues.push(issue(
                        Code::GrainMismatch,
                        format!("{p}.set"),
                        format!(
                            "{} is at grain {}, which this {} set cannot count",
                            h.set, child.grain, set.grain
                        ),
                        "has counts a descendant, a group keyed by this grain, or a same grain set",
                    ));
                }
                if h.window.is_some() && (!set.grain.dated() || !child.grain.dated()) {
                    issues.push(issue(
                        Code::NotDated,
                        format!("{p}.window"),
                        "a windowed count needs two dated grains",
                        "drop the window or count a dated set",
                    ));
                }
                if h.min.is_none() && h.max.is_none() && h.as_.is_none() {
                    issues.push(issue(
                        Code::MissingOrder,
                        p.clone(),
                        "has needs min, max or as",
                        "add min: 1 for exists",
                    ));
                }
                if let Some(as_) = &h.as_ {
                    exposed.bindings.push(as_.clone());
                }
            }
        }
    }

    // bind, then where, then pick, each reading what came before
    for (bname, c) in set.bind.0.iter() {
        let bpath = format!("{}.{bname}", path("bind"));
        if set.grain != Grain::Group && names.field(set.grain.name(), bname).is_some() {
            issues.push(issue(
                Code::AmbiguousPath,
                bpath.clone(),
                format!(
                    "{bname} is a field of {}; a binding may not shadow a field",
                    set.grain
                ),
                "rename the binding",
            ));
        }
        if exposed.bindings.iter().any(|b| b == bname) {
            issues.push(issue(
                Code::AmbiguousPath,
                bpath.clone(),
                format!("{bname} is already bound"),
                "rename the binding",
            ));
        }
        check_clause(
            c, &bpath, set, name, ask, so_far, &exposed, names, scope, issues,
        );
        if c.op == "change" {
            exposed.change_bindings.push(bname.clone());
        }
        exposed.bindings.push(bname.clone());
    }
    for (i, c) in set.where_.iter().enumerate() {
        check_clause(
            c,
            &format!("{}[{i}]", path("where")),
            set,
            name,
            ask,
            so_far,
            &exposed,
            names,
            scope,
            issues,
        );
    }
    if let Some(pk) = &set.pick {
        if pk.by.is_empty() {
            issues.push(issue(
                Code::MissingOrder,
                path("pick.by"),
                "a pick orders by an explicit preference list",
                "add by: [[clause, asc|desc]]",
            ));
        }
        if !pk.per.is_ancestor_of(set.grain) {
            issues.push(issue(
                Code::GrainMismatch,
                path("pick.per"),
                format!(
                    "per names an ancestor grain of {}; {} is not one",
                    set.grain, pk.per
                ),
                "pick per: session for one stack per session",
            ));
        }
        for (i, o) in pk.by.iter().enumerate() {
            check_clause(
                &o.0,
                &format!("{}[{i}]", path("pick.by")),
                set,
                name,
                ask,
                so_far,
                &exposed,
                names,
                scope,
                issues,
            );
        }
        exposed.picked = true;
    }
    exposed
}

/// A path's first segment, when it names a level whose fields a set of
/// this grain carries (§4.2: the ancestor keys and fields).
fn level_prefix(grain: Grain, first: &str) -> bool {
    let ancestors: &[&str] = match grain {
        Grain::Cohort => &[],
        Grain::Subject => &["cohort", "subject"],
        Grain::Session => &["subject", "session"],
        Grain::Stack => &["subject", "study", "series", "session", "stack"],
        Grain::Instance => &["subject", "study", "series", "session", "stack", "instance"],
        Grain::Event => &["subject", "event"],
        Grain::Group | Grain::Pair => &[],
    };
    ancestors.contains(&first)
}

/// The values a field of how a person is held may take, where the path
/// reads one, and what they are, for a refusal: `data_tier`'s three tiers,
/// `joined_through`'s datasets and `by_hand`, and the ID types an answer
/// may name (none checked where the catalog knows none).
fn people_values(path: &str, names: &dyn Names) -> Option<(Vec<String>, &'static str)> {
    use crate::compile::{BY_HAND, DATA_TIER, ID_TYPES, JOINED_THROUGH, TIERS};
    let field = path.strip_prefix("subject.").unwrap_or(path);
    match field {
        DATA_TIER => Some((
            TIERS.iter().map(|t| t.to_string()).collect(),
            "a tier of what the registry holds of a person",
        )),
        JOINED_THROUGH => {
            let mut known: Vec<String> = names.datasets().into_iter().map(|d| d.name).collect();
            known.push(BY_HAND.to_string());
            Some((known, "a dataset a member joined through, nor by_hand"))
        }
        ID_TYPES => {
            let known = names.id_types();
            (!known.is_empty()).then_some((known, "an ID type an answer may name"))
        }
        _ => None,
    }
}

/// What a subject set says of `cohort.id` (rule 4, C40).
enum CohortEdge {
    /// The set names a cohort set in its own `of`, or it is an intersect
    /// or an except whose left operand, whose rows it keeps, carries it.
    Carried,
    /// The set is drawn of no cohort set.
    Missing,
    /// The set is a union, or keeps the rows of one. A union keeps what its
    /// operands have in common (rule 4), and the edge is no binding: its
    /// rows come from sets that need not be drawn of the same cohort set,
    /// or of any, so no one cohort is each row's. The compiler projected
    /// none and the statement failed where it ran (2026-11-13).
    Union,
}

/// The cohort edge of a subject set, as the compiler projects it.
fn cohort_edge(ask: &Ask, set: &Set, depth: usize) -> CohortEdge {
    // a cycle, which is refused as one, ends here
    if depth > ask.sets.len() {
        return CohortEdge::Missing;
    }
    if let Some(a) = &set.algebra {
        if a.op == crate::ast::AlgOp::Union {
            return CohortEdge::Union;
        }
        return match a.sets.first().and_then(|left| ask.sets.get(left)) {
            Some(left) => cohort_edge(ask, left, depth + 1),
            None => CohortEdge::Missing,
        };
    }
    let of_cohorts = set
        .of
        .as_ref()
        .and_then(|of| ask.sets.get(of))
        .is_some_and(|of| of.grain == Grain::Cohort);
    if of_cohorts {
        CohortEdge::Carried
    } else {
        CohortEdge::Missing
    }
}

/// The exposed names of `near` and `attach` partners beyond their sets'
/// own fields and bindings.
const PARTNER_EXTRAS: &[&str] = &["date", "precision", "offset_days", "tied", "candidates"];
const PICK_EXTRAS: &[&str] = &["tied", "candidates", "rank"];

/// Resolve a `field` path in the namespace of a set: its own fields, its
/// bindings, `<as>.<...>` of a partner, `<of set>.<...>` of the ancestor,
/// `<level>.<field>` of a carried ancestor, `pick.*`, and a group's names.
#[allow(clippy::too_many_arguments)]
fn resolve_field(
    path: &str,
    set: &Set,
    set_name: &str,
    ask: &Ask,
    so_far: &Validated,
    exposed: &Exposed,
    names: &dyn Names,
    depth: u8,
) -> Result<Option<FieldInfo>, String> {
    if depth > 6 {
        return Err(format!("{path} is too deep"));
    }
    let grain = set.grain;
    // a binding, by its whole name (bindings may carry dots: comparable.largest)
    if exposed.bindings.iter().any(|b| b == path) {
        return Ok(None);
    }
    // a change pair's fields under its binding's name
    for b in &exposed.change_bindings {
        if let Some(rest) = path
            .strip_prefix(b.as_str())
            .and_then(|r| r.strip_prefix('.'))
        {
            return if matches!(rest, "from_date" | "to_date" | "precision" | "gap_days") {
                Ok(None)
            } else {
                Err(format!(
                    "{b} is a change pair; it exposes from_date, to_date, precision and gap_days"
                ))
            };
        }
    }
    if grain == Grain::Group {
        if exposed.group_by.iter().any(|b| b == path) || path == "_rows" || path == "_subjects" {
            return Ok(None);
        }
        // a group's by paths keep their names, so `cohort.id` on a group is
        // the by field
        return Err(format!(
            "{path} is not a by field, an aggregate, _rows or _subjects of group {set_name}"
        ));
    }
    let (first, rest) = match path.split_once('.') {
        Some((f, r)) => (f, Some(r)),
        None => (path, None),
    };
    // pick.*
    if first == "pick" {
        return match rest {
            Some(r) if PICK_EXTRAS.contains(&r) && exposed.picked => Ok(None),
            Some(r) if PICK_EXTRAS.contains(&r) => {
                Err(format!("{set_name} has no pick, so pick.{r} is nothing"))
            }
            _ => Err(format!("pick exposes {}", PICK_EXTRAS.join(", "))),
        };
    }
    // a partner: <as>.<rest>
    if let Some(partner_name) = exposed.partners.get(first) {
        let Some(rest) = rest else {
            return Err(format!(
                "{first} is a partner; name one of its fields, {first}.<field>"
            ));
        };
        if PARTNER_EXTRAS.contains(&rest) {
            return Ok(None);
        }
        let partner = ask
            .sets
            .get(partner_name)
            .ok_or_else(|| format!("no set named {partner_name}"))?;
        let partner_exposed = so_far.sets.get(partner_name).cloned().unwrap_or_default();
        return resolve_field(
            rest,
            partner,
            partner_name,
            ask,
            so_far,
            &partner_exposed,
            names,
            depth + 1,
        );
    }
    // the of ancestor: <of set>.<rest>
    if let Some(of) = &exposed.of
        && of == first
    {
        let Some(rest) = rest else {
            return Err(format!(
                "{first} is the ancestor set; name one of its fields, {first}.<field>"
            ));
        };
        let ancestor = ask
            .sets
            .get(of)
            .ok_or_else(|| format!("no set named {of}"))?;
        let ancestor_exposed = so_far.sets.get(of).cloned().unwrap_or_default();
        return resolve_field(
            rest,
            ancestor,
            of,
            ask,
            so_far,
            &ancestor_exposed,
            names,
            depth + 1,
        );
    }
    // a membership's own fields (2026-12-06): how the member joined, read
    // off the membership row, so carried as `cohort.id` is, by a subject
    // set that names a cohort set in its own `of`
    use crate::compile::{JOINED_REASON, JOINED_THROUGH};
    let membership = matches!(path, JOINED_THROUGH | JOINED_REASON)
        || (level_prefix(grain, first) && matches!(rest, Some(JOINED_THROUGH | JOINED_REASON)));
    if membership {
        let field = rest.unwrap_or(path);
        let drawn = set.algebra.is_none()
            && set
                .of
                .as_ref()
                .and_then(|of| ask.sets.get(of))
                .is_some_and(|of| of.grain == Grain::Cohort);
        if grain != Grain::Subject || rest.is_some() || !drawn {
            return Err(format!(
                "{field} is how a member joined its cohort, carried by a subject set drawn of a cohort set \
                 (of: <a set of grain cohort>), and {set_name} is not one: read {field} there, or bind it \
                 there (bind: {{joined: [\"field\", {{}}, \"{field}\"]}}) and read the binding"
            ));
        }
        return Ok(Some(names.field("subject", field).unwrap_or(FieldInfo {
            class: Class::Technical,
            dated: false,
            federated: false,
        })));
    }
    // a carried level: subject.birth_date, study.id, cohort.id
    if let Some(rest) = rest
        && level_prefix(grain, first)
    {
        if first == "cohort" && grain == Grain::Subject {
            // the cohort edge exposes the cohort key alone (rule 4), and
            // only on a subject set that names a cohort set in its own `of`
            // (C40): a set drawn `from` another is not passed it. The
            // compiler projects it nowhere else, and refused what was
            // passed here one reader at a time (2026-11-13).
            if rest != "id" {
                return Err("the cohort edge exposes cohort.id alone".into());
            }
            return match cohort_edge(ask, set, 0) {
                CohortEdge::Carried => Ok(None),
                CohortEdge::Missing => Err(format!(
                    "cohort.id is carried by a subject set drawn of a cohort set, and {set_name} is not: \
                     give {set_name} of: <a set of grain cohort>, or read cohort.id on the set that has one \
                     (from does not pass it on)"
                )),
                CohortEdge::Union => Err(format!(
                    "cohort.id is not carried by a union, and {set_name} is one or keeps the rows of one: \
                     a union's rows come from sets that need not be drawn of the same cohort set, or of any. \
                     Bind it on every operand (bind: {{cohort: [\"field\", {{}}, \"cohort.id\"]}}) and read \
                     the binding, which a union keeps where all its operands have it; or use intersect, \
                     which keeps its left operand's rows and their cohort"
                )),
            };
        }
        return match names.field(first, rest) {
            Some(info) => Ok(Some(info)),
            None => Err(format!("{first} has no field {rest}")),
        };
    }
    // the set's own grain
    if let Some(info) = names.field(grain.name(), path) {
        return Ok(Some(info));
    }
    if let Some(r) = rest
        && level_prefix(grain, first)
    {
        return Err(format!("{first} has no field {r}"));
    }
    Err(format!(
        "{path} is not a field of {grain}, a binding, a partner or an ancestor of {set_name}"
    ))
}

#[allow(clippy::too_many_arguments)]
fn check_clause(
    c: &Clause,
    path: &str,
    set: &Set,
    set_name: &str,
    ask: &Ask,
    so_far: &Validated,
    exposed: &Exposed,
    names: &dyn Names,
    scope: &Scope,
    issues: &mut Vec<Issue>,
) {
    let mut all: Vec<&Clause> = Vec::new();
    c.walk(&mut all);
    // an equality on an axis checks the value against the pack: a value is
    // named by its identity, an identity it had before a rename, or its
    // label (Wave 7a)
    for cl in &all {
        if (COMPARISONS.contains(&cl.op.as_str()) || cl.op == "has")
            && let (Some(Arg::Clause(l)), Some(r)) = (cl.args.first(), cl.args.get(1))
            && l.op == "axis"
            && let Some(axis) = l.ref_name()
            && let Some(values) = names.axis_names(axis)
        {
            // a value is text, so a number a document wrote is read as its
            // digits, as the compiler reads it
            let literal = |a: &Arg| match a {
                Arg::Text(t) => Some(t.clone()),
                Arg::Int(n) => Some(n.to_string()),
                Arg::Number(n) => Some(n.to_string()),
                _ => None,
            };
            let literals: Vec<String> = match r {
                Arg::List(items) => items.iter().filter_map(literal).collect(),
                other => literal(other).into_iter().collect(),
            };
            for v in literals {
                if values.named(&v).is_none() {
                    // what the text may mean: the values that have it as a
                    // name in another letter case or as a word the pack
                    // lists for them. Nothing is read here: the refusal
                    // names them, so whoever wrote it picks one
                    let meant = values.listed(&v);
                    let words: Vec<&str> = meant.iter().map(|(x, _)| values.stored(x)).collect();
                    let (mut message, mut next) = (
                        format!("{v} is not a value of axis {axis}"),
                        format!(
                            "GET /api/ask/catalog for the values of {axis}, each named by its id or its label"
                        ),
                    );
                    match meant.as_slice() {
                        [] => {}
                        [(_, false)] => {
                            message.push_str(&format!("; the pack writes it {}", words[0]));
                            next = format!("write {}; or {next}", words[0]);
                        }
                        [_] => {
                            message.push_str(&format!(
                                "; the pack lists it as a word for {}",
                                words[0]
                            ));
                            next = format!("write {}; or {next}", words[0]);
                        }
                        _ => {
                            let any = either(&words);
                            message.push_str(&format!(
                                "; the pack has it as a word for more than one value: {any}"
                            ));
                            next = format!("write the one meant: {any}; or {next}");
                        }
                    }
                    issues.push(issue(Code::UnknownValue, path, message, next));
                }
            }
        }
    }
    // a literal a date field is compared with, and one in a date function's
    // date, is a date (2026-10-12): the compiler reads it as one, since
    // Postgres compares no date with text and answered 500, so any other
    // text, or a number, is refused here at the clause
    for cl in &all {
        let dated = |a: &Arg| {
            matches!(a, Arg::Clause(f) if f.op == "field"
            && f.ref_name().is_some_and(|p| matches!(
                resolve_field(p, set, set_name, ask, so_far, exposed, names, 0),
                Ok(Some(FieldInfo { dated: true, .. }))
            )))
        };
        fn one_or_list(a: &Arg) -> Vec<&Arg> {
            match a {
                Arg::List(items) => items.iter().collect(),
                other => vec![other],
            }
        }
        let written: Vec<&Arg> = match (cl.op.as_str(), cl.args.first(), cl.args.get(1)) {
            (op, Some(l), Some(r)) if COMPARISONS.contains(&op) && dated(l) => one_or_list(r),
            (op, Some(l), Some(r)) if COMPARISONS.contains(&op) && dated(r) => one_or_list(l),
            ("days_between" | "months_between" | "years_between", ..) => {
                cl.args.iter().take(2).collect()
            }
            ("age_at", ..) => cl.args.get(1).into_iter().collect(),
            ("shift" | "bucket" | "part", ..) => cl.args.first().into_iter().collect(),
            _ => Vec::new(),
        };
        for a in written {
            let text = match a {
                Arg::Text(t) if written_date(t).is_none() => t.clone(),
                Arg::Int(n) => n.to_string(),
                Arg::Number(n) => n.to_string(),
                Arg::Bool(b) => b.to_string(),
                _ => continue,
            };
            issues.push(issue(
                Code::UnknownValue,
                path,
                format!("{text} is not a date"),
                format!("{DATE_FORMS}, as 2020-01-31"),
            ));
        }
    }
    // Wave 7a: a dataset named by its literal is one the registry holds, so
    // a misspelt name is refused rather than answered with nothing
    for cl in &all {
        if matches!(cl.op.as_str(), "=" | "<>" | "in" | "not_in" | "has")
            && let (Some(Arg::Clause(l)), Some(r)) = (cl.args.first(), cl.args.get(1))
            && l.op == "field"
            && let Some(p) = l.ref_name()
            && is_dataset_path(p)
            && matches!(
                resolve_field(p, set, set_name, ask, so_far, exposed, names, 0),
                Ok(Some(_))
            )
        {
            let literals: Vec<&str> = match r {
                Arg::Text(t) => vec![t.as_str()],
                Arg::List(items) => items.iter().filter_map(Arg::as_text).collect(),
                _ => Vec::new(),
            };
            let known: Vec<String> = names.datasets().into_iter().map(|d| d.name).collect();
            for v in literals {
                if !known.iter().any(|k| k == v) {
                    let listed = if known.is_empty() {
                        "this registry holds none".to_string()
                    } else if known.len() > 12 {
                        format!(
                            "the datasets are {} and {} more",
                            known[..12].join(", "),
                            known.len() - 12
                        )
                    } else {
                        format!("the datasets are {}", known.join(", "))
                    };
                    issues.push(issue(
                        Code::UnknownValue,
                        path,
                        format!("{v} is not a dataset of this registry; {listed}"),
                        "GET /api/ask/catalog for the datasets",
                    ));
                }
            }
        }
    }
    // 2026-12-06: a person's tier, the dataset a member joined through and
    // an ID type named by their literal are ones the registry knows, so a
    // misspelt one is refused rather than answered with nothing
    for cl in &all {
        if matches!(cl.op.as_str(), "=" | "<>" | "in" | "not_in" | "has")
            && let (Some(Arg::Clause(l)), Some(r)) = (cl.args.first(), cl.args.get(1))
            && l.op == "field"
            && let Some(p) = l.ref_name()
            && let Some((known, what)) = people_values(p, names)
            && matches!(
                resolve_field(p, set, set_name, ask, so_far, exposed, names, 0),
                Ok(Some(_))
            )
        {
            let literals: Vec<&str> = match r {
                Arg::Text(t) => vec![t.as_str()],
                Arg::List(items) => items.iter().filter_map(Arg::as_text).collect(),
                _ => Vec::new(),
            };
            for v in literals {
                if !known.iter().any(|k| k == v) {
                    issues.push(issue(
                        Code::UnknownValue,
                        path,
                        format!("{v} is not {what}; they are {}", known.join(", ")),
                        "GET /api/ask/catalog for the values",
                    ));
                }
            }
        }
    }
    // an event kind named by its literal is checked against the vocabulary,
    // and a sensitive kind is refused without the class (rule 15)
    if set.grain == Grain::Event {
        for cl in &all {
            if (cl.op == "=" || cl.op == "in")
                && let (Some(Arg::Clause(l)), Some(r)) = (cl.args.first(), cl.args.get(1))
                && l.op == "field"
                && l.ref_name() == Some("kind")
            {
                let literals: Vec<&str> = match r {
                    Arg::Text(t) => vec![t.as_str()],
                    Arg::List(items) => items.iter().filter_map(Arg::as_text).collect(),
                    _ => Vec::new(),
                };
                for name in literals {
                    match names.kind(name) {
                        None => issues.push(issue(Code::UnknownValue, path, format!("{name} is not an observation kind the registry holds"), "GET /api/ask/catalog for the kinds")),
                        Some(k) if k.sensitive && !scope.classes.contains(&Class::Sensitive) => issues.push(issue(Code::ForbiddenField, path, format!("{name} is a sensitive kind and this principal holds no class for it"), "ask for the class, or drop the kind")),
                        Some(_) => {}
                    }
                }
            }
        }
    }
    // the clauses read in this set's namespace: an aggregate's inner clause
    // reads its target's names and is checked there, so the walk stops at
    // it, and every clause beside an aggregate is still checked here (it
    // once stopped at the first aggregate and left the rest of the clause
    // unchecked)
    let mut own: Vec<&Clause> = Vec::new();
    outside_aggregates(c, &mut own);
    for cl in own {
        let op = cl.op.as_str();
        for key in NAME_OPTIONS {
            if let Some(Value::Bool(b)) = cl.opts.get(*key) {
                issues.push(read_as_boolean(path, op, key, *b));
            }
        }
        for key in BOOL_OPTIONS {
            if let Some(v) = cl.opts.get(*key)
                && !v.is_boolean()
            {
                issues.push(not_a_boolean(path, op, key, v));
            }
        }
        match op {
            "field" => {
                let Some(p) = cl.ref_name() else {
                    issues.push(issue(
                        Code::UnknownField,
                        path,
                        "a field ref names a path",
                        "[\"field\", {}, \"<path>\"]",
                    ));
                    continue;
                };
                match resolve_field(p, set, set_name, ask, so_far, exposed, names, 0) {
                    Ok(Some(info)) => check_class(&info, p, path, scope, issues),
                    Ok(None) => {}
                    Err(m) => issues.push(issue(
                        Code::UnknownField,
                        path,
                        m,
                        "GET /api/ask/options for what this set exposes",
                    )),
                }
            }
            "axis" => {
                let Some(a) = cl.ref_name() else {
                    issues.push(issue(
                        Code::UnknownField,
                        path,
                        "an axis ref names an axis",
                        "[\"axis\", {}, \"<name>\"]",
                    ));
                    continue;
                };
                if set.grain != Grain::Stack {
                    issues.push(issue(
                        Code::GrainMismatch,
                        path,
                        format!(
                            "axis {a} is a stack fact; this set is at grain {}",
                            set.grain
                        ),
                        "read it on a stack set and has or attach it",
                    ));
                } else if names.axis_values(a).is_none() {
                    issues.push(issue(
                        Code::UnknownField,
                        path,
                        format!("no axis named {a} in the pack"),
                        "GET /api/ask/catalog for the axes",
                    ));
                }
                // Record 38 S4: `each` is how a group counts a stack with
                // several values; an axis takes no other option.
                for (k, v) in &cl.opts {
                    if k != "each" || !v.is_boolean() {
                        issues.push(issue(
                            Code::UnknownField,
                            path,
                            format!(
                                "axis {a} takes no option {k} {v}; it takes each: true or false"
                            ),
                            "drop the option",
                        ));
                    }
                }
            }
            "derived" => {
                let Some(d) = cl.ref_name() else {
                    issues.push(issue(
                        Code::UnknownField,
                        path,
                        "a derived ref names a derived field",
                        "[\"derived\", {params}, \"<name>\"]",
                    ));
                    continue;
                };
                match names.derived(d) {
                    None => issues.push(issue(
                        Code::UnknownField,
                        path,
                        format!("no derived field named {d}"),
                        "GET /api/ask/catalog for the derived fields",
                    )),
                    Some(info) => {
                        if info.grain != set.grain {
                            issues.push(issue(
                                Code::GrainMismatch,
                                path,
                                format!(
                                    "{d} is derived at grain {}; this set is at {}",
                                    info.grain, set.grain
                                ),
                                "read it at its grain",
                            ));
                        }
                        for k in cl.opts.keys() {
                            if !info.params.iter().any(|p| p == k) {
                                issues.push(issue(
                                    Code::UnknownField,
                                    path,
                                    format!(
                                        "{d} takes no parameter {k}; it takes {}",
                                        info.params.join(", ")
                                    ),
                                    "drop the option",
                                ));
                            }
                        }
                        if d == "signature"
                            && let Some(Value::String(level)) = cl.opts.get("level")
                            && !names.level(level)
                        {
                            issues.push(issue(
                                Code::UnknownLevel,
                                path,
                                format!("{level} is not a comparability level of the pack"),
                                "GET /api/ask/catalog for the levels",
                            ));
                        }
                    }
                }
            }
            "param" => {
                let Some(p) = cl.ref_name() else {
                    issues.push(issue(
                        Code::UnknownField,
                        path,
                        "a param ref names a parameter",
                        "[\"param\", {}, \"<name>\"]",
                    ));
                    continue;
                };
                match ask.params.get(p) {
                    None => issues.push(issue(Code::UnknownField, path, format!("no parameter named {p}"), "declare it under params")),
                    Some(decl) if decl.type_.structural() => issues.push(issue(Code::UnknownField, path, format!("{p} is a structural parameter and desugars into the document; it may not be read as a scalar here"), "desugar first")),
                    Some(_) => {}
                }
            }
            "change" => {
                if set.grain != Grain::Subject {
                    issues.push(issue(
                        Code::GrainMismatch,
                        path,
                        "change is a subject's course or event history",
                        "bind it on a subject set",
                    ));
                }
                for k in ["of", "from", "to"] {
                    if !cl.opts.contains_key(k)
                        && !cl
                            .args
                            .iter()
                            .any(|a| matches!(a, Arg::Clause(c) if c.op == "param"))
                    {
                        issues.push(issue(
                            Code::UnknownField,
                            path,
                            format!(
                                "change takes {{of, from, to, disease?, adjacent?}}; {k} is missing"
                            ),
                            "add it",
                        ));
                    }
                }
                if let Some(Value::String(of)) = cl.opts.get("of")
                    && of != "course"
                    && names.kind(of).is_none()
                {
                    issues.push(issue(
                        Code::UnknownField,
                        path,
                        format!("change of {of}: neither course nor an event kind"),
                        "GET /api/ask/catalog for the kinds",
                    ));
                }
            }
            // one place of truth (2026-10-11): `picked` reads a dataset's
            // or a cohort's main scans by its name, or of no scope each
            // subject's own dataset's
            "picked" => {
                let named = |k: &str| cl.opts.get(k);
                match (named("dataset"), named("cohort")) {
                    (Some(_), Some(_)) => issues.push(issue(
                        Code::UnknownValue,
                        path,
                        "picked reads one scope: a dataset or a cohort, not both",
                        "drop one of them",
                    )),
                    (Some(Value::String(d)), None)
                        if !names
                            .datasets()
                            .iter()
                            .any(|x| x.name == d.trim_start_matches('@')) =>
                    {
                        issues.push(issue(
                            Code::UnknownValue,
                            path,
                            format!("picked reads no dataset named {d}"),
                            "GET /api/ask/catalog for the datasets",
                        ))
                    }
                    (None, Some(Value::String(c))) if !names.cohorts().iter().any(|x| x == c) => {
                        issues.push(issue(
                            Code::UnknownValue,
                            path,
                            format!("picked reads no cohort named {c}"),
                            "GET /api/ask/catalog for the cohorts",
                        ))
                    }
                    (Some(Value::String(_)), None)
                    | (None, Some(Value::String(_)))
                    | (None, None) => {}
                    _ => issues.push(issue(
                        Code::UnknownValue,
                        path,
                        "picked names its dataset or its cohort by name",
                        "{dataset: NAME} or {cohort: NAME}",
                    )),
                }
                check_picked_names(cl, path, names, issues);
            }
            "share" => {
                // what a share divides is read in this set as a field is,
                // and held to the caller's classes as one (2026-10-12)
                match cl.opts.get("of") {
                    Some(Value::String(of)) => {
                        match resolve_field(of, set, set_name, ask, so_far, exposed, names, 0) {
                            Ok(Some(info)) => check_class(&info, of, path, scope, issues),
                            Ok(None) => {}
                            Err(m) => issues.push(issue(
                                Code::UnknownField,
                                path,
                                m,
                                "GET /api/ask/options for what this set exposes",
                            )),
                        }
                    }
                    // said above: a name read as a boolean
                    Some(Value::Bool(_)) => {}
                    _ => issues.push(issue(
                        Code::UnknownField,
                        path,
                        "share names what it divides: {of: <a binding or a field>, over: <set>}",
                        "add of",
                    )),
                }
                match cl.opts.get("over").and_then(Value::as_str) {
                    // said above: a name read as a boolean
                    None if matches!(cl.opts.get("over"), Some(Value::Bool(_))) => {}
                    None => issues.push(issue(
                        Code::UnknownSet,
                        path,
                        "share names its denominator: {over: <set>}",
                        "add over",
                    )),
                    Some(over) if !ask.sets.contains_key(over) => issues.push(issue(
                        Code::UnknownSet,
                        path,
                        format!("no set named {over}"),
                        "name the denominator's set",
                    )),
                    Some(_) => {}
                }
            }
            op if AGGREGATES.contains(&op) => {
                check_aggregate_form(cl, op, path, issues);
                match cl.opts.get("set").and_then(Value::as_str) {
                    None => issues.push(issue(
                        Code::UnknownSet,
                        path,
                        format!("{op} aggregates over a set: {{set: <name>}}"),
                        "add set",
                    )),
                    Some(s) => match ask.sets.get(s) {
                        None => issues.push(issue(
                            Code::UnknownSet,
                            path,
                            format!("no set named {s}"),
                            "name a set of this document",
                        )),
                        Some(target) => {
                            let below = set.grain.is_ancestor_of(target.grain);
                            let group_here = target.grain == Grain::Group;
                            let same = set.grain == target.grain;
                            let own_child = set.grain == Grain::Group
                                && set.group.as_ref().is_some_and(|g| g.of == *s);
                            if !(below || group_here || same || own_child) {
                                issues.push(issue(
                                    Code::GrainMismatch,
                                    path,
                                    format!(
                                        "{op} over {s} at grain {} from a {} set",
                                        target.grain, set.grain
                                    ),
                                    "aggregate a descendant, a group or a same grain set",
                                ));
                            }
                            // the aggregated clause reads the target's names
                            if let Some(Arg::Clause(inner)) = cl.args.first() {
                                let target_exposed =
                                    so_far.sets.get(s).cloned().unwrap_or_default();
                                let mut inner_issues = Vec::new();
                                check_clause(
                                    inner,
                                    path,
                                    target,
                                    s,
                                    ask,
                                    so_far,
                                    &target_exposed,
                                    names,
                                    scope,
                                    &mut inner_issues,
                                );
                                issues.extend(inner_issues);
                            }
                        }
                    },
                }
            }
            op if ARITHMETIC.contains(&op)
                || COMPARISONS.contains(&op)
                || PREDICATES.contains(&op)
                || FUNCTIONS.contains(&op)
                || REFS.contains(&op) =>
            {
                if op == "~=" && !cl.opts.contains_key("tol") {
                    issues.push(issue(
                        Code::MissingOrder,
                        path,
                        "~= needs tol",
                        "add {tol: <number>}",
                    ));
                }
                check_form(cl, op, path, issues);
            }
            other => {
                // a role written as an op: the main scans are asked with
                // picked, never the pick clause (2026-10-11)
                let next = if names.role(other).is_some() {
                    format!(
                        "{other} is a role: a stack picked as a visit's main {other} is [\"picked\", {{role: {other}}}] in a where"
                    )
                } else {
                    "GET /api/ask/catalog for the function table".to_string()
                };
                issues.push(issue(
                    Code::UnknownField,
                    path,
                    format!("{other} is not an op of the language"),
                    next,
                ));
            }
        }
    }
}

/// Every clause of `c` that reads the namespace `c` is read in, depth
/// first: an aggregate is listed and its inner clause, which reads its
/// target set's names, is not.
fn outside_aggregates<'a>(c: &'a Clause, out: &mut Vec<&'a Clause>) {
    fn arg<'a>(a: &'a Arg, out: &mut Vec<&'a Clause>) {
        match a {
            Arg::Clause(inner) => outside_aggregates(inner, out),
            Arg::List(items) => items.iter().for_each(|i| arg(i, out)),
            _ => {}
        }
    }
    out.push(c);
    if !AGGREGATES.contains(&c.op.as_str()) {
        c.args.iter().for_each(|a| arg(a, out));
    }
}

/// An aggregate's form: its one option is `set`, and the column it reads is
/// its one argument, a clause. The chat sandbox bench of 2026-10-12 wrote
/// the column as an option (`column:`, `field:`), which was read as
/// nothing: `min`, `max` and `avg` then totalled the rows' own keys, and an
/// answer named the youngest and the oldest age while it held row numbers.
/// `count` and `distinct` read the rows themselves without a column.
fn check_aggregate_form(cl: &Clause, op: &str, path: &str, issues: &mut Vec<Issue>) {
    let set = cl
        .opts
        .get("set")
        .and_then(Value::as_str)
        .unwrap_or("<set>");
    let rows_alone = matches!(op, "count" | "distinct");
    let placeholder = "[\"field\", {}, \"<column>\"]".to_string();
    let form = |column: &str| format!("write [\"{op}\", {{set: {set}}}, {column}]");
    let mut misplaced = false;
    for (k, v) in cl.opts.iter().filter(|(k, _)| k.as_str() != "set") {
        misplaced = true;
        let next = match v {
            Value::String(name) => form(&format!("[\"field\", {{}}, \"{name}\"]")),
            Value::Array(_) => form(&v.to_string()),
            // a count of the rows themselves takes no column at all
            _ if rows_alone => format!("write [\"{op}\", {{set: {set}}}]"),
            _ => form(&placeholder),
        };
        issues.push(issue(
            Code::UnknownField,
            path,
            format!(
                "{op} takes one option, set, and {k} is not one: the column an aggregate reads is its argument, after the options"
            ),
            next,
        ));
    }
    if cl.args.len() > 1 {
        issues.push(issue(
            Code::UnknownField,
            path,
            format!("{op} reads one column; an aggregate of a tuple is not available"),
            "group by the columns instead",
        ));
    }
    match cl.args.first() {
        None if !misplaced && !rows_alone => issues.push(issue(
            Code::UnknownField,
            path,
            format!("{op} names the column it reads; without one it would read the rows' own keys"),
            form(&placeholder),
        )),
        Some(a) if !matches!(a, Arg::Clause(_)) => issues.push(issue(
            Code::UnknownField,
            path,
            format!(
                "{op} reads a column, a clause such as [\"field\", {{}}, \"age\"], not a literal"
            ),
            form(&placeholder),
        )),
        _ => {}
    }
}

/// What an op reads, as the compiler reads it: its arguments in words,
/// each as the form to write shows it, and how many a clause must have.
/// The chat sandbox bench of 2026-10-12 bound a `bucket` without its unit:
/// the validator passed it, the compiler refused it, and the draft door,
/// whose diagnosis compiles what it counts, answered a bare 500. A clause
/// the compiler cannot read is refused here instead, at its path, with
/// the form to write in `next`, as an aggregate without its column is.
fn form_of(op: &str) -> Option<(&'static str, &'static [&'static str], usize)> {
    const VALUE: &str = "[\"field\", {}, \"<field>\"]";
    const DATE: &str = "[\"field\", {}, \"<date>\"]";
    const LATER: &str = "[\"field\", {}, \"<later date>\"]";
    const CLAUSE: &str = "<clause>";
    Some(match op {
        "=" | "<>" | ">" | ">=" | "<" | "<=" | "~=" => ("two values", &[VALUE, "<value>"], 2),
        "in" | "not_in" => ("a value and a list", &[VALUE, "[<value>, <value>]"], 2),
        "has" => (
            "an axis and a value",
            &["[\"axis\", {}, \"<axis>\"]", "<value>"],
            2,
        ),
        "not_null" | "is_null" | "abs" | "prev" | "next" => ("a value", &[VALUE], 1),
        "contains" | "starts_with" => ("a value and a text", &[VALUE, "\"<text>\""], 2),
        "and" | "or" => ("one clause or more", &[CLAUSE], 1),
        "not" => ("a clause", &[CLAUSE], 1),
        "+" | "-" | "*" | "/" => ("two values", &[VALUE, "<value>"], 2),
        "round" => (
            "a value, and its places as a whole number if any",
            &[VALUE, "<places>"],
            1,
        ),
        "coalesce" | "concat" => ("one value or more", &[VALUE], 1),
        "case" => (
            "a condition and a then, and an else if any",
            &[CLAUSE, "<then>", "<else>"],
            2,
        ),
        "days_between" | "months_between" | "years_between" => {
            ("two dates, the later first", &[LATER, DATE], 2)
        }
        "shift" => ("a date and a count", &[DATE, "<count>"], 2),
        "age_at" => (
            "a birth date and a day",
            &["[\"field\", {}, \"subject.birth_date\"]", DATE],
            2,
        ),
        "bucket" | "part" => ("a date", &[DATE], 1),
        _ => return None,
    })
}

/// The units an op's `unit` takes, as the compiler reads them, whether a
/// clause must name one, and the one the form to write shows.
fn units_of(op: &str) -> Option<(&'static [&'static str], bool, &'static str)> {
    match op {
        "bucket" => Some((&["year", "month", "day"], true, "month")),
        "part" => Some((&["year", "month", "day", "dow"], true, "year")),
        "shift" => Some((&["day", "month", "year"], false, "day")),
        _ => None,
    }
}

/// `a, b or c`.
fn either(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [one] => (*one).to_string(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// How many arguments a clause was given, in words.
fn given(n: usize) -> String {
    match n {
        0 => "it has none".to_string(),
        1 => "it has one".to_string(),
        n => format!("it has {n}"),
    }
}

/// An option's value as a form shows it: a name bare, anything else as
/// JSON.
fn option_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// An argument as it was written, as JSON.
fn arg_text(a: &Arg) -> String {
    serde_json::to_string(a).unwrap_or_default()
}

/// A clause as the form to write: its op and its own options with `fill`
/// in place, then its arguments as written, each one missing below
/// `needed` or `bad` written as its slot's form.
fn written(
    cl: &Clause,
    slots: &[&str],
    needed: usize,
    fill: Option<(&str, &str)>,
    bad: &[usize],
) -> String {
    let mut opts: BTreeMap<&str, String> = cl
        .opts
        .iter()
        .map(|(k, v)| (k.as_str(), option_text(v)))
        .collect();
    if let Some((k, v)) = fill {
        opts.insert(k, v.to_string());
    }
    let opts: Vec<String> = opts.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    let mut parts = vec![format!("\"{}\"", cl.op), format!("{{{}}}", opts.join(", "))];
    for i in 0..needed.max(cl.args.len()) {
        match (cl.args.get(i), slots.get(i)) {
            (Some(a), _) if !bad.contains(&i) => parts.push(arg_text(a)),
            (_, Some(slot)) => parts.push((*slot).to_string()),
            (Some(a), None) => parts.push(arg_text(a)),
            (None, None) => {}
        }
    }
    format!("[{}]", parts.join(", "))
}

/// Whether an argument is a parameter ref.
fn is_param(a: &Arg) -> bool {
    matches!(a, Arg::Clause(c) if c.op == "param")
}

/// A clause's form, checked as the compiler reads it (2026-10-12): the
/// arguments its op reads, the unit `bucket` and `part` must name and
/// `shift` may, a list only as the list of `in` and `not_in`, holding
/// literals, a literal text for `contains` and `starts_with`, whole places
/// for `round`, and a clause before `has`'s value. Each refusal names the
/// clause's path and carries the form to write.
fn check_form(cl: &Clause, op: &str, path: &str, issues: &mut Vec<Issue>) {
    let Some((words, slots, needed)) = form_of(op) else {
        return;
    };
    let mut wrong: Vec<String> = Vec::new();
    let mut fill = None;
    let mut bad: Vec<usize> = Vec::new();
    // a whole other form, where the clause asked for one of a list
    let mut instead: Option<String> = None;
    if let Some((units, required, shown)) = units_of(op) {
        let listed = either(units);
        match cl.opts.get("unit") {
            None if required => {
                wrong.push(format!("{op} needs its unit: {listed}"));
                fill = Some(("unit", shown));
            }
            None => {}
            Some(Value::String(u)) if units.contains(&u.as_str()) => {}
            Some(v) => {
                wrong.push(format!(
                    "{op}'s unit is {listed}, and {} is not one",
                    option_text(v)
                ));
                fill = Some(("unit", shown));
            }
        }
    }
    if cl.args.len() < needed {
        wrong.push(format!("{op} reads {words}; {}", given(cl.args.len())));
    }
    let list_at = matches!(op, "in" | "not_in").then_some(1);
    for (i, a) in cl.args.iter().enumerate() {
        let Arg::List(items) = a else {
            continue;
        };
        if list_at == Some(i) {
            if !items
                .iter()
                .all(|x| matches!(x, Arg::Text(_) | Arg::Int(_) | Arg::Number(_)))
            {
                wrong.push(format!("{op}'s list holds texts and numbers alone"));
                bad.push(i);
            }
            continue;
        }
        wrong.push(format!(
            "a list is read only as the list of in or not_in, never as an argument of {op}"
        ));
        bad.push(i);
        // one of several values is asked with in
        if i == 1
            && let (Some(first), Some(one_of)) = (
                cl.args.first(),
                match op {
                    "=" | "has" => Some("in"),
                    "<>" => Some("not_in"),
                    _ => None,
                },
            )
        {
            instead = Some(format!(
                "write [\"{one_of}\", {{}}, {}, {}] for one of the list",
                arg_text(first),
                arg_text(a)
            ));
        }
    }
    match (op, cl.args.first(), cl.args.get(1)) {
        ("in" | "not_in", _, Some(a)) if !matches!(a, Arg::List(_)) && !is_param(a) => {
            wrong.push(format!(
                "{op} reads its values as a list, or as a list parameter"
            ));
            bad.push(1);
        }
        ("contains" | "starts_with", _, Some(a)) if !matches!(a, Arg::Text(_)) => {
            wrong.push(format!("{op} reads a literal text after its value"));
            bad.push(1);
        }
        ("round", _, Some(a)) if !matches!(a, Arg::Int(_)) => {
            wrong.push("round's places are a literal whole number".to_string());
            bad.push(1);
        }
        ("has", Some(a), _) if !matches!(a, Arg::Clause(_)) => {
            wrong.push("has reads an axis, or a dataset field, then a value".to_string());
            bad.push(0);
        }
        _ => {}
    }
    if wrong.is_empty() {
        return;
    }
    let next =
        instead.unwrap_or_else(|| format!("write {}", written(cl, slots, needed, fill, &bad)));
    for message in wrong {
        issues.push(issue(Code::NotCompilable, path, message, next.clone()));
    }
}

/// What `picked` names beside its scope (2026-10-12): the role whose main
/// scans it reads, and a model where it names one, each a name or a
/// parameter. The compiler reads the role first and refused a `picked`
/// without one, which the draft door answered with a bare 500; a role
/// written as a number reached Postgres as one.
fn check_picked_names(cl: &Clause, path: &str, names: &dyn Names, issues: &mut Vec<Issue>) {
    let named =
        |v: &Value| v.is_string() || crate::ast::clause_of(v).is_ok_and(|c| c.op == "param");
    let roles = names.roles();
    let role = roles.first().map_or("<role>", String::as_str);
    let next = |fill: Option<(&str, &str)>| {
        let listed = if roles.is_empty() {
            String::new()
        } else {
            format!("; the roles are {}", roles.join(", "))
        };
        format!(
            "write {} in a stack set's where{listed}",
            written(cl, &[], 0, fill, &[])
        )
    };
    match cl.opts.get("role") {
        None => issues.push(issue(
            Code::NotCompilable,
            path,
            "picked names the role whose main scans it reads",
            next(Some(("role", role))),
        )),
        Some(v) if !named(v) => issues.push(issue(
            Code::NotCompilable,
            path,
            format!(
                "picked's role is a role's name, and {} is not one",
                option_text(v)
            ),
            next(Some(("role", role))),
        )),
        // a role the pack does not pick read no rows at all (2026-10-12):
        // it is refused, naming the roles the served pack picks
        Some(Value::String(r)) if names.role(r).is_none() => issues.push(issue(
            Code::UnknownValue,
            path,
            if roles.is_empty() {
                format!("picked reads no role named {r}")
            } else {
                format!(
                    "picked reads no role named {r}; the pack's roles are {}",
                    roles.join(", ")
                )
            },
            next(Some(("role", role))),
        )),
        Some(_) => {}
    }
    if let Some(v) = cl.opts.get("model")
        && !named(v)
    {
        issues.push(issue(
            Code::NotCompilable,
            path,
            format!(
                "picked's model is a pick's name, and {} is not one",
                option_text(v)
            ),
            "write the model's name as text, or drop it to read every model's picks",
        ));
    }
}

fn check_class(info: &FieldInfo, field: &str, path: &str, scope: &Scope, issues: &mut Vec<Issue>) {
    match info.class {
        Class::Identifying => issues.push(issue(Code::ForbiddenField, path, format!("{field} is an identifier; identifiers enter through values and leave through out.identifiers"), "use values or out.identifiers")),
        Class::Sensitive if !scope.classes.contains(&Class::Sensitive) => issues.push(issue(Code::ForbiddenField, path, format!("{field} is sensitive and this principal holds no class for it"), "ask for the class, or drop the field")),
        _ => {}
    }
    if scope.federated && !info.federated {
        issues.push(issue(
            Code::FederatedScope,
            path,
            format!("{field} is local and never leaves the node"),
            "run at home, or drop the field",
        ));
    }
}

/// Whether a field path reads a pipeline run's measure (record 49 A3):
/// `measure.<pipeline>.<name>`, on the set's own grain or through a level,
/// a partner or an ancestor (`session.measure.synthseg.total_intracranial`).
pub fn is_measure_path(path: &str) -> bool {
    path.starts_with("measure.") || path.contains(".measure.")
}

/// Record 49 R4: a run's numbers are read per scan only by a caller whose
/// detail reaches quasi identifying fields; below it, a measure is read as
/// a total over a group, in an aggregate of a group set's binding (count,
/// distinct, sum, avg, min or max, never list), and in a predicate, which
/// answers a count. It is refused in a column, an order, a group's key and
/// a binding of any other set, where it would be one scan's value.
fn measures_within_detail(ask: &Ask, scope: &Scope, issues: &mut Vec<Issue>) {
    if scope.classes.contains(&Class::QuasiIdentifying) {
        return;
    }
    // the first measure a clause reads per row, outside a total
    fn per_row(c: &Clause, totalled: bool, in_group: bool) -> Option<String> {
        if c.op == "field"
            && let Some(p) = c.ref_name()
            && is_measure_path(p)
            && !(totalled && in_group)
        {
            return Some(p.to_string());
        }
        let totals = AGGREGATES.contains(&c.op.as_str()) && c.op != "list";
        let mut all: Vec<&Clause> = Vec::new();
        for a in &c.args {
            match a {
                Arg::Clause(inner) => all.push(inner),
                Arg::List(items) => {
                    for i in items {
                        if let Arg::Clause(inner) = i {
                            all.push(inner);
                        }
                    }
                }
                _ => {}
            }
        }
        all.into_iter()
            .find_map(|inner| per_row(inner, totalled || totals, in_group))
    }
    let refuse = |issues: &mut Vec<Issue>, path: String, field: String| {
        issues.push(issue(
            Code::ForbiddenField,
            path,
            format!(
                "{field} is a scan's measure, read per row only at detail quasi (record 49 R4); at this detail the ask answers its totals"
            ),
            "group the set and bind count, sum, avg, min or max over it, or ask for detail quasi",
        ));
    };
    for (name, set) in &ask.sets {
        let in_group = set.grain == Grain::Group;
        for (b, c) in &set.bind.0 {
            if let Some(f) = per_row(c, false, in_group) {
                refuse(issues, format!("sets.{name}.bind.{b}"), f);
            }
        }
        if let Some(g) = &set.group {
            for (i, c) in g.by.iter().enumerate() {
                if let Some(f) = per_row(c, false, false) {
                    refuse(issues, format!("sets.{name}.group.by[{i}]"), f);
                }
            }
        }
    }
    let in_group = ask
        .sets
        .get(&ask.out.set)
        .is_some_and(|s| s.grain == Grain::Group);
    for (i, c) in ask.out.columns.iter().enumerate() {
        if let Some(f) = per_row(c, false, in_group) {
            refuse(issues, format!("out.columns[{i}]"), f);
        }
    }
    for (i, o) in ask.out.order.iter().enumerate() {
        if let Some(f) = per_row(&o.0, false, in_group) {
            refuse(issues, format!("out.order[{i}]"), f);
        }
    }
}

/// A sequence and a `where` in one set. Inside a set the order is source,
/// near, attach, has, bind, where, pick (rule 5), so `ordinal`, `prev` and
/// `next` count the rows the set's relations kept (`has` among them) and a
/// `where` of the same set cuts them afterwards: "the session before, among
/// those from 2020 on" written as one set reads the session before among
/// all of them, and nothing said so. Where a set binds a sequence and has
/// a `where` clause that reads no binding made from one, the clause is
/// warned about, with the two sets to write instead. A clause that reads
/// the sequence (`n = 1`, a gap above a bound) is what the order is for.
fn sequence_before_where(ask: &Ask, issues: &mut Vec<Issue>) {
    const SEQUENCES: [&str; 3] = ["ordinal", "prev", "next"];
    let sequence_in = |c: &Clause| -> Option<String> {
        let mut all = Vec::new();
        c.walk(&mut all);
        all.iter()
            .find(|x| SEQUENCES.contains(&x.op.as_str()))
            .map(|x| x.op.clone())
    };
    let reads = |c: &Clause, names: &BTreeSet<&str>| -> bool {
        let mut all = Vec::new();
        c.walk(&mut all);
        all.iter().any(|x| {
            x.op == "field"
                && x.ref_name().is_some_and(|p| {
                    names.contains(p) || names.iter().any(|n| p.starts_with(&format!("{n}.")))
                })
        })
    };
    for (name, set) in &ask.sets {
        if name.contains("__") || set.where_.is_empty() || set.grain == Grain::Group {
            continue;
        }
        // the bindings made from a sequence, by themselves or through another
        let mut made: BTreeSet<&str> = BTreeSet::new();
        let mut first: Option<(&str, String)> = None;
        for (b, c) in &set.bind.0 {
            let own = sequence_in(c);
            if own.is_some() || reads(c, &made) {
                made.insert(b.as_str());
            }
            if let (None, Some(op)) = (&first, own) {
                first = Some((b.as_str(), op));
            }
        }
        let Some((binding, op)) = first else {
            continue;
        };
        for (i, c) in set.where_.iter().enumerate() {
            if sequence_in(c).is_some() || reads(c, &made) {
                continue;
            }
            let grain = set.grain;
            issues.push(issue(
                Code::SequenceBeforeWhere,
                format!("sets.{name}.where[{i}]"),
                format!(
                    "{op} in {binding} counts the set's rows before where keeps its rows (a set's order is its relations, has among them, then bind, then where), so it is the row among all of them, not among those this clause keeps"
                ),
                format!(
                    "to count among the rows this clause keeps, put the clause in a set of its own and draw this one from it: {name}_kept: {{grain: {grain}, where: [<this clause>]}} with this set's source and relations, then {name}: {{grain: {grain}, from: {name}_kept, bind: {{{binding}: ...}}}}; leave it where the count over all the rows is meant"
                ),
            ));
        }
    }
}

/// A sequence read after the rows it counted were cut. A set drawn `from`
/// another has that set's bindings as they were made: an `ordinal` or a
/// `prev` bound in `visits` is the place or the row before among the rows
/// of `visits`, and stays so in a set drawn from it that keeps only some
/// of them. Filtered there, "the session before" is one that may no
/// longer be among the rows, and nothing said so: a count of subjects
/// with two kept sessions close together was wrong that way.
///
/// Where a `where` clause or a `pick`'s order of a set reads a binding
/// made from a sequence (by itself or through other bindings) in a set it
/// is drawn from, and a set on the way from that one down to this one
/// keeps only some rows (a `where`, a bounded `has`, a `near` or an
/// `attach` that drops, a `pick`; for this set itself its relations,
/// which come before its `where`), the clause is warned about, naming the
/// set that made the binding and the first one that cut its rows, with
/// the set to write. With nothing between that keeps only some rows the
/// binding is still what it says, and nothing is warned.
fn sequence_inherited(ask: &Ask, issues: &mut Vec<Issue>) {
    const SEQUENCES: [&str; 3] = ["ordinal", "prev", "next"];
    let sequence_in = |c: &Clause| -> Option<String> {
        let mut all = Vec::new();
        c.walk(&mut all);
        all.iter()
            .find(|x| SEQUENCES.contains(&x.op.as_str()))
            .map(|x| x.op.clone())
    };
    let fields = |c: &Clause| -> Vec<String> {
        let mut all = Vec::new();
        c.walk(&mut all);
        all.iter()
            .filter(|x| x.op == "field")
            .filter_map(|x| x.ref_name().map(str::to_string))
            .collect()
    };
    let relations_drop = |s: &Set| {
        s.has.iter().any(|h| h.min.is_some() || h.max.is_some())
            || s.near.iter().any(|n| !n.optional)
            || s.attach.iter().any(|a| !a.optional)
    };
    // the sets a set is drawn from, nearest first
    let chain = |name: &str| -> Vec<String> {
        let mut out = Vec::new();
        let mut at = name;
        while let Some(Src::Set(from)) = ask.sets.get(at).and_then(|s| s.from.as_ref()) {
            if out.len() > 32 || out.iter().any(|o| o == from) || from == name {
                break;
            }
            out.push(from.clone());
            at = from;
        }
        out
    };
    // the bindings a set has that a sequence made: each with the set that
    // made it and the function, its own after those passed on to it
    let made_in = |name: &str| -> BTreeMap<String, (String, String)> {
        let mut made: BTreeMap<String, (String, String)> = BTreeMap::new();
        let mut sets = chain(name);
        sets.reverse();
        sets.push(name.to_string());
        for owner in sets {
            let Some(set) = ask.sets.get(&owner) else {
                continue;
            };
            for (b, c) in &set.bind.0 {
                if let Some(op) = sequence_in(c) {
                    made.insert(b.clone(), (owner.clone(), op));
                } else if let Some(through) = fields(c).iter().find_map(|f| made.get(f)) {
                    // a value made from one is as old as the one it reads
                    made.insert(b.clone(), through.clone());
                } else {
                    made.remove(b);
                }
            }
        }
        made
    };
    for (name, set) in &ask.sets {
        if name.contains("__") || !matches!(set.from, Some(Src::Set(_))) {
            continue;
        }
        let made = made_in(name);
        if made.is_empty() {
            continue;
        }
        let above = chain(name);
        let read: Vec<(String, &Clause)> = set
            .where_
            .iter()
            .enumerate()
            .map(|(i, c)| (format!("sets.{name}.where[{i}]"), c))
            .chain(set.pick.iter().flat_map(|pk| {
                pk.by
                    .iter()
                    .enumerate()
                    .map(|(i, o)| (format!("sets.{name}.pick.by[{i}]"), &o.0))
            }))
            .collect();
        for (path, c) in read {
            let Some((binding, (owner, op))) = fields(c)
                .into_iter()
                .find_map(|f| made.get(&f).map(|m| (f, m.clone())))
            else {
                continue;
            };
            if owner == *name {
                continue;
            }
            // the sets between, from the one drawn from the maker down to
            // this one: the first that keeps only some rows
            let Some(at) = above.iter().position(|a| *a == owner) else {
                continue;
            };
            let cut = above[..at]
                .iter()
                .rev()
                .find(|between| {
                    ask.sets.get(*between).is_some_and(|s| {
                        relations_drop(s) || !s.where_.is_empty() || s.pick.is_some()
                    })
                })
                .cloned()
                .or_else(|| relations_drop(set).then(|| name.clone()));
            let Some(cut) = cut else {
                continue;
            };
            let grain = set.grain;
            let here = if cut == *name {
                "this set's own relations kept".to_string()
            } else {
                format!("{cut} kept")
            };
            let from = above.first().cloned().unwrap_or_default();
            issues.push(issue(
                Code::SequenceInherited,
                path,
                format!(
                    "{binding} was counted among the rows of {owner} ({op}), before {here} only some of them, so it is not the one among the rows here"
                ),
                format!(
                    "bind it again in this set, where bind comes after the relations and before where: {name}: {{grain: {grain}, from: {from}, bind: {{{binding}_here: <the clause of {owner}.{binding}>}}, where: [<the clauses, reading {binding}_here>]}}; or bind it in a set drawn from {cut} and draw this one from that"
                ),
            ));
        }
    }
}

/// Whether a JSON form of a clause, or of anything holding clauses, reads a
/// measure: a `["field", {}, path]` whose path is one.
fn reads_measure(v: &Value) -> bool {
    match v {
        Value::Array(items) => {
            let is_field = items.first().and_then(Value::as_str) == Some("field");
            (is_field
                && items
                    .iter()
                    .skip(1)
                    .any(|a| a.as_str().is_some_and(is_measure_path)))
                || items.iter().any(reads_measure)
        }
        Value::Object(map) => map.values().any(reads_measure),
        _ => false,
    }
}

/// The sets whose totals are held to [`MEASURE_K`] (see
/// [`Validated::small_cells`]): none at detail quasi or above.
fn small_cells(ask: &Ask, scope: &Scope) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if scope.classes.contains(&Class::QuasiIdentifying) {
        return out;
    }
    let filtered = measure_filtered(ask);
    for (name, set) in &ask.sets {
        if set.grain != Grain::Group {
            continue;
        }
        let totals = set
            .bind
            .0
            .iter()
            .any(|(_, c)| serde_json::to_value(c).is_ok_and(|v| reads_measure(&v)));
        let over_filtered = set.group.as_ref().is_some_and(|g| filtered.contains(&g.of));
        if totals || over_filtered {
            out.insert(name.clone());
        }
    }
    // a count or an existence answered over a filtered set
    if matches!(ask.out.level, Level::Count | Level::Boolean) && filtered.contains(&ask.out.set) {
        out.insert(ask.out.set.clone());
    }
    out
}

/// Nima's ruling after record 49's review: below detail quasi, the rows of
/// a set filtered on a measure are never listed, since the list says each
/// member's measure against the bound; only the totals the k rule holds
/// (a group's, a count, an existence) are answered over it.
fn rows_within_detail(ask: &Ask, scope: &Scope, issues: &mut Vec<Issue>) {
    if scope.classes.contains(&Class::QuasiIdentifying) {
        return;
    }
    let Some(set) = ask.sets.get(&ask.out.set) else {
        return;
    };
    if set.grain == Grain::Group
        || !matches!(ask.out.level, Level::Record | Level::Aggregate)
        || !measure_filtered(ask).contains(&ask.out.set)
    {
        return;
    }
    issues.push(issue(
        Code::ForbiddenField,
        "out.level",
        format!(
            "the set {} is filtered on a measure, and a list of its rows would say each one's measure against the bound; at this detail the ask answers only its count, or totals over groups of 5 scans or more (record 49 R4)",
            ask.out.set
        ),
        "ask for level count, or group the set, or ask for detail quasi",
    ));
}

/// The sets filtered on a measure: a set that reads one outside a group's
/// totals, or that reads such a set.
fn measure_filtered(ask: &Ask) -> BTreeSet<String> {
    let mut filtered: BTreeSet<String> = BTreeSet::new();
    loop {
        let before = filtered.len();
        for (name, set) in &ask.sets {
            if filtered.contains(name) {
                continue;
            }
            let own = if set.grain == Grain::Group {
                set.where_
                    .iter()
                    .any(|c| serde_json::to_value(c).is_ok_and(|v| reads_measure(&v)))
            } else {
                let mut v = serde_json::to_value(set).unwrap_or(Value::Null);
                // what a set binds is read per row, and is refused where it
                // would show; a filter is what narrows it
                if let Some(o) = v.as_object_mut() {
                    o.remove("bind");
                }
                reads_measure(&v)
            };
            if own || set.reads().iter().any(|r| filtered.contains(*r)) {
                filtered.insert(name.clone());
            }
        }
        if filtered.len() == before {
            break;
        }
    }
    filtered
}

/// How deep clauses may nest in an ask. The shapes check traces a value
/// through every level, so it is bounded, and validate refuses a document
/// deeper than the bound. Deep enough for a case ladder over every value of
/// an axis, which the profile door writes (one level per value).
pub const MAX_CLAUSE_DEPTH: usize = 64;

/// Derived fields whose value is a date of the record, and so read a quasi
/// identifying field.
const QUASI_DERIVED: &[&str] = &["study_day"];

/// What a value read below detail quasi carries of a quasi identifying field
/// (record 55 K7).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Carry {
    /// Nothing of one: a technical or a clinical value, a count of rows, a
    /// comparison or a predicate.
    #[default]
    Nothing,
    /// A group's mean or count of distinct values of one (the ruling of
    /// 2026-10-12): a number where the group holds [`MEASURE_K`] subjects
    /// with a value, held back where it holds fewer. It names the bindings
    /// of its group set whose subjects hold it.
    Held(BTreeSet<String>),
    /// The value itself, or one person's own: the field, a value made from
    /// it, its min, max, sum or list, a group's key made from it, a share
    /// of it. It is answered as its shape.
    Raw,
}

impl Carry {
    fn join(self, other: Carry) -> Carry {
        match (self, other) {
            (Carry::Raw, _) | (_, Carry::Raw) => Carry::Raw,
            (Carry::Held(mut a), Carry::Held(b)) => {
                a.extend(b);
                Carry::Held(a)
            }
            (Carry::Held(a), Carry::Nothing) | (Carry::Nothing, Carry::Held(a)) => Carry::Held(a),
            (Carry::Nothing, Carry::Nothing) => Carry::Nothing,
        }
    }

    /// What it carries where nothing holds it to its group's subjects: read
    /// by another set, or made in a set the answer does not project, a
    /// held value is the field's own.
    fn unheld(self) -> Carry {
        match self {
            Carry::Held(_) => Carry::Raw,
            c => c,
        }
    }
}

/// The aggregates a group's subjects hold below detail quasi (the ruling of
/// 2026-10-12): its mean and its count of distinct values. Its min, max and
/// list are one person's own value, and its sum stays a shape.
fn held_kind(op: &str) -> bool {
    matches!(op, "avg" | "distinct")
}

/// What reads a quasi identifying field the scope may not project raw
/// (record 55 K7): per set, what each name it exposes carries, bindings and
/// a group's keys, filled in topological order.
struct Shapes<'a> {
    ask: &'a Ask,
    names: &'a dyn Names,
    scope: &'a Scope,
    v: &'a Validated,
    carried: BTreeMap<String, BTreeMap<String, Carry>>,
}

impl Shapes<'_> {
    fn below(&self, info: &FieldInfo) -> Carry {
        if may_project_raw(info.class, self.scope) {
            Carry::Nothing
        } else {
            Carry::Raw
        }
    }

    fn below_quasi(&self) -> Carry {
        if may_project_raw(Class::QuasiIdentifying, self.scope) {
            Carry::Nothing
        } else {
            Carry::Raw
        }
    }

    /// What a clause's value, read in a set, carries of a field below the
    /// rule. A comparison or a predicate answers a boolean and a count of
    /// rows a number, as a filter does, so neither carries it. An aggregate
    /// of such a field is the field's own wherever it is made but as a
    /// group set's own mean or count of distinct values (see `traced`): a
    /// row's aggregate in any other set reads the rows of the row's own
    /// subject, session or stack, one person's.
    fn clause(&self, c: &Clause, set: &str, depth: u8) -> Carry {
        let op = c.op.as_str();
        // past the bound nothing is traced, so the value counts as carrying
        // the field: validate refuses such a document first, and this keeps
        // the check closed if it ever is not
        if usize::from(depth) >= MAX_CLAUSE_DEPTH {
            return Carry::Raw;
        }
        if COMPARISONS.contains(&op) || PREDICATES.contains(&op) {
            return Carry::Nothing;
        }
        match op {
            "field" => c
                .ref_name()
                .map_or(Carry::Nothing, |p| self.path(p, set, 0)),
            "derived" => match c.ref_name() {
                Some(n) if QUASI_DERIVED.contains(&n) => self.below_quasi(),
                _ => Carry::Nothing,
            },
            "axis" | "param" | "count" => Carry::Nothing,
            op if AGGREGATES.contains(&op) => {
                // the aggregated clause reads the target's names, and what
                // another set holds to its subjects is the field's here
                let target = c.opts.get("set").and_then(Value::as_str).unwrap_or(set);
                c.args
                    .iter()
                    .fold(Carry::Nothing, |acc, a| {
                        acc.join(self.arg(a, target, depth + 1))
                    })
                    .unheld()
            }
            // a share divides the name its `of` gives by a count the answer
            // also says, so it carries what it divides: a share of an age
            // over a set of 38 is the age over 38 (2026-10-12)
            "share" => c
                .opts
                .get("of")
                .and_then(Value::as_str)
                .map_or(Carry::Nothing, |of| self.path(of, set, 0)),
            _ => c.args.iter().fold(Carry::Nothing, |acc, a| {
                acc.join(self.arg(a, set, depth + 1))
            }),
        }
    }

    fn arg(&self, a: &Arg, set: &str, depth: u8) -> Carry {
        match a {
            Arg::Clause(c) => self.clause(c, set, depth),
            Arg::List(items) => items
                .iter()
                .fold(Carry::Nothing, |acc, i| acc.join(self.arg(i, set, depth))),
            _ => Carry::Nothing,
        }
    }

    /// What a path, read in a set, carries: a field below the rule or a
    /// name made from one; the walk follows `resolve_field`'s. What another
    /// set holds to its subjects is the field's own here.
    fn path(&self, path: &str, set_name: &str, depth: u8) -> Carry {
        let (Some(set), Some(exposed)) = (self.ask.sets.get(set_name), self.v.sets.get(set_name))
        else {
            return Carry::Nothing;
        };
        if depth > 6 {
            // resolve_field refuses a path this deep; closed if it ever does not
            return Carry::Raw;
        }
        let own = || {
            self.carried
                .get(set_name)
                .and_then(|t| t.get(path))
                .cloned()
                .unwrap_or_default()
        };
        if exposed.bindings.iter().any(|b| b == path) {
            return own();
        }
        for b in &exposed.change_bindings {
            if let Some(rest) = path
                .strip_prefix(b.as_str())
                .and_then(|r| r.strip_prefix('.'))
            {
                // a change pair's days, and the days between them
                return match rest {
                    "from_date" | "to_date" | "gap_days" => self.below_quasi(),
                    _ => Carry::Nothing,
                };
            }
        }
        if set.grain == Grain::Group {
            return own();
        }
        if is_measure_path(path) {
            // record 49 R4 decides a pipeline's measures
            return Carry::Nothing;
        }
        let (first, rest) = match path.split_once('.') {
            Some((f, r)) => (f, Some(r)),
            None => (path, None),
        };
        if first == "pick" {
            return Carry::Nothing;
        }
        if let Some(partner) = exposed.partners.get(first) {
            return match rest {
                None => Carry::Nothing,
                // the partner's day, and the days to it
                Some("date" | "offset_days") => self.below_quasi(),
                Some(r) if PARTNER_EXTRAS.contains(&r) => Carry::Nothing,
                Some(r) => self.path(r, partner, depth + 1).unheld(),
            };
        }
        if let Some(of) = &exposed.of
            && of == first
        {
            return rest.map_or(Carry::Nothing, |r| self.path(r, of, depth + 1).unheld());
        }
        if let Some(rest) = rest
            && level_prefix(set.grain, first)
        {
            return self
                .names
                .field(first, rest)
                .map_or(Carry::Nothing, |i| self.below(&i));
        }
        self.names
            .field(set.grain.name(), path)
            .map_or(Carry::Nothing, |i| self.below(&i))
    }

    /// Whether a group's binding is a mean or a count of distinct values of
    /// a field below the rule over the group's own child: the group's
    /// subjects hold it (2026-10-12).
    fn group_held(&self, c: &Clause, child: &str) -> bool {
        held_kind(&c.op)
            && c.opts.get("set").and_then(Value::as_str) == Some(child)
            && c.args.len() == 1
            && self.arg(&c.args[0], child, 1) == Carry::Raw
    }
}

impl<'a> Shapes<'a> {
    /// The trace of a document below detail quasi: per set, in topological
    /// order, what the names it exposes carry. None at detail quasi and
    /// above, where nothing is shaped or held.
    fn traced(
        ask: &'a Ask,
        names: &'a dyn Names,
        scope: &'a Scope,
        v: &'a Validated,
    ) -> Option<Shapes<'a>> {
        if may_project_raw(Class::QuasiIdentifying, scope) || !ask.sets.contains_key(&ask.out.set) {
            return None;
        }
        let mut s = Shapes {
            ask,
            names,
            scope,
            v,
            carried: BTreeMap::new(),
        };
        for name in &v.order {
            let Some(set) = ask.sets.get(name) else {
                continue;
            };
            let mut t: BTreeMap<String, Carry> = BTreeMap::new();
            fn pass(t: &mut BTreeMap<String, Carry>, from: Option<&BTreeMap<String, Carry>>) {
                for (k, c) in from.into_iter().flatten() {
                    let e = t.entry(k.clone()).or_default();
                    *e = std::mem::take(e).join(c.clone().unheld());
                }
            }
            // what a set narrows or combines passes its bindings on, where
            // nothing holds them to a group's subjects any more
            if let Some(Src::Set(from)) = &set.from {
                pass(&mut t, s.carried.get(from));
            }
            if let Some(a) = &set.algebra {
                for operand in &a.sets {
                    pass(&mut t, s.carried.get(operand));
                }
            }
            if let Some(g) = &set.group {
                for c in &g.by {
                    if let Some(p) = c.ref_name() {
                        let carry = s.clause(c, &g.of, 0).unheld();
                        if carry != Carry::Nothing {
                            t.insert(p.to_string(), carry);
                        }
                    }
                }
            }
            s.carried.insert(name.clone(), t);
            // bind reads what was bound before it; a group's mean and count
            // of distinct values are held to its subjects, and what its
            // other bindings make of them with them
            for (b, c) in &set.bind.0 {
                let carry = match &set.group {
                    Some(g) if s.group_held(c, &g.of) => Carry::Held([b.clone()].into()),
                    Some(_) => s.clause(c, name, 0),
                    None => s.clause(c, name, 0).unheld(),
                };
                if carry != Carry::Nothing {
                    s.carried
                        .entry(name.clone())
                        .or_default()
                        .insert(b.clone(), carry);
                }
            }
        }
        Some(s)
    }

    /// What each column of the answer carries, in order.
    fn columns(&self) -> Vec<Carry> {
        self.ask
            .out
            .columns
            .iter()
            .map(|c| self.clause(c, &self.ask.out.set, 0))
            .collect()
    }
}

/// Record 55 K7, small counts at plain (the ruling of 2026-10-12): what
/// reads a quasi identifying field below detail quasi, whatever it makes of
/// it. Unlike [`Carry`], a comparison, a predicate and a count read the
/// field too: a count of the subjects aged 40 to 44 is answered as a
/// number, and still says how many people a quasi identifying field picked.
/// Per set, in topological order: the names it exposes whose value reads
/// one (`names`), and whether such a field chose or grouped its rows
/// (`sets`).
struct Reads<'a, 's> {
    s: &'a Shapes<'s>,
    names: BTreeMap<String, BTreeSet<String>>,
    sets: BTreeSet<String>,
}

impl<'a, 's> Reads<'a, 's> {
    fn below_quasi(&self) -> bool {
        self.s.below_quasi() != Carry::Nothing
    }

    /// Whether a clause, read in a set, reads a field below the rule.
    fn clause(&self, c: &Clause, set: &str, depth: u8) -> bool {
        if usize::from(depth) >= MAX_CLAUSE_DEPTH {
            return true;
        }
        let op = c.op.as_str();
        match op {
            "field" => c.ref_name().is_some_and(|p| self.path(p, set, 0)),
            "derived" => c
                .ref_name()
                .is_some_and(|n| QUASI_DERIVED.contains(&n) && self.below_quasi()),
            "axis" | "param" => false,
            // a share reads what it divides
            "share" => c
                .opts
                .get("of")
                .and_then(Value::as_str)
                .is_some_and(|of| self.path(of, set, 0)),
            op if AGGREGATES.contains(&op) => {
                // an aggregate reads the target's rows: what chose them, and
                // what it reads of them
                let target = c.opts.get("set").and_then(Value::as_str).unwrap_or(set);
                self.sets.contains(target) || c.args.iter().any(|a| self.arg(a, target, depth + 1))
            }
            _ => c.args.iter().any(|a| self.arg(a, set, depth + 1)),
        }
    }

    fn arg(&self, a: &Arg, set: &str, depth: u8) -> bool {
        match a {
            Arg::Clause(c) => self.clause(c, set, depth),
            Arg::List(items) => items.iter().any(|i| self.arg(i, set, depth)),
            _ => false,
        }
    }

    /// Whether a path, read in a set, reads a field below the rule; the walk
    /// follows [`Shapes::path`]'s.
    fn path(&self, path: &str, set_name: &str, depth: u8) -> bool {
        let (Some(set), Some(exposed)) =
            (self.s.ask.sets.get(set_name), self.s.v.sets.get(set_name))
        else {
            return false;
        };
        if depth > 6 {
            return true;
        }
        let own = || self.names.get(set_name).is_some_and(|n| n.contains(path));
        if exposed.bindings.iter().any(|b| b == path) {
            return own();
        }
        for b in &exposed.change_bindings {
            if let Some(rest) = path
                .strip_prefix(b.as_str())
                .and_then(|r| r.strip_prefix('.'))
            {
                return match rest {
                    "from_date" | "to_date" | "gap_days" => self.below_quasi(),
                    _ => self.names.get(set_name).is_some_and(|n| n.contains(b)),
                };
            }
        }
        if set.grain == Grain::Group {
            return own();
        }
        if is_measure_path(path) {
            // record 49 R4 decides a pipeline's measures (`small_cells`)
            return false;
        }
        let (first, rest) = match path.split_once('.') {
            Some((f, r)) => (f, Some(r)),
            None => (path, None),
        };
        if first == "pick" {
            return false;
        }
        if let Some(partner) = exposed.partners.get(first) {
            // a near's partner is found by the days between the two rows, a
            // partner window, so everything read of it reads a day
            if set.near.iter().any(|n| n.as_ == first) {
                return self.below_quasi();
            }
            return match rest {
                None => false,
                Some(r) if PARTNER_EXTRAS.contains(&r) => false,
                Some(r) => self.sets.contains(partner) || self.path(r, partner, depth + 1),
            };
        }
        if let Some(of) = &exposed.of
            && of == first
        {
            return rest.is_some_and(|r| self.path(r, of, depth + 1));
        }
        if let Some(rest) = rest
            && level_prefix(set.grain, first)
        {
            return self
                .s
                .names
                .field(first, rest)
                .is_some_and(|i| self.s.below(&i) != Carry::Nothing);
        }
        self.s
            .names
            .field(set.grain.name(), path)
            .is_some_and(|i| self.s.below(&i) != Carry::Nothing)
    }

    /// The trace, set by set in topological order. A set's rows are chosen
    /// by a quasi identifying field when it narrows, combines, groups or is
    /// under such a set; when a near finds its partners by a window of days
    /// (every near does) and keeps only the rows with one; when it keeps
    /// the rows that have rows of such a set or rows within a window of
    /// days (`has`), or that have a partner of such a set (`attach`); when
    /// a group is keyed by such a field or a value made from one (a band, a
    /// year); and when a `where` reads one. A `pick` keeps the same number
    /// of rows whatever it orders by, and so chooses none.
    fn traced(s: &'a Shapes<'s>) -> Reads<'a, 's> {
        let mut r = Reads {
            s,
            names: BTreeMap::new(),
            sets: BTreeSet::new(),
        };
        for name in &s.v.order {
            let Some(set) = s.ask.sets.get(name) else {
                continue;
            };
            let mut quasi = false;
            let mut names: BTreeSet<String> = BTreeSet::new();
            if let Some(Src::Set(from)) = &set.from {
                quasi |= r.sets.contains(from);
                names.extend(r.names.get(from).cloned().unwrap_or_default());
            }
            if let Some(of) = &set.of {
                quasi |= r.sets.contains(of);
            }
            if let Some(a) = &set.algebra {
                for operand in &a.sets {
                    quasi |= r.sets.contains(operand);
                    names.extend(r.names.get(operand).cloned().unwrap_or_default());
                }
                if let Some(tag) = &a.tag
                    && a.sets.iter().any(|o| r.sets.contains(o))
                {
                    names.insert(tag.clone());
                }
            }
            if let Some(g) = &set.group {
                quasi |= r.sets.contains(&g.of);
                for c in &g.by {
                    if r.clause(c, &g.of, 0) {
                        quasi = true;
                        if let Some(p) = c.ref_name() {
                            names.insert(p.to_string());
                        }
                    }
                }
            }
            if set.near.iter().any(|n| !n.optional) && r.below_quasi() {
                quasi = true;
            }
            for a in &set.attach {
                quasi |= !a.optional && r.sets.contains(&a.set);
            }
            for h in &set.has {
                let reads = r.sets.contains(&h.set) || (h.window.is_some() && r.below_quasi());
                if let Some(as_) = &h.as_
                    && reads
                {
                    names.insert(as_.clone());
                }
                quasi |= reads && (h.min.is_some() || h.max.is_some());
            }
            r.names.insert(name.clone(), names);
            if set.group.is_some() && quasi {
                // a group's counts read what chose or keyed its rows
                let counts = r.names.entry(name.clone()).or_default();
                counts.insert("_rows".into());
                counts.insert("_subjects".into());
            }
            if quasi {
                r.sets.insert(name.clone());
            }
            for (b, c) in &set.bind.0 {
                let reads = match &set.group {
                    // a group's aggregate reads its child's rows; a count of
                    // a group keyed by such a field reads it too
                    Some(_) if quasi && AGGREGATES.contains(&c.op.as_str()) => true,
                    _ => r.clause(c, name, 0),
                };
                if reads {
                    r.names.entry(name.clone()).or_default().insert(b.clone());
                }
            }
            if set.where_.iter().any(|c| r.clause(c, name, 0)) {
                r.sets.insert(name.clone());
            }
        }
        r
    }
}

/// What a value of the answer's group set counts, by the sizes that hold
/// it (record 55 K7, small counts at plain).
struct Counted<'a, 'r, 's> {
    reads: &'a Reads<'r, 's>,
    rule: CountRule,
    /// Per name the group exposes, the sizes holding it.
    by_name: BTreeMap<String, BTreeSet<usize>>,
}

impl Counted<'_, '_, '_> {
    fn size(&mut self, size: CountSize) -> usize {
        match self.rule.sizes.iter().position(|s| *s == size) {
            Some(i) => i,
            None => {
                self.rule.sizes.push(size);
                self.rule.sizes.len() - 1
            }
        }
    }

    /// The sizes holding a value made in the group from its names.
    fn of_clause(&self, c: &Clause) -> BTreeSet<usize> {
        let mut all = Vec::new();
        c.walk(&mut all);
        let mut out = BTreeSet::new();
        for inner in all {
            let named = match inner.op.as_str() {
                "field" => inner.ref_name(),
                "share" => inner.opts.get("of").and_then(Value::as_str),
                _ => None,
            };
            if let Some(sizes) = named.and_then(|n| self.by_name.get(n)) {
                out.extend(sizes.iter().copied());
            }
        }
        out
    }

    /// The rule for the answer's set, when it is a group set: which of its
    /// counts are held, by which sizes, and which answer columns read them.
    fn rule(reads: &Reads<'_, '_>) -> CountRule {
        let ask = reads.s.ask;
        let Some(set) = ask.sets.get(&ask.out.set) else {
            return CountRule::default();
        };
        let Some(g) = &set.group else {
            return CountRule::default();
        };
        if !matches!(ask.out.level, Level::Aggregate | Level::Record) {
            return CountRule::default();
        }
        let mut c = Counted {
            reads,
            rule: CountRule::default(),
            by_name: BTreeMap::new(),
        };
        let keyed = reads.sets.contains(&ask.out.set);
        let group = keyed.then(|| c.size(CountSize::Group));
        for n in ["_rows", "_subjects"] {
            c.by_name.insert(n.into(), group.into_iter().collect());
        }
        for (b, clause) in &set.bind.0 {
            let op = clause.op.as_str();
            let mut sizes = BTreeSet::new();
            if AGGREGATES.contains(&op) {
                let first = clause.args.first();
                let own = first.is_some_and(|a| c.reads.arg(a, &g.of, 1));
                // its value as the shapes see it: a comparison or a count
                // carries nothing of the field, so a sum of one is a count
                let carried = first.map_or(Carry::Nothing, |a| c.reads.s.arg(a, &g.of, 1));
                match op {
                    "count" => {
                        sizes.extend(group);
                        if own {
                            sizes.insert(c.size(CountSize::Own {
                                binding: b.clone(),
                                nonzero: false,
                            }));
                        }
                    }
                    "distinct" => sizes.extend(group),
                    "sum" | "avg" if own && carried == Carry::Nothing => {
                        sizes.insert(c.size(CountSize::Own {
                            binding: b.clone(),
                            nonzero: true,
                        }));
                    }
                    _ => {}
                }
            } else {
                sizes = c.of_clause(clause);
            }
            c.by_name.insert(b.clone(), sizes);
        }
        for (i, col) in ask.out.columns.iter().enumerate() {
            let sizes = c.of_clause(col);
            if !sizes.is_empty() {
                c.rule.columns.insert(i, sizes);
            }
        }
        if c.rule.columns.is_empty() {
            return CountRule::default();
        }
        c.rule
    }
}

/// What record 55 K7 makes of a document's answer below detail quasi.
#[derive(Debug, Default)]
struct Rule {
    shaped: BTreeSet<usize>,
    held: BTreeMap<usize, BTreeSet<String>>,
    held_measures: BTreeSet<String>,
    quasi_sets: BTreeSet<String>,
    counts: CountRule,
    refused: Vec<Issue>,
}

/// Record 55 K7 (spec §7.1): below detail quasi, a column of the answer that
/// reads a quasi identifying field is projected as its shape, as the values
/// sampler shows it, whichever door ran the question (a run, a preview, a
/// job, and MCP through them): the field itself, a binding or a group's key
/// made from it, a value computed from it, a share of it, and its `min`,
/// `max`, `sum` and `list` over a set, which are one person's own value or
/// a shape still. Its use as a filter, an order or a count of rows stays
/// allowed. The ruling of 2026-10-12: a group set's mean (`avg`) and count
/// of distinct values (`distinct`) of such a field over its child, and
/// what its other bindings and the answer's columns make of them alone,
/// are answered where the group holds [`MEASURE_K`] subjects with a value
/// and held back (null) where it holds fewer. A mean made anywhere else is
/// one person's, a row's aggregate over its own subject's rows, and a
/// shape. Empty at detail quasi and above.
fn shapes_of(ask: &Ask, names: &dyn Names, scope: &Scope, v: &Validated) -> Rule {
    let Some(s) = Shapes::traced(ask, names, scope, v) else {
        return Rule::default();
    };
    let mut rule = Rule::default();
    for (i, carry) in s.columns().into_iter().enumerate() {
        match carry {
            Carry::Raw => {
                rule.shaped.insert(i);
            }
            Carry::Held(by) => {
                rule.held.insert(i, by);
            }
            Carry::Nothing => {}
        }
    }
    measures_of_shapes(ask, &mut rule, &s);
    // small counts at plain (the ruling of 2026-10-12)
    let reads = Reads::traced(&s);
    rule.counts = Counted::rule(&reads);
    rule.quasi_sets = reads.sets;
    rule
}

/// A post pass measure that reads a field below the rule. A measure of a
/// shaped column would compute over values the caller may not see, so it is
/// refused (record 55 K7). A group's scalar measure of a field of its child
/// that the answer does not carry is read row by row: its `stddev`, the
/// group's spread, is answered for a group of [`MEASURE_K`] subjects with a
/// value and held back below (the ruling of 2026-10-12); its `median` and
/// `percentile` are one person's own value and refused (the percentiles of
/// an age, 2026-10-12).
fn measures_of_shapes(ask: &Ask, rule: &mut Rule, s: &Shapes<'_>) {
    let column_name = |i: usize, c: &Clause| {
        c.ref_name()
            .map(str::to_string)
            .unwrap_or_else(|| format!("col{i}"))
    };
    let shaped_names: BTreeSet<String> = ask
        .out
        .columns
        .iter()
        .enumerate()
        .filter(|(i, _)| rule.shaped.contains(i))
        .map(|(i, c)| column_name(i, c))
        .collect();
    let carried: BTreeSet<String> = ask
        .out
        .columns
        .iter()
        .enumerate()
        .map(|(i, c)| column_name(i, c))
        .chain(["_key".to_string(), "_subject".to_string()])
        .collect();
    let child = ask
        .sets
        .get(&ask.out.set)
        .and_then(|set| set.group.as_ref())
        .map(|g| g.of.as_str());
    let k = MEASURE_K;
    for (i, m) in ask.out.measures.iter().enumerate() {
        for (kind, v) in &m.0 {
            let Some(of) = v.get("of").and_then(Value::as_str) else {
                continue;
            };
            if shaped_names.contains(of) {
                rule.refused.push(issue(
                    Code::ForbiddenField,
                    format!("out.measures[{i}]"),
                    format!(
                        "{kind} of {of}: {of} reads a quasi identifying field, which this detail sees only as its shape (record 55 K7)"
                    ),
                    if kind == "stddev" {
                        format!(
                            "group the set and measure the stddev of the field the group's rows carry, answered for a group of {k} subjects or more, or ask for detail quasi"
                        )
                    } else {
                        "measure another column, or ask for detail quasi".to_string()
                    },
                ));
            } else if let Some(child) = child
                && crate::measure::is_scalar(kind)
                && !carried.contains(of)
                && s.path(of, child, 0) != Carry::Nothing
            {
                if kind == "stddev" {
                    // the group's spread, held to its subjects
                    rule.held_measures
                        .insert(crate::measure::name_of(kind, of, None));
                } else {
                    rule.refused.push(issue(
                        Code::ForbiddenField,
                        format!("out.measures[{i}]"),
                        format!(
                            "{kind} of {of}: {of} of {child} reads a quasi identifying field, and a {kind} is one person's own value, which this detail never sees (record 55 K7)"
                        ),
                        format!(
                            "measure its mean (avg) or its spread (stddev), answered for a group of {k} subjects or more, or ask for detail quasi"
                        ),
                    ));
                }
            }
        }
    }
}

/// Pin every bare `selection:<name>` to its current version (§8.2), inside
/// the document, so that the stored and hashed core says which question it
/// read. Returns what was pinned.
pub fn pin_selections(
    ask: &mut Ask,
    names: &dyn Names,
) -> Result<Vec<(String, String, u64)>, Issue> {
    let mut pinned = Vec::new();
    for (set_name, set) in ask.sets.iter_mut() {
        if let Some(Src::Selection { name, version }) = &mut set.from
            && version.is_none()
        {
            let current = names.selection(name).ok_or_else(|| {
                issue(
                    Code::UnknownSet,
                    format!("sets.{set_name}.from"),
                    format!("no selection named {name}"),
                    "GET /api/ask/selections",
                )
            })?;
            *version = Some(current);
            pinned.push((set_name.clone(), name.clone(), current));
        }
    }
    Ok(pinned)
}

/// Every level a path may start with, for the catalog's own listing.
pub fn levels() -> &'static [&'static str] {
    LEVELS
}
