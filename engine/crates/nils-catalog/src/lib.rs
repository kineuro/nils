// SPDX-License-Identifier: AGPL-3.0-only

//! The catalog of NILS (`docs/specs/wave4b-the-ask.md`, §9): the engine's
//! only schema knowledge, in its own crate because the ask, the release, the
//! review and the federation need the same policy. It carries the grains
//! with their keys and days, the tree's edges with their standing
//! predicates, the fields per grain with their class and visibility, the
//! axes, the kinds with their precision, the diseases and courses, the
//! identifier namespaces, the cohorts, the schemes, the roles, the
//! comparability levels, the derived fields, the window presets, the
//! function table, the caps, the epoch and the ask-schema digest.
//!
//! It is built from a registry and a pack, curated from `catalog_curation`
//! (keyed by path, so a re-sync never overwrites a person's words), and
//! served per principal with the policy of §4.4 rule 15 applied inside it:
//! an identifying field has no record, a sensitive field or kind is absent
//! for a principal without the class, and nothing a caller says can widen
//! that.

use std::collections::{BTreeMap, BTreeSet};

use nils_ask::ast::Grain;
use nils_ask::hash::Locale;
use nils_ask::validate::{
    AxisKin, AxisNames, AxisValueNames, Class, ColumnRef, DATASET_TABLE, Dataset, DerivedInfo,
    FieldInfo, KindInfo, LevelSpec, Names, Scope, WiderAxis,
};
use nils_dicom::catalogue::{self, Level as CatalogueLevel, Sensitivity};
use nils_pack::pack::{Pack, Visibility};
use nils_registry::clinical;
use nils_registry::place::{self, DatasetSources};
use nils_registry::schema::{Type, table};
use nils_registry::session::Scheme;
use nils_registry::time::now_iso;
use nils_registry::{Insert, Param, Registry, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub type Error = nils_registry::store::Error;

/// The byte budget of one page of a grain's field listing (§9), a
/// published constant set from a rendering of the real response.
pub const PAGE_BYTES: usize = 8192;

/// The caps of the bounded path (§11.5): the mechanism is ratified, the
/// numbers are provisional until the timing run of slice 9.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Caps {
    pub sync_timeout_ms: u64,
    pub sync_max_rows: u64,
    pub sync_max_bytes: u64,
    pub page_rows: u64,
    pub page_rows_max: u64,
    pub page_rows_mcp: u64,
    pub preview_rows: u64,
    pub options_values: u64,
    pub values_inline_rows: u64,
    pub diagnose_variants: u64,
    pub catalog_page_bytes: u64,
    pub count_on_options: bool,
    pub preview_on_options: bool,
    pub move_kinds: u64,
    /// The time a draft's diagnosis has for all its counts together
    /// (2026-11-13): a draft answers whether the document is valid and
    /// stores it within about this long, and where the counts take longer
    /// it says so and names the job path. Well under `sync_timeout_ms`,
    /// since a funnel is a statement for each set, and for each stage one
    /// pass does not count, and a draft is written, read and written again.
    pub draft_timeout_ms: u64,
}

impl Default for Caps {
    fn default() -> Caps {
        Caps {
            sync_timeout_ms: 20_000,
            sync_max_rows: 5_000,
            sync_max_bytes: 4 * 1024 * 1024,
            page_rows: 200,
            page_rows_max: 1_000,
            page_rows_mcp: 50,
            preview_rows: 10,
            options_values: 50,
            values_inline_rows: 500,
            diagnose_variants: 24,
            catalog_page_bytes: PAGE_BYTES as u64,
            count_on_options: false,
            preview_on_options: false,
            move_kinds: 30,
            draft_timeout_ms: 5_000,
        }
    }
}

/// The fields every catalog has, by (level, path): the catalogue's own
/// columns of each level and the fixed fields a grain carries. A registry
/// adds its measures to them, and a pack and a curation only change how a
/// field is shown.
pub fn level_fields() -> BTreeMap<(String, String), Field> {
    let mut fields: BTreeMap<(String, String), Field> = BTreeMap::new();
    // the catalogue's own columns, per level, with the pack's visibility
    for level in CatalogueLevel::ALL {
        let name = match level {
            CatalogueLevel::SeriesMr | CatalogueLevel::SeriesCt | CatalogueLevel::SeriesPet => {
                "series"
            }
            other => other.name(),
        };
        let table = match level {
            CatalogueLevel::SeriesMr => "series_mr",
            CatalogueLevel::SeriesCt => "series_ct",
            CatalogueLevel::SeriesPet => "series_pet",
            other => other.name(),
        };
        for (_, f) in catalogue::fields_of(level) {
            let class = class_of(f.class);
            if class == Class::Identifying {
                continue;
            }
            let key = (name.to_string(), f.column.to_string());
            fields.entry(key).or_insert(Field {
                values: Vec::new(),
                level: name.into(),
                path: f.column.into(),
                type_: type_name(Type::of(f.converter)).into(),
                class,
                dated: matches!(Type::of(f.converter), Type::Date),
                federated: class == Class::Technical,
                description: f.note.to_string(),
                caveats: None,
                ai_context: None,
                curated: false,
                provenance: "catalogue",
                table: table.into(),
                column: f.column.into(),
            });
        }
    }
    for f in fixed_fields() {
        fields.insert((f.level.clone(), f.path.clone()), f);
    }
    fields
}

/// The window presets, by convention (§5.1).
pub use nils_ask::moves::PRESETS;

pub mod families;
pub mod people;

/// One field of one level, as the catalog serves it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Field {
    pub level: String,
    pub path: String,
    #[serde(rename = "type")]
    pub type_: String,
    pub class: Class,
    pub dated: bool,
    /// Whether the value may leave the node in a federated answer.
    pub federated: bool,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caveats: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_context: Option<String>,
    /// Whether a person curated this record.
    pub curated: bool,
    /// Where the record came from: `catalogue`, `registry`, `fingerprint`,
    /// `session`, `clinical`.
    pub provenance: &'static str,
    /// The table and column the field reads (§11).
    pub table: String,
    pub column: String,
    /// Every value the field can hold, where they are a fixed few the
    /// engine itself gives (the acquisition family); empty for every
    /// other field, whose values the values door samples.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxisRecord {
    pub name: String,
    pub multi: bool,
    /// Wave 7a: which name of a value a row stores, `id` or `label` (the
    /// pack's `stores`): the form a group's key and the value sampler
    /// answer. A document may name a value by either, or by an alias.
    #[serde(default = "stores_id")]
    pub stores: String,
    /// The axis this one is the coarse form of, where the pack declares one
    /// (`coarse_of`): each of its values then lists the values of that axis
    /// it covers (`covers`). Absent on every other axis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coarse_of: Option<String>,
    /// The value the pack's rules give the axis where nothing else says,
    /// by identity, where it is a value of the axis. Not served: what a
    /// reader needs of it is in `ask_default_clause`.
    #[serde(skip)]
    pub default: Option<String>,
    /// The values of the axis a question counts unless it says otherwise,
    /// by identity (the pack's `ask_default`): a question authored as text
    /// whose stack set names no value of the axis is read as keeping
    /// these, and told so. Absent on every other axis.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ask_default: Vec<String>,
    /// The clause that keeps them, as a reading adds it and a document
    /// writes it: `["in", {unset: true}, ["axis", {}, "disposition"],
    /// [...]]`, with `unset: true` where a stack that holds no value of
    /// the axis yet is counted too (the value a sort gives by default is
    /// among those counted). Served so that nobody works it out again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ask_default_clause: Option<Value>,
    pub values: Vec<AxisValueRecord>,
}

