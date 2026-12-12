// SPDX-License-Identifier: AGPL-3.0-only

//! The schema, declared once as data (`docs/specs/wave1-parse-and-digest.md`,
//! §4.1 and §4.2) and rendered per backend by [`crate::dialect`]. The catalogue
//! columns of `subject`, `study`, `series`, the three detail tables, `stack`
//! and `instance` come from `nils_dicom::catalogue::CATALOGUE`, so the
//! catalogue and the schema cannot drift apart; the fixed columns are here.
//!
//! The linkage store is a second declaration ([`linkage_tables`]) that lives in
//! its own file or schema (§7.2).

use std::sync::OnceLock;

use nils_dicom::catalogue::{CATALOGUE, fields_of};
use nils_dicom::{Converter, Level};

/// The logical types of §4.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    /// The generated primary key.
    Id,
    Text,
    Int,
    Double,
    Bool,
    /// `YYYY-MM-DD`.
    Date,
    /// `HH:MM:SS.ffffff`.
    Time,
    /// ISO 8601, UTC.
    Timestamp,
    Json,
    Bytes,
}

impl Type {
    /// The type a catalogue converter's values are stored as.
    pub fn of(converter: Converter) -> Type {
        match converter {
            Converter::Text => Type::Text,
            Converter::Int => Type::Int,
            Converter::Double => Type::Double,
            Converter::Date => Type::Date,
            Converter::Time => Type::Time,
            Converter::Json => Type::Json,
        }
    }
}

/// One column.
#[derive(Debug, Clone)]
pub struct Column {
    pub name: &'static str,
    pub ty: Type,
    pub not_null: bool,
    /// A catalogue column, as opposed to a fixed one.
    pub catalogue: bool,
}

pub(crate) const fn col(name: &'static str, ty: Type) -> Column {
    Column {
        name,
        ty,
        not_null: false,
        catalogue: false,
    }
}

pub(crate) const fn req(name: &'static str, ty: Type) -> Column {
    Column {
        name,
        ty,
        not_null: true,
        catalogue: false,
    }
}

/// A unique key over the rows a predicate names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partial {
    pub name: &'static str,
    pub columns: Vec<&'static str>,
    /// SQL both dialects read the same, over the table's own columns.
    pub predicate: &'static str,
}

/// One table: its columns in order, its unique keys and its indexes.
#[derive(Debug, Clone)]
pub struct Table {
    pub name: &'static str,
    pub columns: Vec<Column>,
    /// Column sets with a unique index; the first is the `ON CONFLICT` target
    /// of the writer.
    pub uniques: Vec<Vec<&'static str>>,
    pub indexes: Vec<Vec<&'static str>>,
    /// Unique indexes over part of the table: a name, the columns and the
    /// predicate that says which rows the key holds for (record 43 S4: one
    /// live embedding per stack, encoder and preprocessing).
    pub partial_uniques: Vec<Partial>,
    /// A table whose primary key is a column of its own (`series_id` on the
    /// detail tables) instead of a generated id.
    pub primary: Option<&'static str>,
}

impl Table {
    fn new(name: &'static str, columns: Vec<Column>) -> Table {
        Table {
            name,
            columns,
            uniques: Vec::new(),
            indexes: Vec::new(),
            partial_uniques: Vec::new(),
            primary: None,
        }
    }

    fn unique_where(
        mut self,
        name: &'static str,
        cols: &[&'static str],
        predicate: &'static str,
    ) -> Table {
        self.partial_uniques.push(Partial {
            name,
            columns: cols.to_vec(),
            predicate,
        });
        self
    }

    fn unique(mut self, cols: &[&'static str]) -> Table {
        self.uniques.push(cols.to_vec());
        self
    }

    fn index(mut self, cols: &[&'static str]) -> Table {
        self.indexes.push(cols.to_vec());
        self
    }

    fn keyed_by(mut self, column: &'static str) -> Table {
        self.primary = Some(column);
        self
    }

    /// The column of that name.
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| c.name == name)
    }

    /// Every column but the generated id.
    pub fn data_columns(&self) -> impl Iterator<Item = &Column> {
        self.columns.iter().filter(|c| c.ty != Type::Id)
    }

    /// The names of the catalogue columns, in catalogue order.
    pub fn catalogue_columns(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.columns.iter().filter(|c| c.catalogue).map(|c| c.name)
    }
}

/// The catalogue columns of one level, in catalogue order.
fn catalogue_columns(level: Level) -> Vec<Column> {
    fields_of(level)
        .map(|(_, f)| Column {
            name: f.column,
            ty: Type::of(f.converter),
            not_null: false,
            catalogue: true,
        })
        .collect()
}

fn with_catalogue(mut fixed: Vec<Column>, level: Level, tail: Vec<Column>) -> Vec<Column> {
    fixed.extend(catalogue_columns(level));
    fixed.extend(tail);
    fixed
}

/// The registry's tables, in creation order.
pub fn registry_tables() -> &'static [Table] {
    static TABLES: OnceLock<Vec<Table>> = OnceLock::new();
    TABLES.get_or_init(build_registry)
}

/// The linkage store's tables, in creation order (§7.2).
pub fn linkage_tables() -> &'static [Table] {
    static TABLES: OnceLock<Vec<Table>> = OnceLock::new();
    TABLES.get_or_init(build_linkage)
}

/// The table of that name, in either store.
pub fn table(name: &str) -> &'static Table {
    registry_tables()
        .iter()
        .chain(linkage_tables())
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no table named {name}"))
}

/// A table a migration created and a later migration dropped, kept in the
/// shape the dropping migration expects, so that the upgrade path still runs
/// on a registry that has it. Never created for a fresh registry.
pub fn historical(name: &str) -> &'static Table {
    static HISTORICAL: OnceLock<Vec<Table>> = OnceLock::new();
    HISTORICAL
        .get_or_init(build_historical)
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no historical table named {name}"))
}

fn build_historical() -> Vec<Table> {
    vec![
        // Wave 3 §9's manifest, a row per file per version: created by
        // migration 11, rebuilt by 16 to know its stack, folded into
        // `release_stack` and dropped by 18 (Wave 4a §4).
        Table::new(
            "release_file",
            vec![
                col("id", Type::Id),
                req("release_id", Type::Int),
                req("stack_id", Type::Int),
                col("instance_id", Type::Int),
                req("path", Type::Text),
                req("digest", Type::Text),
                req("bytes", Type::Int),
            ],
        )
        .index(&["release_id"])
        .index(&["instance_id"]),
    ]
}

