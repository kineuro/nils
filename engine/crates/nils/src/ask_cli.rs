// SPDX-License-Identifier: AGPL-3.0-only

//! `nils ask` (Wave 4b §12.3): the non-interactive runner in the same
//! binary. `run`, `explain`, `validate`, `options`, `diagnose`,
//! `describe`, `handles` and `selections` each build one JSON document and
//! print it through one renderer, so the same call reads alike whether the
//! crate answered in process (a standalone registry) or a door answered
//! over HTTP (`--server`), and the same document produces the same content
//! hash either way. `promote` and `time` are the job path's and the caps
//! measurement's. `gate` is slice 12's. A listing and a prune stay on the
//! node: they read the registry, not a door.

use std::path::PathBuf;
use std::time::Instant;

use clap::{Args, Subcommand};
use nils_ask::affordance::{self, Setting};
use nils_ask::ast::Ask;
use nils_ask::exec::{Bounds, ExecError};
use nils_ask::handle;
use nils_ask::run::{self, Request};
use nils_ask::selection;
use nils_ask::validate::{Class, Scope};
use nils_ask::{diagnose, document, parse, promote};
use nils_catalog::{Caps, Catalog};
use nils_registry::Registry;
use nils_registry::home::Home;
use nils_registry::job::{self, Claim, State};
use nils_registry::session::Scheme;
use serde_json::json;

use crate::door_client::Door;
use crate::{Exit, actor, fail, open, usage};

#[derive(Debug, Subcommand)]
pub(crate) enum AskCommand {
    /// Run a document to a handle: a stored document by handle, or a file
    Run(AskRunArgs),
    /// Validate a document strictly, or repair it first, and print its hash
    Validate(AskValidateArgs),
    /// Authored text with add only repair: the repairs, the diagnosis and,
    /// when it validates, the stored document (Wave 4c section 6.4)
    Draft(AskDraftArgs),
    /// Print the SQL a document compiles to, on either dialect or both
    Explain(AskExplainArgs),
    /// The typed moves a set offers, with their templates and fillers
    Options(AskSetArgs),
    /// The funnel, the drops, the ties and the cost of a document
    Diagnose(AskDiagnoseArgs),
    /// One sentence per set, the conventions, the denominators, the mechanisms
    Describe(AskDocArgs),
    /// Result handles: list, show, export to CSV, prune
    Handles {
        #[command(subcommand)]
        command: HandlesCommand,
    },
    /// Saved asks: save, list, show
    Selections {
        #[command(subcommand)]
        command: SelectionsCommand,
    },
    /// Promote a subject grain handle into a cohort (Wave 4b section 8.3)
    Promote(AskPromoteArgs),
    /// Time the fixtures on this registry, for the caps of section 11.5
    Time(AskTimeArgs),
    /// The gate (Wave 4b section 13): every fixture of the repository
    /// against its canonical, on this registry's backend
    Gate(AskGateArgs),
}

#[derive(Debug, Args)]
pub(crate) struct AskDraftArgs {
    /// The text to draft from, YAML or JSON; `-` reads standard input
    #[arg(long, value_name = "FILE")]
    file: PathBuf,
    #[command(flatten)]
    at: Where,
}