fn stores_id() -> String {
    "id".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AxisValueRecord {
    pub id: String,
    pub label: String,
    /// The identities the value had before a rename, which still name it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    /// What a row stores where the axis stores labels and the label changed
    /// after rows were written (record 55, ruling 23).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stored: Option<String>,
    /// What the value means, in a line, where the pack says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Other words a person knows the value by, as the pack lists them.
    /// They explain the value and are no names of it: a document names a
    /// value by its `id`, its `label` or an alias.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terms: Vec<String>,
    /// On an axis that is the coarse form of another (`coarse_of`): the
    /// values of that axis this value covers, by identity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covers: Vec<String>,
    /// On an axis another is the coarse form of: the value of each coarser
    /// axis that covers this one, the wider choice where any of the values
    /// it covers will do.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub within: Vec<WiderValue>,
    /// On a value the pack reads as its wider value where a question
    /// writes it alone (`read_for` on the coarse axis's value): that wider
    /// value. A question authored as text that keeps this value by itself
    /// is rewritten to it and told so; `exact: true` on the clause keeps
    /// the value as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_as: Option<WiderValue>,
    /// On a value of a coarse axis: the values it covers that a question
    /// is read as this one for, as the pack lists them (`read_for`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_for: Vec<String>,
}

/// A value of a coarser axis that covers a value of a finer one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WiderValue {
    pub axis: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KindRecord {
    pub id: i64,
    pub name: String,
    pub category: String,
    pub value_type: Option<String>,
    pub unit: Option<String>,
    pub precision: String,
    pub sensitive: bool,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiseaseRecord {
    pub id: i64,
    pub name: String,
    pub courses: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CohortRecord {
    pub id: i64,
    pub name: String,
    pub owner: String,
    pub members: i64,
    /// When the cohort was made, `YYYY-MM-DDTHH:MM:SSZ` on either backend:
    /// the cohort's own date, not a subject's, so the chat can say which
    /// cohort was made when (2026-10-12).
    pub created_at: String,
    /// 2026-12-06: how the current members joined, one row per dataset
    /// whose bring-in made their memberships or `by_hand`, largest first;
    /// the rows sum to `members`. Absent where it could not be counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined: Option<Vec<people::Joined>>,
    /// What the registry holds of the current members, each in one of the
    /// three tiers (`data_tier`); they sum to `members`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiers: Option<people::Tiers>,
    /// For each other cohort in use that shares members with this one, how
    /// many of this one's current members are its current members too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared: Option<Vec<people::Shared>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchemeRecord {
    pub name: String,
    pub digest: String,
    pub window_days: i64,
    pub anchor: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LevelRecord {
    pub name: String,
    pub description: String,
    pub exact: Vec<String>,
    pub rounded: BTreeMap<String, f64>,
    pub ignored: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DerivedRecord {
    pub name: String,
    pub grain: Grain,
    pub params: Vec<(String, String)>,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GrainRecord {
    pub grain: Grain,
    pub key: String,
    pub day: Option<String>,
    pub carries: Vec<String>,
    pub reaches_release: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EdgeRecord {
    pub from: Grain,
    pub to: Grain,
    pub cardinality: String,
    pub standing: Vec<String>,
}

/// What a person wrote about a path.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Curation {
    pub description: Option<String>,
    pub caveats: Option<String>,
    pub ai_context: Option<String>,
    pub visibility: Option<String>,
    pub class: Option<String>,
}

/// The catalog, built once per epoch and pack version.
#[derive(Debug, Clone)]
pub struct Catalog {
    pub epoch: i64,
    pub pack: String,
    pub pack_version: String,
    pub grains: Vec<GrainRecord>,
    pub edges: Vec<EdgeRecord>,
    /// Every field, by (level, path).
    pub fields: BTreeMap<(String, String), Field>,
    pub axes: Vec<AxisRecord>,
    /// How each acquisition family is filed, as the pack's `families`
    /// files say it, in the order of the files' names.
    pub families: Vec<nils_pack::families::Family>,
    pub kinds: Vec<KindRecord>,
    pub diseases: Vec<DiseaseRecord>,
    pub namespaces: Vec<String>,
    /// 2026-12-06: the ID types an answer may name, by name: the built-in
    /// types and the registry's own whose values the registry keeps
    /// (`nils_registry::linkage::keeps`), the values of the subject field
    /// `id_types`.
    pub id_types: Vec<String>,
    pub cohorts: Vec<CohortRecord>,
    /// 2026-12-06: the registry's people, every subject once, by tier;
    /// none where they could not be counted.
    pub subjects: Option<people::Subjects>,
    /// The distinct subjects whose files each dataset holds, in the order
    /// of `datasets`; none where they could not be counted.
    pub dataset_subjects: Option<Vec<people::DatasetSubjects>>,
    pub schemes: Vec<SchemeRecord>,
    pub roles: Vec<String>,
    pub pick_models: Vec<String>,
    pub levels: Vec<LevelRecord>,
    pub derived: Vec<DerivedRecord>,
    pub selections: BTreeMap<String, u64>,
    pub handles: BTreeMap<String, Grain>,
    /// The uploads the registry holds, and the stamp they were read at
    /// ([`Catalog::refresh_uploads`]): an upload is made without the epoch
    /// moving.
    pub uploads: BTreeSet<String>,
    pub uploads_stamp: (i64, i64),
    /// Wave 7a: the datasets a stack can be of, each with the `source` rows
    /// that are its own, which the `dataset` fields read, and the stamp
    /// they were read at ([`place::dataset_stamp`]).
    pub datasets: Vec<DatasetSources>,
    pub datasets_stamp: String,
    /// The registry's reading of dates (Wave 5 section 12.6).
    pub locale: Locale,
    pub caps: Caps,
    pub schema_digest: String,
    /// The pack the catalog was built from, for the one thing a question
    /// needs of it that is not a name: the stacks' acquisition families
    /// are read by its values ([`Names::freshen_families`]).
    pack_in_force: Option<PackInForce>,
}

/// The pack a catalog was built from, shared and shown by its name.
#[derive(Clone)]
struct PackInForce(std::sync::Arc<Pack>);

impl std::fmt::Debug for PackInForce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0.id())
    }
}

fn class_of(s: Sensitivity) -> Class {
    match s {
        Sensitivity::Identifying => Class::Identifying,
        Sensitivity::QuasiIdentifying => Class::QuasiIdentifying,
        Sensitivity::Clinical => Class::Clinical,
        Sensitivity::Technical => Class::Technical,
    }
}

fn type_name(t: Type) -> &'static str {
    match t {
        Type::Id | Type::Int => "integer",
        Type::Text => "text",
        Type::Double => "number",
        Type::Bool => "boolean",
        Type::Date => "date",
        Type::Time => "time",
        Type::Timestamp => "timestamp",
        Type::Json => "json",
        Type::Bytes => "bytes",
    }
}

/// The values of the stack field `acquisition_family`: the families the
/// classifier's one reading gives, each once, in the order of its routes,
/// and last the value a stack of none reads (`none`).
fn family_values() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, family) in nils_classify::family::ROUTE_FAMILIES {
        if !out.iter().any(|f| f == family) {
            out.push(family.to_string());
        }
    }
    out.push(nils_classify::family::NO_FAMILY.to_string());
    out
}