fn build_registry() -> Vec<Table> {
    debug_assert!(!CATALOGUE.is_empty());
    vec![
        Table::new(
            "registry_meta",
            vec![req("key", Type::Text), req("value", Type::Text)],
        )
        .keyed_by("key"),
        // Record 57 P5 (Wave 7b, section 6.5; migration 108): a tool's terms
        // accepted by an administrator, as an event: who, when, which terms
        // (address and version) and, for a site licence file, its sha256.
        // The file's content is never recorded.
        Table::new(
            "software_acceptance",
            vec![
                col("id", Type::Id),
                req("app", Type::Text),
                req("version", Type::Text),
                req("principal", Type::Text),
                req("accepted_at", Type::Timestamp),
                req("terms_address", Type::Text),
                col("terms_version", Type::Text),
                col("file_sha256", Type::Text),
                col("file_name", Type::Text),
                col("note", Type::Text),
                col("spdx", Type::Text),
            ],
        ),
        // Wave 3 §5. A scheme says HOW a subject's studies become sessions; it
        // never stores the sessions. Labels are derived on read, so
        // re-labelling a cohort is an edit to one row rather than a migration
        // over every study. `definition` is the scheme itself as JSON, because
        // it is configuration to be read whole, not something anything joins
        // on; `check()` is what stands between it and the resolver.
        Table::new(
            "session_scheme",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("definition", Type::Json),
                req("created_at", Type::Timestamp),
                col("note", Type::Text),
                // Wave 4b §7: the definition's digest, so that a pick, a
                // label and a handle name the scheme they were made under by
                // content and not only by a name whose definition can be
                // replaced.
                col("digest", Type::Text),
            ],
        )
        .unique(&["name"]),
        // Wave 4a §9.2: the audit log that is a table. Who did what, to
        // which scope, when, under which policy; never an identifier.
        Table::new(
            "audit",
            vec![
                col("id", Type::Id),
                req("at", Type::Timestamp),
                req("principal", Type::Text),
                req("action", Type::Text),
                req("scope", Type::Json),
                col("policy", Type::Json),
                col("job_id", Type::Int),
                col("epoch", Type::Int),
                col("details", Type::Json),
                // Wave 4c §5.5: who acted for the principal, as JSON.
                col("actor", Type::Json),
            ],
        )
        .index(&["principal"])
        .index(&["action"]),
        Table::new(
            "job",
            vec![
                col("id", Type::Id),
                req("kind", Type::Text),
                col("name", Type::Text),
                col("args", Type::Json),
                req("state", Type::Text),
                col("pid", Type::Int),
                col("host", Type::Text),
                req("started_at", Type::Timestamp),
                col("heartbeat_at", Type::Timestamp),
                col("finished_at", Type::Timestamp),
                col("progress", Type::Json),
                col("error", Type::Text),
                col("result", Type::Json),
            ],
        )
        .index(&["state"]),
        Table::new(
            "source",
            vec![
                col("id", Type::Id),
                req("root", Type::Text),
                req("root_canonical", Type::Text),
                req("first_seen_at", Type::Timestamp),
            ],
        )
        .unique(&["root_canonical"]),
        // `reparse_from` is set on a batch that ends `failed`: the `seen_at`
        // of the files its last transaction recorded, which the runs after it
        // read again, since a crash between the registry's commit and the
        // linkage store's loses the identity rows of that transaction (§9.3).
        Table::new(
            "ingest_batch",
            vec![
                col("id", Type::Id),
                req("source_id", Type::Int),
                col("job_id", Type::Int),
                req("name", Type::Text),
                req("config", Type::Json),
                req("started_at", Type::Timestamp),
                col("finished_at", Type::Timestamp),
                req("state", Type::Text),
                col("counts", Type::Json),
                col("epoch_after", Type::Int),
                col("reparse_from", Type::Timestamp),
                // Record 26 §3 and §14: which step the batch is, `digest` or
                // `pseudonymize`. A pseudonymise step and the digest that
                // follows it share a name on one source, so a batch page
                // ties the two; a row from before reads as a digest.
                col("kind", Type::Text),
            ],
        )
        .index(&["source_id"]),
        Table::new(
            "source_file",
            vec![
                col("id", Type::Id),
                req("source_id", Type::Int),
                req("batch_id", Type::Int),
                req("dir", Type::Text),
                req("path", Type::Text),
                req("size", Type::Int),
                req("mtime_ns", Type::Int),
                req("status", Type::Text),
                col("reason", Type::Text),
                col("detail", Type::Text),
                col("instance_id", Type::Int),
                req("seen_at", Type::Timestamp),
                // Record 55 (Nima, 2026-10-10): a file is a location of its
                // instance, the instance's own or another copy of it, and
                // says when it was first seen as well as when last
                // (`seen_at`). Null on a row from before, which migration 87
                // fills from `seen_at`.
                col("first_seen_at", Type::Timestamp),
            ],
        )
        .unique(&["source_id", "path"])
        .index(&["source_id", "dir"])
        .index(&["batch_id", "status"])
        .index(&["instance_id"])
        // 2026-10-17 (migration 106): a dataset's files counted by status
        // from the index, and its refused and copied files found among few
        .index(&["source_id", "status"]),
        // Record 55 (Nima's duplicate policy, 2026-10-10): the stacks a
        // source holds a file of, whoever read the stack first. A file whose
        // subject, study, series and instance UIDs are an instance the
        // registry holds is that instance's location and not a new one, so
        // a dataset holds every scan its tree has a file of, and counts and
        // lists it as its own; one row per source and stack, written by the
        // digest as it files a file, moved by an echo fold with the
        // instances and removed with the stack.
        Table::new(
            "source_stack",
            vec![
                col("id", Type::Id),
                req("source_id", Type::Int),
                req("stack_id", Type::Int),
                req("first_seen_at", Type::Timestamp),
            ],
        )
        .unique(&["source_id", "stack_id"])
        .index(&["stack_id"]),
        // Record 55 E5 (spec section 10.4, ruling R3 of 2026-10-10): the
        // sha256 of a source file's bytes, learnt when a pipeline read the
        // file whole and said so, never by a pass over the archive. A file
        // is named as `source_file` names it, by its source and path, with
        // the size and time it had when its content was hashed: the hash
        // holds only while `source_file` still says that size and time, so
        // a file that changed is never given its old content's hash. The
        // slice cache is keyed by it beside the SOP Instance UID.
        Table::new(
            "file_content",
            vec![
                col("id", Type::Id),
                req("source_id", Type::Int),
                req("path", Type::Text),
                req("size", Type::Int),
                req("mtime_ns", Type::Int),
                // sha256:<hex>
                req("sha256", Type::Text),
                req("learnt_at", Type::Timestamp),
                // the pipeline run whose image read it whole
                col("run_id", Type::Int),
            ],
        )
        .unique(&["source_id", "path"]),
        // `code_digest` and `first_batch_id` are null for a subject that
        // `nils linkage import` created: its code came from outside, not from
        // the scheme, and no batch made it (§7.4).
        Table::new(
            "subject",
            with_catalogue(
                vec![
                    col("id", Type::Id),
                    req("code", Type::Text),
                    col("code_digest", Type::Bytes),
                ],
                Level::Subject,
                vec![
                    col("first_batch_id", Type::Int),
                    req("created_at", Type::Timestamp),
                    // Wave 4a §7.1: the birth date and the sex are catalogue
                    // columns already, read from the files; the importer
                    // fills them where the files are silent, and a later
                    // file that disagrees is a review item rather than an
                    // overwrite (§13.3). What no file carries is when the
                    // subject died.
                    col("deceased_at", Type::Date),
                    // Record 26 §4: 1 on a subject the pseudonymiser made
                    // from an identifier no map named, coded anyway under
                    // the key; a map that names the identifier later merges
                    // it. Null or 0 on every other subject.
                    col("provisional", Type::Int),
                    // Record 26 §6: a subject merged into another stays as a
                    // row that says so, and every listing leaves it out. Its
                    // code is filed on the canonical subject as an identifier
                    // of type `subject-code`.
                    col("merged_into", Type::Int),
                    col("merged_at", Type::Timestamp),
                ],
            ),
        )
        .unique(&["code"])
        .index(&["merged_into"]),
        Table::new(
            "study",
            with_catalogue(
                vec![
                    col("id", Type::Id),
                    req("study_instance_uid", Type::Text),
                    req("subject_id", Type::Int),
                ],
                Level::Study,
                vec![
                    req("first_batch_id", Type::Int),
                    // The day the study happened on, when `study_date` did not
                    // say (Wave 3 §4). Never written over the measured column:
                    // `date_source` names which vote won and `date_weight` and
                    // `date_runner_up` say how close it was.
                    col("date_filled", Type::Date),
                    col("date_source", Type::Text),
                    col("date_weight", Type::Int),
                    col("date_runner_up", Type::Int),
                    // Wave 3 §6: whether any stack of this study is what the
                    // scanner called its output. A fact about the study, not
                    // about a session: the session rescue is this composed
                    // with a scheme, and it is composed on read because the
                    // scheme can change.
                    col("has_original_primary", Type::Int),
                ],
            ),
        )
        .unique(&["study_instance_uid"])
        .index(&["subject_id"]),
        Table::new(
            "series",
            with_catalogue(
                vec![
                    col("id", Type::Id),
                    req("series_instance_uid", Type::Text),
                    req("study_id", Type::Int),
                    req("subject_id", Type::Int),
                ],
                Level::Series,
                vec![
                    req("n_instances", Type::Int),
                    req("n_stacks", Type::Int),
                    req("first_batch_id", Type::Int),
                ],
            ),
        )
        .unique(&["series_instance_uid"])
        .index(&["study_id"])
        .index(&["subject_id"]),
        detail("series_mr", Level::SeriesMr),
        detail("series_ct", Level::SeriesCt),
        detail("series_pet", Level::SeriesPet),
        // Wave 4a §5.2: the private elements a pack asked the digest to read,
        // per series, as one JSON object keyed by each element's address
        // (`0019xx0C SIEMENS MR HEADER`). A series and not a column per
        // element, because which elements are read is pack data and changes
        // without the schema changing; a series and not an instance, because
        // an element worth reading is a parameter of the acquisition, and the
        // writer's rule for a field two files disagree on applies (the
        // smaller value in text order stays, and the address is listed under
        // `varied` so a reader knows the series was not of one mind).
        Table::new(
            "series_private",
            vec![
                col("id", Type::Id),
                req("series_id", Type::Int),
                req("elements", Type::Json),
                col("varied", Type::Text),
            ],
        )
        .unique(&["series_id"]),
        // Wave 4a §7.1: the clinical layer, in the one registry, holding what
        // v0 kept in a second database. The date is the join key: an import
        // matches on (subject, event_date), a session anchor is an event
        // date, and age, disease duration and the nearest observation are
        // date arithmetic. Nothing here is rewritten by a date policy. A
        // correction supersedes the old row and the old row stays
        // (`superseded_by`), which is the rule `decision` already lives by.
        //
        // A cohort is a membership fact in this wave (§13.7).
        Table::new(
            "cohort",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("owner", Type::Text),
                col("description", Type::Text),
                req("created_at", Type::Timestamp),
                // Record 26 §9: a retired cohort keeps its members and its
                // history and leaves the lists the ask and the summary read.
                col("retired_at", Type::Timestamp),
            ],
        )
        .unique(&["name"]),
        // Wave 4b §8.1: an interval log, not a row per pair. A subject may
        // join, leave and join again; at most one interval per pair is open,
        // which the writer keeps, and the row that opened an interval says
        // what opened it: an import, a promotion (with the handle, its epoch,
        // scheme digest and bound parameters), or a hand with a reason.
        Table::new(
            "cohort_member",
            vec![
                col("id", Type::Id),
                req("cohort_id", Type::Int),
                req("subject_id", Type::Int),
                req("joined_at", Type::Timestamp),
                col("left_at", Type::Timestamp),
                col("notes", Type::Text),
                col("actor", Type::Text),
                // `import`, `promotion`, `manual`, and since record 26 §8
                // `digest`: the batch of the dataset that fed the cohort.
                col("source", Type::Text),
                col("handle_id", Type::Int),
                col("batch_id", Type::Int),
                col("epoch", Type::Int),
                col("scheme_digest", Type::Text),
                col("params", Type::Json),
                col("ask_hash", Type::Text),
                col("selection_version", Type::Int),
                col("reason", Type::Text),
                col("left_by", Type::Text),
            ],
        )
        .unique(&["cohort_id", "subject_id", "joined_at"])
        .index(&["subject_id"])
        .index(&["cohort_id", "left_at"]),
        // The vocabulary: diseases and their types, and the kinds of
        // observation. Pack data, loaded by `nils clinical vocabulary load`,
        // because which scales a clinic records is knowledge about the
        // clinic and not about the engine.
        Table::new(
            "disease",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                col("code", Type::Text),
                col("description", Type::Text),
            ],
        )
        .unique(&["name"]),
        Table::new(
            "disease_type",
            vec![
                col("id", Type::Id),
                req("disease_id", Type::Int),
                req("name", Type::Text),
                col("description", Type::Text),
                col("sort_order", Type::Int),
            ],
        )
        .unique(&["disease_id", "name"]),
        Table::new(
            "observation_type",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("category", Type::Text),
                // numeric, text, boolean, json, or none for an observation
                // that is a date and nothing else (a diagnosis, an onset).
                col("value_type", Type::Text),
                col("unit", Type::Text),
                col("min_value", Type::Double),
                col("max_value", Type::Double),
                req("is_primary", Type::Int),
                // Wave 4a §7.4: a kind the pack marks sensitive is never
                // released, by name or by default.
                col("is_sensitive", Type::Int),
                col("description", Type::Text),
                // Wave 4b §5.2: the precision a source records this kind at
                // (`day`, `month`, `year`), the default an import applies
                // when the row has nothing finer.
                col("precision", Type::Text),
            ],
        )
        .unique(&["name"]),
        Table::new(
            "subject_disease",
            vec![
                col("id", Type::Id),
                req("subject_id", Type::Int),
                req("disease_id", Type::Int),
                col("onset_event_id", Type::Int),
                col("diagnosis_event_id", Type::Int),
                col("notes", Type::Text),
                col("family_history", Type::Text),
                req("created_at", Type::Timestamp),
                col("actor", Type::Text),
                col("superseded_by", Type::Int),
            ],
        )
        .index(&["subject_id"]),
        Table::new(
            "subject_disease_type",
            vec![
                col("id", Type::Id),
                req("subject_disease_id", Type::Int),
                req("disease_type_id", Type::Int),
                col("assigned_on", Type::Date),
                col("assigned_on_precision", Type::Text),
                col("transition_event_id", Type::Int),
                col("notes", Type::Text),
                req("created_at", Type::Timestamp),
                col("actor", Type::Text),
                col("superseded_by", Type::Int),
            ],
        )
        .index(&["subject_disease_id"]),
        // One event-attribute-value shape for every clinical import, kept
        // from v0 because every import is one: what was observed, when, of
        // whom, and the value if the kind has one. `value` is the text as
        // it arrived; `number` is the value as a number when the kind is
        // numeric, so a window and a nearest-of are arithmetic and not a
        // parse.
        Table::new(
            "event",
            vec![
                col("id", Type::Id),
                req("subject_id", Type::Int),
                req("observation_type_id", Type::Int),
                req("event_date", Type::Date),
                // Wave 4b §5.2: `day`, `month` or `year`; a coarse date
                // denotes the interval it names and a comparison against it
                // is forgiving unless the clause is strict.
                col("event_date_precision", Type::Text),
                col("event_time", Type::Time),
                col("value", Type::Text),
                col("number", Type::Double),
                col("unit", Type::Text),
                col("source", Type::Text),
                col("quality", Type::Text),
                col("notes", Type::Text),
                req("created_at", Type::Timestamp),
                col("actor", Type::Text),
                col("superseded_by", Type::Int),
            ],
        )
        .index(&["subject_id", "observation_type_id", "event_date"])
        .index(&["observation_type_id", "event_date"]),
        Table::new(
            "stack",
            with_catalogue(
                vec![
                    col("id", Type::Id),
                    req("series_id", Type::Int),
                    req("stack_index", Type::Int),
                    req("stack_key", Type::Text),
                    req("modality", Type::Text),
                    req("orientation", Type::Text),
                ],
                Level::Stack,
                vec![
                    col("orientation_confidence", Type::Double),
                    req("n_instances", Type::Int),
                    req("first_batch_id", Type::Int),
                ],
            ),
        )
        .unique(&["series_id", "stack_index"])
        .unique(&["series_id", "stack_key"]),
        Table::new(
            "instance",
            with_catalogue(
                vec![
                    col("id", Type::Id),
                    req("sop_instance_uid", Type::Text),
                    req("series_id", Type::Int),
                    col("stack_id", Type::Int),
                ],
                Level::Instance,
                vec![
                    col("source_file_id", Type::Int),
                    req("first_batch_id", Type::Int),
                ],
            ),
        )
        .unique(&["sop_instance_uid"])
        .index(&["series_id"])
        .index(&["stack_id"]),
        // Record 37 S8: which frames of an enhanced multi-frame instance are
        // in which stack. One row per stack of a file whose frames held more
        // than one; a file whose frames are all in one stack has none, since
        // its instance row already names that stack.
        Table::new(
            "instance_frame",
            vec![
                col("id", Type::Id),
                req("instance_id", Type::Int),
                req("stack_id", Type::Int),
                // How many frames of the instance are in the stack.
                req("n_frames", Type::Int),
                req("first_frame", Type::Int),
                // The frames, counting from one, as ranges: `1-4,9,12-20`.
                req("frames", Type::Text),
                req("first_batch_id", Type::Int),
            ],
        )
        .unique(&["instance_id", "stack_id"])
        .index(&["stack_id"]),
        // The fingerprint of Wave 2 (`docs/specs/wave2-fingerprint-and-classify.md`,
        // §4.2): the join a classifier would otherwise do per stack, materialized
        // and typed. It holds what is true of the file; what is true of MRI is in
        // a pack, so there are no flags here and the text is folded but not
        // rewritten.
        Table::new(
            "stack_fingerprint",
            vec![
                col("id", Type::Id),
                req("stack_id", Type::Int),
                req("series_id", Type::Int),
                req("study_id", Type::Int),
                req("subject_id", Type::Int),
                req("modality", Type::Text),
                // folded text: NFKC, whitespace collapsed, case kept, because a
                // pack's first normalizer step is a case-sensitive removal
                col("text_series_description", Type::Text),
                col("text_protocol_name", Type::Text),
                col("text_sequence_name", Type::Text),
                col("text_body_part", Type::Text),
                col("text_series_comments", Type::Text),
                col("text_image_comments", Type::Text),
                col("text_all", Type::Text),
                col("text_contrast", Type::Text),
                // Wave 4b §11.3: the same eight, folded and lower-cased
                // (NFKC plus Unicode lowercase), so that `contains` and
                // `starts_with` compare the same way on both backends
                // instead of SQLite's ASCII LIKE against Postgres's exact
                // one. A pack never reads these; the compiler does.
                col("text_series_description_ci", Type::Text),
                col("text_protocol_name_ci", Type::Text),
                col("text_sequence_name_ci", Type::Text),
                col("text_body_part_ci", Type::Text),
                col("text_series_comments_ci", Type::Text),
                col("text_image_comments_ci", Type::Text),
                col("text_all_ci", Type::Text),
                col("text_contrast_ci", Type::Text),
                // the multi-valued fields as read; a parser tokenizes them
                col("image_type", Type::Text),
                col("scanning_sequence", Type::Text),
                col("sequence_variant", Type::Text),
                col("scan_options", Type::Text),
                col("image_orientation_patient", Type::Text),
                // physics
                col("echo_time", Type::Double),
                col("repetition_time", Type::Double),
                col("inversion_time", Type::Double),
                col("flip_angle", Type::Double),
                col("echo_train_length", Type::Int),
                col("echo_numbers", Type::Text),
                // The shell, not the raw element: the values are per image
                // now (§6), and a rule that compares this compares a number.
                col("diffusion_b_value", Type::Double),
                col("magnetic_field_strength", Type::Double),
                col("slice_thickness", Type::Double),
                col("spacing_between_slices", Type::Double),
                col("number_of_averages", Type::Double),
                col("pixel_bandwidth", Type::Text),
                // shape
                col("mr_acquisition_type", Type::Text),
                req("orientation", Type::Text),
                col("orientation_confidence", Type::Double),
                req("n_instances", Type::Int),
                req("stack_index", Type::Int),
                col("signature", Type::Text),
                req("stacks_in_series", Type::Int),
                // Why this stack's series split, when it did: v0's stack key
                // (`sort/stack_key.py`), which its own classifier reads for
                // three flags and never receives. Null for a single-stack
                // series.
                col("split_reason", Type::Text),
                col("rows", Type::Int),
                col("columns", Type::Int),
                col("pixel_spacing", Type::Text),
                // Wave 4b §11.2, H6: the two numbers of the raw spacing
                // string, written by the fingerprint so no query splits text.
                col("pixel_spacing_row", Type::Double),
                col("pixel_spacing_col", Type::Double),
                col("fov_x", Type::Double),
                col("fov_y", Type::Double),
                col("aspect_ratio", Type::Double),
                // Record 37 S1: what the stack covers. Rows, columns, the
                // spacings and the thickness say what one slice looks like;
                // nothing said how many slices there were nor how far they
                // reached, and on a real archive the slice count is the
                // commonest single difference between two stacks that
                // otherwise share everything. `coverage_source` says which
                // evidence answered, so an unmeasured coverage reads as
                // unmeasured rather than as zero. The acquisition matrix is
                // the rest of the geometry, read from the series.
                col("n_slices", Type::Int),
                col("slice_span_mm", Type::Double),
                col("coverage_source", Type::Text),
                col("acquisition_matrix", Type::Text),
                // Record 37 S3: which coil received the signal. A series is
                // already split into one stack per coil, so the digest reads
                // the value, uses it to decide that these are two stacks, and
                // then keeps it nowhere a classifier or a name can reach: the
                // engine manufactured a difference it could not say. From the
                // stack's own row and never the series', because the series
                // holds one of the coils its stacks were split over.
                col("receive_coil_name", Type::Text),
                // Record 38 S2: what a repeat is compared on that the row did
                // not hold. The centre of the slice positions along the slice
                // normal, because two stations of one prescription agree on
                // the count and the extent and differ only in place. The
                // earliest acquisition date and time of the stack's images,
                // because a rescan is made at its own moment and `run-`
                // follows that order, then the series number. The gradient
                // directions the stack played, because readout-segmented
                // diffusion stored one series per direction is alike in
                // everything else. And the temporal position of the series
                // and how many there are, because a dynamic stored one series
                // per time point is too.
                col("slice_centre_mm", Type::Double),
                // The same centre in three dimensions, the midpoint of the
                // extremes of the images' ImagePositionPatient, because the
                // stations of a sagittal spine are displaced in the plane of
                // their slices and share every SliceLocation.
                col("centre_x_mm", Type::Double),
                col("centre_y_mm", Type::Double),
                col("centre_z_mm", Type::Double),
                col("earliest_acquisition_date", Type::Date),
                col("earliest_acquisition_time", Type::Time),
                col("series_number", Type::Int),
                col("dwi_gradients", Type::Text),
                col("temporal_position", Type::Int),
                col("temporal_positions", Type::Int),
                // Which derivation wrote the row. The fingerprint is a cache
                // of the registry's own columns, so a build that learned a
                // new fact has to rewrite what an older one left: a row
                // whose revision is not the current one is stale however
                // many instances its stack still has.
                col("fingerprint_revision", Type::Int),
                // provenance
                col("manufacturer", Type::Text),
                col("manufacturer_model_name", Type::Text),
                col("station_name", Type::Text),
                col("implementation_class_uid", Type::Text),
                col("implementation_version_name", Type::Text),
                // Wave 3 §6: worked out, not read, and beside the measured
                // column rather than over it. v0 writes each of these back
                // into the column it was inferred from, so a guess one run
                // made is a measurement the next run reads.
                col("field_strength_tesla", Type::Double),
                col("field_strength_normalized", Type::Double),
                col("field_strength_unit", Type::Text),
                col("acquisition_type_filled", Type::Text),
                col("acquisition_type_source", Type::Text),
                col("image_role", Type::Text),
                // Wave 3 §6, from the per-image diffusion values: the shell,
                // every shell, the anatomical phase-encoding direction, the
                // gradient count, and which kind of evidence answered each.
                col("dwi_b_value", Type::Double),
                col("dwi_b_values", Type::Text),
                col("dwi_b_value_source", Type::Text),
                col("dwi_pe_direction", Type::Text),
                col("dwi_pe_direction_source", Type::Text),
                col("dwi_directions", Type::Int),
                col("dwi_directions_source", Type::Text),
                // The 2026-09-28 sequence research: PulseSequenceName
                // (0018,9005) from the series, which Siemens XA writes where
                // it leaves SequenceName empty.
                col("pulse_sequence_name", Type::Text),
                // Record 53 S1: the SOP class, and the mechanism attributes
                // of the MR Pulse Sequence module an enhanced MR object
                // writes (the deep research's cases 16 and 22).
                col("sop_class_uid", Type::Text),
                col("echo_pulse_sequence", Type::Text),
                col("multiple_spin_echo", Type::Text),
                col("echo_planar_pulse_sequence", Type::Text),
                col("steady_state_pulse_sequence", Type::Text),
                col("phase_contrast", Type::Text),
                col("time_of_flight_contrast", Type::Text),
                col("arterial_spin_labeling_contrast", Type::Text),
                col("geometry_of_k_space_traversal", Type::Text),
                col("segmented_k_space_traversal", Type::Text),
                col("spoiling", Type::Text),
                col("inversion_recovery", Type::Text),
                // The ImageType Philips writes per frame of an enhanced MR
                // object in (2005,140F), from the stack's own row: its third
                // and fourth values name a Dixon part (W, F, IP or OP).
                col("private_frame_image_type", Type::Text),
                // The 2026-10-03 fingerprint fields. AngioFlag (0018,0025)
                // and AcquisitionContrast (0008,9209) from the MR series;
                // how fast a dynamic series samples, from TemporalResolution
                // (0020,0110) where the series writes one above nought and
                // otherwise from when the images at one slice position were
                // acquired, in milliseconds, and which of the two answered;
                // the directionality the stack's images write in
                // DiffusionDirectionality (0018,9075), every distinct value;
                // and how the series stores its pixels.
                col("angio_flag", Type::Text),
                col("acquisition_contrast", Type::Text),
                col("temporal_resolution", Type::Double),
                col("temporal_resolution_source", Type::Text),
                col("diffusion_directionality", Type::Text),
                col("photometric_interpretation", Type::Text),
                col("samples_per_pixel", Type::Int),
                // what made it
                req("job_id", Type::Int),
                req("epoch", Type::Int),
            ],
        )
        .unique(&["stack_id"])
        .index(&["series_id"])
        .index(&["modality"])
        // Wave 4b §11.4: a session-to-stack or subject-to-stack set is not
        // measurable at the reference scale without these.
        .index(&["study_id"])
        .index(&["subject_id"]),
        // What a pack decided, and what made it decide
        // (`docs/specs/wave2-fingerprint-and-classify.md`, §8).
        //
        // The axes are the pack's and not the engine's, so they are rows and
        // not columns: the registry stores what a pack says without knowing
        // what any of it means, which is what lets a modality be added
        // without touching this file (§13, slice 8).
        // Wave 4c §6.6: an overlay as a registry object, proposed with the
        // rehearsal that justified it and adopted by a reclassify job. The
        // document is the overlay as written (buckets, cases, scope); the
        // pack directory stays where an adopted one is exported to, by a
        // command.
        Table::new(
            "overlay",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("version", Type::Text),
                req("pack", Type::Text),
                req("author", Type::Text),
                req("author_kind", Type::Text),
                col("actor", Type::Json),
                req("scope", Type::Json),
                req("status", Type::Text),
                req("document", Type::Json),
                col("tried", Type::Json),
                col("why", Type::Text),
                req("created_at", Type::Timestamp),
                col("decided_at", Type::Timestamp),
                col("decided_by", Type::Text),
                col("review_item", Type::Int),
                col("job_id", Type::Int),
            ],
        )
        .unique(&["name", "version"])
        .index(&["status"]),
        // Wave 5 §12.5 and §10.2: a place is a named location with a role
        // and the guarantees behind it. Every path the engine takes is
        // bound to a place by role rather than typed; the rules of §10.2
        // are checked at the doors against these rows. `guarantees` is what
        // the operator declared, `probed` what the engine measured.
        Table::new(
            "place",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("role", Type::Text),
                req("path", Type::Text),
                req("guarantees", Type::Json),
                col("probed", Type::Json),
                col("probed_at", Type::Timestamp),
                req("created_at", Type::Timestamp),
                col("updated_at", Type::Timestamp),
                col("retired_at", Type::Timestamp),
                // How what comes in through a source is handled, as the
                // operator declared it: whether it arrives identified, and
                // what a release does to it on the way out.
                col("handling", Type::Json),
                // Record 26: the dataset a source place is. What arrives
                // (identified, deidentified, coded), the two trees under the
                // path (the originals the pseudonymiser reads and the
                // pseudonymised tree the registry reads, or the folder itself
                // as `.`), the identity rule, what an unmapped identifier
                // does (hold, code), the cohort every digest feeds, the tag
                // lists and what becomes of the originals. Null on any other
                // role; `place::dataset_of` reads it whole.
                col("dataset", Type::Json),
                // Record 56 section 3: a dataset whose headers are damaged
                // or foreign (stripped names, another site's anonymised
                // export, another language). The flag in force, {damaged,
                // why, by, at}, and beside it `person`, a person's word,
                // which wins, and `signs`, what the signs read at the end of
                // the dataset's last sort with their thresholds (record 55,
                // ruling 31 (c)). The flag alone is a person's, as an engine
                // before the signs were kept wrote it. Null: neither, and
                // the signs are read when asked.
                col("headers", Type::Json),
            ],
        )
        .unique(&["name"])
        .index(&["role"]),
        // Record 26 §3 and §4: every file of a dataset's originals as the
        // pseudonymiser last saw it, one row per file, so a run resumes by
        // size and modification time, a held file waits for its map with
        // nothing but its shape and a keyed lookup here, and a page counts
        // what was written, held and refused. Never a name, never an
        // identifier in the clear.
        Table::new(
            "pseudonym_file",
            vec![
                col("id", Type::Id),
                // The dataset, a source place, whose originals hold the file.
                req("place_id", Type::Int),
                // The file's path under the originals tree, and its
                // directory part, so a run reads its records one directory
                // at a time as the digest reads `source_file`.
                req("path", Type::Text),
                col("dir", Type::Text),
                // Its size and modification time as last read, in
                // nanoseconds since the epoch as `source_file` keeps them; a
                // file with both unchanged is not read again.
                req("size", Type::Int),
                req("mtime", Type::Int),
                // written: a pseudonymised copy is in the anon tree;
                // unchanged: the copy from before still stands; held: the
                // linkage store does not know its identifier and the
                // dataset holds; refused: the file could not be read or
                // written, with the reason on the job.
                req("state", Type::Text),
                // Of a held file: the shape of its identifier, digits as 9
                // and letters as A, which a review item groups by.
                col("shape", Type::Text),
                // The keyed lookup of the identifier, as the linkage store
                // keys it, so that a map naming the identifier releases the
                // file without the identifier being kept here.
                col("lookup", Type::Bytes),
                // The identifier sealed under the registry's key, for the
                // reveal door alone: read at detail sensitive and audited.
                col("sealed", Type::Bytes),
                // The id type the rule read the identifier as.
                col("id_type", Type::Text),
                // Where the copy was written under the anon tree, its size
                // and its digest, hashed while writing.
                col("out_path", Type::Text),
                col("out_size", Type::Int),
                col("digest", Type::Text),
                // The digest of the original itself, hashed while the run
                // read it (lab 26d, finding 2). The copy is proved by
                // content and the original was proved by two numbers
                // anything may set, so a file changed in place under its own
                // modification time passed as verified and a purge destroyed
                // it. A purge proves each original by this digest, read from
                // the file at the moment it removes it; a row without one
                // cannot be proved and is refused.
                col("original_digest", Type::Text),
                // The pseudonymise batch that last touched the row.
                col("batch_id", Type::Int),
                req("first_seen", Type::Timestamp),
                col("written_at", Type::Timestamp),
                // When a map released a held file.
                col("released_at", Type::Timestamp),
                // 1 when a person asked for the held file to be coded
                // anyway, from the identifier under the key; 0 otherwise.
                req("code_anyway", Type::Int),
                // Wave 7a §5.4: a file whose subject is known but has no
                // value of the id type the dataset writes into PatientID is
                // held with its subject and that type, and released when
                // the subject has one.
                col("subject_id", Type::Int),
                col("wants_type", Type::Text),
            ],
        )
        .unique(&["place_id", "path"])
        .index(&["place_id", "dir"])
        // 2026-10-17 (migration 106): the subjects a place's copies carry
        // read from the index a subject at a time, where the place and the
        // state alone were indexed before
        .index(&["place_id", "state", "subject_id"]),
        Table::new(
            "classification",
            vec![
                col("id", Type::Id),
                req("stack_id", Type::Int),
                // Which pack judged it, and under which overlay. This is the
                // column that turns a re-classification from a blind
                // overwrite into a diff (§5.2).
                req("pack", Type::Text),
                req("pack_version", Type::Text),
                req("contract", Type::Int),
                col("overlay", Type::Text),
                req("job_id", Type::Int),
                req("epoch", Type::Int),
                // How many review items this stack's verdict raised.
                req("review_items", Type::Int),
                // Record 55 H3: what the sort decided without asking anybody,
                // as one document (who beat whom where the pack's ranking
                // decided, the answers below the pack's threshold, the axes
                // no rule answered, the split note, the equal-rank
                // disagreements), and how many equal-rank disagreements the
                // stack holds.
                col("notes", Type::Json),
                col("disagreements", Type::Int),
            ],
        )
        .unique(&["stack_id"])
        .index(&["pack", "pack_version"]),
        Table::new(
            "classification_axis",
            vec![
                col("id", Type::Id),
                req("stack_id", Type::Int),
                req("axis", Type::Text),
                // One value per row (Wave 4a §6.1, fault 4): a single-valued
                // axis has one row, a multi-valued one has a row per value,
                // and an axis decided to nothing has one row with no value.
                // Wave 2 stored several values comma-joined, as v0 did, which
                // is why a role match was four LIKE patterns.
                col("value", Type::Text),
                req("confidence", Type::Double),
                req("tier", Type::Text),
            ],
        )
        .unique(&["stack_id", "axis", "value"])
        .index(&["axis", "value"]),
        // One row a stack, what a question reads of every stack of a set
        // (`crate::stack_axis`). The axes are a read model of
        // `classification_axis` that every writer of it keeps in the same
        // transaction: `axes` is one object, each axis with the array of
        // its values, and `excluded` is 1 where the pack ruled the stack
        // out, the few rows the partial key lists. The stack's series,
        // whether it has a fingerprint and the fingerprint columns a
        // question filters stacks on are kept by triggers on `stack` and
        // `stack_fingerprint` (schema 119). A stack set is read from
        // here, one row a stack, where it was a join of the stack, its
        // fingerprint and a lookup per axis.
        Table::new(
            "stack_axis",
            vec![
                req("stack_id", Type::Int),
                req("axes", Type::Json),
                req("excluded", Type::Int),
                col("series_id", Type::Int),
                req("fingerprinted", Type::Int),
                col("acquisition_type_filled", Type::Text),
                col("mr_acquisition_type", Type::Text),
                col("pixel_spacing_row", Type::Double),
                col("pixel_spacing_col", Type::Double),
                col("slice_thickness", Type::Double),
            ],
        )
        .keyed_by("stack_id")
        .index(&["series_id"])
        .unique_where("excluded", &["stack_id"], "excluded = 1"),
        // The acquisition family of each stack that is in one (schema 120):
        // SyMRI's, an SWI's, a mix sequence's or STAGE's, as the one
        // reading of it says (`nils_classify::family::acquisition_family`:
        // the routes' evidence, the decisions in force over it, the
        // provenance). A stack in no family has no row. The reading itself
        // fills the table and keeps beside it, in the registry's meta, a
        // mark of what it was built from; it is made again where the mark
        // moved, before a question reads it (`nils_classify::family::refresh`).
        // Nothing else writes it, and nothing here is the place of truth.
        Table::new(
            "stack_family",
            vec![req("stack_id", Type::Int), req("family", Type::Text)],
        )
        .keyed_by("stack_id")
        .index(&["family"]),
        // The ID types each subject holds an ID of (schema 121): one row a
        // subject and type, the type by its name, never a value, a lookup
        // or a ciphertext. The linkage store is the place of truth, on a
        // connection and, on SQLite, in a file of its own, so a question
        // cannot join it; this table is what the ask reads (`id_types`) and
        // the catalog counts. It is made again for a subject wherever the
        // linkage store files, moves or removes its identities
        // (`crate::subject_types`), and whole once after the update.
        Table::new(
            "subject_id_type",
            vec![
                col("id", Type::Id),
                req("subject_id", Type::Int),
                req("id_type", Type::Text),
            ],
        )
        .unique(&["subject_id", "id_type"])
        .index(&["id_type"]),
        Table::new(
            "classification_evidence",
            vec![
                col("id", Type::Id),
                req("stack_id", Type::Int),
                req("axis", Type::Text),
                req("value", Type::Text),
                req("tier", Type::Text),
                req("confidence", Type::Double),
                req("rule_set", Type::Text),
                req("rule", Type::Text),
                req("source", Type::Text),
                col("matched", Type::Text),
                // A pass wrote this, and against which named reference. Null
                // when a rule did, which is most of the time.
                col("pass", Type::Text),
                col("reference", Type::Text),
                // Or a person, an agent or a model did (§10.1), and which one.
                // Null when a rule or a pass did. A value a model produced may
                // not sit where a rule's answer belongs and look the same.
                col("author", Type::Text),
                col("author_kind", Type::Text),
                // Record 42 S1: the registered model a model's answer came
                // from, and the campaign an answer was given in. Null when
                // neither.
                col("model_id", Type::Int),
                col("campaign_id", Type::Int),
            ],
        )
        .index(&["stack_id"]),
        // Record 41, S2: every rule's vote, and not only the one the
        // evidence cites. A voter is one clause of one rule of a pack, for
        // one axis its rule writes, numbered once per pack version, so that
        // a stack's votes are one short list of numbers and values rather
        // than a row per vote: the MRI pack's corpus hears seven clauses a
        // stack, which is a few million rows over an archive.
        Table::new(
            "classification_voter",
            vec![
                col("id", Type::Id),
                req("pack", Type::Text),
                req("pack_version", Type::Text),
                req("rule_set", Type::Text),
                req("rule", Type::Text),
                // The clause's place in its rule, from 0.
                req("clause", Type::Int),
                req("axis", Type::Text),
                req("tier", Type::Text),
                // 1 where the clause only restates another axis (record 41,
                // S3): a schema implication, not a witness.
                req("restates", Type::Int),
            ],
        )
        .unique(&[
            "pack",
            "pack_version",
            "rule_set",
            "rule",
            "clause",
            "axis",
            "tier",
        ]),
        Table::new(
            "classification_vote",
            vec![
                col("id", Type::Id),
                req("stack_id", Type::Int),
                // `class` or `disposition`: the second phase is decided after
                // the passes and replaces its own votes alone.
                req("phase", Type::Text),
                // A JSON array of `[voter, value]` pairs, in the order the
                // rules were heard; the value is what a row would store, the
                // empty string where the rule decides the axis to nothing.
                req("votes", Type::Text),
            ],
        )
        .unique(&["stack_id", "phase"]),
        // A person's or an agent's verdict, which outranks a rule and
        // survives a re-classification (C15, D7).
        Table::new(
            "decision",
            vec![
                col("id", Type::Id),
                // What it applies to: stack, series, subject or origin.
                req("scope", Type::Text),
                req("ref", Type::Text),
                req("axis", Type::Text),
                col("value", Type::Text),
                req("actor", Type::Text),
                // Wave 3 §10.1: whether a person, an agent or a model made
                // it, and for a model which version. In the live v0 archive
                // 4,692 body parts are an image model's predictions committed
                // through its QC into the classifier's own column with nothing
                // to mark them; they are discoverable only because v0's
                // keyword classifier happens to disagree.
                req("author_kind", Type::Text),
                col("author_version", Type::Text),
                // Wave 4c §5.5: the actor object beside the author.
                col("actor_detail", Type::Json),
                col("why", Type::Text),
                req("decided_at", Type::Timestamp),
                // Wave 4a §10.2: a staged decision is written but not in
                // force until committed; the epoch at staging is the drift
                // signature a commit checks.
                col("staged_at", Type::Timestamp),
                col("committed_at", Type::Timestamp),
                col("epoch_staged", Type::Int),
                // A decision a later person withdrew stays, and stops
                // applying: nothing about a human's judgement is deleted.
                col("withdrawn_at", Type::Timestamp),
                // Record 42 S1: the registered model that answered, when the
                // author is a model (D15); the campaign the answer closed;
                // and who put it in force, which for a staged answer is the
                // person who committed it and not its author.
                col("model_id", Type::Int),
                col("campaign_id", Type::Int),
                col("committed_by", Type::Text),
                // Record 55 D6 (spec §11.4): 1 where the value was given
                // blind (before any suggestion showed), 0 where it was
                // not; null for a decision from before the mark, or one no
                // person answered. Only a blind answer becomes a training
                // label. The seconds the answer took, where measured, and
                // the question's mode.
                col("blind", Type::Int),
                col("seconds", Type::Double),
                col("mode", Type::Text),
                // Record 56 §5.2 (2026-10-15): the rules' answer on the axis
                // as the person saw it when they decided ("" where the
                // rules gave none); null where it was not in view. A sort
                // asks about the decision again only when the rules' answer
                // has moved from it.
                col("rules_in_view", Type::Text),
            ],
        )
        .index(&["scope", "ref", "axis"]),
        // Wave 3 §10: which stack stands for a session's role. One row per
        // role and occasion, and the stacks it names in `pick_stack`.
        //
        // Not an axis, because it is not a property of a stack: the same
        // stack is the session's main T1w or not depending on what else the
        // session holds. And not derived on read either, because it is a
        // decision with evidence and a person may overrule it.
        Table::new(
            "pick",
            vec![
                col("id", Type::Id),
                req("model", Type::Text),
                req("role", Type::Text),
                req("subject_id", Type::Int),
                // The occasion, as the day it opened. A session has no id
                // because it is derived from a scheme (§5), so a pick names
                // the scheme it was made under and the day it names.
                req("session_day", Type::Date),
                req("scheme", Type::Text),
                // Wave 4b §7: the digest of the scheme's definition when the
                // pick was made, so a `picked` predicate can tell a renamed
                // scheme from a redefined one.
                col("scheme_digest", Type::Text),
                col("score", Type::Double),
                // How far ahead of the next candidate, as a fraction. Zero is
                // a tie, and a tie is reported rather than settled by row
                // order.
                col("margin", Type::Double),
                col("runner_up_score", Type::Double),
                // `too_close`, `rare`, `nothing_eligible`, comma-joined.
                col("borders", Type::Text),
                // The component scores, and what each read to get there.
                col("parts", Type::Json),
                // Every candidate and its score: what the alternatives were.
                col("considered", Type::Json),
                // The population the cohort-relative components were scored
                // against. v0 computes the same numbers and records none of
                // them, so its picks cannot be reproduced from what is stored.
                req("reference", Type::Text),
                req("pack", Type::Text),
                req("pack_version", Type::Text),
                // Who made it (§10.1). An automatic pick is an agent's.
                req("actor", Type::Text),
                req("author_kind", Type::Text),
                col("author_version", Type::Text),
                col("job_id", Type::Int),
                req("decided_at", Type::Timestamp),
                // A pick a person overruled stays and stops applying.
                col("withdrawn_at", Type::Timestamp),
                // Record 42 S1: the registered model and the campaign, as on
                // a decision.
                col("model_id", Type::Int),
                col("campaign_id", Type::Int),
                // Record 42 S3: why a person picked, in their words, and who
                // withdrew a pick. A run's own pick has no why: its parts
                // are the reason.
                col("why", Type::Text),
                col("withdrawn_by", Type::Text),
                // The person's pick that stopped this run's pick from
                // applying. Withdrawing that person's pick lets it apply
                // again, so a person's mistake is undone without a new run.
                col("overruled_by", Type::Int),
                // Record 55, decision 6 (the main-scans study, section 4):
                // the scope a pick belongs to, a `dataset` or a `cohort` and
                // its id, both null for the pack's; and the version of the
                // scope's rules it was made with (1 is the pack's defaults).
                // A run writes and replaces the run picks of its own scope.
                col("rules_scope_kind", Type::Text),
                col("rules_scope_id", Type::Int),
                col("rules_version", Type::Int),
            ],
        )
        .index(&["role", "subject_id", "session_day"]),
        // Record 42 S2 (D15): a model whose answers become registry facts,
        // identified by the digest of its canonical artifact and described
        // by its card (`contracts/model/v1`). Registered, admitted by a check
        // that passed, promoted, retired (record 55 D4: several per task and
        // slot, one of them chosen, `model_choice`); nothing is
        // deleted, because a retired model still names what it decided.
        Table::new(
            "model",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("version", Type::Text),
                // encoder, head, pass or segmenter
                req("kind", Type::Text),
                // sha256:<hex> of the canonical artifact: the identity
                req("digest", Type::Text),
                // what it answers, such as axis:body_part, and where: site,
                // or cohort:<name> (record 42 R4)
                req("task", Type::Text),
                req("slot", Type::Text),
                req("state", Type::Text),
                // the card as it was registered, kept whole; since record 55
                // ruling 31 (a) it may gain the claims it lacked (the label
                // set it was trained on, its tested claims, its speed), each
                // addition a claims_added event holding what was added
                req("card", Type::Json),
                // a head names the encoder whose features it reads; the
                // first of them, when it reads several (model_encoder)
                col("encoder_model_id", Type::Int),
                // the digest of the label set it was fitted on (C7)
                col("trained_on", Type::Text),
                col("pack_version", Type::Text),
                // the check that admitted it, or the last one that failed
                // while it was registered
                col("gate", Type::Json),
                req("registered_by", Type::Text),
                req("registered_at", Type::Timestamp),
                col("admitted_by", Type::Text),
                col("admitted_at", Type::Timestamp),
                col("promoted_by", Type::Text),
                col("promoted_at", Type::Timestamp),
                col("retired_by", Type::Text),
                col("retired_at", Type::Timestamp),
                // the review item a person accepted to promote it
                col("review_item", Type::Int),
                // the job that fitted it, when a job did
                col("job_id", Type::Int),
                // Whether the label set `trained_on` names is held at the
                // training site, not in this registry (a foreign claim,
                // 2026-10-30): the digest is kept as the card wrote it and
                // nothing is checked against the set. Null on a row from
                // before, which was registered on a set this registry holds.
                col("trained_on_foreign", Type::Bool),
            ],
        )
        .unique(&["digest"])
        .unique(&["name", "version"])
        .index(&["task", "slot", "state"]),
        // Every transition of a model, with who and when: the lifecycle's
        // own record beside the audit row (`contracts/model/v1`).
        Table::new(
            "model_event",
            vec![
                col("id", Type::Id),
                req("model_id", Type::Int),
                // registered, admitted, admission_failed, promoted, retired,
                // chosen, unchosen (record 55 D4), claims_added (record 55
                // ruling 31 (a))
                req("transition", Type::Text),
                req("principal", Type::Text),
                req("at", Type::Timestamp),
                col("detail", Type::Json),
            ],
        )
        .index(&["model_id"]),
        // Record 55 D4: the model a site chose for a task and slot, as a
        // history: the newest row of a task and slot is the choice in force,
        // and a row with no model sends it back to the default (the model a
        // recorded certificate names). Nothing is deleted.
        Table::new(
            "model_choice",
            vec![
                col("id", Type::Id),
                req("task", Type::Text),
                req("slot", Type::Text),
                // none: back to the default
                col("model_id", Type::Int),
                req("chosen_by", Type::Text),
                req("chosen_at", Type::Timestamp),
                col("why", Type::Text),
            ],
        )
        .index(&["task", "slot"]),
        // Record 55 D3 and record 56 (spec §11.1): System 1's answer on a
        // stack and axis, a second opinion beside the rules' and never a
        // decision: its value, its calibrated probability, the rules'
        // reliability on that header, and the fields that mattered most.
        // A newer run of a model writes newer rows; the newest is read.
        Table::new(
            "opinion",
            vec![
                col("id", Type::Id),
                req("stack_id", Type::Int),
                req("axis", Type::Text),
                req("model_id", Type::Int),
                col("run_id", Type::Int),
                // a value, values joined by a comma for a multi-valued axis,
                // or null for "no value here"
                col("value", Type::Text),
                req("p", Type::Double),
                col("reliability", Type::Double),
                // [{field, effect}], each field's effect measured by
                // leaving it out, largest first
                col("fields", Type::Json),
                col("probabilities", Type::Json),
                col("note", Type::Text),
                // 1 where the model said how it read the rules' answer, and
                // that reading (record 55 D3, after D2): what the gate and
                // the suggestions compare its answer with
                col("rules_read", Type::Int),
                col("rules_value", Type::Text),
                req("created_at", Type::Timestamp),
            ],
        )
        .index(&["stack_id", "axis"])
        .index(&["model_id"]),
        // Record 55 D3 (spec §11.2): a round is a pair of a rules version
        // and a System 1 version (none until one is chosen); a new rules
        // release or a new chosen model starts a new one, and the gate's
        // thresholds, as the model's card set them, belong to the pair.
        Table::new(
            "review_round",
            vec![
                col("id", Type::Id),
                req("pack", Type::Text),
                req("pack_version", Type::Text),
                col("model_id", Type::Int),
                // {axis: {lambda1, lambda2}} from the card, frozen here
                col("gate", Type::Json),
                // whether a recorded certificate named the model when the
                // round began (record 56: its gate waits for D2)
                col("confirmed", Type::Int),
                req("started_at", Type::Timestamp),
                req("started_by", Type::Text),
            ],
        )
        .index(&["pack", "pack_version"]),
        // Record 56 section 3 (spec §11.2): the gate's outcome on a stack
        // and axis of a dataset flagged as having damaged headers: accepted
        // (both authors recorded: the round names the rules' version and
        // System 1's model), disagree or unsure (a review question).
        Table::new(
            "gate_outcome",
            vec![
                col("id", Type::Id),
                req("round_id", Type::Int),
                req("stack_id", Type::Int),
                req("axis", Type::Text),
                req("outcome", Type::Text),
                col("rules_value", Type::Text),
                col("model_value", Type::Text),
                col("p", Type::Double),
                col("reliability", Type::Double),
                col("review_item", Type::Int),
                req("at", Type::Timestamp),
            ],
        )
        .unique(&["round_id", "stack_id", "axis"])
        .index(&["stack_id"]),
        // Record 55 D6 (spec §11.4): a blind-first question's provisional
        // answer, given before the suggestions showed, with the time it
        // took; the suggestions show to that person only after one.
        Table::new(
            "review_provisional",
            vec![
                col("id", Type::Id),
                req("item_id", Type::Int),
                req("principal", Type::Text),
                // {value} or {values: {axis: value}}, as the apply door
                // takes it
                req("answer", Type::Json),
                col("seconds", Type::Double),
                req("answered_at", Type::Timestamp),
            ],
        )
        .unique(&["item_id", "principal"]),
        // Record 55 D6: when a person first opened a review question, so
        // the time an answer took is measured by the engine.
        Table::new(
            "review_read",
            vec![
                col("id", Type::Id),
                req("item_id", Type::Int),
                req("principal", Type::Text),
                req("first_read_at", Type::Timestamp),
                // when the suggestions were first shown to the person
                col("revealed_at", Type::Timestamp),
            ],
        )
        .unique(&["item_id", "principal"]),
        // Record 55 D6 (spec §11.4): when a rater of a blind-first
        // campaign was first shown an item's suggestion, after their answer.
        Table::new(
            "campaign_reveal",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                req("principal", Type::Text),
                req("revealed_at", Type::Timestamp),
            ],
        )
        .unique(&["item_id", "principal"]),
        // Record 58 P1 (Wave 7b spec §12.3): the planted items of a verify
        // campaign, drawn from its seed when it is made. The axis, the
        // proposal's true value and the plausible wrong value shown in its
        // place are fixed when the item's proposal is first served; an item
        // never served keeps them null. Never served to a reader while the
        // campaign is open; opened at the close.
        Table::new(
            "campaign_planted",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                col("axis", Type::Text),
                col("true_value", Type::Text),
                col("wrong_value", Type::Text),
                col("served_at", Type::Timestamp),
            ],
        )
        .unique(&["campaign_id", "item_id"]),
        // Record 58 P1 (Wave 7b spec §12.5): the name an account goes by,
        // as the token that last made, claimed or answered in a campaign
        // carried it, so Results and Pace name a reader by their account's
        // name and never by the sign-in subject. The engine keeps no user
        // table; this is what its tokens told it.
        Table::new(
            "principal_name",
            vec![
                col("id", Type::Id),
                req("principal", Type::Text),
                req("name", Type::Text),
                req("seen_at", Type::Timestamp),
            ],
        )
        .unique(&["principal"]),
        // Record 55 D7 (spec §11.5): a round's blind audit draw, a seeded
        // share of its accepted stacks keyed by DICOM identity, the frame
        // it was drawn from (its size and the digest of its identities),
        // the audit campaign it is read in, and the grade of its settled
        // answers (the accepted error and its exact bound).
        Table::new(
            "audit_draw",
            vec![
                col("id", Type::Id),
                req("round_id", Type::Int),
                req("seed", Type::Text),
                req("share", Type::Double),
                req("frame_count", Type::Int),
                req("frame_digest", Type::Text),
                req("drawn", Type::Int),
                col("campaign_id", Type::Int),
                req("created_by", Type::Text),
                req("created_at", Type::Timestamp),
                col("grade", Type::Json),
                col("graded_at", Type::Timestamp),
                col("graded_by", Type::Text),
                // Record 58 P2 (Wave 7b spec §13): a draw by count reads a
                // fixed number of the stacks accepted since a time (the last
                // draw's, or one given); the settle campaign a person reads
                // in verify mode, with the seed and share of the agreements
                // it settles; and the rule review a round over the rule
                // opened.
                col("count", Type::Int),
                col("since", Type::Timestamp),
                col("settle_campaign_id", Type::Int),
                col("settle_seed", Type::Text),
                col("settle_share", Type::Double),
                col("review_campaign_id", Type::Int),
            ],
        )
        .index(&["round_id"]),
        // One stack of a draw, by its DICOM identity (the study and series
        // instance UIDs and the stack key in its series) and its id now, with
        // the rules' answer it was accepted with, frozen at the draw.
        Table::new(
            "audit_draw_stack",
            vec![
                col("id", Type::Id),
                req("draw_id", Type::Int),
                req("stack_id", Type::Int),
                req("study_uid", Type::Text),
                req("series_uid", Type::Text),
                req("stack_key", Type::Text),
                // {axis: value} the rules gave it when it was drawn
                req("accepted", Type::Json),
                // Record 58 P2: its vendor and acquisition year, frozen at
                // the draw, which the round's report counts by
                col("vendor", Type::Text),
                col("year", Type::Int),
            ],
        )
        .unique(&["draw_id", "stack_id"]),
        // Site participation (2026-11-01): one row, how this install takes
        // part: its site name, the tiers it shares as a JSON list of
        // numbers, the receiver, the path of the file its bearer key is
        // read from (never the key), the public half of the signing key
        // pair made at enable (the private half lives in the registry
        // home, never here), whether the counts go by themselves, and who
        // turned it on when. Default closed: no row, nothing leaves.
        Table::new(
            "participation",
            vec![
                col("id", Type::Id),
                req("site", Type::Text),
                req("tiers", Type::Json),
                col("receiver", Type::Text),
                col("key_file", Type::Text),
                req("public_key", Type::Text),
                req("auto", Type::Int),
                req("enabled_at", Type::Timestamp),
                req("enabled_by", Type::Text),
                // {tier: {digest, at}}: the newest preview of each tier,
                // which a send of that digest needs on record
                col("previewed", Type::Json),
            ],
        ),
        // Every send, tried or made: the tier, the sha256 of the body as
        // sent, its size, when and by whom, to which receiver, the receipt
        // it answered or the error's words, and when the document it sent
        // was previewed.
        Table::new(
            "participation_send",
            vec![
                col("id", Type::Id),
                req("tier", Type::Int),
                req("digest", Type::Text),
                req("bytes", Type::Int),
                req("sent_at", Type::Timestamp),
                req("sent_by", Type::Text),
                req("receiver", Type::Text),
                col("receipt", Type::Text),
                col("error", Type::Text),
                col("previewed_at", Type::Timestamp),
                col("draw_id", Type::Int),
            ],
        )
        .index(&["tier"]),
        // Record 43: every encoder a head reads, in the order it
        // concatenates their features. A small table rather than a list
        // in the model row, so that the heads a new encoder makes stale are
        // one read; `model.encoder_model_id` keeps the first.
        Table::new(
            "model_encoder",
            vec![
                col("id", Type::Id),
                req("model_id", Type::Int),
                req("encoder_model_id", Type::Int),
                req("position", Type::Int),
            ],
        )
        .unique(&["model_id", "position"])
        .index(&["encoder_model_id"]),
        Table::new(
            "pick_stack",
            vec![
                col("id", Type::Id),
                req("pick_id", Type::Int),
                req("stack_id", Type::Int),
            ],
        )
        .index(&["pick_id"])
        .index(&["stack_id"]),
        // Record 55, decision 6 (the main-scans study, section 4): a
        // dataset's or a cohort's own main-scan rules, one row per version.
        // Version 1 is the pack's defaults and is never stored; a row is
        // never changed or deleted, so every release names rules it can
        // still read.
        Table::new(
            "pick_rules",
            vec![
                col("id", Type::Id),
                // `dataset` (a source place's id) or `cohort` (a cohort's id)
                req("scope_kind", Type::Text),
                req("scope_id", Type::Int),
                req("version", Type::Int),
                req("rules", Type::Json),
                // of the rules as stored
                req("digest", Type::Text),
                req("reason", Type::Text),
                req("author", Type::Text),
                req("created_at", Type::Timestamp),
            ],
        )
        .unique(&["scope_kind", "scope_id", "version"]),
        // Record 55, decision 6: each run of a scope's saved rules, so that
        // a scope is read only once a run of a version has finished over all
        // its subjects; until then its readers keep the version before, or
        // the pack's picks. `state` is `running`, `done` or `failed`;
        // `whole` says the run decided every subject of the scope.
        Table::new(
            "pick_rules_run",
            vec![
                col("id", Type::Id),
                req("scope_kind", Type::Text),
                req("scope_id", Type::Int),
                req("version", Type::Int),
                col("job_id", Type::Int),
                req("state", Type::Text),
                req("whole", Type::Int),
                col("error", Type::Text),
                req("started_at", Type::Timestamp),
                col("finished_at", Type::Timestamp),
            ],
        )
        .index(&["scope_kind", "scope_id", "version"]),
        // Record 42 S4: a file made from the archive that is not the archive,
        // a mask, an embedding, a pipeline's output, kept in a working place
        // (Wave 5 section 10.2) and named here by its digest. The registry
        // holds the row and the digest; the bytes are the place's.
        Table::new(
            "derivative",
            vec![
                col("id", Type::Id),
                // `mask`, `embedding`, `pyramid`, `output`.
                req("kind", Type::Text),
                // What it belongs to: `stack`, `series`, `session` or
                // `subject`, and the ids that say which. The subject is
                // filled for each of those, so a merge moves it and a
                // subject's derivatives are one read. Record 43's `run`
                // (a run's own file, seeds or a model it fitted) and record
                // 50's `model` (a registered model's artifact, kept by
                // `nils model keep`) name no subject.
                req("scope", Type::Text),
                col("stack_id", Type::Int),
                col("series_id", Type::Int),
                col("subject_id", Type::Int),
                col("session_day", Type::Date),
                // Where it lives: a place of role working, and the path
                // under it.
                req("place_id", Type::Int),
                req("path", Type::Text),
                req("bytes", Type::Int),
                req("sha256", Type::Text),
                req("media_type", Type::Text),
                // Who made it. A person's upload names the principal and who
                // acted for it; a model by its id in the model table (record
                // 42 S2), checked when the row is written; a pipeline run by
                // its id in pipeline_run (record 43 S2), null for an upload.
                col("registered_by", Type::Text),
                col("actor", Type::Json),
                col("model_id", Type::Int),
                col("run_id", Type::Int),
                // For an embedding: the preprocessing it was made under.
                col("preprocess_version", Type::Text),
                // The row this one replaces. Nothing is deleted: the old row
                // and its file stay, and a reader follows the link.
                col("supersedes_id", Type::Int),
                req("created_at", Type::Timestamp),
                col("withdrawn_at", Type::Timestamp),
                // Job type 3, check a result (record 55 H3): a mask's grid,
                // read from its file's header when it is registered, as
                // {dims, affine (4 by 4, voxel to RAS millimetres),
                // datatype}; the scan whose grid it is on; and how the two
                // are tied: `same` (voxel for voxel), `world` (another grid
                // in the scan's frame, resampled by world position) or
                // `none` (no scan known, never drawn).
                col("grid", Type::Json),
                col("grid_stack_id", Type::Int),
                col("grid_link", Type::Text),
                // The part sets the mask is read as: [{key, words, kind
                // (components, labels or whole), labels, names,
                // connectivity, note}], its parts in derivative_part.
                col("part_sets", Type::Json),
                // The status a check wrote, as a person's decision:
                // accepted, rejected, flagged or null (not checked), the
                // result-level reasons of the deciding answer, the
                // decision's id and when. `check` is a word SQL keeps for
                // itself, so the column is `check_status`; the doors call
                // it `check`.
                col("check_status", Type::Text),
                col("check_reasons", Type::Json),
                col("check_decision_id", Type::Int),
                col("checked_at", Type::Timestamp),
            ],
        )
        .index(&["stack_id"])
        .index(&["subject_id"])
        .index(&["kind"])
        .index(&["sha256"])
        .index(&["check_status"])
        .index(&["grid_stack_id"])
        // Record 43 S4: the embedding cache's key. One live embedding per
        // stack, encoder and preprocessing version; a new preprocessing
        // version is a new key, so its rows sit beside the old ones, and a
        // withdrawn row frees its key. A row with no encoder or no version
        // (one registered at the door before the cache) is outside the key.
        .unique_where(
            "embedding",
            &["kind", "stack_id", "model_id", "preprocess_version"],
            "kind = 'embedding' AND withdrawn_at IS NULL",
        ),
        // Job type 3, check a result (record 55 H3): one part of a mask,
        // computed in the mask's own grid when it is registered or by
        // `nils derivative parts`: a connected component of a lesion
        // label (`components`), or one label of a label map (`labels`).
        // `label` is the component's number or the label's value; the
        // anchor is the part's voxel nearest its centre of mass and the box
        // the world minimum and maximum of its voxels' corners, both in
        // millimetres, LPS; `position` the order along the grid scan's
        // slice direction, bottom to top. `check_status` (accepted,
        // rejected, flagged) is a person's decision, as the result's is.
        Table::new(
            "derivative_part",
            vec![
                col("id", Type::Id),
                req("derivative_id", Type::Int),
                req("part_set", Type::Text),
                req("label", Type::Int),
                col("name", Type::Text),
                req("voxels", Type::Int),
                req("volume_mm3", Type::Double),
                req("anchor_mm", Type::Json),
                req("box_mm", Type::Json),
                req("position", Type::Int),
                req("method", Type::Text),
                col("check_status", Type::Text),
                col("check_reason", Type::Text),
                col("check_decision_id", Type::Int),
            ],
        )
        .unique(&["derivative_id", "part_set", "label"])
        .index(&["derivative_id"]),
        // Wave 3 §8.5: what a release did, as rows.
        //
        // Not a workbook beside the originals under a password kept in a
        // database, which is v0's audit, and deliberately without an old-value
        // column anywhere: an audit that records what was removed is a copy of
        // the identifiers, in the registry, in clear. What a release removed is
        // recoverable from the originals by someone entitled to read them.
        // Wave 4a §4: a dataset is a name released into a root, and it is what
        // a version is a version of. Running the same name into the same root
        // makes the next version of the same tree (§8.6).
        Table::new(
            "dataset",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("root", Type::Text),
                req("created_at", Type::Timestamp),
            ],
        )
        .unique(&["name", "root"]),
        Table::new(
            "release",
            vec![
                col("id", Type::Id),
                // The dataset. Running the same name again makes the next
                // version of the same tree (§8.6).
                req("name", Type::Text),
                // And the row that says so, since Wave 4a §4.
                col("dataset_id", Type::Int),
                // `YYYY.MM.DD.N`: it sorts by component, reads as the day it
                // was made, and N separates two runs on one day.
                req("version", Type::Text),
                // The version this one was worked out against. Null for the
                // first, which is why a first release writes everything.
                col("previous_id", Type::Int),
                req("root", Type::Text),
                // Every policy, written down, because "de-identified" is not a
                // property a file can carry without saying under what rule.
                req("policy", Type::Json),
                // What the release selected, as it was asked for.
                req("selection", Type::Json),
                // The categories it applied, by name. v0's table is a menu and
                // nothing in its output says which pick was made.
                req("categories", Type::Text),
                req("session_scheme", Type::Text),
                // Which of the two layouts of §9 the tree is in, and for the
                // BIDS one the placements it chose (§9.3): a tree that does
                // not say where it put its localizers is a tree whose absence
                // of localizers means nothing.
                req("layout", Type::Text),
                // Record 37 S7: which naming mode the names were built under,
                // the standard's entities or every axis the pack declares. A
                // tree that did not say would be a tree whose names cannot be
                // reproduced, since the same registry writes two of them.
                col("naming", Type::Text),
                req("placements", Type::Json),
                // The converter it found, recorded because a tree should say
                // which converter made it (§9.6).
                col("converter", Type::Text),
                req("pack", Type::Text),
                req("pack_version", Type::Text),
                req("actor", Type::Text),
                req("started_at", Type::Timestamp),
                col("finished_at", Type::Timestamp),
                // Wave 4a §13.1: a release is never removed; it may be
                // withdrawn, with a reason, by a person.
                col("withdrawn_at", Type::Timestamp),
                col("withdrawn_by", Type::Text),
                col("withdrawn_why", Type::Text),
                req("files", Type::Int),
                req("subjects", Type::Int),
                // What a re-run did, and mostly did not do (§8.6).
                req("unchanged", Type::Int),
                req("moved", Type::Int),
                req("rewritten", Type::Int),
                req("added", Type::Int),
                req("removed", Type::Int),
                col("error", Type::Text),
                // Record 26 §13: the leaving policy of each dataset the
                // release spanned, `[{dataset, dates, uids, from}]`, beside
                // the run's own `policy`.
                col("policies", Type::Json),
                // §4.3 with record 26 §13: why this release's sessions were
                // numbered in date order rather than labelled the way its
                // scheme asked, where a dataset's declared shift moved the
                // dates. Nothing writes it since record 38 S3 removed the
                // shift; a row from before keeps its sentence and is read as
                // it stands.
                col("session_naming", Type::Text),
                // §8.4: stacks whose file said their pixels carry text, which
                // this release held, and stacks whose file would not say,
                // which it counted. The second is the number the spec asks a
                // release for by name, and `policy.on_unknown` beside it says
                // whether those stacks were written or held. Null on a run
                // that never closed and on a row written before this.
                col("burned_in", Type::Int),
                col("unjudged", Type::Int),
                // Record 42 S2: the registered models whose answers are in
                // force on the stacks of the tree, each by name, version and
                // digest. Null on a row written before this.
                col("models", Type::Json),
                // Record 43: why the tree was made. Null for a release a
                // person asked for; `run_input` for the bids input a
                // pipeline run materialised, which the history leaves out
                // unless asked (the run names it as `input_release_id`).
                col("purpose", Type::Text),
                // Record 55, decision 6: the main-scan rules whose picks the
                // release read, `{scope, version, digest}`, or the pack's
                // defaults with the pack's version. Null where it read none.
                col("pick_rules", Type::Json),
                // Whether the run was asked to stop and did, written where it
                // closes the row unfinished. Null on a row from before, which
                // is read by the stopped words in its `error`.
                col("stopped", Type::Bool),
                // Wave 7b (3.x6): the seconds the stacks it wrote spent in
                // each phase, summed over them, `{staging, conversion,
                // digest, sidecar}`. Null on a row from before, and on a
                // row whose run has not closed it.
                col("phases", Type::Json),
                // The ID types the release names its subjects by, in order,
                // as a JSON list of type names: for each subject the first
                // type it holds a kept value of gives the name after `sub-`,
                // and the subject code is the last fallback. Null on a
                // release that names every subject by its code, which is
                // every release from before.
                col("name_by", Type::Json),
            ],
        )
        .index(&["name"]),
        // What a release that names its subjects by an ID type called each
        // of them: the subject, the name written after `sub-`, the type the
        // name came from (null where the subject fell back to its code) and
        // whether a person chose the value among several. One row a subject
        // a version, written before any file is, so a result that comes back
        // under a name is linked to its subject, and a later version of the
        // same release reads the choices and does not ask again. A release
        // that names by the code alone writes none. No pair is unique: two
        // subjects merged after a release keep the two names it gave them.
        Table::new(
            "release_name",
            vec![
                col("id", Type::Id),
                req("release_id", Type::Int),
                req("subject_id", Type::Int),
                req("name", Type::Text),
                col("id_type", Type::Text),
                req("chosen", Type::Bool),
            ],
        )
        .index(&["release_id"])
        .index(&["subject_id"]),
        // The **current state** of each stack of a dataset: one row per
        // stack, updated in place, whatever the number of versions (Wave 4a
        // §4). The history is `release_move`. "What is in the tree now" is a
        // lookup; "what did version 4 do" is a query on the log; "what was in
        // version 3" is a replay of the log backwards, exact and rare.
        //
        // Wave 3 wrote a row per stack per version and a row per file per
        // version, measured at 1.4 KB of memory and of disk per file, which is
        // tens of gigabytes at the archive's size for every version.
        //
        // The content digest covers everything that decides the file's
        // **bytes** and deliberately not where it goes: keeping the place out
        // of it is what lets a move be seen as a move rather than as a
        // rewrite, and a name is a rendering of the decided axes, none of which
        // touches a byte.
        Table::new(
            "release_stack",
            vec![
                col("id", Type::Id),
                req("dataset_id", Type::Int),
                req("stack_id", Type::Int),
                // The version that last changed this row.
                req("release_id", Type::Int),
                req("content", Type::Text),
                // Where it went. A directory in the descriptive layout, where
                // a stack owns one; a directory and a file stem in BIDS, where
                // stacks share `anat/` and are told apart by their names. The
                // two together are the stack's **place**, and a change to it
                // is a move (§8.6).
                req("dir", Type::Text),
                col("stem", Type::Text),
                // Which of §9.3's routes it took, so a tree can be asked what
                // it holds and what it left out.
                req("route", Type::Text),
                // What was written: how many files, how many bytes, and one
                // digest over the files' digests, which is what a handover
                // verifies at (Wave 4a §4.3). A converted stack's files are
                // its stem plus these extensions; a DICOM stack owns its
                // directory and its files are its instances.
                req("files", Type::Int),
                req("bytes", Type::Int),
                req("digest", Type::Text),
                col("extensions", Type::Text),
            ],
        )
        .unique(&["dataset_id", "stack_id"])
        .index(&["release_id"]),
        // Where this version means to put each stack, written as the plan is
        // made and read back joined to the state, so that the five outcomes of
        // §8.6 are a join in the database and not two maps in memory. Emptied
        // when the version closes.
        Table::new(
            "release_plan",
            vec![
                col("id", Type::Id),
                req("release_id", Type::Int),
                req("stack_id", Type::Int),
                req("content", Type::Text),
                req("dir", Type::Text),
                col("stem", Type::Text),
                req("route", Type::Text),
                req("fallback_dir", Type::Text),
                col("fallback_stem", Type::Text),
                req("code", Type::Text),
                req("label", Type::Text),
            ],
        )
        .unique(&["release_id", "stack_id"]),
        // Wave 3 §11: how a dataset physically left. The archive set is part
        // of the release record, so "what did we send them, and is it still
        // intact" is a query rather than a folder somebody remembers.
        //
        // The password is not here in clear and never will be: it is derived
        // from a named key in the store, or, typed by a person, sealed under
        // the registry's key.
        Table::new(
            "handover",
            vec![
                col("id", Type::Id),
                req("release_id", Type::Int),
                // Where the archives were written, which is not where the tree
                // is: a handover leaves.
                req("root", Type::Text),
                req("strategy", Type::Text),
                req("chunk_bytes", Type::Int),
                req("level", Type::Int),
                // The key the password was derived from, by name. Knowing which
                // key opens an archive is not knowing the password.
                req("key_name", Type::Text),
                // The archiver that made it, so a set says what it needs to be
                // opened with.
                req("tool", Type::Text),
                col("par2_percent", Type::Int),
                req("actor", Type::Text),
                req("started_at", Type::Timestamp),
                col("finished_at", Type::Timestamp),
                req("archives", Type::Int),
                req("files", Type::Int),
                req("bytes", Type::Int),
                // The bytes the archives themselves take, which is what a
                // recipient has to receive.
                req("packed_bytes", Type::Int),
                col("error", Type::Text),
                // Record 55, ruling 35 (c), Nima 2026-10-16 (registry schema
                // 105): how the archives are kept closed. `made`, a password
                // of this handover alone, derived from the key named above
                // and the handover's id, never stored; `typed`, one the
                // person handing over gave, kept sealed under the registry's
                // key below and never in clear; `none`, not encrypted, with
                // the reason given; empty for a handover from before, whose
                // password is the old one of its key, shared by every
                // handover under it.
                col("password", Type::Text),
                col("password_sealed", Type::Bytes),
                col("unencrypted_why", Type::Text),
            ],
        )
        .index(&["release_id"]),
        Table::new(
            "handover_archive",
            vec![
                col("id", Type::Id),
                req("handover_id", Type::Int),
                req("ordinal", Type::Int),
                req("name", Type::Text),
                // Of the archive file, so a set can be checked without opening
                // any of it.
                req("digest", Type::Text),
                req("bytes", Type::Int),
                req("files", Type::Int),
                req("subjects", Type::Int),
                // Whether it was read back, and when. An archive nobody can
                // open is not an archive that was handed over.
                col("verified_at", Type::Timestamp),
                col("error", Type::Text),
            ],
        )
        .unique(&["handover_id", "ordinal"])
        .index(&["handover_id"]),
        // Which people are in which archive. One row per subject and archive,
        // not per file: a subject is the unit a handover packs, because a
        // recipient who has half a person has nothing.
        Table::new(
            "handover_subject",
            vec![
                col("id", Type::Id),
                req("archive_id", Type::Int),
                req("subject_id", Type::Int),
                req("code", Type::Text),
                req("files", Type::Int),
                req("bytes", Type::Int),
            ],
        )
        .index(&["archive_id"])
        .index(&["subject_id"]),
        // And what a version could place nowhere, with the reason. §9.3's
        // fourth route is never a silent drop.
        Table::new(
            "release_absent",
            vec![
                col("id", Type::Id),
                req("release_id", Type::Int),
                req("stack_id", Type::Int),
                // A word for the tally: `no_suffix`, `no_task`, and the rest.
                req("kind", Type::Text),
                req("why", Type::Text),
            ],
        )
        .index(&["release_id"]),
        // And what became of each stack that was not left alone, so that "what
        // did version 4 do" is a query rather than a diff of two trees.
        Table::new(
            "release_move",
            vec![
                col("id", Type::Id),
                req("release_id", Type::Int),
                req("stack_id", Type::Int),
                // `moved`, `rewritten`, `added`, `removed`. Never `unchanged`:
                // a row per untouched stack is a row per stack.
                req("action", Type::Text),
                col("was", Type::Text),
                col("now", Type::Text),
            ],
        )
        .index(&["release_id"]),
        // §8.5: what a release changed, by tag and action and count. No old
        // value: an audit that records what was removed is a copy of the
        // identifiers, in the registry, in clear.
        Table::new(
            "release_change",
            vec![
                col("id", Type::Id),
                req("release_id", Type::Int),
                // `(0010,0010)` for a standard element, `(0019,xx0C) CREATOR`
                // for a private one, `overlay` and `curve` for a whole group.
                req("tag", Type::Text),
                // `removed`, `replaced`, `remapped`, `kept`; `shifted` on
                // a row from before record 38 S3.
                req("action", Type::Text),
                req("count", Type::Int),
            ],
        )
        .index(&["release_id"]),
        // Record 55 (rulings of 2026-10-12, item 6, carried to releases):
        // the main scans a release read, frozen when it was made. A
        // scope's newer rules replace the picks of the version before, and
        // the pack's run makes its own again, so a reader of a release's
        // picks after it was made reads these, never the live picks
        // (`pick_truth::Picks::Frozen`). One row per visit, role and
        // stack: of each visit the release took a stack of, every live
        // pick of what it read (`release.pick_rules`) with each stack the
        // pick names, and the scope and version of the rules the pick was
        // made with, the scope null for the pack's. Never changed.
        Table::new(
            "release_pick",
            vec![
                col("id", Type::Id),
                req("release_id", Type::Int),
                req("subject_id", Type::Int),
                // the visit, as the pick names it: its first day
                req("session_day", Type::Date),
                req("role", Type::Text),
                req("stack_id", Type::Int),
                col("rules_scope_kind", Type::Text),
                col("rules_scope_id", Type::Int),
                col("rules_version", Type::Int),
            ],
        )
        .index(&["release_id"])
        .index(&["stack_id"])
        .index(&["subject_id"]),
        // Record 55 F2 and F5 (spec §12.3): the post-contrast label of a
        // stack, which the time rule's session pass and the subject step
        // after it write (`nils_pack::contrast`, `nils_classify::contrast`).
        // One row a stack, written again whole for a subject each time its
        // sessions are labelled: the state, the minutes since injection and
        // what they are counted from, where the label came from, the 72-hour
        // flag, ASL after contrast, and the reason and every check that
        // fired, with the session's bracket and the rule's version.
        Table::new(
            "contrast_label",
            vec![
                col("id", Type::Id),
                req("stack_id", Type::Int),
                req("study_id", Type::Int),
                req("subject_id", Type::Int),
                // pre, post, by_definition, undetermined
                req("contrast_state", Type::Text),
                col("minutes_since_injection", Type::Double),
                // bolus_start or first_post_t1
                col("injection_ref", Type::Text),
                // instance or stack_time
                col("minutes_basis", Type::Text),
                // t1_anchor_time_rule, header, image, reader
                req("contrast_source", Type::Text),
                // own_answer, bracket, bolus, family, none
                req("basis", Type::Text),
                // yes, no, unknown
                req("contrast_prior_72h", Type::Text),
                // yes, no, unknown on an ASL stack; null on any other
                col("asl_after_contrast", Type::Text),
                // the check or the rule's reason, on undetermined
                col("reason", Type::Text),
                // a JSON array of every check that fired, flags included
                req("checks", Type::Json),
                req("weak_f", Type::Int),
                req("family", Type::Text),
                req("t1_family", Type::Int),
                req("use_level", Type::Text),
                // whether the session holds a certified T1 answer
                req("anchored", Type::Int),
                col("first_post_stack", Type::Int),
                col("last_pre_stack", Type::Int),
                req("rule", Type::Text),
                req("labelled_at", Type::Timestamp),
            ],
        )
        .unique(&["stack_id"])
        .index(&["subject_id"])
        .index(&["study_id"]),
        Table::new(
            "diagnostic",
            vec![
                col("id", Type::Id),
                req("batch_id", Type::Int),
                req("kind", Type::Text),
                req("scope", Type::Text),
                col("ref_id", Type::Int),
                req("count", Type::Int),
                col("sample", Type::Json),
                req("created_at", Type::Timestamp),
            ],
        )
        .index(&["batch_id", "kind"]),
        Table::new(
            "review_item",
            vec![
                col("id", Type::Id),
                req("kind", Type::Text),
                req("scope", Type::Text),
                col("ref", Type::Json),
                col("evidence", Type::Json),
                req("status", Type::Text),
                col("actor", Type::Text),
                req("created_at", Type::Timestamp),
                col("decided_at", Type::Timestamp),
                col("decision", Type::Json),
                // Wave 4a §9.2 and §13.4: "the machine was right and I
                // checked" is an acknowledgement, not a decision. It has
                // its own home and its own count.
                col("accepted_by", Type::Text),
                col("accepted_at", Type::Timestamp),
                // Wave 4a §10.2: the run that asked, and for a grouped
                // question how many members it has and what groups them.
                col("job_id", Type::Int),
                col("members", Type::Int),
                col("group_key", Type::Text),
                // The decision that closed or staged it, so a commit or a
                // withdrawal finds its items by a number and not by
                // matching JSON text, which the two backends spell apart.
                col("decision_id", Type::Int),
                // Record 55 D6 (spec §11.4): routine or blind_first, drawn
                // once when the question is first read and kept.
                col("mode", Type::Text),
            ],
        )
        .index(&["status", "kind"])
        .index(&["job_id"])
        .index(&["decision_id"]),
        // Wave 4a §10.2: one question about a rule is one item with n
        // members, not n items. Each member is a stack with the evidence
        // the question was raised on, and a member decided one at a time
        // says when.
        Table::new(
            "review_member",
            vec![
                col("id", Type::Id),
                req("item_id", Type::Int),
                req("stack_id", Type::Int),
                col("evidence", Type::Json),
                col("decided_at", Type::Timestamp),
            ],
        )
        .unique(&["item_id", "stack_id"])
        .index(&["stack_id"]),
        // Wave 4b §7: the session cache. Identity is a function of the
        // window alone and is keyed by it; the labels a scheme gives sit
        // beside it keyed by the scheme's digest, so a label tweak never
        // rebuilds identity. The key is a surrogate: `first` moves when a
        // study date is repaired or a late study arrives, and a stored pick
        // keyed on a day that no longer opens a session would vanish.
        Table::new(
            "session_cache",
            vec![
                col("id", Type::Id),
                req("subject_id", Type::Int),
                req("window_days", Type::Int),
                req("timeline_digest", Type::Text),
                req("first", Type::Date),
                req("last", Type::Date),
                req("n_studies", Type::Int),
                req("epoch", Type::Int),
                req("built_at", Type::Timestamp),
            ],
        )
        .unique(&["subject_id", "window_days", "first"])
        .index(&["subject_id", "window_days"]),
        Table::new(
            "session_cache_study",
            vec![
                col("id", Type::Id),
                req("session_id", Type::Int),
                req("study_id", Type::Int),
                req("window_days", Type::Int),
            ],
        )
        .unique(&["study_id", "window_days"])
        .index(&["session_id"]),
        Table::new(
            "session_label",
            vec![
                col("id", Type::Id),
                req("session_id", Type::Int),
                req("scheme_digest", Type::Text),
                col("label", Type::Text),
                col("months", Type::Int),
                col("nominal", Type::Int),
                col("offset_months", Type::Double),
                req("flagged", Type::Int),
                col("reason", Type::Text),
            ],
        )
        .unique(&["session_id", "scheme_digest"]),
        // Wave 4b §8.4: a result handle, the rows it named for a stated
        // window, and the pages it was read by. The desugared ask is stored
        // with it, because a handle may not be named without one.
        Table::new(
            "handle",
            vec![
                col("id", Type::Id),
                col("name", Type::Text),
                req("grain", Type::Text),
                req("columns", Type::Json),
                req("row_count", Type::Int),
                col("content_hash", Type::Text),
                req("ast_version", Type::Int),
                req("ask", Type::Json),
                col("params", Type::Json),
                col("selection_versions", Type::Json),
                req("principal", Type::Text),
                req("created_at", Type::Timestamp),
                req("node", Type::Text),
                col("pack_version", Type::Text),
                req("epoch", Type::Int),
                col("scheme_digest", Type::Text),
                req("disclosure", Type::Text),
                col("suppression", Type::Json),
                req("truncated", Type::Int),
                col("values_unresolved", Type::Json),
                col("last_read_at", Type::Timestamp),
                col("rows_dropped_at", Type::Timestamp),
                col("withdrawn_at", Type::Timestamp),
                col("withdrawn_by", Type::Text),
                col("withdrawn_why", Type::Text),
                // Wave 4c §5.5: who acted for the principal that ran it.
                col("actor", Type::Json),
                // Schema 121: where the answer is a group whose groups hold
                // subjects, the people under them, each once, beside the sum
                // of each group's own: {distinct, in_groups, overlap}. Null
                // on any other answer and on a handle from before.
                col("subjects", Type::Json),
            ],
        )
        .unique(&["name"]),
        Table::new(
            "handle_member",
            vec![
                col("id", Type::Id),
                req("handle_id", Type::Int),
                req("position", Type::Int),
                req("key", Type::Int),
                col("subject_id", Type::Int),
            ],
        )
        .unique(&["handle_id", "position"])
        .index(&["handle_id", "key"]),
        Table::new(
            "handle_page",
            vec![
                col("id", Type::Id),
                req("handle_id", Type::Int),
                req("page", Type::Int),
                req("rows", Type::Json),
            ],
        )
        .unique(&["handle_id", "page"]),
        // Wave 5 §12.8: an adoption, a pack bump or an erasure invalidates the
        // handles the dependency door names, and the invalidation is a row:
        // the handle, why, by what kind of change and which one, when, who.
        Table::new(
            "handle_invalidation",
            vec![
                col("id", Type::Id),
                req("handle_id", Type::Int),
                req("reason", Type::Text),
                req("kind", Type::Text),
                req("ref", Type::Text),
                req("at", Type::Timestamp),
                req("by", Type::Text),
            ],
        )
        .index(&["handle_id"]),
        // Wave 4b §4.3 (C41): an uploaded identifier list goes by reference.
        // The upload's rows die on resolution; what stays is the source,
        // its digest and the resolved keys. No identifier is ever here.
        Table::new(
            "values_source",
            vec![
                col("id", Type::Id),
                req("upload_id", Type::Text),
                req("namespace", Type::Text),
                req("digest", Type::Text),
                req("n", Type::Int),
                req("unresolved", Type::Int),
                req("principal", Type::Text),
                req("created_at", Type::Timestamp),
                col("handle_id", Type::Int),
            ],
        )
        .unique(&["upload_id"]),
        Table::new(
            "values_member",
            vec![
                col("id", Type::Id),
                req("source_id", Type::Int),
                req("position", Type::Int),
                col("subject_id", Type::Int),
            ],
        )
        .unique(&["source_id", "position"])
        .index(&["subject_id"]),
        // Wave 4b §8.2: a saved ask is a selection, a question with a
        // version log. A version is immutable; an edit makes the next one.
        Table::new(
            "selection",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("owner", Type::Text),
                req("created_at", Type::Timestamp),
                req("current_version", Type::Int),
                col("cohort_id", Type::Int),
                col("description", Type::Text),
            ],
        )
        .unique(&["name"]),
        Table::new(
            "selection_version",
            vec![
                col("id", Type::Id),
                req("selection_id", Type::Int),
                req("version", Type::Int),
                req("ask", Type::Json),
                req("hash", Type::Text),
                req("created_at", Type::Timestamp),
                req("actor", Type::Text),
                col("note", Type::Text),
            ],
        )
        .unique(&["selection_id", "version"]),
        // Wave 4b §9: what a person wrote about a catalog path, keyed by the
        // path so that a re-sync never overwrites it.
        Table::new(
            "catalog_curation",
            vec![
                col("id", Type::Id),
                req("path", Type::Text),
                col("description", Type::Text),
                col("caveats", Type::Text),
                col("ai_context", Type::Text),
                col("visibility", Type::Text),
                col("class", Type::Text),
                req("updated_at", Type::Timestamp),
                req("actor", Type::Text),
            ],
        )
        .unique(&["path"]),
        // Wave 4b §9: who projected identifiers through which handle, at
        // every role, because knowing costs one row. Not `read_audit`: the
        // linkage store owns that name for a reveal.
        Table::new(
            "handle_read_audit",
            vec![
                col("id", Type::Id),
                req("principal", Type::Text),
                req("handle_id", Type::Int),
                req("read_at", Type::Timestamp),
                req("columns", Type::Json),
                req("rows", Type::Int),
                col("purpose", Type::Text),
                req("epoch", Type::Int),
            ],
        )
        .index(&["handle_id"])
        .index(&["principal"]),
        // Wave 4c §6.3: what a writing door answered under an idempotency
        // key, per principal, for a day.
        Table::new(
            "idempotency",
            vec![
                col("id", Type::Id),
                req("principal", Type::Text),
                req("key", Type::Text),
                req("body_digest", Type::Text),
                req("status", Type::Int),
                req("reply", Type::Json),
                req("created_at", Type::Timestamp),
            ],
        )
        .index(&["principal", "key"]),
        // Wave 4b §10: a document under authoring, addressed by handle so
        // `apply` never returns a document; `digest` covers the whole
        // canonical text (parameters bound) where `hash` is the core's.
        Table::new(
            "ask_document",
            vec![
                col("id", Type::Id),
                req("digest", Type::Text),
                req("hash", Type::Text),
                req("ask", Type::Json),
                req("principal", Type::Text),
                req("created_at", Type::Timestamp),
                req("last_used_at", Type::Timestamp),
                col("parent_id", Type::Int),
                // Record 55 K6 (2026-10-16): a person kept the card this
                // document starts, and when. The mark sits on the first
                // document of a line of versions and keeps the whole line;
                // null where nobody has, as for a draft an assistant proposed.
                col("kept_by", Type::Text),
                col("kept_at", Type::Timestamp),
            ],
        )
        .unique(&["digest"])
        .index(&["principal"]),
        // Record 42 S5: one campaign mechanism for annotation and curation.
        // A campaign asks one question of a frozen list of items, each item
        // backed by a review item so that closing it writes through the one
        // path decisions already have. No table here belongs to one QC
        // product of v0, and a test holds every table name to that.
        Table::new(
            "campaign",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("owner", Type::Text),
                // open | closing (a close is writing it) | closed | archived
                req("status", Type::Text),
                // {kind: axis|pick|form|derivative|free, ...}
                req("question", Type::Json),
                // stack | session: what one item is
                req("grain", Type::Text),
                // {selection: name@v} | {handle: id} | {review: {...}}
                req("source", Type::Json),
                // The frozen list a selection gave, pinned by the campaign.
                col("handle_id", Type::Int),
                col("content_hash", Type::Text),
                req("epoch", Type::Int),
                col("pack_version", Type::Text),
                req("raters_per_item", Type::Int),
                // {raters: [..], adjudicators: [..]}; absent means anyone
                // holding campaigns:work
                col("rater_policy", Type::Json),
                // {when: disagree|always|never, metric: exact|kappa|external,
                // threshold}
                req("adjudication", Type::Json),
                // decision | stage | pick | none
                req("closes_into", Type::Text),
                req("lease_seconds", Type::Int),
                req("created_at", Type::Timestamp),
                col("closed_at", Type::Timestamp),
                col("closed_by", Type::Text),
                // What the close measured over the whole campaign: the share
                // of items the raters agreed on, Cohen's and Fleiss' kappa.
                col("agreement", Type::Json),
                // Record 48 R1: the share of each batch accepted in one move
                // that is held back to be read alone, which the campaign's
                // maker sets, and the seed the engine drew for the choice,
                // which no door returns.
                col("hold_back", Type::Double),
                col("hold_back_seed", Type::Text),
                // What the reader shows beside each item as the answer
                // suggested: none | rules | imported, said when it is made.
                col("suggest", Type::Text),
                // 1 where the reader shows the pictures alone, with no text
                // of the file's header beside them, as pair mode does; said
                // when it is made. Null or 0 shows the header.
                col("hide_header", Type::Int),
                // Record 55 D6 and D7 (spec §11.4, §11.5): what its answers
                // are for: decide (null), train or measure, read blind
                // first always, or audit, read blind and never training.
                col("purpose", Type::Text),
                // Record 58 P1 (Wave 7b spec §12.3): how a verify campaign
                // plants, {share, seed, from, opened_at}, said when it is
                // made. The seed is returned by no door before the close.
                // Null on any other campaign.
                col("planted", Type::Json),
            ],
        )
        .unique(&["name"]),
        Table::new(
            "campaign_item",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("position", Type::Int),
                req("review_item_id", Type::Int),
                col("stack_id", Type::Int),
                // A session-grain item names its subject and the day the
                // session opened, as a pick does.
                col("subject_id", Type::Int),
                col("session_day", Type::Date),
                req("key", Type::Text),
                // Seeds and pre-segmentations an annotator starts from.
                col("input_derivative_ids", Type::Json),
                // open | awaiting_metric | needs_adjudication | agreed |
                // adjudicated | disagreed | refused | resolved
                req("state", Type::Text),
                req("round", Type::Int),
                // The share of the raters whose answer is the item's outcome.
                col("agreement", Type::Double),
                // An external metric posted for the item (a Dice over masks).
                col("metric", Type::Json),
                // What the item came to: the value, or the derivative.
                col("outcome", Type::Json),
                col("decision_id", Type::Int),
                col("pick_id", Type::Int),
                col("resolved_at", Type::Timestamp),
                // Record 48 R1: 1 when a batch accepted in one move held the
                // item back to be read alone; no later batch takes it.
                col("held_back", Type::Int),
                // Job type 3, check a result (record 55 H3): the one result
                // a check item asks about, the part set it is read as, and at
                // part grain the part's label (null at result grain).
                // `input_derivative_ids` stays the starting files of an
                // annotator (type 4).
                col("derivative_id", Type::Int),
                col("part_set", Type::Text),
                col("part_label", Type::Int),
                // An item its close could not write (state `refused`): when
                // the close refused it and why, in the close's own words.
                // Nothing was written for it; a later close tries it again
                // and clears both once it writes it.
                col("refused_at", Type::Timestamp),
                col("refused_why", Type::Text),
                // Site participation (2026-11-01): how many raters this one
                // item wants where it differs from the campaign's
                // `raters_per_item` (a seeded share of a verify campaign's
                // items read twice for a disagreement count); null takes
                // the campaign's.
                col("raters", Type::Int),
            ],
        )
        .unique(&["campaign_id", "position"])
        .index(&["review_item_id"])
        .index(&["subject_id"])
        // a commit by filter and a label set read an item by its decision
        .index(&["decision_id"])
        .index(&["derivative_id"]),
        Table::new(
            "campaign_assignment",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                // Null while a round-two assignment waits for any adjudicator.
                col("principal", Type::Text),
                // rater | adjudicator
                req("role", Type::Text),
                req("round", Type::Int),
                // offered | leased | submitted | expired | released
                req("state", Type::Text),
                req("created_at", Type::Timestamp),
                col("leased_at", Type::Timestamp),
                col("lease_until", Type::Timestamp),
                col("ended_at", Type::Timestamp),
                // Record 48 R1: the instant of the lease in milliseconds,
                // which an answer's time is counted from.
                col("leased_ms", Type::Int),
            ],
        )
        .index(&["item_id"])
        .index(&["campaign_id", "state"]),
        // A rater's answer is never a decision: `apply` withdraws the
        // earlier decision on the same key, so two raters written as
        // decisions would cancel each other. Every answer is kept.
        Table::new(
            "campaign_answer",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                req("assignment_id", Type::Int),
                req("principal", Type::Text),
                req("role", Type::Text),
                req("round", Type::Int),
                // person | agent | model, from the verified actor
                req("author_kind", Type::Text),
                // The registered model, when a model answered (record 42
                // S2), carried onto the decision a close writes from it.
                col("model_id", Type::Int),
                col("value", Type::Text),
                col("form", Type::Json),
                col("derivative_id", Type::Int),
                col("why", Type::Text),
                col("actor_detail", Type::Json),
                req("answered_at", Type::Timestamp),
                col("supersedes_id", Type::Int),
                // Record 48 R1: how long the answer took, from the claim
                // that leased the item to the answer, in seconds (null for
                // an answer given to a whole batch, which had no claim);
                // the answer the engine suggested, as an answer's value
                // is kept; whether the answer differs from it (null where
                // there was no suggestion); and how it came: `claim` or
                // `batch`.
                col("seconds", Type::Double),
                col("suggested", Type::Text),
                col("changed", Type::Int),
                col("via", Type::Text),
                // Record 48: 1 where the rater marked the stack unsure (a
                // second look wanted); it never bears on the answer's fit.
                col("unsure", Type::Int),
                // Record 48, after the first real read: the axes the engine
                // derived from the answer through the pack, as
                // {axis: value | [values] | null | "cant_tell"}; null where
                // the question derives none.
                col("derived", Type::Json),
                // Record 50 R3: who suggested the answer the engine kept
                // beside it: the author of the outside suggestion a
                // campaign carries (`v0-model`, `v0-person`, a model id),
                // or `rules` where the engine's own rules and System 1 did;
                // null where nothing was suggested.
                col("suggested_by", Type::Text),
                // Record 48, after the first gold campaign: an answer its
                // rater corrected while the campaign was open names the
                // answer that corrected it. The earlier is kept, never
                // deleted; the correction names it in `supersedes_id`.
                // Agreement, the outcome and the close read the answer no
                // later one supersedes.
                col("superseded_by", Type::Int),
                // Record 48, the reference read by judges: on an item of an
                // A/B campaign, what the answer chose on each axis, as the
                // engine read it from the value against the item's
                // candidates: a candidate's letter, `confirm` (the one
                // value the voters agreed on), `neither`, `cant_tell` or
                // `not_asked`. Null on any other campaign's answer.
                col("choices", Type::Json),
                // Record 55 D6 (spec §11.4): 1 where the answer was given
                // blind, before the rater was shown any suggestion of the
                // item; 0 where after; null from before the mark.
                col("blind", Type::Int),
                // Record 58 P1, amended 2026-12-12 (spec §12.7): the
                // rater's reason for each axis, {axis: text}, given with the
                // answer or attached to it once later, never changing its
                // value; and when they were kept, later than `answered_at`
                // where they were attached after. Null where none was given.
                col("reasons", Type::Json),
                col("reasons_at", Type::Timestamp),
            ],
        )
        // one first answer per item, rater and round: a repeat is the same
        // answer; a correction supersedes it and each answer is superseded
        // once at most
        .unique_where(
            "first",
            &["item_id", "principal", "round"],
            "supersedes_id IS NULL",
        )
        .unique_where("amends", &["supersedes_id"], "supersedes_id IS NOT NULL")
        .index(&["item_id"])
        .index(&["campaign_id"]),
        // Record 50 R3: an answer suggested for a campaign's item from
        // outside the engine (v0's committed labels, a model's proposals),
        // with its author and, where the source gave them, a confidence per
        // class. A suggestion is never an answer and never a decision: a
        // person accepts or corrects it, and what a person accepted is the
        // label. None is kept for a stack of a sample sealed when it came.
        Table::new(
            "campaign_suggestion",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                col("stack_id", Type::Int),
                // as an answer to the question keeps its value
                req("value", Type::Text),
                // who suggested it: `v0-model`, `v0-person`, a model id
                req("author", Type::Text),
                // {value: p} per class, as the source gave them; null where
                // it gave none
                col("confidences", Type::Json),
                // the confidence of the value suggested, from `confidences`
                col("confidence", Type::Double),
                // what the suggestions came from, as the importer named it
                col("source", Type::Text),
                req("imported_by", Type::Text),
                req("imported_at", Type::Timestamp),
                // Record 58 P1, amended 2026-12-12: the source's reason for
                // each axis, {axis: text}, where the row gave any; shown on
                // the A/B side of a verify item that holds its value
                col("reasons", Type::Json),
            ],
        )
        // one suggestion per item and author: an author's later import
        // replaces its earlier one
        .unique(&["item_id", "author"])
        .index(&["campaign_id"]),
        // Record 48, the reference read by judges: an item of an A/B
        // campaign, where independent voters (raters that read the header,
        // the rules) differ on an axis of a stack (`split`), or agree on
        // every axis and were drawn with the campaign's pre-registered seed
        // for the audit of agreements (`audit`). The kind is never served
        // to a rater while the campaign is open.
        Table::new(
            "campaign_ab_item",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                req("stack_id", Type::Int),
                // split | audit
                req("kind", Type::Text),
                // 1 where every voter that answered said the stack is a
                // localizer: only the axes a localizer is asked are asked
                req("localizer", Type::Int),
                // the axes the voters differ on, in the question's order
                req("split_axes", Type::Json),
            ],
        )
        .unique(&["item_id"])
        .index(&["campaign_id"]),
        // Record 48, the reference read by judges: one candidate value of
        // one axis of an A/B item, under a letter drawn at random for the
        // item and axis, with the one reason shown beside it. Which voters
        // gave it (`sources`) is kept for the export and never served to
        // the person who settles the item.
        Table::new(
            "campaign_ab_candidate",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                req("axis", Type::Text),
                // A, B, C, ...
                req("label", Type::Text),
                // the axis's value as an axes answer says it
                req("value", Type::Json),
                // the reason shown: the header facts one voter cited
                col("reason", Type::Text),
                // every voter that gave the value, with its reason
                req("sources", Type::Json),
            ],
        )
        .unique(&["item_id", "axis", "label"])
        .index(&["campaign_id"]),
        // Record 48, the reference read by judges: the cause the person
        // who settled an A/B item gave for one axis of their answer (rule
        // bug, convention gap, header ambiguity, rater error, reader slip).
        // A later row for the same answer and axis replaces the earlier as
        // the cause in force; a row with no cause takes it away.
        Table::new(
            "campaign_ab_cause",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                req("answer_id", Type::Int),
                req("axis", Type::Text),
                col("cause", Type::Text),
                req("principal", Type::Text),
                req("at", Type::Timestamp),
            ],
        )
        .index(&["answer_id"])
        .index(&["campaign_id"]),
        // Post-contrast gold, pair mode (P6 of the post-contrast study): one
        // side of an item of a pair campaign, the stack shown on the left or
        // on the right, drawn from the campaign's seed. The item names
        // neither stack, so which side a stack is on is kept here alone, and
        // an answer's `left_post` or `right_post` is read back through it.
        Table::new(
            "campaign_pair_side",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                // left | right
                req("side", Type::Text),
                req("stack_id", Type::Int),
            ],
        )
        .unique(&["item_id", "side"])
        .index(&["campaign_id"])
        .index(&["stack_id"]),
        // Job type 3, check a result (record 55 H3, the build spec's
        // section 5): one panel of a check item, frozen when the campaign
        // is made so its content hash names what was shown. Panel 0 is the
        // scan the result was made on (role `made_on`); the others are the
        // visit's main scans for the roles the campaign declares (`t1w`,
        // `flair`, ...), each in the result's frame: `same` where its grid
        // is the result's own, else `world`.
        Table::new(
            "campaign_check_panel",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                // 0 is made_on, then the declared roles in their order
                req("panel", Type::Int),
                req("role", Type::Text),
                req("stack_id", Type::Int),
                // same | world
                req("link", Type::Text),
            ],
        )
        .unique(&["item_id", "panel"])
        .index(&["campaign_id"])
        .index(&["stack_id"]),
        // Post-contrast gold, anchored reading (record 48, 2026-09-29
        // night): one panel of an item of an anchored campaign, the stack it
        // shows and the role it plays there (the candidate, the pre anchor
        // or the post anchor), in the order the campaign's seed drew. The
        // item names none of the three, so the roles are kept here alone,
        // and an answer's like_pre or like_post is read back through it. An
        // anchor of another session than its candidate's is flagged.
        Table::new(
            "campaign_anchor_panel",
            vec![
                col("id", Type::Id),
                req("campaign_id", Type::Int),
                req("item_id", Type::Int),
                // 0, 1, 2: left to right
                req("panel", Type::Int),
                // candidate | pre | post
                req("role", Type::Text),
                req("stack_id", Type::Int),
                req("other_session", Type::Bool),
            ],
        )
        .unique(&["item_id", "panel"])
        .unique(&["item_id", "role"])
        .index(&["campaign_id"])
        .index(&["stack_id"]),
        // Record 42 S7 (C7): labels exported with their provenance. The
        // digest covers the canonical labels.tsv, so the same state gives
        // the same digest and one new decision changes it.
        Table::new(
            "label_set",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                // A set written again under a name taken is the name's next
                // version, in files of its own.
                req("version", Type::Int),
                // decisions | answers | outcomes | imported
                req("kind", Type::Text),
                // the axis, or the question a campaign asked
                req("what", Type::Text),
                req("source", Type::Json),
                col("campaign_id", Type::Int),
                // The frozen stack list it covers, pinned while the set is.
                col("handle_id", Type::Int),
                req("epoch", Type::Int),
                col("pack_version", Type::Text),
                col("scheme_digest", Type::Text),
                // Record 40 R3: 1 when the set was drawn from a sealed
                // certification sample, which is never training data.
                req("sealed", Type::Int),
                req("rows", Type::Int),
                req("digest", Type::Text),
                col("place_id", Type::Int),
                col("path", Type::Text),
                req("created_by", Type::Text),
                req("created_at", Type::Timestamp),
            ],
        )
        .unique(&["name", "version"])
        .index(&["digest"])
        .index(&["handle_id"]),
        // Record 40 R3: the stacks of a sample drawn for certification and
        // sealed by an operator before anyone looked (`nils labels seal`).
        // A label set any of whose items is one of them, or of a sealed
        // stack's subject where the item is a session, is sealed, and never
        // training data. The seal is the registry's, never a caller's flag.
        Table::new(
            "sealed_stack",
            vec![
                col("id", Type::Id),
                // what was sealed: a selection as name@version, or a handle
                req("sample", Type::Text),
                req("stack_id", Type::Int),
                req("subject_id", Type::Int),
                // the frozen list the sample came from, pinned by the seal
                col("handle_id", Type::Int),
                req("sealed_by", Type::Text),
                req("sealed_at", Type::Timestamp),
                // Record 48 R2: a sample is unsealed once the certificate
                // it was drawn for is recorded; the row stays, as history,
                // naming the certificate and who unsealed it.
                col("unsealed_at", Type::Timestamp),
                col("unsealed_by", Type::Text),
                col("certificate_id", Type::Int),
            ],
        )
        .unique(&["sample", "stack_id"])
        .index(&["stack_id"])
        .index(&["subject_id"]),
        // Record 48 R2: what a certification measured on a sealed sample:
        // the sample, the models it certified, and the result as recorded.
        // Its labels train the next model only once this row exists.
        // Record 55 ruling 22 (b): a certificate may cite its graded run
        // instead of a sample sealed in this registry.
        Table::new(
            "certificate",
            vec![
                col("id", Type::Id),
                // the sealed sample, as `nils labels seal` named it; for a
                // certificate that cites its graded run, `evidence:<run>`
                req("sample", Type::Text),
                // the registered models it measured, a list of ids
                req("model_ids", Type::Json),
                // the result as the certifying tool gave it
                req("result", Type::Json),
                req("created_by", Type::Text),
                req("created_at", Type::Timestamp),
                // the graded run it cites: the run, its manifest's sha256,
                // the commit that registered the plan and the artifact
                // digest of the model it graded; none on a sealed sample
                col("evidence", Type::Json),
                // the one model a certificate citing its graded run names;
                // a run certifies a model once
                col("model_id", Type::Int),
            ],
        )
        .index(&["sample"])
        .unique_where("cited", &["sample", "model_id"], "model_id IS NOT NULL"),
        // Record 43 S1: the pipeline catalog. One row per version of a
        // descriptor (`contracts/job/v1`), kept whole with its digest; a
        // name's next version is a descriptor that differs, and the same
        // descriptor added again is the version it already is. The image is
        // pinned by its registry manifest digest, or it was refused.
        Table::new(
            "pipeline",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("version", Type::Int),
                req("tool_version", Type::Text),
                req("descriptor", Type::Json),
                // sha256:<hex> of the descriptor's canonical JSON
                req("descriptor_digest", Type::Text),
                // repository@sha256:<hex>, and the digest alone
                req("image", Type::Text),
                req("image_digest", Type::Text),
                // bids | stacks, and participant | session | stack
                req("layout", Type::Text),
                req("level", Type::Text),
                // active | retired
                req("state", Type::Text),
                req("added_by", Type::Text),
                req("added_at", Type::Timestamp),
                // Record 49 A4: `starter` for a version the engine seeded
                // from its starter catalog, null for one a person added.
                col("origin", Type::Text),
                // Record 57 P1 (Wave 7b A1): the pack beside the descriptor
                // (contracts/pipeline-pack/v1), kept whole with its digest,
                // null for a version with no pack; and the digest of the
                // pair, which is what a version is. A row from before has
                // none, and is read as a version with no pack.
                col("pack", Type::Json),
                col("pack_digest", Type::Text),
                col("version_digest", Type::Text),
            ],
        )
        .unique(&["name", "version"])
        .index(&["descriptor_digest"]),
        // Record 43 S2: one run of a pipeline over a frozen selection, with
        // everything it needs to be run again: every parameter with its
        // default filled, the runtime and its version, the host and the
        // device, the models and the label set it read, the handle it
        // pinned, where its outputs went, and the digest of what it said.
        Table::new(
            "pipeline_run",
            vec![
                col("id", Type::Id),
                req("pipeline_id", Type::Int),
                col("job_id", Type::Int),
                // the frozen list of stacks it ran over, pinned while the
                // run's row stands, and the selection it was frozen from
                col("handle_id", Type::Int),
                col("selection", Type::Text),
                req("params", Type::Json),
                // podman | apptainer | docker
                req("runtime", Type::Text),
                req("runtime_version", Type::Text),
                req("host", Type::Text),
                // cpu | cuda:<name>
                req("device", Type::Text),
                req("model_ids", Type::Json),
                col("label_set_id", Type::Int),
                // running | done | partial | failed | cancelled
                req("status", Type::Text),
                req("started_at", Type::Timestamp),
                col("finished_at", Type::Timestamp),
                col("exit_code", Type::Int),
                // sha256:<hex> of the results as the engine read them
                col("results_digest", Type::Text),
                // the working place of its outputs and the output folder
                // under it
                col("place_id", Type::Int),
                col("output", Type::Text),
                // the release a bids input was materialised by
                col("input_release_id", Type::Int),
                // units by status, derivatives, review items, proposals
                col("summary", Type::Json),
                req("principal", Type::Text),
                col("actor", Type::Json),
                col("error", Type::Text),
                // record 49 A1: together | apart, how often a run that
                // stopped was taken up again, and the caller's threshold,
                // which a resume keeps
                col("units", Type::Text),
                col("resumes", Type::Int),
                col("threshold", Type::Double),
                // record 49 R7: the working place of its scratch (its input,
                // each unit's folder, its log, apptainer's images) where it
                // is not the output's; none on a run from before, which
                // kept both in place_id
                col("scratch_place_id", Type::Int),
                // 2026-10-12: what its failure was, {kind, cause, advice,
                // fix}, beside its error; none on a run that did not fail
                // and on one from before, which the doors read from its
                // error
                col("failure", Type::Json),
                // Wave 7b A1: the person's choices at the pack (goal, switches,
                // let-run), kept so a resume judges under the same ones
                col("person", Type::Json),
                // Wave 7b A7 (section 8.4): the workflow run this run is a
                // step of, and which step (from 0); none for a run of its own
                col("workflow_run_id", Type::Int),
                col("step", Type::Int),
            ],
        )
        .index(&["pipeline_id"])
        .index(&["handle_id"])
        .index(&["job_id"]),
        // Record 49 A1: one work unit of a run, as the lane schedules it.
        // A unit over is kept when a run that stopped is taken up again; a
        // unit in flight then runs again. What it declared of the lane's
        // budget and the card it leased stand on the row while it runs.
        Table::new(
            "pipeline_unit",
            vec![
                col("id", Type::Id),
                req("run_id", Type::Int),
                // sub-<s>, sub-<s>_ses-<t> or stack-<id>
                req("unit", Type::Text),
                req("position", Type::Int),
                // queued | running | registering | over
                req("state", Type::Text),
                req("attempts", Type::Int),
                col("cores", Type::Int),
                col("memory_mb", Type::Int),
                // the card a lease holds and the card memory it declared
                col("gpu_card", Type::Int),
                col("gpu_memory_mb", Type::Int),
                // cpu | cuda:<name>
                col("device", Type::Text),
                // the container's name, and the process that ran it, so a
                // resume stops what a killed engine left running
                col("container", Type::Text),
                col("pid", Type::Int),
                col("host", Type::Text),
                col("started_at", Type::Timestamp),
                col("finished_at", Type::Timestamp),
                col("exit_code", Type::Int),
                // status, error, metrics, the files hashed and registered,
                // the files refused
                col("outcome", Type::Json),
                // Record 57 P2 to P4 (Wave 7b A1): what the pack decided of
                // the unit, {status, need, words, variant, caveats, knobs
                // {value, by, rule, facts}, facts, flags}, and the two keys
                // every result of the unit carries: the comparability key
                // and the result key, sha256:<hex> each
                col("pack", Type::Json),
                col("comparability_key", Type::Text),
                col("result_key", Type::Text),
                // Wave 7b A7 (section 8.5, G6): the run whose kept result
                // this unit reused in place of running, none where it ran
                col("reused_from_run", Type::Int),
                // Wave 7b A7 (record 58 P5): the curation state of the
                // unit's inputs when it ran, {rules {pack, version, digest},
                // label_set {id, digest}, system1 {model, version}, overrides
                // [{stack, axis, by}]}, which the provenance door compares
                // with the inputs' state now
                col("curation", Type::Json),
            ],
        )
        .unique(&["run_id", "unit"])
        .index(&["state"]),
        // Wave 7b A7 (record 57 P7): a workflow of the catalog, versioned
        // as a pipeline is: its document (contracts/workflow/v1) kept
        // whole with its digest, the same document again is the version it
        // is, and `replaces` in the document decides whether an older
        // version stays selectable.
        Table::new(
            "workflow",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                req("version", Type::Int),
                req("document", Type::Json),
                req("digest", Type::Text),
                // active | retired
                req("state", Type::Text),
                req("added_by", Type::Text),
                req("added_at", Type::Timestamp),
                // starter for a version the engine seeded, none for one a
                // person added
                col("origin", Type::Text),
            ],
        )
        .unique(&["name", "version"]),
        // Wave 7b A7 (record 57 P7, section 8.4): one run of a workflow
        // over a frozen scope: the handle it pinned, the person's choices,
        // and a summary that sums each step's units; each step's pipeline
        // run as the chain makes it is a `workflow_step` row. A step's
        // pipeline run names it back (pipeline_run.workflow_run_id, step).
        Table::new(
            "workflow_run",
            vec![
                col("id", Type::Id),
                req("workflow_id", Type::Int),
                col("job_id", Type::Int),
                col("handle_id", Type::Int),
                col("selection", Type::Text),
                // {goal, switches, knobs}
                col("person", Type::Json),
                // running | done | partial | failed | cancelled | interrupted
                req("status", Type::Text),
                req("started_at", Type::Timestamp),
                col("finished_at", Type::Timestamp),
                col("summary", Type::Json),
                req("principal", Type::Text),
                col("actor", Type::Json),
                col("error", Type::Text),
            ],
        )
        .index(&["workflow_id"])
        .index(&["status"]),
        // Wave 7b A7 (section 8.4, after review): one step of a workflow
        // run, a row of its own, so the step threads of one run never
        // read, change and write one JSON over each other: what the
        // document said of the step (`doc`: {step, id, of, name, pipeline,
        // waits_for, ...}), and what the chain records as it goes (its
        // pipeline run, its status, its error, its units summed, when it
        // ended), each written by (run, step).
        Table::new(
            "workflow_step",
            vec![
                col("id", Type::Id),
                req("workflow_run_id", Type::Int),
                req("step", Type::Int),
                req("doc", Type::Json),
                col("run_id", Type::Int),
                // queued | running | done | partial | failed | cancelled |
                // interrupted | refused | skipped
                req("status", Type::Text),
                col("error", Type::Text),
                col("units", Type::Json),
                col("finished_at", Type::Timestamp),
            ],
        )
        .unique(&["workflow_run_id", "step"]),
        // Record 49 A3: one measure of one unit from one run, loaded from a
        // table the run wrote (or a metric its results declared), so the
        // ask reads it as a field of the unit's grain. A newer run of the
        // pipeline is the value the ask reads; the older rows stay.
        Table::new(
            "measure",
            vec![
                col("id", Type::Id),
                req("run_id", Type::Int),
                req("pipeline_id", Type::Int),
                // the pipeline's name: the ask's field family is
                // measure.<pipeline>.<name>
                req("pipeline", Type::Text),
                // the table derivative it was read from; null for a metric
                // from results.json
                col("derivative_id", Type::Int),
                // the output it came from, or `metrics`
                req("source", Type::Text),
                // `subject`, `session` or `stack`, and the ids that say which
                req("scope", Type::Text),
                col("subject_id", Type::Int),
                col("session_day", Type::Date),
                col("stack_id", Type::Int),
                // the work unit as the run named it: sub-<s>, sub-<s>_ses-<t>
                // or stack-<id>
                req("unit_id", Type::Text),
                req("name", Type::Text),
                // number | integer | text, as the table declares it
                req("type", Type::Text),
                col("number", Type::Double),
                col("text", Type::Text),
                // the value's unit of measurement, such as mm3
                col("unit", Type::Text),
                req("created_at", Type::Timestamp),
            ],
        )
        .index(&["pipeline", "name"])
        .index(&["run_id"])
        .index(&["subject_id"])
        .index(&["stack_id"]),
        // Record 56 (sections 5.3 to 5.6, 6.4 and 6.5): a proposed rule
        // change, typed operations with their reason, evidence and scope,
        // kept with the effect report it was rehearsed into and decided by
        // a person. Adopted, a pack edit is the pack's next version (the
        // rules version written, `version`) and a scoped one a change every
        // sort applies to the stacks its scope holds; `applied` is what the
        // re-sort after it did.
        Table::new(
            "rule_proposal",
            vec![
                col("id", Type::Id),
                req("pack", Type::Text),
                req("title", Type::Text),
                // pack (a pack edit) or scoped (a site's, a dataset's, a
                // scanner's or a batch's)
                req("kind", Type::Text),
                // the pack version it was last rehearsed against
                req("on_version", Type::Text),
                // the scopes of its operations, as their text
                req("scopes", Type::Json),
                // the patch as rehearsed: its operations as written, each
                // with its scope, reason and evidence, its cases and ships
                req("patch", Type::Json),
                col("reason", Type::Text),
                col("evidence", Type::Json),
                // the datasets it touches, by name
                col("datasets", Type::Json),
                // proposed, adopted or rejected
                req("status", Type::Text),
                col("report", Type::Json),
                col("card", Type::Json),
                col("rehearsed_at", Type::Timestamp),
                req("author", Type::Text),
                req("author_kind", Type::Text),
                col("actor", Type::Json),
                req("created_at", Type::Timestamp),
                col("decided_at", Type::Timestamp),
                col("decided_by", Type::Text),
                col("why", Type::Text),
                // the re-sort an adoption queued
                col("job_id", Type::Int),
                // the rules version an adopted pack edit wrote
                col("version", Type::Json),
                // what the re-sort did: expected (the report's) and measured
                col("applied", Type::Json),
            ],
        )
        .index(&["pack", "status"]),
    ]
}