#[derive(Debug, Args)]
pub(crate) struct AskGateArgs {
    /// The pack directory
    #[arg(long, value_name = "DIR")]
    pack_dir: PathBuf,
    /// The pack, by name in the pack directory
    #[arg(long, default_value = "mri")]
    pack: String,
    /// The gate's own directory; the repository's when absent
    #[arg(long, value_name = "DIR")]
    gate: Option<PathBuf>,
    /// Take the canonicals from this run instead of checking against them
    #[arg(long)]
    write: bool,
    #[arg(long)]
    json: bool,
    /// The DSN of the ask doors' SELECT only role on Postgres, for the
    /// write refusal fixture (Wave 4c section 6.8); deferred when absent
    #[arg(long, value_name = "DSN")]
    ask_dsn: Option<String>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum HandlesCommand {
    /// Every handle this registry keeps, newest first (the node's own)
    List {
        #[arg(long)]
        withdrawn: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// One handle with its provenance and what pins it
    Show(HandleArgs),
    /// A handle's rows as CSV, from its pages, with no database driver
    Export(ExportArgs),
    /// Drop the rows of every handle unread for the retention (the node's own)
    Prune {
        #[arg(long, default_value_t = nils_ask::handle::KEEP_DAYS)]
        keep_days: i64,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum SelectionsCommand {
    /// Save a document as the next version of a selection
    Save(SelectionSaveArgs),
    /// Every selection, by name (the node's own)
    List {
        #[arg(long)]
        json: bool,
    },
    /// One selection: its current version, or `name@version`
    Show(SelectionShowArgs),
}

/// Where a call is answered: this registry, or a running engine.
#[derive(Debug, Args)]
pub(crate) struct Where {
    /// Ask a running engine instead of this registry, as http://host:port
    #[arg(long, value_name = "URL")]
    server: Option<String>,
    /// The bearer token the engine knows; NILS_TOKEN when absent
    #[arg(long, value_name = "TOKEN")]
    token: Option<String>,
    /// The pack directory, when this registry answers
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// The pack, by name in the pack directory
    #[arg(long, default_value = "mri")]
    pack: String,
    /// Print the document as JSON, which is what the door answered
    #[arg(long)]
    json: bool,
}

/// A document to act on: a file, or one the engine already holds.
#[derive(Debug, Args)]
pub(crate) struct Which {
    /// A document file, JSON or YAML
    #[arg(long, value_name = "FILE", conflicts_with = "document")]
    file: Option<PathBuf>,
    /// A document handle
    #[arg(long, value_name = "ID")]
    document: Option<i64>,
}

#[derive(Debug, Args)]
pub(crate) struct AskDocArgs {
    #[command(flatten)]
    which: Which,
    #[command(flatten)]
    at: Where,
}

#[derive(Debug, Args)]
pub(crate) struct AskValidateArgs {
    #[command(flatten)]
    which: Which,
    /// Repair what is structural first (a missing {}, a lone clause, an
    /// operator alias) and read the values as a draft does (another name
    /// of a value, a fine value read as its wider one), then validate
    #[arg(long)]
    repair: bool,
    #[command(flatten)]
    at: Where,
}

#[derive(Debug, Args)]
pub(crate) struct AskExplainArgs {
    #[command(flatten)]
    which: Which,
    /// Which text to print
    #[arg(long, default_value = "both", value_name = "sqlite|postgres|both")]
    dialect: String,
    #[command(flatten)]
    at: Where,
}

#[derive(Debug, Args)]
pub(crate) struct AskSetArgs {
    #[command(flatten)]
    which: Which,
    /// The set to offer moves on; the answer's set when absent
    #[arg(long)]
    set: Option<String>,
    #[command(flatten)]
    at: Where,
}

#[derive(Debug, Args)]
pub(crate) struct AskDiagnoseArgs {
    #[command(flatten)]
    which: Which,
    /// Carry the surviving subject keys through the funnel
    #[arg(long)]
    keys: bool,
    #[command(flatten)]
    at: Where,
}

#[derive(Debug, Args)]
pub(crate) struct HandleArgs {
    #[arg(long, value_name = "ID")]
    handle: i64,
    #[command(flatten)]
    at: Where,
}

#[derive(Debug, Args)]
pub(crate) struct ExportArgs {
    #[arg(long, value_name = "ID")]
    handle: i64,
    /// Where the CSV goes; standard output when absent
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    #[command(flatten)]
    at: Where,
}

#[derive(Debug, Args)]
pub(crate) struct SelectionSaveArgs {
    /// The selection's name
    #[arg(long)]
    name: String,
    #[command(flatten)]
    which: Which,
    /// A note on this version
    #[arg(long)]
    note: Option<String>,
    /// What the selection is for, on its first version
    #[arg(long)]
    description: Option<String>,
    #[command(flatten)]
    at: Where,
}

#[derive(Debug, Args)]
pub(crate) struct SelectionShowArgs {
    /// The selection, as `name` or `name@version`
    #[arg(value_name = "NAME[@VERSION]")]
    name: String,
    #[command(flatten)]
    at: Where,
}

#[derive(Debug, Args)]
pub(crate) struct AskRunArgs {
    /// A document handle, from POST /api/ask/documents
    #[arg(long, value_name = "ID", conflicts_with = "file")]
    document: Option<i64>,
    /// A document file, JSON or YAML
    #[arg(long, value_name = "FILE")]
    file: Option<PathBuf>,
    /// A name for the handle; a named handle stores its ask
    #[arg(long)]
    name: Option<String>,
    /// Honour the document's `keep`
    #[arg(long)]
    keep: bool,
    /// The pack directory, when this registry answers; found as `nils
    /// classify` finds it when absent (NILS_PACK_DIR, then the installed
    /// packs)
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// The pack, by name in the pack directory
    #[arg(long, default_value = "mri")]
    pack: String,
    /// Run on a running engine instead of this registry, as http://host:port
    #[arg(long, value_name = "URL")]
    server: Option<String>,
    /// The bearer token the engine knows; NILS_TOKEN when absent
    #[arg(long, value_name = "TOKEN")]
    token: Option<String>,
    /// Print the outcome as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct AskPromoteArgs {
    /// The handle, a complete one at subject, session or stack grain; the
    /// distinct subjects of its rows join
    #[arg(long, value_name = "ID")]
    handle: i64,
    /// The cohort's name
    #[arg(long)]
    cohort: String,
    /// Open the cohort when it does not exist
    #[arg(long)]
    create: bool,
    /// Why, on every interval opened
    #[arg(long)]
    reason: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
pub(crate) struct AskTimeArgs {
    #[arg(long, value_name = "DIR")]
    pack_dir: PathBuf,
    #[arg(long, default_value = "mri")]
    pack: String,
    /// The fixture directory, `*.ask.yml`
    #[arg(long, value_name = "DIR")]
    fixtures: PathBuf,
    /// Runs per fixture
    #[arg(long, default_value_t = 5)]
    runs: usize,
}

pub(crate) fn principal() -> String {
    std::env::var("NILS_PRINCIPAL")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(actor)
}

pub(crate) fn load_pack(dir: &std::path::Path, name: &str) -> Result<nils_pack::Pack, Exit> {
    nils_pack::load(&dir.join(name), None)
        .map_err(|e| usage(format!("the pack {name} in {}: {e}", dir.display())))
}

/// The bounds of an answer a person waits for: the caps of the bounded path
/// (Wave 4b §11.5), which the verbs that answer at once run under.
fn bounds() -> Bounds {
    let caps = Caps::default();
    Bounds {
        timeout_ms: caps.sync_timeout_ms,
        max_rows: caps.sync_max_rows,
        max_bytes: caps.sync_max_bytes,
    }
}

/// How long a job's statement may run where nothing names another time.
const JOB_TIMEOUT_MS: u64 = 30 * 60 * 1000;

/// The variable that names another time for a job's statement, in
/// milliseconds. It is read where the statement runs: in the environment of
/// the engine whose worker runs the job, or of the command at the keyboard.
const JOB_TIMEOUT_VAR: &str = "NILS_ASK_JOB_TIMEOUT_MS";

/// The time a job's statement has. Postgres takes a statement's timeout as
/// a 32 bit count of milliseconds, so no time is longer than that.
fn job_timeout_ms(named: Option<&str>) -> u64 {
    named
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(JOB_TIMEOUT_MS)
        .min(i32::MAX as u64)
}

/// The bounds a job runs under (Wave 4b §12.2, the unbounded path): no row
/// or byte cap, so its answer is whole, hashed and may be exported, pinned
/// and promoted, and a job's time rather than an answer's. `nils ask run`
/// beside the registry runs under them, whether a worker runs it for a door
/// that queued it or a person typed it, since neither is a door a person
/// waits at; so does a freeze that keeps every key. Before 2026-11-13 a
/// queued question ran under the caps of the bounded path, and was stopped
/// at their timeout with the advice to queue it as a job, which it was.
fn job_bounds() -> Bounds {
    Bounds {
        timeout_ms: job_timeout_ms(std::env::var(JOB_TIMEOUT_VAR).ok().as_deref()),
        max_rows: u64::MAX,
        max_bytes: u64::MAX,
    }
}

/// What a job says of a statement that ran past a job's time: that it was
/// the job's time it ran past, and the two things left to do.
fn past_a_jobs_time(ms: u64) -> String {
    format!(
        "the question ran past {ms} ms, the time a job has, and was stopped; narrow it (a cohort, a dataset or a tighter where on the set it opens with) and run it again, or give jobs longer with {JOB_TIMEOUT_VAR}, in milliseconds, in the environment of the engine that runs them"
    )
}

/// A run's error as a job says it: a statement stopped by the timeout in a
/// job's words, anything else as it reads.
fn said_by_a_job(e: &run::RunError) -> String {
    match e {
        run::RunError::Exec(ExecError::Timeout(ms)) => past_a_jobs_time(*ms),
        other => other.to_string(),
    }
}

/// A verb of the command line holds every class: it runs as the operator
/// at the keyboard, or as the worker under the principal that queued it.
/// Record 48, D1 of the move: it reads the stacks of a sample sealed now
/// only with `--unsealed-access`, or as a queued job of a caller who held
/// the certificate's grant.
fn scope() -> Scope {
    Scope {
        federated: false,
        classes: [Class::QuasiIdentifying, Class::Sensitive]
            .into_iter()
            .collect(),
        unsealed: crate::sealed::keyboard_reads(),
    }
}

pub(crate) fn ask_command(home: &Home, cmd: AskCommand) -> Result<(), Exit> {
    match cmd {
        AskCommand::Run(args) => ask_run(home, args),
        AskCommand::Validate(args) => validate(home, args),
        AskCommand::Draft(args) => draft(home, args),
        AskCommand::Explain(args) => explain(home, args),
        AskCommand::Options(args) => options(home, args),
        AskCommand::Diagnose(args) => diagnose_cmd(home, args),
        AskCommand::Describe(args) => describe(home, args),
        AskCommand::Handles { command } => handles(home, command),
        AskCommand::Selections { command } => selections(home, command),
        AskCommand::Promote(args) => ask_promote(home, args),
        AskCommand::Time(args) => ask_time(home, args),
        AskCommand::Gate(args) => crate::gate::gate(
            home,
            args.pack_dir,
            &args.pack,
            args.gate,
            args.write,
            args.json,
            args.ask_dsn,
        ),
    }
}

// ------------------------------------------------------- where a call lands

impl Where {
    fn door(&self) -> Result<Option<Door>, Exit> {
        let Some(url) = &self.server else {
            return Ok(None);
        };
        let token = self
            .token
            .clone()
            .or_else(|| std::env::var("NILS_TOKEN").ok().filter(|t| !t.is_empty()))
            .or_else(crate::login::saved_token);
        Door::new(url, token, Caps::default().sync_timeout_ms + 5_000).map(Some)
    }
}

/// This registry, its catalog and its pack: what answers when no door does.
struct Local {
    registry: Registry,
    catalog: Catalog,
}

fn local(home: &Home, at: &Where) -> Result<Local, Exit> {
    let dir = crate::pack_dir(home, at.pack_dir.clone()).map_err(|_| {
        usage("no packs here: pass --pack-dir DIR, or --server URL to ask a running engine")
    })?;
    let pack = load_pack(&dir, &at.pack)?;
    let mut registry = open(home)?;
    let catalog = Catalog::build(&mut registry, &pack).map_err(|e| fail(e.to_string()))?;
    Ok(Local { registry, catalog })
}

impl Local {
    /// The session scheme a document reads; `stored` is the document's id
    /// when it is one the registry holds (2026-10-12).
    fn scheme(&mut self, ask: &Ask, stored: Option<i64>) -> Result<Scheme, Exit> {
        match &ask.scheme {
            Some(nils_ask::ast::SchemeRef::Name(n)) if n != "default" && n != "day" => {
                kept_or_refused(&mut self.registry, n, stored)
            }
            Some(nils_ask::ast::SchemeRef::Inline(m)) => {
                Scheme::from_json(&serde_json::to_string(m).unwrap_or_default())
                    .map_err(|e| usage(format!("the inline scheme: {e}")))
            }
            _ => Ok(Scheme::default()),
        }
    }

    fn setting<'a>(&'a self, scheme: &'a Scheme, scope: &'a Scope) -> Setting<'a> {
        Setting {
            names: &self.catalog,
            scope,
            scheme,
            principal: "",
            bounds: bounds(),
            values_cap: Caps::default().options_values as usize,
        }
    }
}

/// The document a call names: a file, or one the engine holds.
enum Document {
    /// The document a file holds; boxed, because an ask is far larger than
    /// a handle and both travel in one value.
    File(Box<Ask>),
    Stored(i64),
}

impl Which {
    fn read(&self) -> Result<Document, Exit> {
        match (&self.file, self.document) {
            (Some(path), _) => {
                let text = std::fs::read_to_string(path)
                    .map_err(|e| usage(format!("{}: {e}", path.display())))?;
                Ok(Document::File(Box::new(
                    parse(&text).map_err(|e| usage(format!("{}: {e}", path.display())))?,
                )))
            }
            (None, Some(id)) => Ok(Document::Stored(id)),
            (None, None) => Err(usage("--file FILE or --document ID")),
        }
    }

    /// The body a door takes: the document itself, or its handle.
    fn body(&self) -> Result<serde_json::Value, Exit> {
        Ok(match self.read()? {
            Document::File(ask) => json!({"document": ask}),
            Document::Stored(id) => json!({"document_id": id}),
        })
    }
}

/// The document itself, fetching a stored one when the registry holds it.
fn ask_of(local: &mut Local, which: &Which) -> Result<Ask, Exit> {
    match which.read()? {
        Document::File(ask) => Ok(*ask),
        Document::Stored(id) => Ok(document::get(local.registry.store(), id)
            .map_err(|e| fail(e.to_string()))?
            .ok_or_else(|| usage(format!("no document {id}")))?
            .ask),
    }
}

fn print_json(doc: &serde_json::Value) {
    println!("{}", serde_json::to_string_pretty(doc).unwrap_or_default());
}

fn text_of(v: &serde_json::Value) -> String {
    v.as_str()
        .map(String::from)
        .unwrap_or_else(|| v.to_string())
}

/// A handle's row count as the terminal says it: `held` where the list was
/// held back whole and gives no length (record 55 K7, small lists at plain,
/// the ruling of 2026-10-13).
fn rows_or_held(v: &serde_json::Value) -> String {
    if v.is_null() {
        "held".to_string()
    } else {
        v.to_string()
    }
}

// ------------------------------------------------------------------ validate

fn validate(home: &Home, args: AskValidateArgs) -> Result<(), Exit> {
    let doc = match args.at.door()? {
        Some(door) => {
            let mut body = args.which.body()?;
            if args.repair {
                body["mode"] = json!("repair");
            }
            door.post("/api/ask/validate", &body)?
        }
        None => {
            let mut l = local(home, &args.at)?;
            let scope = scope();
            let (ask, repairs) = match (&args.which.file, args.repair) {
                (Some(path), true) => {
                    let text = std::fs::read_to_string(path)
                        .map_err(|e| usage(format!("{}: {e}", path.display())))?;
                    // as the door under mode repair: the values read too
                    nils_ask::parse_read(&text, &l.catalog)
                        .map_err(|e| usage(format!("{}: {e}", path.display())))?
                }
                _ => (ask_of(&mut l, &args.which)?, Vec::new()),
            };
            let prepared = nils_ask::prepare(ask.clone(), &l.catalog, &scope).map_err(refused)?;
            // strict validate compiles what run would, as the door does
            // (kineuro/nils#93), so what only the compiler refuses is
            // refused here too (2026-10-12)
            if !args.repair {
                let scheme = l.scheme(&ask, args.which.document)?;
                let issues =
                    run::not_compilable(&mut l.registry, &ask, &l.catalog, &scope, &scheme);
                if !issues.is_empty() {
                    return Err(refused(nils_ask::Error::Invalid(issues)));
                }
            }
            json!({
                "hash": prepared.hash,
                "bound_hash": prepared.bound_hash,
                "warnings": prepared.validated.warnings,
                "pinned": prepared.pinned.iter().map(|(s, n, v)| json!({"set": s, "selection": n, "version": v})).collect::<Vec<_>>(),
                "repairs": repairs,
                "order": prepared.validated.order,
            })
        }
    };
    if args.at.json {
        print_json(&doc);
        return Ok(());
    }
    println!("hash {}", text_of(&doc["hash"]));
    for r in doc["repairs"].as_array().into_iter().flatten() {
        println!("repaired {}: {}", text_of(&r["path"]), text_of(&r["what"]));
    }
    for p in doc["pinned"].as_array().into_iter().flatten() {
        println!(
            "pinned   {} reads {} at version {}",
            text_of(&p["set"]),
            text_of(&p["selection"]),
            p["version"]
        );
    }
    for w in doc["warnings"].as_array().into_iter().flatten() {
        println!(
            "warning  {} at {}: {} ({})",
            text_of(&w["code"]),
            text_of(&w["path"]),
            text_of(&w["message"]),
            text_of(&w["next"])
        );
    }
    Ok(())
}

// ------------------------------------------------------------------- explain

fn explain(home: &Home, args: AskExplainArgs) -> Result<(), Exit> {
    if !matches!(args.dialect.as_str(), "sqlite" | "postgres" | "both") {
        return Err(usage(format!(
            "--dialect is sqlite, postgres or both, not {}",
            args.dialect
        )));
    }
    let doc = match args.at.door()? {
        Some(door) => door.post("/api/ask/explain", &args.which.body()?)?,
        None => {
            let mut l = local(home, &args.at)?;
            let ask = ask_of(&mut l, &args.which)?;
            let scheme = l.scheme(&ask, args.which.document)?;
            let scope = scope();
            let ex = run::explain(&mut l.registry, ask, &l.catalog, &scope, &scheme)
                .map_err(run_refused)?;
            serde_json::to_value(ex).unwrap_or_default()
        }
    };
    if args.at.json {
        print_json(&doc);
        return Ok(());
    }
    println!("hash {}", text_of(&doc["hash"]));
    println!(
        "{} parameters, columns {}",
        doc["params"],
        doc["columns"]
            .as_array()
            .map(|a| a.iter().map(text_of).collect::<Vec<_>>().join(", "))
            .unwrap_or_default()
    );
    for i in doc["inlined"].as_array().into_iter().flatten() {
        println!(
            "inlined {} from {} at version {}",
            text_of(&i["set"]),
            text_of(&i["name"]),
            i["version"]
        );
    }
    for dialect in ["sqlite", "postgres"] {
        if args.dialect == "both" || args.dialect == dialect {
            println!("\n-- {dialect}\n{}", text_of(&doc[dialect]));
        }
    }
    Ok(())
}

// ------------------------------------------------------------------- options

fn options(home: &Home, args: AskSetArgs) -> Result<(), Exit> {
    let doc = match args.at.door()? {
        Some(door) => {
            let mut body = args.which.body()?;
            if let Some(set) = &args.set {
                body["set"] = json!(set);
            }
            door.post("/api/ask/options", &body)?
        }
        None => {
            let mut l = local(home, &args.at)?;
            let ask = ask_of(&mut l, &args.which)?;
            let scheme = l.scheme(&ask, args.which.document)?;
            let epoch = l.registry.meta().epoch;
            let scope = scope();
            let setting = l.setting(&scheme, &scope);
            let opts = affordance::options(epoch, &ask, args.set.as_deref(), &setting)
                .map_err(|e| usage(e.to_string()))?;
            serde_json::to_value(opts).unwrap_or_default()
        }
    };
    if args.at.json {
        print_json(&doc);
        return Ok(());
    }
    println!(
        "{} ({}s)   epoch {}   token {}",
        text_of(&doc["set"]),
        text_of(&doc["grain"]),
        doc["epoch"],
        text_of(&doc["token"])
    );
    println!("{}", text_of(&doc["describe"]));
    for d in doc["diagnostics"].as_array().into_iter().flatten() {
        println!(
            "warning {} at {}: {}",
            text_of(&d["code"]),
            text_of(&d["path"]),
            text_of(&d["message"])
        );
    }
    println!("\nmoves");
    for m in doc["moves"].as_array().into_iter().flatten() {
        println!("{:>4}  {}", m["id"], text_of(&m["template"]));
        for h in m["holes"].as_array().into_iter().flatten() {
            let fillers: Vec<String> = h["fillers"]
                .as_array()
                .map(|a| a.iter().take(8).map(text_of).collect())
                .unwrap_or_default();
            let more = h["fillers"].as_array().map(|a| a.len()).unwrap_or(0);
            println!(
                "        {} ({}{}){}",
                text_of(&h["name"]),
                text_of(&h["type"]),
                if h["optional"].as_bool().unwrap_or(false) {
                    ", optional"
                } else {
                    ""
                },
                if fillers.is_empty() {
                    String::new()
                } else {
                    format!(
                        ": {}{}",
                        fillers.join(", "),
                        if more > fillers.len() {
                            format!(" and {} more", more - fillers.len())
                        } else {
                            String::new()
                        }
                    )
                }
            );
        }
    }
    for n in doc["next"].as_array().into_iter().flatten() {
        println!("next    {}", text_of(n));
    }
    Ok(())
}

// ------------------------------------------------------------------ diagnose

fn diagnose_cmd(home: &Home, args: AskDiagnoseArgs) -> Result<(), Exit> {
    let doc = match args.at.door()? {
        Some(door) => {
            let mut body = args.which.body()?;
            body["keys"] = json!(args.keys);
            door.post("/api/ask/diagnose", &body)?
        }
        None => {
            let mut l = local(home, &args.at)?;
            let ask = ask_of(&mut l, &args.which)?;
            let scheme = l.scheme(&ask, args.which.document)?;
            let scope = scope();
            // as the door: the timeout is for the diagnosis as a whole, and
            // counts that run past it are said, on a diagnosis that is valid
            let d = diagnose::diagnose_within(
                &mut l.registry,
                ask,
                Vec::new(),
                &l.catalog,
                &scope,
                &scheme,
                bounds(),
                args.keys,
                None,
                Some(bounds().timeout_ms),
            )
            .map_err(|e| fail(e.to_string()))?;
            let d = match args.which.document {
                Some(id) => d.of_stored(id),
                None => d,
            };
            serde_json::to_value(d).unwrap_or_default()
        }
    };
    if args.at.json {
        print_json(&doc);
        return Ok(());
    }
    if !doc["valid"].as_bool().unwrap_or(false) {
        for i in doc["issues"].as_array().into_iter().flatten() {
            println!(
                "{} at {}: {}\n  {}",
                text_of(&i["code"]),
                text_of(&i["path"]),
                text_of(&i["message"]),
                text_of(&i["next"])
            );
        }
        return Err(Exit {
            code: crate::USAGE,
            message: String::new(),
        });
    }
    let cost = &doc["cost"];
    println!(
        "cost {}   {} sets, {} near, {} groups",
        text_of(&cost["class"]),
        cost["sets"],
        cost["near"],
        cost["groups"]
    );
    if let Some(why) = doc["zero_rows"].as_str() {
        println!("no rows: {why}");
    }
    print_unavailable(&doc);
    println!("\nfunnel");
    for s in doc["funnel"].as_array().into_iter().flatten() {
        println!(
            "{:>28}  {:>6} rows  {:>6} subjects   {}",
            format!("{}/{}", text_of(&s["set"]), text_of(&s["stage"])),
            s["rows"],
            s["subjects"],
            if s["on_path"].as_bool().unwrap_or(false) {
                ""
            } else {
                "(a helper set)"
            }
        );
    }
    for d in doc["drops"].as_array().into_iter().flatten() {
        // each with its set: the drops of the sets the answer reads its
        // rows through are listed beside its own, in rows of their set
        println!(
            "drop   {}/{}: {} to {} rows, {} unknown",
            text_of(&d["set"]),
            text_of(&d["clause"]),
            d["before"],
            d["after"],
            d["nulls"]
        );
    }
    for t in doc["ties"].as_array().into_iter().flatten() {
        println!("ties   {} rows in {}", t[1], text_of(&t[0]));
    }
    for c in doc["coarse"].as_array().into_iter().flatten() {
        println!("coarse {} rows in {}", c[1], text_of(&c[0]));
    }
    for w in doc["warnings"].as_array().into_iter().flatten() {
        println!(
            "warning {}: {}",
            text_of(&w["code"]),
            text_of(&w["message"])
        );
    }
    for n in doc["next"].as_array().into_iter().flatten() {
        println!("next   {}", text_of(n));
    }
    Ok(())
}

/// The line that says a diagnosis is valid and what of it was not counted
/// because the counts ran past their time; nothing where all was counted.
fn print_unavailable(diagnosis: &serde_json::Value) {
    let u = &diagnosis["unavailable"];
    if u.is_null() {
        return;
    }
    println!(
        "valid, not counted ({} after {} ms): {}",
        text_of(&u["code"]),
        u["budget_ms"],
        u["parts"]
            .as_array()
            .map(|a| a.iter().map(text_of).collect::<Vec<_>>().join(", "))
            .unwrap_or_default()
    );
}

// ------------------------------------------------------------------ describe

fn describe(home: &Home, args: AskDocArgs) -> Result<(), Exit> {
    let doc = match args.at.door()? {
        Some(door) => door.post("/api/ask/describe", &args.which.body()?)?,
        None => {
            let mut l = local(home, &args.at)?;
            let ask = ask_of(&mut l, &args.which)?;
            let scheme = l.scheme(&ask, args.which.document)?;
            let scope = scope();
            let setting = l.setting(&scheme, &scope);
            let d = affordance::describe(&ask, &setting).map_err(|e| usage(e.to_string()))?;
            serde_json::to_value(d).unwrap_or_default()
        }
    };
    if args.at.json {
        print_json(&doc);
        return Ok(());
    }
    for s in doc["sets"].as_array().into_iter().flatten() {
        println!("{}", text_of(&s[1]));
    }
    println!("\nconventions");
    for c in doc["conventions"].as_array().into_iter().flatten() {
        println!("  {}", text_of(c));
    }
    if let Some(d) = doc["denominators"].as_array().filter(|a| !a.is_empty()) {
        println!("denominators");
        for x in d {
            println!("  {} counts {}", text_of(&x[0]), text_of(&x[1]));
        }
    }
    if let Some(m) = doc["mechanisms"].as_array().filter(|a| !a.is_empty()) {
        println!("mechanisms");
        for x in m {
            println!(
                "  {} chose {} by {}",
                text_of(&x[0]),
                text_of(&x[1]),
                text_of(&x[2])
            );
        }
    }
    println!("disclosure {}", text_of(&doc["disclosure"]));
    println!("{}", text_of(&doc["answer"]));
    Ok(())
}

// ------------------------------------------------------------------- handles

fn handles(home: &Home, cmd: HandlesCommand) -> Result<(), Exit> {
    match cmd {
        HandlesCommand::List {
            withdrawn,
            limit,
            json,
        } => {
            let mut registry = open(home)?;
            let rows =
                handle::list(registry.store(), withdrawn).map_err(|e| fail(e.to_string()))?;
            if json {
                let doc: Vec<serde_json::Value> = rows
                    .iter()
                    .take(limit)
                    .map(|h| serde_json::to_value(h).unwrap_or_default())
                    .collect();
                print_json(&json!({"count": rows.len(), "handles": doc}));
                return Ok(());
            }
            for h in rows.iter().take(limit) {
                println!(
                    "{:>6}  {:<24}  {:<8}  {:>7} rows  {}  {}",
                    h.id,
                    h.name.clone().unwrap_or_else(|| "-".into()),
                    h.grain.name(),
                    h.row_count_shown()
                        .map_or_else(|| "held".to_string(), |n| n.to_string()),
                    if h.has_rows() { "kept   " } else { "dropped" },
                    h.created_at
                );
            }
            Ok(())
        }
        HandlesCommand::Show(args) => {
            let doc = match args.at.door()? {
                Some(door) => door.get(&format!("/api/ask/handles/{}", args.handle))?,
                None => {
                    let mut registry = open(home)?;
                    let h = handle::get(registry.store(), args.handle)
                        .map_err(|e| fail(e.to_string()))?
                        .ok_or_else(|| usage(format!("no handle {}", args.handle)))?;
                    let pins = handle::pinned_by(registry.store(), args.handle)
                        .map_err(|e| fail(e.to_string()))?;
                    let pages = handle::page_count(registry.store(), args.handle)
                        .map_err(|e| fail(e.to_string()))?;
                    let reads = handle::read_count(registry.store(), args.handle)
                        .map_err(|e| fail(e.to_string()))?;
                    let mut v = serde_json::to_value(&h).unwrap_or_default();
                    v["row_count"] = json!(h.row_count_shown());
                    v["held_back"] = json!(h.held_back());
                    v["pinned_by"] = json!(pins);
                    v["pages"] = json!(pages);
                    v["reads"] = json!(reads);
                    v
                }
            };
            if args.at.json {
                print_json(&doc);
                return Ok(());
            }
            println!(
                "handle {}   {}   {} rows   {} pages   {}",
                doc["id"],
                text_of(&doc["grain"]),
                rows_or_held(&doc["row_count"]),
                doc["pages"],
                doc["name"]
                    .as_str()
                    .map(|n| format!("named {n}"))
                    .unwrap_or_else(|| "unnamed".into())
            );
            println!(
                "hash {}   epoch {}   scheme {}   {}",
                doc["content_hash"]
                    .as_str()
                    .unwrap_or("none: the answer was capped"),
                doc["epoch"],
                text_of(&doc["scheme_digest"]),
                text_of(&doc["disclosure"])
            );
            println!(
                "{} at {} on {}   pack {}",
                text_of(&doc["principal"]),
                text_of(&doc["created_at"]),
                text_of(&doc["node"]),
                text_of(&doc["pack_version"])
            );
            let columns: Vec<String> = doc["columns"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|c| format!("{} ({})", text_of(&c["name"]), text_of(&c["type"])))
                        .collect()
                })
                .unwrap_or_default();
            println!("columns {}", columns.join(", "));
            for p in doc["pinned_by"].as_array().into_iter().flatten() {
                println!("pinned by {}", text_of(p));
            }
            if let Some(w) = doc["withdrawn_at"].as_str() {
                println!(
                    "withdrawn {} by {}: {}",
                    w,
                    text_of(&doc["withdrawn_by"]),
                    text_of(&doc["withdrawn_why"])
                );
            }
            Ok(())
        }
        HandlesCommand::Export(args) => export(home, args),
        HandlesCommand::Prune { keep_days, json } => {
            let mut registry = open(home)?;
            let now = nils_registry::time::now_iso();
            let pruned = handle::prune(registry.store(), &now, keep_days)
                .map_err(|e| fail(e.to_string()))?;
            if json {
                print_json(&serde_json::to_value(&pruned).unwrap_or_default());
                return Ok(());
            }
            println!(
                "dropped the rows of {} handles unread for {keep_days} days",
                pruned.dropped.len()
            );
            for (id, why) in &pruned.pinned {
                println!("kept {id}: {}", why.join(", "));
            }
            Ok(())
        }
    }
}

/// A handle's rows as CSV, read from its stored pages: no compiler, no
/// statement, no database driver (§15, slice 10).
fn export(home: &Home, args: ExportArgs) -> Result<(), Exit> {
    // record 55 K7, small lists at plain (the ruling of 2026-10-13): a
    // handle whose list was held back whole holds no row, and says so
    let held: bool;
    let (columns, pages): (Vec<String>, Vec<Vec<Vec<serde_json::Value>>>) = match args.at.door()? {
        Some(door) => {
            let head = door.get(&format!("/api/ask/handles/{}", args.handle))?;
            held = head["row_count"].is_null();
            let columns = head["columns"]
                .as_array()
                .map(|a| a.iter().map(|c| text_of(&c["name"])).collect())
                .unwrap_or_default();
            let n = head["pages"].as_i64().unwrap_or(0);
            let mut pages = Vec::new();
            for page in 0..n {
                let doc = door.get(&format!(
                    "/api/ask/handles/{}/rows?page={page}",
                    args.handle
                ))?;
                pages.push(
                    serde_json::from_value(doc["rows"].clone())
                        .map_err(|e| fail(format!("page {page}: {e}")))?,
                );
            }
            (columns, pages)
        }
        None => {
            let mut registry = open(home)?;
            let h = handle::get(registry.store(), args.handle)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| usage(format!("no handle {}", args.handle)))?;
            if !h.has_rows() {
                return Err(usage(format!(
                    "handle {} has expired: its rows were dropped by retention and only its metadata, hash and ask remain",
                    args.handle
                )));
            }
            // record 48, D1 of the move: as the rows door reads it
            let scope = scope();
            if !scope.unsealed && h.suppression["sealed"] != "withheld" {
                return Err(usage(crate::sealed::refusal(&format!(
                    "handle {}, answered with the stacks of a sealed sample in it or before they were withheld,",
                    args.handle
                ))));
            }
            held = h.rows_held();
            let n = handle::page_count(registry.store(), args.handle)
                .map_err(|e| fail(e.to_string()))?;
            let mut pages = Vec::new();
            for page in 0..n {
                if let Some(mut rows) = handle::page(registry.store(), args.handle, page)
                    .map_err(|e| fail(e.to_string()))?
                {
                    crate::ask_doors::withhold_rows(registry.store(), &h, &scope, &mut rows)
                        .map_err(|r| fail(r.body.to_string()))?;
                    pages.push(rows);
                }
            }
            // Wave 4c §6.1: an export is a read, audited like a page.
            let columns: Vec<String> = h.columns.iter().map(|c| c.name.clone()).collect();
            let total: usize = pages.iter().map(Vec::len).sum();
            let epoch = registry.meta().epoch;
            handle::read_audit(
                registry.store(),
                &principal(),
                args.handle,
                &columns,
                total,
                Some("nils ask handles export"),
                epoch,
            )
            .map_err(|e| fail(e.to_string()))?;
            (columns, pages)
        }
    };
    let mut writer: Box<dyn std::io::Write> = match &args.out {
        Some(path) => Box::new(
            std::fs::File::create(path).map_err(|e| usage(format!("{}: {e}", path.display())))?,
        ),
        None => Box::new(std::io::stdout()),
    };
    let mut csv = csv::Writer::from_writer(&mut writer);
    csv.write_record(&columns)
        .map_err(|e| fail(format!("the header: {e}")))?;
    let mut rows = 0;
    for page in &pages {
        for row in page {
            let cells: Vec<String> = row
                .iter()
                .map(|c| match c {
                    serde_json::Value::Null => String::new(),
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect();
            csv.write_record(&cells)
                .map_err(|e| fail(format!("a row: {e}")))?;
            rows += 1;
        }
    }
    csv.flush().map_err(|e| fail(e.to_string()))?;
    drop(csv);
    if held {
        eprintln!(
            "handle {} holds no rows: its answer was {}",
            args.handle,
            nils_ask::validate::held_list_why()
        );
    } else if let Some(path) = &args.out {
        println!("{rows} rows to {}", path.display());
    }
    Ok(())
}

// ---------------------------------------------------------------- selections

fn selections(home: &Home, cmd: SelectionsCommand) -> Result<(), Exit> {
    match cmd {
        SelectionsCommand::Save(args) => {
            let doc = match args.at.door()? {
                Some(door) => {
                    let mut body = args.which.body()?;
                    if let Some(n) = &args.note {
                        body["note"] = json!(n);
                    }
                    if let Some(d) = &args.description {
                        body["description"] = json!(d);
                    }
                    door.put(&format!("/api/ask/selections/{}", args.name), &body)?
                }
                None => {
                    let mut l = local(home, &args.at)?;
                    let ask = ask_of(&mut l, &args.which)?;
                    let scope = scope();
                    let prepared = nils_ask::prepare(ask, &l.catalog, &scope).map_err(refused)?;
                    let saved = selection::save(
                        &mut l.registry,
                        &args.name,
                        &prepared.ask,
                        &prepared.bound_hash,
                        &principal(),
                        args.note.as_deref(),
                        args.description.as_deref(),
                    )
                    .map_err(|e| usage(e.to_string()))?;
                    serde_json::to_value(saved).unwrap_or_default()
                }
            };
            if args.at.json {
                print_json(&doc);
                return Ok(());
            }
            println!(
                "{} at version {}   hash {}   epoch {}",
                text_of(&doc["name"]),
                doc["version"],
                text_of(&doc["hash"]),
                doc["epoch"]
            );
            Ok(())
        }
        SelectionsCommand::List { json } => {
            let mut registry = open(home)?;
            let rows = selection::list(registry.store()).map_err(|e| fail(e.to_string()))?;
            if json {
                print_json(&serde_json::to_value(&rows).unwrap_or_default());
                return Ok(());
            }
            for s in &rows {
                println!(
                    "{:<28}  version {:<4}  {}  {}",
                    s.name,
                    s.current_version,
                    s.owner,
                    s.cohort_id
                        .map(|c| format!("the source ask of cohort {c}"))
                        .unwrap_or_default()
                );
            }
            Ok(())
        }
        SelectionsCommand::Show(args) => {
            let doc = match args.at.door()? {
                Some(door) => door.get(&format!("/api/ask/selections/{}", args.name))?,
                None => {
                    let (name, version) = match args.name.rsplit_once('@') {
                        Some((n, v)) => (
                            n.to_string(),
                            Some(
                                v.parse::<u64>()
                                    .map_err(|_| usage(format!("{v} is not a version")))?,
                            ),
                        ),
                        None => (args.name.clone(), None),
                    };
                    let mut registry = open(home)?;
                    let v = selection::get(registry.store(), &name, version)
                        .map_err(|e| fail(e.to_string()))?
                        .ok_or_else(|| usage(format!("no selection {}", args.name)))?;
                    serde_json::to_value(v).unwrap_or_default()
                }
            };
            if args.at.json {
                print_json(&doc);
                return Ok(());
            }
            println!(
                "{} version {} of {}   hash {}   {} by {}",
                text_of(&doc["name"]),
                doc["version"],
                doc["current_version"],
                text_of(&doc["hash"]),
                text_of(&doc["created_at"]),
                text_of(&doc["actor"])
            );
            if let Some(note) = doc["note"].as_str() {
                println!("note {note}");
            }
            println!(
                "{}",
                nils_ask::to_yaml(
                    &serde_json::from_value(doc["ask"].clone())
                        .map_err(|e| fail(format!("the stored ask: {e}")))?
                )
                .map_err(|e| fail(e.to_string()))?
            );
            Ok(())
        }
    }
}

/// The session scheme kept under a name, or a refusal that names it and
/// what to do, exit 2, as the doors refuse it (2026-10-12): a stored
/// document whose scheme was removed failed as the engine's own fault.
fn kept_or_refused(
    registry: &mut Registry,
    name: &str,
    stored: Option<i64>,
) -> Result<Scheme, Exit> {
    crate::kept_scheme(registry, name)?.ok_or_else(|| {
        refused(nils_ask::Error::Invalid(vec![
            nils_ask::validate::scheme_not_kept(name, stored),
        ]))
    })
}

/// A refused document, with every issue and the call that settles it.
fn refused(e: nils_ask::Error) -> Exit {
    match e {
        nils_ask::Error::Invalid(issues) => {
            let mut message = String::from("the document is refused:");
            for i in &issues {
                message.push_str(&format!(
                    "\n  {} at {}: {} ({})",
                    i.code.name(),
                    i.path,
                    i.message,
                    i.next
                ));
            }
            usage(message)
        }
        other => usage(other.to_string()),
    }
}

fn ask_run(home: &Home, args: AskRunArgs) -> Result<(), Exit> {
    // A running engine answers the same call, and leaves the same handle.
    if let Some(url) = &args.server {
        let at = Where {
            server: Some(url.clone()),
            token: args.token.clone(),
            pack_dir: None,
            pack: args.pack.clone(),
            json: args.json,
        };
        let door = at.door()?.expect("a server was named");
        let which = Which {
            file: args.file.clone(),
            document: args.document,
        };
        let mut body = which.body()?;
        if let Some(n) = &args.name {
            body["name"] = json!(n);
        }
        body["keep"] = json!(args.keep);
        let doc = door.post("/api/ask/run", &body)?;
        if args.json {
            print_json(&doc);
        } else {
            println!(
                "nils ask run   handle {}   {} rows   hash {}   {}",
                doc["handle"],
                rows_or_held(&doc["row_count"]),
                text_of(&doc["hash"]),
                if doc["truncated"].as_bool().unwrap_or(false) {
                    "truncated"
                } else {
                    "complete"
                }
            );
        }
        return Ok(());
    }
    let dir = crate::pack_dir(home, args.pack_dir.clone()).map_err(|_| {
        usage("no packs here: pass --pack-dir DIR, or --server URL to run on a running engine")
    })?;
    let mut registry = open(home)?;
    let pack = load_pack(&dir, &args.pack)?;
    let who = principal();
    let ask = match (&args.document, &args.file) {
        (Some(id), _) => {
            document::get(registry.store(), *id)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| usage(format!("no document {id}")))?
                .ask
        }
        (None, Some(path)) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| usage(format!("{}: {e}", path.display())))?;
            parse(&text).map_err(|e| usage(format!("{}: {e}", path.display())))?
        }
        (None, None) => return Err(usage("--document ID or --file FILE")),
    };
    let scheme = match &ask.scheme {
        Some(nils_ask::ast::SchemeRef::Name(n)) if n != "default" && n != "day" => {
            kept_or_refused(&mut registry, n, args.document)?
        }
        Some(nils_ask::ast::SchemeRef::Inline(m)) => {
            Scheme::from_json(&serde_json::to_string(m).unwrap_or_default())
                .map_err(|e| usage(format!("the inline scheme: {e}")))?
        }
        _ => Scheme::default(),
    };
    let catalog = Catalog::build(&mut registry, &pack).map_err(|e| fail(e.to_string()))?;
    let job_name = args
        .name
        .clone()
        .or_else(|| ask.name.clone())
        .unwrap_or_else(|| "ask".to_string());
    let job = job::claim(
        registry.store(),
        &Claim {
            kind: "ask",
            name: &job_name,
            args: json!({"document": args.document, "file": args.file, "name": args.name, "keep": args.keep}),
        },
    )
    .map_err(|e| fail(e.to_string()))?;
    // Wave 4c §6.1: under a claim a door queued, the detail the job
    // recorded decides the scope and the projection, never the worker's
    // own; a worker from before grants hands the roles instead. From a
    // terminal, the operator at the keyboard holds every class.
    let queued = std::env::var("NILS_JOB_DETAIL")
        .ok()
        .map(|d| crate::grants::Detail::parse(d.trim()).unwrap_or_default())
        .or_else(|| {
            std::env::var("NILS_JOB_ROLES")
                .ok()
                .filter(|r| !r.is_empty())
                .map(|list| crate::grants::Detail::of_steps(list.split(',')))
        });
    let (scope, may_project_raw) = match queued {
        Some(detail) => (
            {
                let mut scope = crate::ask_doors::scope_of_detail(detail);
                scope.unsealed = crate::sealed::keyboard_reads();
                scope
            },
            detail == crate::grants::Detail::Sensitive
                && std::env::var("NILS_JOB_RAW").ok().as_deref() == Some("1"),
        ),
        None => (scope(), true),
    };
    let pack_version = pack.version.to_string();
    let node = job::hostname();
    let outcome = run::run(
        &mut registry,
        Request {
            ask,
            names: &catalog,
            scope: &scope,
            principal: &who,
            node: &node,
            pack_version: Some(&pack_version),
            scheme: &scheme,
            // a job's bounds, queued or typed: not the caps of the door a
            // person waits at
            bounds: job_bounds(),
            page_rows: Caps::default().page_rows as usize,
            name: args.name.as_deref(),
            keep: args.keep,
            after: None,
            limit: None,
            may_project_raw,
            purpose: Some("nils ask run"),
            reader: None,
        },
    );
    match outcome {
        Ok(out) => {
            job::finish(registry.store(), job, State::Done, None)
                .map_err(|e| fail(e.to_string()))?;
            // Record 55 K7 (spec §7.1): the keyboard holds every class, and
            // what it read raw is audited, one row per run
            if queued.is_none() {
                let epoch = registry.meta().epoch;
                handle::read_audit(
                    registry.store(),
                    &who,
                    out.handle.id,
                    &out.answer.columns,
                    out.answer.rows.len(),
                    Some("nils ask run at the keyboard"),
                    epoch,
                )
                .map_err(|e| fail(e.to_string()))?;
            }
            let doc = json!({
                "handle": out.handle.id,
                "hash": out.hash,
                "grain": out.handle.grain,
                // record 55 K7, small lists at plain (the ruling of
                // 2026-10-13): a list held back whole gives no length
                "row_count": out.answer.row_count(),
                "content_hash": out.handle.content_hash,
                "truncated": out.answer.truncated,
                "columns": out.answer.columns,
                // record 55 K7: under a queued detail below quasi, the
                // columns it answered as shapes and those with values held
                // back for a group too small; none at the keyboard
                "shaped": out.answer.shaped_names(),
                "held_back": out.answer.held_back_named(),
                "kept": out.kept.iter().map(|k| k.id).collect::<Vec<_>>(),
                "drift": out.drift,
                "job": job,
            });
            // 2026-12-06: who is under a grouped answer, each once
            let mut doc = doc;
            if let Some(subjects) = &out.subjects {
                doc["subjects"] = json!(subjects);
            }
            // Wave 4c §6.1: the job row carries what it produced.
            job::set_result(registry.store(), job, &doc).map_err(|e| fail(e.to_string()))?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else {
                println!(
                    "nils ask run   handle {}   {} rows   hash {}   {}",
                    out.handle.id,
                    out.answer
                        .row_count()
                        .map_or_else(|| "held".to_string(), |n| n.to_string()),
                    out.hash,
                    if out.answer.truncated {
                        "truncated"
                    } else {
                        "complete"
                    }
                );
            }
            Ok(())
        }
        Err(e) => {
            // a statement that ran past a job's time says so, and never to
            // queue it as a job
            let said = said_by_a_job(&e);
            let _ = job::finish(registry.store(), job, State::Failed, Some(&said));
            Err(match e {
                run::RunError::Exec(ExecError::Timeout(_)) => fail(said),
                other => run_refused(other),
            })
        }
    }
}