/// The fixed fields a grain carries beyond the catalogue's columns: what
/// the registry, the fingerprint, the session cache and the clinical layer
/// add (§4.2).
fn fixed_fields() -> Vec<Field> {
    use Class::*;
    let f = |level: &str,
             path: &str,
             ty: &str,
             class: Class,
             dated: bool,
             federated: bool,
             provenance: &'static str,
             description: &str| {
        let (table, column): (&str, &str) = match (level, path) {
            // Wave 7a: the name of a source place, through the sources
            // holding a file of a stack
            (_, "dataset") => (DATASET_TABLE, "name"),
            // 2026-12-06: how a person is held, worked out by the ask
            // itself, so no column is read by name
            ("subject", "data_tier" | "id_types" | "joined_through" | "joined_reason") => {
                ("", path)
            }
            ("cohort", _) => ("cohort", path),
            ("subject", _) => ("subject", path),
            // what a scheme says of a session sits beside the cache, one
            // row a scheme, and is read by the scheme's digest
            ("session", "label" | "months" | "nominal" | "flagged" | "reason") => {
                ("session_label", path)
            }
            // whether a study of the session holds one: no column of its
            // own, worked out from its studies where it is read
            ("session", "has_primary") => ("session_cache_study", path),
            ("session", _) => ("session_cache", path),
            ("study", _) => ("study", path),
            ("series", _) => ("series", path),
            ("stack", "id" | "stack_index" | "orientation" | "n_instances") => ("stack", path),
            ("stack", "day") => ("study", "day"),
            // the stack's acquisition family, kept one row a stack that
            // has one (`nils_classify::family::refresh`)
            ("stack", "acquisition_family") => ("stack_family", "family"),
            ("stack", _) => ("stack_fingerprint", path),
            ("instance", _) => ("instance", path),
            ("event", "kind") => ("observation_type", "name"),
            ("event", "date") => ("event", "event_date"),
            ("event", "precision") => ("event", "event_date_precision"),
            ("event", _) => ("event", path),
            _ => ("", path),
        };
        Field {
            values: match (level, path) {
                ("stack", "acquisition_family") => family_values(),
                ("subject", "data_tier") => nils_ask::compile::TIERS
                    .iter()
                    .map(|t| t.to_string())
                    .collect(),
                _ => Vec::new(),
            },
            level: level.into(),
            path: path.into(),
            type_: ty.into(),
            class,
            dated,
            federated,
            description: description.into(),
            caveats: None,
            ai_context: None,
            curated: false,
            provenance,
            table: table.into(),
            column: column.into(),
        }
    };
    vec![
        f(
            "cohort",
            "id",
            "integer",
            Technical,
            false,
            true,
            "registry",
            "the cohort's key; its name is a label",
        ),
        f(
            "cohort",
            "name",
            "text",
            Technical,
            false,
            true,
            "registry",
            "the cohort's name",
        ),
        f(
            "cohort",
            "owner",
            "text",
            Technical,
            false,
            false,
            "registry",
            "who owns the cohort",
        ),
        f(
            "cohort",
            "description",
            "text",
            Technical,
            false,
            false,
            "registry",
            "what the cohort is",
        ),
        // a cohort's dates are the cohort's own, never a subject's, so they
        // are technical at every detail (2026-10-12)
        f(
            "cohort",
            "created_at",
            "timestamp",
            Technical,
            true,
            false,
            "registry",
            "when the cohort was made, YYYY-MM-DDTHH:MM:SSZ: the cohort's own date, not a subject's",
        ),
        f(
            "cohort",
            "retired_at",
            "timestamp",
            Technical,
            true,
            false,
            "registry",
            "when the cohort was retired, null while it is in use; a retired cohort keeps its members and is read at this grain, never in the catalog's list of cohorts",
        ),
        f(
            "subject",
            "id",
            "integer",
            Technical,
            false,
            true,
            "registry",
            "the subject's key; the code is a label",
        ),
        f(
            "subject",
            "code",
            "text",
            QuasiIdentifying,
            false,
            false,
            "registry",
            "the pseudonym the registry knows the subject by",
        ),
        f(
            "subject",
            "dataset",
            "text",
            Technical,
            false,
            false,
            "registry",
            "the datasets holding some of the subject's stacks, by name: a dataset is a folder of stacks and a subject is counted in it when some of its stacks are there (only a cohort has members); null for a subject with no stack in any; = and in ask whether one is among them",
        ),
        f(
            "subject",
            "data_tier",
            "text",
            Technical,
            false,
            false,
            "registry",
            "what the registry holds of the person, one of three: ids_only (the subject and its IDs, nothing else), other_data (no usable image, but a stack of another kind such as a reformat or a scout, or a clinical record) or usable_images (a stack a question counts by default); count people at the subject grain by it",
        ),
        f(
            "subject",
            "id_types",
            "text",
            Technical,
            false,
            false,
            "registry",
            "the ID types the subject holds an ID of, by name, never a value, only types an answer may name; null for none; = and in ask whether one is among them, and a group by it counts a subject under each of its types",
        ),
        f(
            "subject",
            "joined_through",
            "text",
            Technical,
            false,
            false,
            "registry",
            "how the member joined the cohort: the dataset whose bring-in made the membership, or by_hand; read on a subject set drawn of a cohort set, once a membership",
        ),
        f(
            "subject",
            "joined_reason",
            "text",
            Technical,
            false,
            false,
            "registry",
            "the reason given where a member was added by hand; null for a bring-in; read on a subject set drawn of a cohort set",
        ),
        f(
            "subject",
            "deceased_at",
            "date",
            QuasiIdentifying,
            true,
            false,
            "clinical",
            "the date of death, when recorded",
        ),
        f(
            "session",
            "id",
            "integer",
            Technical,
            false,
            true,
            "session",
            "the session's surrogate key",
        ),
        f(
            "session",
            "first",
            "date",
            QuasiIdentifying,
            true,
            false,
            "session",
            "the day the session opened, its first study's day",
        ),
        f(
            "session",
            "last",
            "date",
            QuasiIdentifying,
            true,
            false,
            "session",
            "the day of the session's last study",
        ),
        f(
            "session",
            "n_studies",
            "integer",
            Technical,
            false,
            true,
            "session",
            "how many studies the session holds",
        ),
        // quasi identifying, as the day it may be: a scheme that names a
        // session by its day (the default) writes the day as the label
        f(
            "session",
            "label",
            "text",
            QuasiIdentifying,
            false,
            false,
            "session",
            "the label the document's scheme gives the session; under a scheme that names by the day, the day",
        ),
        f(
            "session",
            "months",
            "integer",
            Technical,
            false,
            true,
            "session",
            "the months from the scheme's anchor, when the scheme names by months",
        ),
        f(
            "session",
            "nominal",
            "integer",
            Technical,
            false,
            true,
            "session",
            "the cadence point the session was placed on",
        ),
        f(
            "session",
            "flagged",
            "boolean",
            Technical,
            false,
            true,
            "session",
            "whether the scheme flagged the session as worth a look",
        ),
        f(
            "session",
            "reason",
            "text",
            Technical,
            false,
            true,
            "session",
            "why it was flagged",
        ),
        f(
            "session",
            "has_primary",
            "boolean",
            Technical,
            false,
            true,
            "session",
            "whether any study of the session holds an original primary",
        ),
        f(
            "session",
            "dataset",
            "text",
            Technical,
            false,
            false,
            "registry",
            "the datasets holding some of the session's stacks, by name; null where none does; = and in ask whether one is among them",
        ),
        f(
            "study",
            "id",
            "integer",
            Technical,
            false,
            true,
            "registry",
            "the study's key",
        ),
        f(
            "study",
            "date_filled",
            "date",
            QuasiIdentifying,
            true,
            false,
            "registry",
            "the study's day as the vote settled it",
        ),
        f(
            "series",
            "id",
            "integer",
            Technical,
            false,
            true,
            "registry",
            "the series' key",
        ),
        f(
            "series",
            "n_instances",
            "integer",
            Technical,
            false,
            true,
            "registry",
            "how many instances the series holds",
        ),
        f(
            "series",
            "n_stacks",
            "integer",
            Technical,
            false,
            true,
            "registry",
            "how many stacks the series split into",
        ),
        f(
            "stack",
            "id",
            "integer",
            Technical,
            false,
            true,
            "registry",
            "the stack's key",
        ),
        f(
            "stack",
            "stack_index",
            "integer",
            Technical,
            false,
            true,
            "registry",
            "the stack's index in its series",
        ),
        f(
            "stack",
            "orientation",
            "text",
            Technical,
            false,
            true,
            "registry",
            "the orientation class: Axial, Sagittal, Coronal",
        ),
        f(
            "stack",
            "n_instances",
            "integer",
            Technical,
            false,
            true,
            "registry",
            "how many instances the stack holds",
        ),
        f(
            "stack",
            "acquisition_family",
            "text",
            Technical,
            false,
            true,
            "registry",
            "the acquisition the stack is an image of, as the scans doors and the viewer group \
             it: swi (every image of an SWI acquisition: its magnitude, phase, processed image, \
             projections and reformats), symri (a SyMRI acquisition and what it computes), mix \
             (an EPIMix or NeuroMix acquisition and its contrasts), stage (a STAGE acquisition \
             and its maps), and none where the stack is an image of none of these. none is \
             known, not missing: it is read for every stack, so an image that is not part of an \
             SWI acquisition is acquisition_family <> swi, which keeps none. The family says \
             which acquisition an image belongs to; the provenance axis says what made the \
             image: an SWI's magnitude and phase are provenance RawRecon and family swi, its \
             processed image SWIRecon, its minimum intensity projection ProjectionDerived, all \
             family swi. Read from the rules that recognised the acquisition, the decisions in \
             force over them and the provenance, so it holds also where the image's own base, \
             construct or provenance do not say it: the magnitude of an SWI is a T2*-weighted \
             image like those of other gradient echoes, and this field is what tells it is the \
             SWI's",
        ),
        f(
            "stack",
            "dataset",
            "text",
            Technical,
            false,
            false,
            "registry",
            "the datasets whose folder holds a file of the stack, by name: a stack with copies in two datasets is one stack in both; = and in ask whether one is among them",
        ),
        f(
            "stack",
            "day",
            "date",
            QuasiIdentifying,
            true,
            false,
            "registry",
            "the stack's day: its study's date as filled, else as read",
        ),
        f(
            "stack",
            "magnetic_field_strength",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the field strength as read, in the units the file carried",
        ),
        f(
            "stack",
            "field_strength_tesla",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the field strength worked out in tesla",
        ),
        f(
            "stack",
            "repetition_time",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "TR in milliseconds",
        ),
        f(
            "stack",
            "echo_time",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "TE in milliseconds",
        ),
        f(
            "stack",
            "inversion_time",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "TI in milliseconds",
        ),
        f(
            "stack",
            "flip_angle",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the flip angle in degrees",
        ),
        f(
            "stack",
            "echo_train_length",
            "integer",
            Technical,
            false,
            true,
            "fingerprint",
            "the echo train length",
        ),
        f(
            "stack",
            "slice_thickness",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the slice thickness in millimetres",
        ),
        f(
            "stack",
            "spacing_between_slices",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the spacing between slices in millimetres",
        ),
        f(
            "stack",
            "pixel_spacing_row",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the row spacing in millimetres",
        ),
        f(
            "stack",
            "pixel_spacing_col",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the column spacing in millimetres",
        ),
        f(
            "stack",
            "rows",
            "integer",
            Technical,
            false,
            true,
            "fingerprint",
            "the image rows",
        ),
        f(
            "stack",
            "columns",
            "integer",
            Technical,
            false,
            true,
            "fingerprint",
            "the image columns",
        ),
        f(
            "stack",
            "fov_x",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the field of view along the columns, in millimetres",
        ),
        f(
            "stack",
            "fov_y",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the field of view along the rows, in millimetres",
        ),
        f(
            "stack",
            "number_of_averages",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the number of averages",
        ),
        f(
            "stack",
            "n_slices",
            "integer",
            Technical,
            false,
            true,
            "fingerprint",
            "how many distinct slice positions the stack covers, which is not how many images it holds",
        ),
        f(
            "stack",
            "slice_span_mm",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the distance from the first slice to the last, in millimetres",
        ),
        f(
            "stack",
            "coverage_source",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "which evidence gave the coverage: slice_location, or none where no image carried a position",
        ),
        f(
            "stack",
            "acquisition_matrix",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "the acquisition matrix as read",
        ),
        f(
            "stack",
            "receive_coil_name",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "the coil that received the signal, as the file names it; absent on about half the stacks of a legacy archive",
        ),
        f(
            "stack",
            "pulse_sequence_name",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "PulseSequenceName (0018,9005) as read; Siemens XA writes it where it leaves the sequence name empty",
        ),
        f(
            "stack",
            "sop_class_uid",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "the SOP class the file was written as: an image, an enhanced image or an MR spectroscopy object (record 53)",
        ),
        f(
            "stack",
            "echo_pulse_sequence",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "EchoPulseSequence (0018,9008) as an enhanced object writes it: SPIN, GRADIENT or BOTH (record 53)",
        ),
        f(
            "stack",
            "multiple_spin_echo",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "MultipleSpinEcho (0018,9011) as an enhanced object writes it: YES or NO (record 53)",
        ),
        f(
            "stack",
            "echo_planar_pulse_sequence",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "EchoPlanarPulseSequence (0018,9018) as an enhanced object writes it: YES or NO (record 53)",
        ),
        f(
            "stack",
            "steady_state_pulse_sequence",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "SteadyStatePulseSequence (0018,9017) as an enhanced object writes it (record 53)",
        ),
        f(
            "stack",
            "phase_contrast",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "PhaseContrast (0018,9014): YES on a phase-contrast acquisition (record 53)",
        ),
        f(
            "stack",
            "time_of_flight_contrast",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "TimeOfFlightContrast (0018,9015): YES on a time-of-flight acquisition (record 53)",
        ),
        f(
            "stack",
            "arterial_spin_labeling_contrast",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "ArterialSpinLabelingContrast (0018,9250): the labelling, where an ASL acquisition says (record 53)",
        ),
        f(
            "stack",
            "geometry_of_k_space_traversal",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "GeometryOfKSpaceTraversal (0018,9032): RECTILINEAR, RADIAL or SPIRAL (record 53)",
        ),
        f(
            "stack",
            "segmented_k_space_traversal",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "SegmentedKSpaceTraversal (0018,9033): SINGLE, PARTIAL or FULL (record 53)",
        ),
        f(
            "stack",
            "spoiling",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "Spoiling (0018,9016) from the MR Modifier group: RF, GRADIENT, RF_AND_GRADIENT or NONE (record 53)",
        ),
        f(
            "stack",
            "inversion_recovery",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "InversionRecovery (0018,9009) from the MR Modifier group: YES or NO (record 53)",
        ),
        f(
            "stack",
            "private_frame_image_type",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "the ImageType Philips writes per frame of an enhanced MR object in (2005,140F); its third and fourth values name a Dixon part W, F, IP or OP. Empty on a classic image and on any other vendor's object",
        ),
        f(
            "stack",
            "angio_flag",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "AngioFlag (0018,0025): Y on an angiographic acquisition, N otherwise (2026-10-03)",
        ),
        f(
            "stack",
            "acquisition_contrast",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "AcquisitionContrast (0008,9209) as an enhanced object writes it: T1, T2, PROTON_DENSITY, FLUID_ATTENUATED, DIFFUSION and so on (2026-10-03)",
        ),
        f(
            "stack",
            "temporal_resolution",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "how fast a dynamic series samples, in milliseconds: TemporalResolution (0020,0110) where the series writes one above nought, else the median interval between acquisitions of one slice position (2026-10-03)",
        ),
        f(
            "stack",
            "temporal_resolution_source",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "where the temporal resolution came from: header or acquisition_times (2026-10-03)",
        ),
        f(
            "stack",
            "diffusion_directionality",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "every DiffusionDirectionality (0018,9075) the stack's images write, comma-separated: ISOTROPIC for an enhanced trace image (2026-10-03)",
        ),
        f(
            "stack",
            "photometric_interpretation",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "PhotometricInterpretation (0028,0004): MONOCHROME2 for a grey image, RGB for a colour one such as a display composite (2026-10-03)",
        ),
        f(
            "stack",
            "samples_per_pixel",
            "integer",
            Technical,
            false,
            true,
            "fingerprint",
            "SamplesPerPixel (0028,0002): 1 for a grey image, 3 for a colour one (2026-10-03)",
        ),
        f(
            "stack",
            "mr_acquisition_type",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "2D or 3D as read",
        ),
        f(
            "stack",
            "acquisition_type_filled",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "2D or 3D as worked out",
        ),
        f(
            "stack",
            "image_role",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "original, derived, or another role of the image type",
        ),
        f(
            "stack",
            "dwi_b_value",
            "number",
            Technical,
            false,
            true,
            "fingerprint",
            "the diffusion shell",
        ),
        f(
            "stack",
            "dwi_directions",
            "integer",
            Technical,
            false,
            true,
            "fingerprint",
            "the diffusion gradient count",
        ),
        f(
            "stack",
            "manufacturer",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "the scanner's maker",
        ),
        f(
            "stack",
            "manufacturer_model_name",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "the scanner's model",
        ),
        f(
            "stack",
            "station_name",
            "text",
            QuasiIdentifying,
            false,
            false,
            "fingerprint",
            "the scanner's station name",
        ),
        f(
            "stack",
            "text_series_description",
            "text",
            // a sequence name is never hidden (ruling of 2026-10-01)
            Technical,
            false,
            false,
            "fingerprint",
            "the series description, folded",
        ),
        f(
            "stack",
            "text_protocol_name",
            "text",
            // a sequence name is never hidden (ruling of 2026-10-01)
            Technical,
            false,
            false,
            "fingerprint",
            "the protocol name, folded",
        ),
        f(
            "stack",
            "text_sequence_name",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "the sequence name, folded",
        ),
        f(
            "stack",
            "text_body_part",
            "text",
            Technical,
            false,
            true,
            "fingerprint",
            "the body part examined, folded",
        ),
        f(
            "stack",
            "text_all",
            "text",
            QuasiIdentifying,
            false,
            false,
            "fingerprint",
            "every text field the pack reads, joined",
        ),
        f(
            "instance",
            "id",
            "integer",
            Technical,
            false,
            true,
            "registry",
            "the instance's key",
        ),
        f(
            "event",
            "id",
            "integer",
            Technical,
            false,
            true,
            "clinical",
            "the event's key",
        ),
        f(
            "event",
            "kind",
            "text",
            Clinical,
            false,
            true,
            "clinical",
            "the observation kind, by its name in the vocabulary",
        ),
        f(
            "event",
            "date",
            "date",
            QuasiIdentifying,
            true,
            false,
            "clinical",
            "the event's day, at its precision",
        ),
        f(
            "event",
            "precision",
            "text",
            Technical,
            false,
            true,
            "clinical",
            "day, month or year: how finely the date is known",
        ),
        f(
            "event",
            "value",
            "text",
            Clinical,
            false,
            true,
            "clinical",
            "the value as text",
        ),
        f(
            "event",
            "number",
            "number",
            Clinical,
            false,
            true,
            "clinical",
            "the value as a number, for a numeric kind",
        ),
        f(
            "event",
            "unit",
            "text",
            Clinical,
            false,
            true,
            "clinical",
            "the value's unit",
        ),
        f(
            "event",
            "source",
            "text",
            Technical,
            false,
            true,
            "clinical",
            "where the row came from",
        ),
        f(
            "event",
            "quality",
            "text",
            Technical,
            false,
            true,
            "clinical",
            "the row's quality note",
        ),
    ]
}