/// Record 42: the words a table of the campaign mechanism may never
/// carry, because the mechanism belongs to no QC product of v0.
pub const PRODUCT_WORDS: [&str; 4] = ["qc", "body_part", "axes", "acquisition"];

fn detail(name: &'static str, level: Level) -> Table {
    Table::new(
        name,
        with_catalogue(vec![req("series_id", Type::Int)], level, Vec::new()),
    )
    .keyed_by("series_id")
}

fn build_linkage() -> Vec<Table> {
    vec![
        Table::new(
            "linkage_meta",
            vec![req("key", Type::Text), req("value", Type::Text)],
        )
        .keyed_by("key"),
        Table::new(
            "id_type",
            vec![
                col("id", Type::Id),
                req("name", Type::Text),
                col("description", Type::Text),
                // record 55, ruling 24: 1 when an ID of the type identifies
                // a person wherever it is met, so resolving one to a subject
                // code is a re-identification; null or 0 for a study's own
                col("identifying", Type::Int),
            ],
        )
        .unique(&["name"]),
        Table::new(
            "identity",
            vec![
                col("id", Type::Id),
                req("subject_id", Type::Int),
                req("id_type_id", Type::Int),
                req("lookup", Type::Bytes),
                req("ciphertext", Type::Bytes),
                req("source", Type::Text),
                col("first_batch_id", Type::Int),
                req("created_at", Type::Timestamp),
            ],
        )
        .unique(&["id_type_id", "lookup"])
        .index(&["subject_id"]),
        Table::new(
            "linkage",
            vec![
                col("id", Type::Id),
                req("subject_a", Type::Int),
                req("subject_b", Type::Int),
                req("kind", Type::Text),
                col("evidence", Type::Json),
                col("actor", Type::Text),
                req("created_at", Type::Timestamp),
                col("reversed_at", Type::Timestamp),
                col("reversed_by", Type::Text),
            ],
        )
        .index(&["subject_a"])
        .index(&["subject_b"]),
        Table::new(
            "read_audit",
            vec![
                col("id", Type::Id),
                req("at", Type::Timestamp),
                req("actor", Type::Text),
                req("identity_id", Type::Int),
                col("why", Type::Text),
            ],
        )
        .index(&["identity_id"]),
    ]
}