/// A run's error as the command line says it: a refusal of the document,
/// what the validator, the compiler or the post pass refuses, names its
/// issues and exits 2, as `validate` does and as a door's 400 reads through
/// `--server`; anything else is a failure (2026-10-12).
fn run_refused(e: run::RunError) -> Exit {
    match e {
        run::RunError::Ask(a) => refused(a),
        run::RunError::Compile(c) => refused(nils_ask::Error::Invalid(c.issues())),
        run::RunError::Measure(m) => refused(nils_ask::Error::Invalid(vec![m.issue()])),
        other => fail(other.to_string()),
    }
}

fn ask_promote(home: &Home, args: AskPromoteArgs) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let who = principal();
    let job = job::claim(
        registry.store(),
        &Claim {
            kind: "ask",
            name: &args.cohort,
            args: json!({"handle": args.handle, "cohort": args.cohort, "create": args.create}),
        },
    )
    .map_err(|e| fail(e.to_string()))?;
    match promote::promote(
        &mut registry,
        args.handle,
        &args.cohort,
        &who,
        args.reason.as_deref(),
        args.create,
    ) {
        Ok(p) => {
            job::finish(registry.store(), job, State::Done, None)
                .map_err(|e| fail(e.to_string()))?;
            // Wave 4c section 6.1: the job row carries what it produced.
            job::set_result(
                registry.store(),
                job,
                &serde_json::to_value(&p).unwrap_or_default(),
            )
            .map_err(|e| fail(e.to_string()))?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&p).unwrap_or_default());
            } else {
                println!(
                    "nils ask promote   cohort {}   {} grain, {} rows   added {}   already {}   epoch {}{}",
                    p.cohort,
                    p.grain,
                    p.rows,
                    p.added,
                    p.already,
                    p.epoch,
                    if p.source_moved {
                        "   the source ask has moved"
                    } else {
                        ""
                    }
                );
            }
            Ok(())
        }
        Err(e) => {
            let _ = job::finish(registry.store(), job, State::Failed, Some(&e.to_string()));
            Err(fail(e.to_string()))
        }
    }
}