/// The table the ask reads a run's measures from (record 49 A3), which the
/// compiler reads through [`ColumnRef`]: its column is
/// `<number|text|run>:<pipeline>:<name>`.
pub const MEASURE_TABLE: &str = "measure";

/// The fields a pipeline's measures make (record 49 A3): for every measure a
/// run loaded, `measure.<pipeline>.<name>` on the grain of its unit (a
/// subject, a session or a stack), a unit's value being its newest run of the current version's;
/// and `measure.<pipeline>.run`, the run that value came from, so every
/// number traces to its run. A measure is read per scan only at detail
/// quasi (R4): it is quasi identifying, and below that detail the ask
/// answers its totals over a group, never its rows.
fn measure_fields(store: &mut Store) -> Result<Vec<Field>, Error> {
    let families = nils_registry::measure::families(store)?;
    if families.is_empty() {
        return Ok(Vec::new());
    }
    // what the newest version of each pipeline says of its columns
    let mut said: BTreeMap<(String, String), (String, Option<String>)> = BTreeMap::new();
    for p in nils_registry::pipeline::list(store)? {
        for o in p.descriptor["x-nils"]["outputs"]
            .as_array()
            .into_iter()
            .flatten()
        {
            for c in o["columns"].as_array().into_iter().flatten() {
                if let Some(name) = c["name"].as_str() {
                    said.insert(
                        (p.name.clone(), name.to_string()),
                        (
                            o["id"].as_str().unwrap_or_default().to_string(),
                            c["description"].as_str().map(str::to_string),
                        ),
                    );
                }
            }
        }
    }
    let mut out = Vec::new();
    let mut runs: BTreeSet<(String, String)> = BTreeSet::new();
    for f in families {
        let text = f.ty == "text";
        let (output, words) = said
            .get(&(f.pipeline.clone(), f.name.clone()))
            .cloned()
            .unwrap_or_default();
        let unit = f
            .unit
            .as_deref()
            .map(|u| format!(", in {u}"))
            .unwrap_or_default();
        let from = if output.is_empty() {
            format!("pipeline {}", f.pipeline)
        } else {
            format!("pipeline {}'s table {output}", f.pipeline)
        };
        out.push(Field {
            values: Vec::new(),
            level: f.scope.clone(),
            path: format!("measure.{}.{}", f.pipeline, f.name),
            type_: if text { "text" } else { "number" }.into(),
            class: Class::QuasiIdentifying,
            dated: false,
            federated: false,
            description: format!(
                "{}{unit}: from {from}, each {}'s value from its newest run of the current version",
                words.unwrap_or_else(|| f.name.replace('_', " ")),
                f.scope
            ),
            caveats: Some(
                "read per row only at detail quasi (record 49 R4); below it, as a total over a group of 5 scans or more"
                    .into(),
            ),
            ai_context: None,
            curated: false,
            provenance: "pipeline",
            table: MEASURE_TABLE.into(),
            column: format!(
                "{}:{}:{}",
                if text { "text" } else { "number" },
                f.pipeline,
                f.name
            ),
        });
        runs.insert((f.scope, f.pipeline));
    }
    for (scope, pipeline) in runs {
        out.push(Field {
            values: Vec::new(),
            level: scope.clone(),
            path: format!("measure.{pipeline}.run"),
            type_: "integer".into(),
            class: Class::Technical,
            dated: false,
            federated: false,
            description: format!(
                "the pipeline run the {scope}'s newest {pipeline} measures came from"
            ),
            caveats: None,
            ai_context: None,
            curated: false,
            provenance: "pipeline",
            table: MEASURE_TABLE.into(),
            column: format!("run:{pipeline}:"),
        });
        // record 55 H3, section 6.5: the status a check left on that run's
        // results of the unit, so "where the segmentation was accepted" is
        // one filter
        out.push(Field {
            values: Vec::new(),
            level: scope.clone(),
            path: format!("measure.{pipeline}.checked"),
            type_: "text".into(),
            class: Class::Technical,
            dated: false,
            federated: false,
            description: format!(
                "what a check said of the {scope}'s results of that {pipeline} run, the worst of them: rejected, flagged, unchecked or accepted; none where the run made no mask for it"
            ),
            caveats: None,
            ai_context: None,
            curated: false,
            provenance: "pipeline",
            table: MEASURE_TABLE.into(),
            column: format!("checked:{pipeline}:"),
        });
        // record 57 P3 (Wave 7b A1): the comparability key of that run's
        // results, to group by where a pipeline's results hold several
        out.push(Field {
            values: Vec::new(),
            level: scope.clone(),
            path: format!("measure.{pipeline}.key"),
            type_: "text".into(),
            class: Class::Technical,
            dated: false,
            federated: false,
            description: format!(
                "the comparability key of the {scope}'s newest {pipeline} results (record 57 P3): results of one key may be pooled, results of several never are; group by it to answer per key"
            ),
            caveats: None,
            ai_context: None,
            curated: false,
            provenance: "pipeline",
            table: MEASURE_TABLE.into(),
            column: format!("key:{pipeline}:"),
        });
    }
    Ok(out)
}