/// The id type a subject code is filed under: the code of a subject merged
/// into another, which the merge files on the canonical subject (record 26
/// §6, source `merge`), and a subject's own code as a pseudonymised tree
/// holds it in PatientID, which a digest of that tree files as the lookup
/// that finds the subject again.
pub const SUBJECT_CODE_TYPE: &str = "subject-code";

/// What a person reads of that type: both of its uses.
pub const SUBJECT_CODE_DESCRIPTION: &str = "a subject code: the code of a subject merged into this one, or the subject's own code as a pseudonymised tree holds it";

/// What the type said before it named both uses; migration 116 rewrites a
/// store's description only where it still reads so.
pub const SUBJECT_CODE_DESCRIPTION_BEFORE: &str =
    "the subject code of a subject merged into this one";

/// The id types seeded at `nils init` (§7.2), the one a merge needs,
/// which migration 39 adds to a store from before it, and the type of an
/// identifying ID that is the same everywhere, which migration 86 adds
/// (2026-10-10: a dataset whose PatientID held such an ID failed at its
/// first run on a registry that lacked the type). Its internal name stays
/// the one the rules, the maps and the generator read.
/// Record 55, ruling 24: the built-in types whose IDs identify a person
/// wherever they are met: what PatientID held as written, a study's DICOM
/// UID, the ID that is the same everywhere and a hospital's reserve number.
/// Seeded with the flag set, and set on a store from before by migrations
/// 102 and 104.
pub const IDENTIFYING_ID_TYPES: [&str; 4] = [
    "patient-id",
    "study-instance-uid",
    GENERATOR_ID_TYPE,
    RESERVE_ID_TYPE,
];