fn percentile(sorted: &[u128], p: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn ask_time(home: &Home, args: AskTimeArgs) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let pack = load_pack(&args.pack_dir, &args.pack)?;
    let catalog = Catalog::build(&mut registry, &pack).map_err(|e| fail(e.to_string()))?;
    let scope = scope();
    let scheme = Scheme::default();
    let who = principal();
    let mut files: Vec<PathBuf> = std::fs::read_dir(&args.fixtures)
        .map_err(|e| usage(format!("{}: {e}", args.fixtures.display())))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".ask.yml"))
        .collect();
    files.sort();
    let mut shapes = Vec::new();
    for path in &files {
        let text =
            std::fs::read_to_string(path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
        let ask = parse(&text).map_err(|e| usage(format!("{}: {e}", path.display())))?;
        let name = path
            .file_name()
            .map(|f| f.to_string_lossy().trim_end_matches(".ask.yml").to_string())
            .unwrap_or_default();
        let mut times: Vec<u128> = Vec::new();
        let mut rows = 0;
        let mut truncated = false;
        let mut error: Option<String> = None;
        for _ in 0..args.runs.max(1) {
            let started = Instant::now();
            let result = run::run(
                &mut registry,
                Request {
                    ask: ask.clone(),
                    names: &catalog,
                    scope: &scope,
                    principal: &who,
                    node: "time",
                    pack_version: None,
                    scheme: &scheme,
                    bounds: bounds(),
                    page_rows: 200,
                    name: None,
                    keep: false,
                    after: None,
                    limit: None,
                    may_project_raw: false,
                    purpose: None,
                    reader: None,
                },
            );
            times.push(started.elapsed().as_millis());
            match result {
                Ok(out) => {
                    rows = out.answer.rows.len();
                    truncated = out.answer.truncated;
                }
                Err(e) => error = Some(e.to_string()),
            }
        }
        times.sort_unstable();
        let started = Instant::now();
        let diagnosed = diagnose::diagnose(
            &mut registry,
            ask.clone(),
            Vec::new(),
            &catalog,
            &scope,
            &scheme,
            bounds(),
            false,
            None,
        );
        let diagnose_ms = started.elapsed().as_millis();
        shapes.push(json!({
            "fixture": name,
            "runs": times.len(),
            "p50_ms": percentile(&times, 50.0),
            "p95_ms": percentile(&times, 95.0),
            "rows": rows,
            "truncated": truncated,
            "error": error,
            "diagnose_ms": diagnose_ms,
            "diagnose_stages": diagnosed.map(|d| d.funnel.len()).unwrap_or(0),
        }));
    }
    let doc = json!({
        "backend": format!("{:?}", registry.config().backend).to_lowercase(),
        "runs": args.runs,
        "caps": Caps::default(),
        "shapes": shapes,
    });
    println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    Ok(())
}