/// The derived fields (§4.3), with their parameters and defaults.
fn derived_fields() -> Vec<DerivedRecord> {
    let d = |name: &str, grain: Grain, params: &[(&str, &str)], description: &str| DerivedRecord {
        name: name.into(),
        grain,
        params: params
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect(),
        description: description.into(),
    };
    vec![
        d(
            "acquisition_type",
            Grain::Stack,
            &[],
            "2D or 3D, as read or as worked out",
        ),
        d(
            "field_strength",
            Grain::Stack,
            &[],
            "the field strength in tesla",
        ),
        d("study_day", Grain::Stack, &[], "the stack's study day"),
        d(
            "voxel",
            Grain::Stack,
            &[("third", "slice_thickness")],
            "the largest voxel edge; third names which column stands for the third dimension: slice_thickness or spacing_between_slices",
        ),
        d("voxel_min", Grain::Stack, &[], "the smallest voxel edge"),
        d("voxel_max", Grain::Stack, &[], "the largest voxel edge"),
        d(
            "resolution",
            Grain::Stack,
            &[],
            "the three voxel edges as text, row by column by slice",
        ),
        d(
            "signature",
            Grain::Stack,
            &[("level", "loose")],
            "the acquisition's tuple at a comparability level of the pack (section 6)",
        ),
        d(
            "course",
            Grain::Subject,
            &[("disease", "")],
            "the subject's current course of a disease",
        ),
    ]
}

fn grains() -> Vec<GrainRecord> {
    let g = |grain: Grain, key: &str, day: Option<&str>, carries: &[&str]| GrainRecord {
        grain,
        key: key.into(),
        day: day.map(str::to_string),
        carries: carries.iter().map(|c| c.to_string()).collect(),
        reaches_release: nils_ask::validate::reaches_release(grain),
    };
    vec![
        g(Grain::Cohort, "cohort.id", None, &[]),
        g(Grain::Subject, "subject.id", None, &["cohort.id"]),
        g(
            Grain::Session,
            "session_cache.id",
            Some("first"),
            &["subject"],
        ),
        g(
            Grain::Stack,
            "stack.id",
            Some("COALESCE(date_filled, study_date)"),
            &["session", "study", "series", "subject"],
        ),
        g(
            Grain::Instance,
            "instance.id",
            Some("study day"),
            &["stack", "session", "subject"],
        ),
        g(
            Grain::Event,
            "event.id",
            Some("event_date, with its precision"),
            &["subject"],
        ),
        g(
            Grain::Group,
            "the by-tuple",
            None,
            &["every ancestor key named in by"],
        ),
    ]
}

fn edges() -> Vec<EdgeRecord> {
    let e = |from: Grain, to: Grain, cardinality: &str, standing: &[&str]| EdgeRecord {
        from,
        to,
        cardinality: cardinality.into(),
        standing: standing.iter().map(|s| s.to_string()).collect(),
    };
    vec![
        e(
            Grain::Cohort,
            Grain::Subject,
            "many to many",
            &["cohort_member.left_at IS NULL (the open interval)"],
        ),
        e(Grain::Subject, Grain::Session, "one to many", &[]),
        e(
            Grain::Session,
            Grain::Stack,
            "one to many, under the document's scheme",
            &["disposition != excluded"],
        ),
        e(Grain::Stack, Grain::Instance, "one to many", &[]),
        e(
            Grain::Subject,
            Grain::Event,
            "one to many",
            &[
                "superseded_by IS NULL",
                "a sensitive kind is absent without the class",
            ],
        ),
    ]
}

/// How many uploads the registry holds and the highest id among them: what
/// [`Catalog::refresh_uploads`] compares. Uploads are only ever added, so a
/// new one moves the highest id.
fn upload_stamp(store: &mut Store) -> Result<(i64, i64), Error> {
    let sql = format!(
        "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM {}",
        store.qualified("values_source")
    );
    let r = &store.query(&sql, &[])?[0];
    Ok((r.int(0)?, r.int(1)?))
}

/// The id of every upload the registry holds.
fn upload_ids(store: &mut Store) -> Result<BTreeSet<String>, Error> {
    let sql = format!("SELECT upload_id FROM {}", store.qualified("values_source"));
    let mut ids = BTreeSet::new();
    for r in store.query(&sql, &[])? {
        ids.insert(r.text(0)?.to_string());
    }
    Ok(ids)
}

impl Catalog {
    /// The pack the catalog was built from.
    pub fn pack_in_force(&self) -> Option<&Pack> {
        self.pack_in_force.as_ref().map(|p| &*p.0)
    }