/// The id types a linkage store is seeded with; migration 104 adds the
/// reserve number's to a store from before.
pub const ID_TYPES: [(&str, &str); 5] = [
    ("patient-id", "PatientID (0010,0020) as written, trimmed"),
    (
        "study-instance-uid",
        "StudyInstanceUID, the fallback when PatientID is absent",
    ),
    (SUBJECT_CODE_TYPE, SUBJECT_CODE_DESCRIPTION),
    (GENERATOR_ID_TYPE, GENERATOR_ID_DESCRIPTION),
    (RESERVE_ID_TYPE, RESERVE_ID_DESCRIPTION),
];

/// The id type of an identifying ID that is the same everywhere (a
/// personnummer, a national ID), which the subject code generator codes
/// with the key and no map, by its internal name.
pub const GENERATOR_ID_TYPE: &str = crate::personnummer::ID_TYPE;

/// What a person reads of that type.
pub const GENERATOR_ID_DESCRIPTION: &str = "An identifying ID that is the same everywhere (personnummer, national ID, social security number), coded by the subject code generator";

/// The id type of a hospital's reserve number (Nima, 2026-10-16): what a
/// dataset whose PatientID holds an ID that is the same everywhere reads a
/// PatientID that is none as, which only a map gives a subject.
pub const RESERVE_ID_TYPE: &str = crate::personnummer::RESERVE_ID_TYPE;