/// `nils ask draft`: the draft affordance, in process or at a door.
fn draft(home: &Home, args: AskDraftArgs) -> Result<(), Exit> {
    let text = if args.file.to_str() == Some("-") {
        let mut t = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut t)
            .map_err(|e| usage(format!("standard input: {e}")))?;
        t
    } else {
        std::fs::read_to_string(&args.file)
            .map_err(|e| usage(format!("{}: {e}", args.file.display())))?
    };
    let doc = match args.at.door()? {
        Some(door) => door.post("/api/ask/draft", &json!({"text": text}))?,
        None => {
            let mut registry = open(home)?;
            let dir = crate::pack_dir(home, args.at.pack_dir.clone()).map_err(|_| {
                usage("no packs here: pass --pack-dir DIR, when drafting in process")
            })?;
            let pack = load_pack(&dir, &args.at.pack)?;
            let catalog = Catalog::build(&mut registry, &pack).map_err(|e| fail(e.to_string()))?;
            let scope = scope();
            let scheme = Scheme::default();
            let s = nils_ask::affordance::Setting {
                names: &catalog,
                scope: &scope,
                scheme: &scheme,
                principal: &principal(),
                bounds: bounds(),
                values_cap: Caps::default().options_values as usize,
            };
            // as the door: the counts have the draft's time together
            let d = nils_ask::affordance::draft_within(
                &mut registry,
                &text,
                &s,
                None,
                Some(Caps::default().draft_timeout_ms),
            )
            .map_err(|e| fail(e.to_string()))?;
            serde_json::to_value(d).unwrap_or_default()
        }
    };
    if args.at.json {
        print_json(&doc);
        return Ok(());
    }
    // what the draft read a value as is said, valid or not: the document
    // stored is the one read
    let readings = || {
        for r in doc["repairs"].as_array().into_iter().flatten() {
            if !r["read"].is_null() {
                println!("read    {}: {}", text_of(&r["path"]), text_of(&r["what"]));
            }
        }
    };
    match doc["document"].as_i64() {
        Some(id) => {
            println!(
                "nils ask draft   document {id}   hash {}   {} repairs",
                text_of(&doc["hash"]),
                doc["repairs"].as_array().map_or(0, Vec::len)
            );
            readings();
            // a valid document whose counts ran past the draft's time: what
            // was not counted, its cost class, and how it is run as a job
            let diagnosis = &doc["diagnosis"];
            if !diagnosis["unavailable"].is_null() {
                print_unavailable(diagnosis);
                println!("cost    {}", text_of(&diagnosis["cost"]["class"]));
                for n in diagnosis["next"].as_array().into_iter().flatten() {
                    println!("next    {}", text_of(n));
                }
                println!(
                    "next    nils ask run --document {id} runs it beside the registry, under a job's time"
                );
            }
        }
        None => {
            println!(
                "nils ask draft   not valid   {} repairs   {} issues",
                doc["repairs"].as_array().map_or(0, Vec::len),
                doc["diagnosis"]["issues"].as_array().map_or(0, Vec::len)
            );
            readings();
        }
    }
    Ok(())
}