    /// Build the catalog from a registry and its pack.
    pub fn build(registry: &mut Registry, pack: &Pack) -> Result<Catalog, Error> {
        let epoch = registry.meta().epoch;
        let locale = Locale {
            timezone: registry.meta().timezone.clone(),
            week_start: registry.meta().week_start.clone(),
        };
        let store = registry.store();
        let mut fields = level_fields();
        for f in measure_fields(store)? {
            fields.insert((f.level.clone(), f.path.clone()), f);
        }
        // the pack's visibility, by column, on every level that carries it
        for ((_, path), f) in fields.iter_mut() {
            if let Some(v) = pack.fields.get(path) {
                match v {
                    Visibility::Local => f.federated = false,
                    Visibility::Federated => f.federated = true,
                    Visibility::Sensitive => {
                        f.class = Class::Sensitive;
                        f.federated = false;
                    }
                }
            }
        }
        // curation, keyed by path
        for r in store.query(
            &format!(
                "SELECT path, description, caveats, ai_context, visibility, class FROM {} ORDER BY path",
                store.qualified("catalog_curation")
            ),
            &[],
        )? {
            let path = r.text(0)?.to_string();
            let Some((level, column)) = path.split_once('.') else {
                continue;
            };
            let Some(f) = fields.get_mut(&(level.to_string(), column.to_string())) else {
                continue;
            };
            if let Some(d) = r.opt_text(1)? {
                f.description = d.to_string();
            }
            f.caveats = r.opt_text(2)?.map(str::to_string);
            f.ai_context = r.opt_text(3)?.map(str::to_string);
            match r.opt_text(4)? {
                Some("local") => f.federated = false,
                Some("federated") => f.federated = true,
                Some("sensitive") => f.class = Class::Sensitive,
                _ => {}
            }
            match r.opt_text(5)? {
                Some("technical") => f.class = Class::Technical,
                Some("quasi_identifying") | Some("quasi-identifying") => f.class = Class::QuasiIdentifying,
                Some("clinical") => f.class = Class::Clinical,
                Some("sensitive") => f.class = Class::Sensitive,
                _ => {}
            }
            f.curated = true;
        }

        // the pack's families, held to the language and to these fields: a
        // family that names what a question may not write is refused here,
        // with its file and the path inside it
        families::held(pack, &fields).map_err(|e| Error::Message(e.to_string()))?;

        let axes = pack
            .axes
            .iter()
            .map(|a| AxisRecord {
                name: a.name.clone(),
                multi: a.multi,
                stores: if a.stores_label { "label" } else { "id" }.to_string(),
                coarse_of: a.coarse_of.clone(),
                default: a
                    .default
                    .as_ref()
                    .and_then(|d| a.id_of(d).map(str::to_string)),
                ask_default: a.ask_default.clone(),
                // filled once the catalog can be asked by name, below
                ask_default_clause: None,
                values: a
                    .values
                    .iter()
                    .map(|v| AxisValueRecord {
                        id: v.id.clone(),
                        label: v.label.clone(),
                        aliases: v.aliases.clone(),
                        stored: v.stored.clone(),
                        description: v.description.clone(),
                        terms: v.terms.clone(),
                        covers: v.covers.clone(),
                        within: nils_pack::coarse::of(&pack.axes, &a.name)
                            .into_iter()
                            .flat_map(|(axis, values)| {
                                values
                                    .into_iter()
                                    .filter(|(_, covers)| covers.contains(&v.id))
                                    .map(move |(value, _)| WiderValue {
                                        axis: axis.to_string(),
                                        value: value.to_string(),
                                    })
                            })
                            .collect(),
                        read_as: pack
                            .axes
                            .iter()
                            .filter(|c| c.coarse_of.as_deref() == Some(a.name.as_str()))
                            .find_map(|c| {
                                c.values
                                    .iter()
                                    .find(|w| w.read_for.contains(&v.id))
                                    .map(|w| WiderValue {
                                        axis: c.name.clone(),
                                        value: w.id.clone(),
                                    })
                            }),
                        read_for: v.read_for.clone(),
                    })
                    .collect(),
            })
            .collect();
        let kinds = clinical::observation_types(store)?
            .into_iter()
            .map(|k| KindRecord {
                id: k.id,
                name: k.name,
                category: k.category,
                value_type: k.value_type,
                unit: k.unit,
                precision: k.precision,
                sensitive: k.sensitive,
                primary: k.primary,
            })
            .collect();
        let mut diseases: Vec<DiseaseRecord> = Vec::new();
        for r in store.query(
            &format!(
                "SELECT id, name FROM {} ORDER BY name",
                store.qualified("disease")
            ),
            &[],
        )? {
            diseases.push(DiseaseRecord {
                id: r.int(0)?,
                name: r.text(1)?.to_string(),
                courses: Vec::new(),
            });
        }
        for r in store.query(
            &format!(
                "SELECT disease_id, name FROM {} ORDER BY disease_id, sort_order, name",
                store.qualified("disease_type")
            ),
            &[],
        )? {
            let id = r.int(0)?;
            if let Some(d) = diseases.iter_mut().find(|d| d.id == id) {
                d.courses.push(r.text(1)?.to_string());
            }
        }
        // the namespaces an answer may reveal: never a type whose value NILS
        // does not keep, the generator's (record 55 B2) or a reserve
        // number's (2026-10-16), so neither is a namespace of any registry's
        // (2026-10-10, the generator's type made built in)
        let namespaces: Vec<String> = nils_registry::schema::ID_TYPES
            .iter()
            .filter(|(n, _)| nils_registry::linkage::keeps(n))
            .map(|(n, _)| n.to_string())
            .collect();
        // 2026-12-06: the ID types an answer may name, the namespaces' rule
        // over the built-in types and the registry's own (a study's ID
        // type), as the registry keeps them beside its subjects
        let mut id_types = namespaces.clone();
        for r in store.query(
            &format!(
                "SELECT DISTINCT id_type FROM {}",
                store.qualified(nils_registry::subject_types::TABLE)
            ),
            &[],
        )? {
            let name = r.text(0)?.to_string();
            if nils_registry::linkage::keeps(&name) && !id_types.contains(&name) {
                id_types.push(name);
            }
        }
        id_types.sort();
        let mut cohorts = Vec::new();
        let created = store.dialect().text_of_qualified(
            Some("c"),
            table("cohort").column("created_at").expect("created_at"),
        );
        for r in store.query(
            &format!(
                "SELECT c.id, c.name, c.owner, \
                 (SELECT COUNT(*) FROM {} m WHERE m.cohort_id = c.id AND m.left_at IS NULL), \
                 {created} \
                 FROM {} c WHERE c.retired_at IS NULL ORDER BY c.name",
                store.qualified("cohort_member"),
                store.qualified("cohort")
            ),
            &[],
        )? {
            cohorts.push(CohortRecord {
                id: r.int(0)?,
                name: r.text(1)?.to_string(),
                owner: r.text(2)?.to_string(),
                members: r.int(3)?,
                created_at: r.opt_text(4)?.unwrap_or_default().to_string(),
                joined: None,
                tiers: None,
                shared: None,
            });
        }
        let mut schemes = Vec::new();
        let def = store.dialect().text_of(
            table("session_scheme")
                .column("definition")
                .expect("definition"),
        );
        for r in store.query(
            &format!(
                "SELECT name, digest, {def} FROM {} ORDER BY name",
                store.qualified("session_scheme")
            ),
            &[],
        )? {
            let scheme = Scheme::from_json(r.text(2)?).ok();
            schemes.push(SchemeRecord {
                name: r.text(0)?.to_string(),
                digest: r
                    .opt_text(1)?
                    .map(str::to_string)
                    .or_else(|| scheme.as_ref().map(Scheme::digest))
                    .unwrap_or_default(),
                window_days: scheme.as_ref().map_or(0, |s| s.window_days),
                anchor: scheme
                    .as_ref()
                    .map(|s| format!("{:?}", s.anchor).to_lowercase())
                    .unwrap_or_default(),
            });
        }
        let default = Scheme::default();
        schemes.insert(
            0,
            SchemeRecord {
                name: "default".into(),
                digest: default.digest(),
                window_days: default.window_days,
                anchor: "first_session".into(),
            },
        );
        let mut roles: Vec<String> = Vec::new();
        let mut pick_models = Vec::new();
        for m in &pack.picks {
            pick_models.push(m.name.clone());
            for r in &m.roles {
                if !roles.contains(r) {
                    roles.push(r.clone());
                }
            }
        }
        let levels = pack
            .levels
            .iter()
            .map(|l| LevelRecord {
                name: l.name.clone(),
                description: l.description.clone(),
                exact: l.exact.clone(),
                rounded: l.rounded.clone(),
                ignored: l.ignored.clone(),
            })
            .collect();
        let mut selections = BTreeMap::new();
        for r in store.query(
            &format!(
                "SELECT name, current_version FROM {}",
                store.qualified("selection")
            ),
            &[],
        )? {
            selections.insert(r.text(0)?.to_string(), r.int(1)? as u64);
        }
        let mut handles = BTreeMap::new();
        for r in store.query(
            &format!(
                "SELECT id, grain FROM {} WHERE withdrawn_at IS NULL",
                store.qualified("handle")
            ),
            &[],
        )? {
            let grain: Grain = serde_json::from_value(Value::String(r.text(1)?.to_string()))
                .unwrap_or(Grain::Subject);
            handles.insert(r.int(0)?.to_string(), grain);
        }
        // the stamp first, so an upload made between the two reads shows in
        // the next stamp and is read then
        let uploads_stamp = upload_stamp(store)?;
        let uploads = upload_ids(store)?;
        let datasets_stamp = place::dataset_stamp(store)?;
        let datasets = place::dataset_sources(store)?;
        let mut catalog = Catalog {
            epoch,
            locale,
            pack: pack.name.clone(),
            pack_version: pack.version.to_string(),
            grains: grains(),
            edges: edges(),
            fields,
            axes,
            families: pack.families.clone(),
            kinds,
            diseases,
            namespaces,
            id_types,
            cohorts,
            subjects: None,
            dataset_subjects: None,
            schemes,
            roles,
            pick_models,
            levels,
            derived: derived_fields(),
            selections,
            handles,
            uploads,
            uploads_stamp,
            datasets,
            datasets_stamp,
            caps: Caps::default(),
            schema_digest: nils_ask::schema::digest(),
            pack_in_force: Some(PackInForce(std::sync::Arc::new(pack.clone()))),
        };
        // the default clause of each axis that has one, as a reading adds it
        let clauses: Vec<Option<Value>> = catalog
            .axes
            .iter()
            .map(|a| {
                nils_ask::reading::default_clause_of(&a.name, &catalog)
                    .and_then(|c| serde_json::to_value(c).ok())
            })
            .collect();
        for (axis, clause) in catalog.axes.iter_mut().zip(clauses) {
            axis.ask_default_clause = clause;
        }
        if let Some(f) = catalog
            .fields
            .get_mut(&("subject".to_string(), "id_types".to_string()))
        {
            f.values = catalog.id_types.clone();
        }
        // 2026-12-06: the people, each counted once, by the questions that
        // read them; a registry they cannot be counted on still has its
        // catalog, without them, and says why on stderr
        match people::count(registry.store(), &catalog) {
            Ok(counted) => catalog.lay_people(counted),
            Err(e) => eprintln!("nils: the catalog's counts of people could not be made: {e}"),
        }
        Ok(catalog)
    }