/// What a person reads of that type.
pub const RESERVE_ID_DESCRIPTION: &str = "a hospital's reserve number for a person without a personnummer, or beside one; never kept, its identity is its keyed lookup alone";

/// Wave 7a (Nima, 2026-10-08: "we never save pn any where on registery";
/// 2026-10-16: reserve numbers "are just like pns however they are not real
/// pns"): the types whose IDs the registry never keeps, not even sealed. An
/// identity of one is its keyed lookup alone, a held file of one keeps its
/// shape and its lookup, and its subject is shown by its code. The linkage
/// store applies it to every row it files ([`crate::linkage::keeps`]).
pub const NEVER_KEPT_ID_TYPES: [&str; 2] = [GENERATOR_ID_TYPE, RESERVE_ID_TYPE];

/// An id type as a person reads it: the generator's as an ID that is the
/// same everywhere, every other type (a hospital or study ID) by its name.
pub fn id_type_label(name: &str) -> &str {
    if name == GENERATOR_ID_TYPE {
        "ID that is the same everywhere"
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_catalogue_level_has_its_table_and_columns() {
        for level in Level::ALL {
            let table = registry_tables()
                .iter()
                .find(|t| t.name == level.name())
                .unwrap_or_else(|| panic!("no table for {level}"));
            let expected: Vec<&str> = fields_of(level).map(|(_, f)| f.column).collect();
            let got: Vec<&str> = table.catalogue_columns().collect();
            assert_eq!(got, expected, "{level}");
        }
        assert_eq!(table("series_mr").primary, Some("series_id"));
        assert_eq!(table("instance").uniques[0], vec!["sop_instance_uid"]);
        assert_eq!(table("source_file").uniques[0], vec!["source_id", "path"]);
        assert_eq!(linkage_tables().len(), 5);
        assert_eq!(linkage_tables()[0].name, "linkage_meta");
    }

    /// Record 42 S5: one campaign mechanism carries v0's five QC products,
    /// so no table is named for one of them.
    #[test]
    fn no_table_belongs_to_one_qc_product() {
        for t in registry_tables().iter().chain(linkage_tables()) {
            for word in PRODUCT_WORDS {
                assert!(
                    !t.name.contains(word),
                    "{} is named for a QC product ({word})",
                    t.name
                );
            }
        }
        for name in [
            "campaign",
            "campaign_item",
            "campaign_assignment",
            "campaign_answer",
            "label_set",
            "sealed_stack",
            "certificate",
            "campaign_suggestion",
            "campaign_ab_item",
            "campaign_ab_candidate",
            "campaign_ab_cause",
            "campaign_pair_side",
            "campaign_anchor_panel",
            "derivative_part",
            "campaign_check_panel",
        ] {
            assert!(registry_tables().iter().any(|t| t.name == name), "{name}");
        }
    }

    /// Record 42: a commit by filter and a label set find a campaign item
    /// by the decision it closed into, and an item holds one answer per
    /// rater and round.
    #[test]
    fn a_campaign_item_is_found_by_its_decision() {
        assert!(
            table("campaign_item")
                .indexes
                .iter()
                .any(|k| k == &vec!["decision_id"])
        );
        assert!(
            table("campaign_answer")
                .partial_uniques
                .iter()
                .any(|k| k.columns == vec!["item_id", "principal", "round"]
                    && k.predicate == "supersedes_id IS NULL")
        );
    }

    #[test]
    fn names_are_distinct_and_every_table_has_a_key() {
        let mut names = HashSet::new();
        for t in registry_tables().iter().chain(linkage_tables()) {
            assert!(names.insert(t.name), "{} twice", t.name);
            let mut cols = HashSet::new();
            for c in &t.columns {
                assert!(cols.insert(c.name), "{}.{} twice", t.name, c.name);
            }
            let has_id = t.columns.iter().any(|c| c.ty == Type::Id);
            assert!(
                has_id != t.primary.is_some(),
                "{} needs exactly one primary key",
                t.name
            );
            for key in t
                .uniques
                .iter()
                .chain(&t.indexes)
                .chain(t.partial_uniques.iter().map(|p| &p.columns))
            {
                for c in key {
                    assert!(t.column(c).is_some(), "{}.{} indexed but absent", t.name, c);
                }
            }
        }
    }
}