/// Record 42: a saved selection frozen into a list of stacks or sessions,
/// for a campaign's items or a label set's stacks. The selection's own set
/// opens the document and, where its grain is wider, the stacks or sessions
/// under it are the answer, at record level so the handle keeps the keys.
/// Answers the handle.
/// Save an ask document as the next version of a selection, as `nils ask
/// selections save` does from a file (record 43: a run's seeds become a
/// selection a campaign starts from). Answers the name, version and hash.
pub(crate) fn save_selection_doc(
    home: &Home,
    name: &str,
    doc: &serde_json::Value,
    pack_dir: Option<PathBuf>,
    pack_name: &str,
    note: Option<&str>,
) -> Result<serde_json::Value, Exit> {
    let at = Where {
        server: None,
        token: None,
        pack_dir,
        pack: pack_name.to_string(),
        json: false,
    };
    let mut l = local(home, &at)?;
    let ask =
        parse(&doc.to_string()).map_err(|e| fail(format!("the selection's document: {e}")))?;
    let prepared = nils_ask::prepare(ask, &l.catalog, &scope()).map_err(refused)?;
    let saved = selection::save(
        &mut l.registry,
        name,
        &prepared.ask,
        &prepared.bound_hash,
        &principal(),
        note,
        None,
    )
    .map_err(|e| usage(e.to_string()))?;
    Ok(serde_json::to_value(saved).unwrap_or_default())
}