    /// What [`people::count`] counted, laid over the cohorts and the
    /// registry's totals.
    pub fn lay_people(&mut self, mut counted: people::People) {
        for c in &mut self.cohorts {
            let p = counted.cohorts.remove(&c.id).unwrap_or_default();
            c.joined = Some(p.joined);
            c.tiers = Some(p.tiers);
            c.shared = Some(p.shared);
        }
        self.subjects = Some(counted.subjects);
        self.dataset_subjects = Some(counted.datasets);
    }

    /// Wave 7a: read the datasets again where a place or a source changed
    /// since. Places are added, changed and retired without the epoch
    /// moving, and a catalog kept at an epoch would still name a retired
    /// dataset or miss a new one's sources.
    pub fn refresh_datasets(&mut self, store: &mut Store) -> Result<(), Error> {
        let stamp = place::dataset_stamp(store)?;
        if stamp != self.datasets_stamp {
            self.datasets = place::dataset_sources(store)?;
            self.datasets_stamp = stamp;
            // each dataset's people, counted again over the datasets now
            self.dataset_subjects = match people::datasets(store, self) {
                Ok(d) => Some(d),
                Err(e) => {
                    eprintln!("nils: the datasets' people could not be counted: {e}");
                    None
                }
            };
        }
        Ok(())
    }

    /// Read the uploads again where one was made since. An upload judges
    /// nothing, so it moves no epoch (the epoch is the clock of judgements:
    /// moving it would make every handle stale and stop every staged commit),
    /// and a catalog kept at an epoch would call an upload made after it was
    /// built unknown, whether a door of another handler thread or the
    /// command line made it. Comparing the stamp is cheaper than reading
    /// every id again.
    pub fn refresh_uploads(&mut self, store: &mut Store) -> Result<(), Error> {
        let stamp = upload_stamp(store)?;
        if stamp != self.uploads_stamp {
            self.uploads = upload_ids(store)?;
            self.uploads_stamp = stamp;
        }
        Ok(())
    }

    /// Whether a principal may see a field at all (rule 15): never an
    /// identifier, and a sensitive one only with the class.
    pub fn visible(&self, f: &Field, scope: &Scope) -> bool {
        match f.class {
            Class::Identifying => false,
            Class::Sensitive => scope.classes.contains(&Class::Sensitive),
            _ => true,
        }
    }

    /// Whether a principal may project a field's raw value (rule 15;
    /// record 55 K7): a quasi-identifying field needs the class; a technical
    /// or clinical one does not. The rule itself is the ask's
    /// [`nils_ask::validate::may_project_raw`], which every door that answers
    /// rows reaches through validation.
    pub fn may_project_raw(&self, f: &Field, scope: &Scope) -> bool {
        self.visible(f, scope) && nils_ask::validate::may_project_raw(f.class, scope)
    }

    /// The fields of one level a principal may see, sorted by path.
    pub fn fields_of(&self, level: &str, scope: &Scope) -> Vec<&Field> {
        self.fields
            .iter()
            .filter(|((l, _), f)| l == level && self.visible(f, scope))
            .map(|(_, f)| f)
            .collect()
    }

    /// The kinds a principal may see.
    pub fn kinds_for(&self, scope: &Scope) -> Vec<&KindRecord> {
        self.kinds
            .iter()
            .filter(|k| !k.sensitive || scope.classes.contains(&Class::Sensitive))
            .collect()
    }

    /// One page of a level's field listing, inside the byte budget, with
    /// the cursor of the next page when there is one.
    pub fn page(&self, level: &str, scope: &Scope, after: Option<&str>, budget: usize) -> Page {
        let all = self.fields_of(level, scope);
        let start = match after {
            Some(a) => all
                .iter()
                .position(|f| f.path.as_str() > a)
                .unwrap_or(all.len()),
            None => 0,
        };
        let mut out: Vec<Value> = Vec::new();
        let mut bytes = 64;
        let mut next = None;
        for f in &all[start..] {
            let v = serde_json::to_value(f).expect("a field serializes");
            let n = v.to_string().len() + 1;
            if !out.is_empty() && bytes + n > budget {
                next = Some(
                    out.last()
                        .and_then(|l| l["path"].as_str())
                        .unwrap_or_default()
                        .to_string(),
                );
                break;
            }
            bytes += n;
            out.push(v);
        }
        Page {
            level: level.to_string(),
            fields: out,
            next,
            total: all.len(),
        }
    }

    /// The whole catalog for a principal, the field listing of every level
    /// paged by `page`.
    pub fn document(&self, scope: &Scope) -> Value {
        let levels: Vec<Value> = nils_ask::validate::levels()
            .iter()
            .map(|l| {
                let page = self.page(l, scope, None, PAGE_BYTES);
                json!({ "level": l, "fields": page.fields, "next": page.next, "total": page.total })
            })
            .collect();
        let doc = json!({
            "epoch": self.epoch,
            "pack": { "name": self.pack, "version": self.pack_version },
            "schema_digest": self.schema_digest,
            "caps": self.caps,
            "grains": self.grains,
            "edges": self.edges,
            "levels": levels,
            "axes": self.axes,
            "kinds": self.kinds_for(scope),
            "diseases": self.diseases,
            "namespaces": self.namespaces,
            "id_types": self.id_types,
            "cohorts": self.cohorts,
            "datasets": self.datasets.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            "schemes": self.schemes,
            "roles": self.roles,
            "pick_models": self.pick_models,
            "comparability_levels": self.levels,
            "derived": self.derived,
            "presets": PRESETS.iter().map(|(n, d)| json!({ "name": n, "days": d })).collect::<Vec<_>>(),
            "functions": functions(),
            "selections": self.selections,
            "moves": nils_ask::moves::CATALOG,
            "move_kinds_cap": nils_ask::moves::MOVE_KINDS_CAP,
        });
        // the pack's families, where it has any: each file whole
        let mut doc = doc;
        // 2026-12-06: the registry's people, each once, and each dataset's,
        // where they were counted
        if let Some(s) = &self.subjects {
            doc["subjects"] = json!(s);
        }
        if let Some(d) = &self.dataset_subjects {
            doc["dataset_subjects"] = json!(d);
        }
        if !self.families.is_empty() {
            doc["families"] = json!(self.families);
        }
        doc
    }
}

/// One page of a level's fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub level: String,
    pub fields: Vec<Value>,
    pub next: Option<String>,
    pub total: usize,
}

/// The function table (§4.3), by family.
pub fn functions() -> Value {
    json!({
        "refs": ["field", "axis", "derived", "param"],
        "arithmetic": ["+", "-", "*", "/", "abs", "round", "coalesce", "case", "concat"],
        "comparison": ["=", "<>", ">", ">=", "<", "<=", "~=", "in", "not_in", "has", "not_null", "is_null", "contains", "starts_with", "and", "or", "not", "picked"],
        "time": ["days_between", "months_between", "years_between", "shift", "age_at", "bucket", "part"],
        "sequence": ["ordinal", "prev", "next", "change"],
        "aggregate": ["count", "distinct", "min", "max", "sum", "avg", "list", "share"],
    })
}

impl Names for Catalog {
    fn locale(&self) -> Locale {
        self.locale.clone()
    }
    fn freshen_families(&self, registry: &mut Registry) -> Result<(), String> {
        nils_classify::family::refresh(registry.store(), self.pack_in_force())
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    fn field(&self, level: &str, path: &str) -> Option<FieldInfo> {
        self.fields
            .get(&(level.to_string(), path.to_string()))
            .map(|f| FieldInfo {
                class: f.class,
                dated: f.dated,
                federated: f.federated,
            })
    }

    fn axis_values(&self, axis: &str) -> Option<Vec<String>> {
        self.axes
            .iter()
            .find(|a| a.name == axis)
            .map(|a| a.values.iter().map(|v| v.id.clone()).collect())
    }

    fn axis_names(&self, axis: &str) -> Option<AxisNames> {
        self.axes
            .iter()
            .find(|a| a.name == axis)
            .map(|a| AxisNames {
                stores_label: a.stores == "label",
                values: a
                    .values
                    .iter()
                    .map(|v| AxisValueNames {
                        id: v.id.clone(),
                        label: v.label.clone(),
                        aliases: v.aliases.clone(),
                        stored: v.stored.clone(),
                        terms: v.terms.clone(),
                    })
                    .collect(),
            })
    }

    fn axis_kin(&self, axis: &str) -> AxisKin {
        let Some(a) = self.axes.iter().find(|a| a.name == axis) else {
            return AxisKin::default();
        };
        AxisKin {
            multi: a.multi,
            coarse_of: a.coarse_of.clone(),
            ask_default: a.ask_default.clone(),
            default: a.default.clone(),
            wider: self
                .axes
                .iter()
                .filter(|c| c.coarse_of.as_deref() == Some(axis))
                .map(|c| WiderAxis {
                    axis: c.name.clone(),
                    values: c
                        .values
                        .iter()
                        .filter(|v| !v.covers.is_empty())
                        .map(|v| (v.id.clone(), v.covers.clone()))
                        .collect(),
                    read_for: c
                        .values
                        .iter()
                        .filter(|v| !v.read_for.is_empty())
                        .map(|v| (v.id.clone(), v.read_for.clone()))
                        .collect(),
                })
                .collect(),
        }
    }

    fn kind(&self, name: &str) -> Option<KindInfo> {
        self.kinds
            .iter()
            .find(|k| k.name.eq_ignore_ascii_case(name))
            .map(|k| KindInfo {
                precision: k.precision.clone(),
                sensitive: k.sensitive,
            })
    }

    fn level(&self, name: &str) -> bool {
        self.levels.iter().any(|l| l.name == name)
    }

    fn role(&self, name: &str) -> Option<Grain> {
        self.roles.iter().any(|r| r == name).then_some(Grain::Stack)
    }

    fn scheme(&self, name: &str) -> Option<String> {
        self.schemes
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.digest.clone())
    }

    fn cohort(&self, name: &str) -> bool {
        self.cohorts.iter().any(|c| c.name == name)
    }

    fn selection(&self, name: &str) -> Option<u64> {
        self.selections.get(name).copied()
    }

    fn handle(&self, id: &str) -> Option<Grain> {
        self.handles.get(id).copied()
    }

    fn upload(&self, id: &str) -> bool {
        self.uploads.contains(id)
    }

    fn derived(&self, name: &str) -> Option<DerivedInfo> {
        self.derived
            .iter()
            .find(|d| d.name == name)
            .map(|d| DerivedInfo {
                grain: d.grain,
                params: d.params.iter().map(|(k, _)| k.clone()).collect(),
            })
    }

    fn level_spec(&self, name: &str) -> Option<LevelSpec> {
        self.levels
            .iter()
            .find(|l| l.name == name)
            .map(|l| LevelSpec {
                exact: l.exact.clone(),
                rounded: l.rounded.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            })
    }

    fn fields_of(&self, level: &str) -> Vec<(String, FieldInfo)> {
        self.fields
            .iter()
            .filter(|((l, _), f)| l == level && f.class != Class::Identifying)
            .map(|((_, p), f)| {
                (
                    p.clone(),
                    FieldInfo {
                        class: f.class,
                        dated: f.dated,
                        federated: f.federated,
                    },
                )
            })
            .collect()
    }

    fn kinds(&self) -> Vec<(String, KindInfo)> {
        self.kinds
            .iter()
            .map(|k| {
                (
                    k.name.clone(),
                    KindInfo {
                        precision: k.precision.clone(),
                        sensitive: k.sensitive,
                    },
                )
            })
            .collect()
    }

    fn axes(&self) -> Vec<String> {
        self.axes.iter().map(|a| a.name.clone()).collect()
    }

    fn levels(&self) -> Vec<String> {
        self.levels.iter().map(|l| l.name.clone()).collect()
    }

    fn roles(&self) -> Vec<String> {
        self.roles.clone()
    }

    fn cohorts(&self) -> Vec<String> {
        self.cohorts.iter().map(|c| c.name.clone()).collect()
    }

    fn derived_fields(&self) -> Vec<(String, DerivedInfo)> {
        self.derived
            .iter()
            .map(|d| {
                (
                    d.name.clone(),
                    DerivedInfo {
                        grain: d.grain,
                        params: d.params.iter().map(|(k, _)| k.clone()).collect(),
                    },
                )
            })
            .collect()
    }

    fn id_types(&self) -> Vec<String> {
        self.id_types.clone()
    }

    fn datasets(&self) -> Vec<Dataset> {
        self.datasets
            .iter()
            .map(|d| Dataset {
                name: d.name.clone(),
                sources: d.sources.clone(),
                id: d.id,
            })
            .collect()
    }

    fn column(&self, level: &str, path: &str) -> Option<ColumnRef> {
        let f = self.fields.get(&(level.to_string(), path.to_string()))?;
        if f.table.is_empty() {
            return None;
        }
        let ci = (f.table == "stack_fingerprint" && f.column.starts_with("text_"))
            .then(|| format!("{}_ci", f.column));
        // a stack of no family has no row of the kept families, and
        // reads `none`
        let absent =
            (f.table == "stack_family").then(|| nils_classify::family::NO_FAMILY.to_string());
        Some(ColumnRef {
            table: f.table.clone(),
            column: f.column.clone(),
            ci,
            absent,
        })
    }
}

/// Write what a person says about a path; a re-sync never overwrites it.
pub fn curate(store: &mut Store, path: &str, c: &Curation, actor: &str) -> Result<(), Error> {
    let now = now_iso();
    let d = store.dialect();
    let existing = store.query_opt(
        &format!(
            "SELECT id FROM {} WHERE path = {}",
            store.qualified("catalog_curation"),
            d.param(1, Type::Text)
        ),
        &[Param::from(path)],
    )?;
    let opt = |v: &Option<String>| v.as_deref().map_or(Param::Null, Param::from);
    match existing {
        Some(r) => {
            store.update_by_id(
                table("catalog_curation"),
                &[
                    ("description", opt(&c.description)),
                    ("caveats", opt(&c.caveats)),
                    ("ai_context", opt(&c.ai_context)),
                    ("visibility", opt(&c.visibility)),
                    ("class", opt(&c.class)),
                    ("updated_at", Param::from(now.as_str())),
                    ("actor", Param::from(actor)),
                ],
                "id",
                r.int(0)?,
            )?;
        }
        None => {
            store.insert(
                &Insert::new(
                    table("catalog_curation"),
                    &[
                        "path",
                        "description",
                        "caveats",
                        "ai_context",
                        "visibility",
                        "class",
                        "updated_at",
                        "actor",
                    ],
                ),
                &[vec![
                    Param::from(path),
                    opt(&c.description),
                    opt(&c.caveats),
                    opt(&c.ai_context),
                    opt(&c.visibility),
                    opt(&c.class),
                    Param::from(now.as_str()),
                    Param::from(actor),
                ]],
            )?;
        }
    }
    Ok(())
}