pub(crate) fn freeze_selection(
    home: &Home,
    spec: &str,
    want: nils_ask::ast::Grain,
    pack_dir: Option<PathBuf>,
    pack_name: &str,
) -> Result<i64, Exit> {
    freeze(home, spec, want, pack_dir, pack_name, Freeze::Answer).map(|f| f.handle)
}

/// How much of a selection a freeze keeps.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Freeze {
    /// Under the ask's own caps, as an answer is: a campaign, a label set
    /// or an A/B view is read by people, and one wider than an answer
    /// holds is refused.
    Answer,
    /// Every stack or session, however many: a pipeline run or a batch of
    /// pyramids works through them as a job, not a person.
    Whole,
    /// At most `limit` keys after the key `after`, in key order: one part
    /// of a run over a selection split into parts.
    Page { after: Option<i64>, limit: u64 },
}

/// A frozen selection: its handle and how many keys it holds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Frozen {
    pub(crate) handle: i64,
    pub(crate) keys: usize,
    pub(crate) last: Option<i64>,
}

/// Freeze a saved selection into a handle of its stacks or sessions, as
/// much of it as `how` keeps. Record 55 (rulings of 2026-10-12, item 6): a
/// dataset's or a cohort's main scans by role, `main:<role>@dataset:<name>`
/// or `main:<role>@cohort:<name>`, are frozen the same way, resolved now
/// (`crate::main_input`).
pub(crate) fn freeze(
    home: &Home,
    spec: &str,
    want: nils_ask::ast::Grain,
    pack_dir: Option<PathBuf>,
    pack_name: &str,
    how: Freeze,
) -> Result<Frozen, Exit> {
    if let Some(main) = crate::main_input::Spec::parse(spec) {
        let main = main.map_err(usage)?;
        // no pipeline here: a spec without a role is refused with the form
        // that names one (2026-10-12)
        return crate::main_input::freeze(home, &main, want, pack_dir, pack_name, how, &[])
            .map(|(f, _)| f);
    }
    let dir = crate::pack_dir(home, pack_dir)
        .map_err(|_| usage("no packs here: pass --pack-dir DIR to freeze a selection"))?;
    let pack = load_pack(&dir, pack_name)?;
    let mut registry = open(home)?;
    let bare = spec.strip_prefix("selection:").unwrap_or(spec);
    let (name, version) = match bare.rsplit_once('@') {
        Some((n, v)) => (n, v.parse::<u64>().ok()),
        None => (bare, None),
    };
    let saved = selection::get(registry.store(), name, version)
        .map_err(|e| fail(e.to_string()))?
        .ok_or_else(|| usage(format!("no selection {spec}")))?;
    let grain = saved
        .ask
        .sets
        .get(&saved.ask.out.set)
        .map(|s| s.grain)
        .unwrap_or(nils_ask::ast::Grain::Subject);
    let doc = crate::campaigns::freeze_document(name, saved.version, grain, want).map_err(usage)?;
    freeze_doc(&mut registry, &pack, &doc, how, spec)
}

/// Freeze an ask document into a handle of its keys, as much of it as
/// `how` keeps: [`freeze`] past reading the selection, and the yield
/// funnel's rows (record 58 P4), each the selection's ask with some of its
/// filters. `spec` names what is frozen in a refusal.
pub(crate) fn freeze_doc(
    registry: &mut Registry,
    pack: &nils_pack::Pack,
    doc: &serde_json::Value,
    how: Freeze,
    spec: &str,
) -> Result<Frozen, Exit> {
    let ask = parse(&doc.to_string()).map_err(|e| fail(format!("the freezing document: {e}")))?;
    let catalog = Catalog::build(registry, pack).map_err(|e| fail(e.to_string()))?;
    let pack_version = pack.version.to_string();
    let node = job::hostname();
    let who = principal();
    let scheme = Scheme::default();
    // record 48, D1 of the move: a frozen selection is a list of keys, the
    // files' identities, read by the campaign, the seal or the label set
    // it is frozen for; the stacks of a sample sealed now are in it, which
    // is how a sealed sample becomes a reading campaign
    let keys = Scope {
        unsealed: true,
        ..scope()
    };
    let out = run::run(
        registry,
        Request {
            ask,
            names: &catalog,
            scope: &keys,
            principal: &who,
            node: &node,
            pack_version: Some(&pack_version),
            scheme: &scheme,
            bounds: match how {
                Freeze::Answer => bounds(),
                // a whole freeze is a job's work, under a job's bounds
                Freeze::Whole | Freeze::Page { .. } => job_bounds(),
            },
            page_rows: Caps::default().page_rows as usize,
            name: None,
            keep: false,
            after: match how {
                Freeze::Page { after, .. } => after,
                _ => None,
            },
            limit: match how {
                Freeze::Page { limit, .. } => Some(limit),
                _ => None,
            },
            may_project_raw: false,
            purpose: Some("freezing a selection"),
            reader: None,
        },
    )
    .map_err(|e| match how {
        Freeze::Answer => usage(e.to_string()),
        Freeze::Whole | Freeze::Page { .. } => usage(said_by_a_job(&e)),
    })?;
    if out.answer.truncated {
        return Err(usage(format!(
            "selection {spec} reaches more than one answer holds; narrow it, or run a pipeline over it, which takes any number of stacks"
        )));
    }
    let keys = out.handle.row_count.max(0) as usize;
    let last = out
        .answer
        .rows
        .last()
        .and_then(|r| r.opt_int(0).ok().flatten());
    Ok(Frozen {
        handle: out.handle.id,
        keys,
        last,
    })
}

#[cfg(test)]
mod job_bounds_tests {
    use super::*;

    /// 2026-11-13: `nils ask run` beside the registry is the job path, and
    /// a queued question was stopped there at the timeout of the door a
    /// person waits at. A job has its own time, far above an answer's, and
    /// no row or byte cap, so its answer is whole.
    #[test]
    fn a_job_has_its_own_time_and_no_cap_on_its_answer() {
        let answer = bounds();
        assert_eq!(job_timeout_ms(None), 30 * 60 * 1000);
        assert!(job_timeout_ms(None) > answer.timeout_ms);
        // another time is named in milliseconds; what is no time is not one
        assert_eq!(job_timeout_ms(Some(" 250 ")), 250);
        assert_eq!(job_timeout_ms(Some("7200000")), 7_200_000);
        for none in ["", "0", "-1", "soon", "1.5"] {
            assert_eq!(job_timeout_ms(Some(none)), JOB_TIMEOUT_MS, "{none}");
        }
        // Postgres counts a statement's timeout in 32 bits
        assert_eq!(job_timeout_ms(Some("99999999999999")), i32::MAX as u64);
        let job = job_bounds();
        assert_eq!((job.max_rows, job.max_bytes), (u64::MAX, u64::MAX));
        assert!(answer.max_rows < job.max_rows);
    }

    /// A statement that ran past a job's time says whose time it was and
    /// what is left to do, and never to queue it as a job.
    #[test]
    fn a_job_past_its_time_says_so_in_a_job_s_words() {
        let stopped = run::RunError::Exec(ExecError::Timeout(1_800_000));
        let said = said_by_a_job(&stopped);
        assert!(
            said.starts_with("the question ran past 1800000 ms, the time a job has"),
            "{said}"
        );
        assert!(said.contains("narrow it"), "{said}");
        assert!(said.contains(JOB_TIMEOUT_VAR), "{said}");
        assert!(!said.contains("queue it"), "{said}");
        // the executor's own words send nobody to the queue either
        let plain = stopped.to_string();
        assert_eq!(plain, "the question ran past 1800000 ms and was stopped");
        // anything else reads as it did
        let other = run::RunError::Message("no set x".into());
        assert_eq!(said_by_a_job(&other), "no set x");
    }
}
