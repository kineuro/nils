// SPDX-License-Identifier: AGPL-3.0-only

//! `nils`, the binary: the command line, configuration, `custody` and the output
//! formatting (`docs/specs/wave1-parse-and-digest.md`, §3 and §13).
//!
//! Slice 6 of the build has `init`, `key`, `digest` (writing, `--dry-run` or
//! `--describe`, with `--identity-rule`, stoppable with one signal and
//! abandonable with two), `status`, `linkage` (`import`, `id-type`, `show`,
//! `link`, `unlink`, `purge`), `quarantine list`, `review list | show` and
//! `custody`; `review apply` is Wave 4's and `doctor` arrives with the slice
//! that gives it something to do (§14).
//!
//! Exit codes: 0 done; 1 the command failed; 2 the arguments or the
//! configuration are wrong; 3 another job holds the registry; 130 the run
//! was stopped by a signal (§10: what was read is written, and the report
//! says so).

#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

mod ab;
mod anchored;
mod ask_cli;
mod ask_doors;
mod ask_scale;
mod assist_cli;
mod audit_cli;
mod backup;
mod batches;
mod browse;
mod campaigns;
mod certainty;
mod chain;
mod checks;
mod clinical_doors;
mod cohort_picks;
mod cohorts;
mod contrast;
mod dataset;
mod dataset_summary;
mod depends;
mod derivatives;
mod disagreements;
mod door_client;
mod drawn;
mod explain;
mod failures;
mod file_header;
mod folders;
mod funnel;
mod gate;
mod grants;
mod handover_doors;
mod headers;
mod intake;
mod job_again;
mod kept;
mod keys_doors;
mod linkage_doors;
mod login;
mod logs;
mod made;
mod main_input;
mod main_scans;
mod mask;
mod mcp;
mod measures;
mod model_cli;
mod operations;
mod originals;
mod origins;
mod packs;
mod pair;
mod participate;
mod pick_after;
mod pick_scopes;
mod pipeline_family;
mod pipeline_pack;
mod pipeline_replay;
mod pipelines;
mod place_transfer;
mod places;
mod preflight;
mod preview;
mod profile;
mod proposal_doors;
mod proposal_grid;
mod proposed_by;
mod provenance;
mod pyramid;
mod reader;
mod rehearse;
mod releases;
mod requirements;
mod resort_job;
mod results;
mod reuse;
mod review_questions;
mod review_rule;
mod rule_changes;
mod rules;
mod scans;
mod schedule;
mod score;
mod sealed;
mod serve;
mod session_schemes;
mod setup;
mod slice_cache;
mod software;
mod sources;
mod spelling;
mod starter;
mod summary;
mod supervise;
mod system1;
mod tilepack;
mod timeline;
mod tools;
mod tui;
mod typed_outputs;
mod update;
mod verify_reasons;
mod versions;
mod viewer;
mod worker;
mod workflow_run;
mod workflows;
use nils_digest::{Cancel, Cancelled, DigestError, Filter, Report, Rule, Settings};
use nils_registry::day::Day;
use nils_registry::home::{
    Config, DSN_ENV, Home, InitOptions, LINKAGE_DB, REGISTRY_DB, REGISTRY_ENV,
};
use nils_registry::keys::strip_newline;
use nils_registry::linkage::{self, Subkeys};
use nils_registry::schema::{Type, table};
use nils_registry::session;
use nils_registry::{Backend, Param, Registry, Scheme, Store};

const FAILED: u8 = 1;
const USAGE: u8 = 2;
const BUSY: u8 = 3;
const STOPPED: u8 = 130;

/// NILS digests DICOM into a registry: one binary, on a laptop or a server.
#[derive(Debug, Parser)]
#[command(name = "nils", version, about, arg_required_else_help = true)]
struct Cli {
    /// The registry home: nils.toml, the key store and, on SQLite, the
    /// databases. NILS_REGISTRY, else the working directory.
    #[arg(long, global = true, value_name = "DIR")]
    registry: Option<PathBuf>,
    /// Record 48: read what a system said of a stack of a sample sealed
    /// now (the rules' values, System 1's, a decision, a review item), which
    /// every command withholds without it. The reason is written to the
    /// audit as `sealed.read`; it is for computing a certificate, never for
    /// a person who reads the sample
    #[arg(long, global = true, value_name = "REASON")]
    unsealed_access: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Create a registry in the home: its configuration and its schema
    Init(InitArgs),
    /// The key store: the keys the pseudonyms are derived from
    Key {
        #[command(subcommand)]
        command: KeyCommand,
    },
    /// Walk a tree of DICOM files, read every header and digest it into the registry
    Digest(DigestArgs),
    /// Rewrite a dataset's originals into its pseudonymised tree: the code
    /// in, the identifiers out, the pixels untouched (record 26)
    Pseudonymize(PseudonymizeArgs),
    /// Bring in what is new: pseudonymise a dataset, then digest, fingerprint
    /// and classify it, as one chain of queued jobs (record 26)
    BringIn(BringInArgs),
    /// Score a batch's new stacks with System 1: the last step of a
    /// bring-in (record 55 E5); body part or post-contrast with --step
    Score(score::ScoreArgs),
    /// A dataset's or a cohort's steps, as their Run on its card runs them:
    /// the sort, body part, post-contrast or System 1 over all its scans,
    /// or body part or post-contrast over those without its answer
    Step {
        #[command(subcommand)]
        command: operations::StepCommand,
    },
    /// The slice cache: what it keeps, and the versions no model reads any
    /// more (record 55 E5)
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },
    /// Derive the per-stack values a classifier reads, once, and store them
    Fingerprint(FingerprintArgs),
    /// Judge every stack with a pack, and write the verdict with its evidence
    Classify(ClassifyArgs),
    /// Why one stack was judged the way it was: the axes, the evidence, the decisions
    Explain {
        /// The stack's id
        stack: i64,
        /// Where the packs are, for the labels of the values; $NILS_PACK_DIR,
        /// else `packs/` in the registry home
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        /// Print the stack's stored header facts instead: the fingerprint
        /// values the rules read, the header's text after the private-element
        /// sweep, echo numbers and times, image types, the file count
        #[arg(long)]
        header: bool,
        /// With --header: the pack whose shown private elements are listed,
        /// by name in the pack directory; the engine's --ask-pack names the
        /// door's
        #[arg(long, default_value = "mri", value_name = "NAME", requires = "header")]
        pack: String,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Classification packs: what is installed, what one says, whether it loads
    Pack {
        #[command(subcommand)]
        command: PackCommand,
    },
    /// The registry: its metadata, the running jobs, the last batches
    Status(StatusArgs),
    /// One archive of the registry and the linkage store, with a manifest
    /// (Wave 4c section 6.5); the key store is copied on its own
    Backup(BackupArgs),
    /// Check an archive against its manifest
    Verify(VerifyArgs),
    /// Put an archive back, with the engine stopped; a pre-restore archive
    /// is written first
    Restore(RestoreArgs),
    /// The jobs: every verb that runs longer than a second is one, with a
    /// heartbeat and its progress; list, show, cancel, resume, queue and
    /// work them (Wave 4a section 9.1)
    #[command(subcommand)]
    Jobs(JobsCommand),
    /// A token for the command line, from the desk or a provider (Wave 4c section 5.8)
    Login(LoginArgs),
    /// Forget the command line's token
    Logout,
    /// Overlays as registry objects: proposed with a rehearsal, adopted by
    /// an operator, exported to a pack directory (Wave 4c section 6.6)
    #[command(subcommand)]
    Overlay(OverlayCommand),
    /// A tree before it is digested: candidate identity rules probed over a
    /// sample, shapes only (Wave 4c section 6.6)
    #[command(subcommand)]
    Ingest(IngestCommand),
    /// Places: named locations with a role and the guarantees behind them;
    /// every path the engine takes is bound to one by role, and the rules
    /// are checked at the doors (Wave 5 section 10.2)
    #[command(subcommand)]
    Place(PlaceCommand),
    /// The audit log: who did what, to which scope, when, under which
    /// policy (Wave 4a section 9.2)
    #[command(subcommand)]
    Audit(AuditCommand),
    /// Site participation: an opt-in, default-closed channel by which this
    /// install shares counts (tier 1) or a sealed read (tier 3), signed,
    /// previewed by a person before anything leaves; and the receiver
    #[command(subcommand)]
    Participate(participate::ParticipateCommand),
    /// The one door: the HTTP API over this registry, one route per
    /// operation, jobs for anything heavy (Wave 4a section 11)
    Serve(Box<ServeArgs>),
    /// The supervisor (Wave 5 section 10.4): keys, artifacts, the verifier,
    /// the channel and the update of a part on this host
    Supervise {
        #[command(subcommand)]
        command: supervise::SuperviseCommand,
    },
    /// Install every part and make what they need: an install wizard that
    /// asks what you want, says what this machine can do, and writes it
    Setup(Box<setup::SetupArgs>),
    /// The steps on a registry nils setup takes as the engine's account,
    /// which setup runs itself under runuser
    #[command(hide = true)]
    SetupRegistry {
        #[command(subcommand)]
        command: setup::RegistryStep,
    },
    /// Replace this binary with the newest release, and the packs with it
    Update(update::UpdateArgs),
    /// Remove what nils setup installed: NILS alone and keep the data, or everything
    Uninstall(setup::UninstallArgs),
    /// What private elements an archive carries, by creator, so an allowlist
    /// is chosen from the data rather than from a chair (§8.4)
    Private(PrivateArgs),
    /// The linkage store: the identifiers behind the codes (§7)
    Linkage {
        #[command(subcommand)]
        command: LinkageCommand,
    },
    /// Mend what an older engine left in the registry
    Repair {
        #[command(subcommand)]
        command: RepairCommand,
    },
    /// The files a digest refused, with the reason (§5.3)
    Quarantine {
        #[command(subcommand)]
        command: QuarantineCommand,
    },
    /// The review items: what a run left for a person to decide (§11)
    Review {
        #[command(subcommand)]
        command: ReviewCommand,
    },
    /// The model registry (record 42, D15): models whose answers become
    /// registry facts, by the digest of their artifact, registered,
    /// admitted by a check, promoted in their slot and retired
    Model {
        #[command(subcommand)]
        command: model_cli::ModelCommand,
    },
    /// Campaigns: one question asked of a frozen list of items, answered by
    /// raters under leases, adjudicated where they disagree, and closed
    /// through the one write path (record 42)
    Campaign {
        #[command(subcommand)]
        command: campaigns::CampaignCommand,
    },
    /// Label sets: decisions as labelled data with their provenance and a
    /// digest, and v0's labels imported (record 42)
    Labels {
        #[command(subcommand)]
        command: campaigns::LabelsCommand,
    },
    /// What a selection would release, without releasing it: each item and
    /// how it resolved, and what it reaches (Wave 4a section 8)
    Select(SelectArgs),
    /// Select, de-identify and write a dataset out, recording the policy it applied (§8)
    Release(Box<ReleaseArgs>),
    /// How a dataset physically leaves: encrypted archives, checksummed and
    /// recorded against the release (§11)
    #[command(subcommand)]
    Handover(HandoverCommand),
    /// The clinical layer: the vocabulary of diseases and observation kinds (Wave 4a section 7.1)
    #[command(subcommand)]
    Clinical(ClinicalCommand),
    /// Which stack stands for each session's role, with the evidence that chose it (§10)
    Pick {
        #[command(subcommand)]
        command: PickCommand,
    },
    /// The occasions a subject came in, derived from a scheme and never stored (§5)
    Session {
        #[command(subcommand)]
        command: SessionCommand,
    },
    /// The viewing pyramid of a stack: four levels of HTJ2K tiles into a working place (Wave 5 section 12.7)
    Pyramid {
        #[command(subcommand)]
        command: PyramidCommand,
    },
    /// A stack's preview: its three middle planes and every plane small, one file a stack beside the pyramids, made on the pictures lane after it is sorted (record 55 H2)
    Preview {
        #[command(subcommand)]
        command: PreviewCommand,
    },
    /// Files made from the archive, kept in a working place and named by their digest: masks, embeddings, a pipeline's outputs (record 42)
    Derivative {
        #[command(subcommand)]
        command: derivatives::DerivativeCommand,
    },
    /// The post-contrast label (record 55 F5): the time rule's session pass
    /// and the subject step, and one stack's label
    Contrast {
        #[command(subcommand)]
        command: contrast::ContrastCommand,
    },
    /// The pipeline catalog: descriptors (nils.job.yml) with their images pinned by digest, the runtime, the runs (record 43)
    #[command(alias = "pipelines")]
    Pipeline {
        #[command(subcommand)]
        command: pipelines::PipelineCommand,
    },
    /// Run a pipeline over a frozen selection: its outputs become derivatives, its failed units review items (record 43)
    Run(Box<pipelines::RunArgs>),
    /// The tools the engine runs beside itself: dcm2niix, whether it is here, and its install from the pinned release (an alias of nils software install dcm2niix for this release)
    Tools {
        #[command(subcommand)]
        command: Option<tools::ToolsCommand>,
    },
    /// Workflows (record 57 P7, Wave 7b section 8): the catalog of nils.workflow.yml documents, the plan that checks every link before anything runs, and the runs that go per unit through the chain
    #[command(alias = "workflows")]
    Workflow {
        #[command(subcommand)]
        command: workflows::WorkflowCommand,
    },
    /// Provenance (record 57 P8, record 58 P5): which steps ran on a subject, a session or a stack, with which keys and results, and each result's curation state
    Provenance(provenance::ProvenanceArgs),
    /// Where each axis label of a scan or a visit's scans came from (UX round 2): the rules, a model or a decision, who and when, and a decision the sort has not applied yet; --resort sorts them again first
    Origins(origins::OriginsArgs),
    /// The yield funnel of a selection through a pipeline or family: subjects, sessions and stacks left after each filter and each hard need, by year, base and 2D or 3D, and the error-budget line (record 58 P4)
    Funnel(funnel::FunnelArgs),
    /// The software place (record 57 P5): the tools installed by digest and the installs a site registers, verified, with their licences as recorded acceptances
    Software {
        #[command(subcommand)]
        command: Option<software::SoftwareCommand>,
    },
    /// The registry's settings: the timezone and the week start its dates are read under (Wave 5 section 12.6)
    Settings {
        #[command(subcommand)]
        command: SettingsCommand,
    },
    /// A synthetic registry, made up by design and deterministic from a seed, into an empty registry (docs/specs/wave4b-the-ask.md, section 13.1)
    Synth(SynthArgs),
    /// The ask (Wave 4b): run a document to a handle, promote a handle, time the fixtures
    Ask {
        #[command(subcommand)]
        command: ask_cli::AskCommand,
    },
    /// The ask on a registry of production size: build the scale registry, time a fixture directory on it and hold its answers against a kept reference
    #[command(hide = true)]
    AskScale {
        #[command(subcommand)]
        command: ask_scale::AskScaleCommand,
    },
    /// The assistant's stations from the command line (Wave 4c section 9.15): words to a document
    Assist {
        #[command(subcommand)]
        command: assist_cli::AssistCommand,
    },
    /// Every store this registry keeps: where, what it holds, how long, and the command that changes it
    Custody {
        /// Machine-readable output
        #[arg(long, conflicts_with = "markdown")]
        json: bool,
        /// The table as a Markdown page, for the deployment's record
        #[arg(long)]
        markdown: bool,
    },
}

#[derive(Debug, Args)]
struct SynthArgs {
    /// The seed; the same seed builds the same registry on either backend
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Subjects in all; the first twenty-four are the yardstick's planted cases
    #[arg(long, default_value_t = 240)]
    subjects: usize,
    /// Write the manifest of what was planted to this file instead of stdout
    #[arg(long)]
    manifest: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct ReleaseArgs {
    /// Where the tree is written
    #[arg(long, value_name = "DIR", required_unless_present_any = ["history", "withdraw", "name_plan"])]
    out: Option<PathBuf>,
    /// What every version of this dataset did, and write nothing (§8.6)
    #[arg(long)]
    history: bool,
    /// With --history: list the releases pipeline runs made of their bids
    /// inputs too, which the history leaves out otherwise (record 43)
    #[arg(long, requires = "history")]
    runs: bool,
    /// What to call this release, on its row and in its report
    #[arg(long, value_name = "NAME")]
    name: Option<String>,
    /// Accepted as `keep` alone, for a caller from before record 38: a
    /// release writes every date as the archive holds it. Given, it applies
    /// the run's policy to every file, as --uids does
    #[arg(long, hide = true, value_name = "keep")]
    dates: Option<String>,
    /// What happens to UIDs. Remapping is keyed and deterministic, so two
    /// releases of overlapping selections agree. Without --uids each
    /// dataset's own leaving policy applies to its files (record 26 section
    /// 13); given, the run's applies to every file. Every release keeps the
    /// dates as the archive holds them
    #[arg(long, value_name = "remap|preserve")]
    uids: Option<String>,
    /// The arc new UIDs hang from. The default is DICOM's UUID arc, which is
    /// legal and needs no registration
    #[arg(long, value_name = "OID")]
    uid_root: Option<String>,
    /// Which categories of element to remove; all of them by default
    #[arg(long, value_name = "patient,trial,provider,institution,times,ids")]
    categories: Option<String>,
    /// What to do with a stack whose file says nothing about text in its
    /// pixels. Writing it is the default, and either way the release says how
    /// many stacks it could not judge
    #[arg(
        long = "on-unknown",
        default_value = "write",
        value_name = "write|hold"
    )]
    on_unknown: String,
    /// Only these subjects, by code
    #[arg(long, value_name = "CODE")]
    subject: Vec<String>,
    /// Only these sessions, as `<subject>:<label>`, by the label the scheme
    /// gives them
    #[arg(long, value_name = "CODE:LABEL")]
    session: Vec<String>,
    /// Only these stacks, by id. The grain a query returns
    #[arg(long, value_name = "ID")]
    stack: Vec<i64>,
    /// Every current member of this cohort, by name (Wave 4a section 8)
    #[arg(long, value_name = "NAME")]
    cohort: Vec<String>,
    /// Only the files under this dataset's pseudonymised tree, by the source
    /// place's name (record 26 section 13)
    #[arg(long, value_name = "NAME")]
    dataset: Vec<String>,
    /// Only stacks holding this value on this pack axis, as `<axis>=<value>`;
    /// several values of one axis are alternatives, several axes all hold
    #[arg(long, value_name = "AXIS=VALUE")]
    axis: Vec<String>,
    /// Read the selection from a file, or from `-` for standard input, so the
    /// answer to a query can be piped in rather than typed. JSON with
    /// `cohorts`, `subjects`, `sessions`, `stacks` and `axes`, or one item a
    /// line: a number is a stack, `@name` a cohort, `<axis>=<value>` an axis,
    /// `<subject>:<label>` a session, anything else a subject by code or by
    /// any identifier the registry resolves
    #[arg(long, value_name = "FILE")]
    select: Option<String>,
    /// Only stacks of these dispositions. By default everything but what the
    /// pack ruled out (excluded) and the display composites
    /// (display_composite, pictures made to be looked at), which a release
    /// takes only where this, or --axis disposition=..., names them
    #[arg(long, value_name = "KIND")]
    disposition: Vec<String>,
    /// Only stacks holding one of these roles
    #[arg(long, value_name = "ROLE")]
    role: Vec<String>,
    /// Only the stacks a pick chose
    #[arg(long)]
    picked: bool,
    /// Only stacks of this modality
    #[arg(long, value_name = "MR|CT|PT|...")]
    modality: Option<String>,
    /// The session scheme the tree's `ses-` directories come from
    #[arg(long, value_name = "FILE", conflicts_with = "scheme_name")]
    scheme: Option<PathBuf>,
    /// A scheme stored in this registry, by name
    #[arg(long = "scheme-name", value_name = "NAME")]
    scheme_name: Option<String>,
    /// Which layout to write: v0's grammar, which names everything, or BIDS,
    /// which names what the standard admits and routes the rest (§9)
    #[arg(long, default_value = "descriptive", value_name = "descriptive|bids")]
    layout: String,
    /// How a BIDS name spells what the entities do not: full puts every slot
    /// without an entity in acq- in v0's order (the default), minimal only 2D
    /// or 3D, the modifiers and the technique. Every axis is in the sidecar's
    /// NILS object either way. The descriptive layout is v0's grammar
    /// whatever this says (record 55 C4)
    #[arg(long, value_name = "full|minimal")]
    naming: Option<String>,
    /// Where a localizer goes in a BIDS tree. BIDS has no word for one, and
    /// 22 percent of a clinical archive is one (§9.3)
    #[arg(
        long,
        default_value = "sourcedata",
        value_name = "sourcedata|datatype|anat|drop"
    )]
    localizers: String,
    /// Where a vendor's synthetic contrast goes. folder (the default, record
    /// 55 C4): SyMRI's images, its synthetic contrasts among them, together
    /// under anat/SyMRI/, and any other synthetic contrast in raw anat/; anat:
    /// raw anat/, no folder; derivatives: derivatives/
    #[arg(long, default_value = "folder", value_name = "folder|anat|derivatives")]
    synthetic: String,
    /// Which stacks a BIDS release also writes as DICOM, under
    /// sourcedata/dicom/ at the path of each NIfTI, in a folder named after
    /// the file: all converted stacks (the default, as v0 did), only the
    /// stacks in a folder of their own (SyMRI), or none (record 55 C4)
    #[arg(long, default_value = "all", value_name = "all|folders|none")]
    dicom: String,
    /// The DICOM to NIfTI converter, a prerequisite of a BIDS release (§9.6)
    #[arg(long, default_value = "dcm2niix", value_name = "PATH")]
    dcm2niix: PathBuf,
    /// Write .nii rather than .nii.gz
    #[arg(long = "no-compress")]
    no_compress: bool,
    /// Whose dataset it is, for dataset_description.json. Repeatable; the
    /// default is whoever ran the release
    #[arg(long, value_name = "NAME")]
    author: Vec<String>,
    /// The pack, recorded on the release so a tree names what judged it
    #[arg(long, default_value = "mri")]
    pack: String,
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// Withdraw a version of this name with --why, instead of releasing: a
    /// release is never removed, only withdrawn (Wave 4a section 13.1)
    #[arg(long, value_name = "VERSION", requires = "why")]
    withdraw: Option<String>,
    /// Why a version is withdrawn
    #[arg(long, value_name = "TEXT")]
    why: Option<String>,
    /// An observation kind whose nearest value each session carries in its
    /// sessions.tsv (Wave 4a §7.4). Repeatable; the default is the
    /// vocabulary's primary kinds
    #[arg(long, value_name = "KIND")]
    observation: Vec<String>,
    /// How many stacks are written at once (1 to 64), the longest first.
    /// Without it, the NILS_RELEASE_WORKERS setting, else the smaller of 8
    /// and the cores. 1 writes one stack after another, in the plan's order
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(1..=64))]
    workers: Option<u16>,
    /// Name each subject by its value of an ID type instead of its subject
    /// code: the first type in the list the subject holds a kept value of,
    /// cleaned to letters and digits, and the subject code only where it
    /// holds none. Repeatable or comma-separated, in the order the types
    /// are tried. A type whose IDs identify a person is refused. Where an
    /// ID names a subject its code is nowhere in the tree; the registry
    /// keeps which name is which subject
    #[arg(long = "name-by", value_name = "ID-TYPE", value_delimiter = ',')]
    name_by: Vec<String>,
    /// With --name-by: which value names a subject that holds several of
    /// the type that names it, as CODE=VALUE with the subject code.
    /// Repeatable. The choice is kept with the release, so its next
    /// version does not need it again
    #[arg(long = "name-choice", value_name = "CODE=VALUE", requires = "name_by")]
    name_choice: Vec<String>,
    /// With --name-by: a file of such choices, one a line, the subject code
    /// and the value separated by a tab, a comma or `=`; `#` starts a
    /// comment
    #[arg(long = "name-choices", value_name = "FILE", requires = "name_by")]
    name_choices: Option<PathBuf>,
    /// With --name-by: say how the subjects would be named and stop: how
    /// many each type names, how many keep their code, which subjects need
    /// a choice (with their values) and which names two subjects would
    /// share. Nothing is written
    #[arg(long = "name-plan", requires = "name_by")]
    name_plan: bool,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
    /// Record 43: release a pipeline run's bids input into the run's own
    /// folder under its working place, which the runner alone asks for
    #[arg(long = "into-run", value_name = "RUN", hide = true)]
    into_run: Option<i64>,
    /// Record 55 (rulings of 2026-10-12, item 6): the selection is a run's
    /// frozen list of a dataset's or a cohort's main scans, and this file
    /// (JSON) the picks it was resolved from with `main`, the role of its
    /// stacks, which the runner alone passes: the list is released as it
    /// was frozen, whatever the picks say now, and the release records
    /// these picks and freezes each stack as the main scan of the role
    #[arg(
        long = "picks-read",
        value_name = "FILE",
        hide = true,
        requires = "picked"
    )]
    picks_read: Option<PathBuf>,
}

#[derive(Debug, Parser)]
struct PrivateArgs {
    /// The tree to read
    /// The tree to survey; with --measured, the registry is read instead
    #[arg(value_name = "ROOT", required_unless_present = "measured")]
    root: Option<PathBuf>,
    /// Stop after this many files. A survey is about what is there, not about
    /// how much of it there is, and a few thousand files of an archive answer
    /// that as well as all of them
    #[arg(long, default_value_t = 20_000, value_name = "N")]
    files: usize,
    /// How many files to read at once
    #[arg(long, default_value_t = 8, value_name = "N")]
    workers: usize,
    /// The pack whose dictionary names the elements and whose ingest list
    /// says which are read already (Wave 4a section 5.3)
    #[arg(long, default_value = "mri", value_name = "PACK")]
    pack: String,
    /// Where the packs are; $NILS_PACK_DIR, else `packs/` in the registry home
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// Print the elements worth ingesting as pack entries, under the rule
    /// that an element varies per acquisition, is printable and is short
    #[arg(long)]
    suggest: bool,
    /// Read what the registry's digests kept per series instead of a tree:
    /// per address, how many series hold it, in how many it varied within
    /// the series, and how many distinct values it takes across series
    /// (Wave 4a section 5.3). A value that varies inside nearly every series
    /// is a per-image value and not a parameter of the acquisition.
    #[arg(long, conflicts_with = "suggest")]
    measured: bool,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct SelectArgs {
    /// Subjects, by code or by any identifier the registry resolves
    #[arg(long, value_name = "SUBJECT")]
    subject: Vec<String>,
    /// Sessions, as `<subject>:<label>`
    #[arg(long, value_name = "SUBJECT:LABEL")]
    session: Vec<String>,
    /// Stacks, by id
    #[arg(long, value_name = "ID")]
    stack: Vec<i64>,
    /// Every current member of this cohort, by name
    #[arg(long, value_name = "NAME")]
    cohort: Vec<String>,
    /// Stacks holding this value on this pack axis, as `<axis>=<value>`
    #[arg(long, value_name = "AXIS=VALUE")]
    axis: Vec<String>,
    /// The selection from a file, or `-` for standard input, in the form
    /// `nils release --select` takes
    #[arg(long, value_name = "FILE")]
    select: Option<String>,
    /// The pack whose axes an axis item is checked against
    #[arg(long, default_value = "mri")]
    pack: String,
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Address to listen on; port 0 picks a free one and prints it
    #[arg(long, default_value = "127.0.0.1:8437", value_name = "ADDR")]
    bind: String,
    /// How a caller is known: `off` (the local user, laptop mode), `token`
    /// (a bearer token names the caller; see --token) or `oidc` (the
    /// engine validates the issuer's token, takes its grants and detail
    /// claims and maps its groups to grants; see --oidc-trust or
    /// --oidc-issuer, --oidc-audience, --oidc-jwks, and --role)
    #[arg(long, default_value = "off", value_name = "off|token|oidc")]
    auth: String,
    /// The OIDC issuer, as the token's `iss` claim spells it
    #[arg(long, value_name = "URL")]
    oidc_issuer: Option<String>,
    /// The audience a token must name (`aud`)
    #[arg(long, value_name = "AUD")]
    oidc_audience: Option<String>,
    /// The issuer's JWKS document, as a file the deployment keeps current
    #[arg(long, value_name = "FILE")]
    oidc_jwks: Option<PathBuf>,
    /// An issuer the engine trusts, as `issuer=URL,audience=ID,jwks=URL`
    /// where jwks is the issuer's JWKS URL or a file; repeatable (Wave 4c
    /// section 5.3). `keep_subject=true` takes a subject that already holds
    /// `@` as the principal, as the desk's own entry does; without it every
    /// subject is qualified by the issuer's host. The three flags above are
    /// one entry, which keeps no subject
    #[arg(long, value_name = "ISSUER,AUDIENCE,JWKS[,KEEP_SUBJECT]")]
    oidc_trust: Vec<String>,
    /// The floor between two fetches of one issuer's keys, in seconds
    /// (for tests)
    #[arg(long, hide = true)]
    jwks_refetch_secs: Option<u64>,
    /// The claim that carries the groups
    #[arg(long, default_value = "groups", value_name = "CLAIM")]
    oidc_groups_claim: String,
    /// A group and what it gives, as `GROUP=GRANT`: a grant such as
    /// `query:see`, or a ladder name (reader, reviewer, operator, admin) or
    /// `assist`, which stands for its set; repeatable, and a group bound
    /// twice holds both. A token's own grants and detail claims count too;
    /// a caller left with no grant is refused at every door
    #[arg(long, value_name = "GROUP=GRANT")]
    role: Vec<String>,
    /// A token, who it names and what it holds, as
    /// `TOKEN=user@node:reader,kvasir:see`, ladder names and grants added
    /// up; repeatable, or NILS_TOKENS as a comma-separated list of the
    /// same, where a piece holding no `=` belongs to the entry before it.
    /// Without a list a token holds every grant and detail sensitive
    /// (a machine token); with an empty list it holds none
    #[arg(long, value_name = "TOKEN=PRINCIPAL[:GRANTS]")]
    token: Vec<String>,
    /// The DSN of the ask doors' SELECT only role on Postgres (Wave 4b
    /// section 12.4); the registry's own, read only, when absent
    #[arg(long, value_name = "DSN")]
    ask_dsn: Option<String>,
    /// Caps for the ask doors, a JSON object over the published defaults
    #[arg(long, value_name = "JSON")]
    ask_caps: Option<String>,
    /// The pack the ask doors read, by name in --pack-dir
    #[arg(long, default_value = "mri", value_name = "NAME")]
    ask_pack: String,
    /// An authorization server the MCP door's metadata names (RFC 9728);
    /// repeatable
    #[arg(long, value_name = "URL")]
    mcp_authorization_server: Vec<String>,
    /// The supervisor on this host (Wave 5 section 10.4), so the desk finds
    /// it through the capabilities; none when absent
    #[arg(long, value_name = "URL")]
    supervisor: Option<String>,
    /// Request handlers, each with a registry connection of its own
    #[arg(long, default_value = "4", value_name = "N")]
    workers: usize,
    /// Wave 7b §18: the calls one turn of an assistant may make, counted by
    /// the turn its X-Nils-Actor names (`conversation` and `turn`); past it a
    /// call is refused with 429, so a check that loops on tool calls ends
    /// and holds no model slot. 0 counts nothing
    #[arg(long, default_value_t = crate::serve::TURN_CALLS, value_name = "N")]
    turn_calls: u32,
    /// The cap on open event streams (Wave 4c section 6.1); half the
    /// workers, at least one, when absent
    #[arg(long, value_name = "N")]
    event_streams: Option<usize>,
    /// The assistant installed beside this engine, published under
    /// capabilities.assist (Wave 4c section 6.5); on Postgres it needs
    /// --ask-dsn
    #[arg(long, value_name = "URL")]
    assist: Option<String>,
    /// The pack directory the doors read packs from
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// An ingest location a queued digest or import may name as
    /// @NAME/relative (Wave 4c section 6.5); repeatable; never a path a
    /// caller composes
    #[arg(long, value_name = "NAME=PATH")]
    ingest_root: Vec<String>,
    /// Where the backup job writes its archives (Wave 4c section 6.5)
    #[arg(long, value_name = "DIR")]
    backup_dir: Option<PathBuf>,
    /// Run the jobs the doors queue, one at a time, beside the doors; without
    /// it a queued job waits for `nils jobs work`
    #[arg(long)]
    worker: bool,
    /// Stop after serving this many requests (for tests)
    #[arg(long, hide = true)]
    requests: Option<usize>,
}

#[derive(Debug, Subcommand)]
enum SettingsCommand {
    /// The settings as they stand
    Show {
        #[arg(long)]
        json: bool,
    },
    /// Set one: `timezone` (UTC or an IANA name) or `week_start` (monday, sunday, saturday); the epoch moves
    Set {
        #[arg(value_name = "KEY")]
        key: String,
        #[arg(value_name = "VALUE")]
        value: String,
    },
}

#[derive(Debug, Subcommand)]
enum PreviewCommand {
    /// Make the previews of stacks already sorted, as the job a sort queues
    /// on the pictures lane does: each made again only when its files
    /// changed, so a run that stopped goes on where it was
    Build {
        /// One stack, by its id
        #[arg(long, value_name = "ID", conflicts_with_all = ["dataset", "all"])]
        stack: Option<i64>,
        /// Every stack of a dataset, by its name
        #[arg(long, value_name = "NAME", conflicts_with = "all")]
        dataset: Option<String>,
        /// Every stack of the registry; previews of stacks it no longer holds are removed
        #[arg(long)]
        all: bool,
        /// Every stack a classify job judged: the job a sort queues on the
        /// pictures lane as it ends (record 55 H2)
        #[arg(long, value_name = "JOB", conflicts_with_all = ["stack", "dataset", "all"])]
        classified: Option<i64>,
        /// The working place to write under; the first working place when absent
        #[arg(long, value_name = "NAME")]
        place: Option<String>,
        /// Pictures encoded at once; the machine's cores when absent
        #[arg(long, value_name = "N")]
        workers: Option<usize>,
        /// Stacks made at once over many, the workers shared between them; a
        /// quarter of the workers, one to sixteen, when absent, and 1 makes
        /// one after another
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=64))]
        at_once: Option<u32>,
        /// Make them again even where they are current
        #[arg(long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
enum PyramidCommand {
    /// Build the pyramid of one stack, or of a selection's stacks as one job that skips those built: every slice at four in-plane levels, 256 by 256 tiles, reversible HTJ2K
    Build {
        /// The stack's id in the registry
        #[arg(long, value_name = "ID", required_unless_present_any = ["select", "handle", "classified"], conflicts_with_all = ["select", "handle"])]
        stack: Option<i64>,
        /// Every stack of a saved selection, frozen now into its stacks (record 45)
        #[arg(long, value_name = "selection:NAME@V", conflicts_with = "handle")]
        select: Option<String>,
        /// Every stack of a frozen handle, such as the one a campaign pins
        #[arg(long, value_name = "ID", conflicts_with = "classified")]
        handle: Option<i64>,
        /// Every stack a classify job judged: the background build a sort
        /// queues on the pictures lane (record 55 H2)
        #[arg(long, value_name = "JOB", conflicts_with_all = ["select", "stack"])]
        classified: Option<i64>,
        /// The pack a selection is frozen under
        #[arg(long, default_value = "mri")]
        pack: String,
        /// Where the packs are
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<std::path::PathBuf>,
        /// The working place to write under; the first working place when absent
        #[arg(long, value_name = "NAME")]
        place: Option<String>,
        /// Planes encoded at once; the machine's cores when absent
        #[arg(long, value_name = "N")]
        workers: Option<usize>,
        /// Stacks built at once over many, the workers shared between them;
        /// an eighth of the workers, one to eight, when absent, and 1 builds
        /// one after another
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=64))]
        at_once: Option<u32>,
        /// Build again the pyramids that are built; without it a stack that has one is skipped
        #[arg(long)]
        force: bool,
    },
    /// Pack pyramids built with a file per tile into one file per level, as new builds are written: a level at a time, safe to stop and run again, the doors serving throughout
    Pack {
        /// The stack whose pyramid is packed
        #[arg(
            long,
            value_name = "ID",
            required_unless_present = "all",
            conflicts_with = "all"
        )]
        stack: Option<i64>,
        /// Every pyramid under the working place
        #[arg(long)]
        all: bool,
        /// The working place; the first working place when absent
        #[arg(long, value_name = "NAME")]
        place: Option<String>,
    },
    /// The pyramids a working place holds
    List {
        #[arg(long, value_name = "NAME")]
        place: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum AuditCommand {
    /// The rows, newest first
    List {
        /// Only this principal, as `user@node`
        #[arg(long, value_name = "WHO")]
        principal: Option<String>,
        /// Only this action, or every action under a dotted prefix (`linkage.`)
        #[arg(long, value_name = "ACTION")]
        action: Option<String>,
        /// From this time on, as an ISO stamp
        #[arg(long, value_name = "STAMP")]
        since: Option<String>,
        #[arg(long, default_value = "50")]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// The sealed protocol (record 58 P6): a seeded draw of accepted stacks,
    /// the verify campaign that reads them against the accepted answer, and
    /// each drawn stack's header as a text packet named by its place in the
    /// draw, with MANIFEST.json (the seed and the frame's digest)
    Draw(Box<audit_cli::DrawArgs>),
    /// The settle of a draw whose raters have answered (record 58 P2): the
    /// verify campaign a person settles, over every stack where a rater
    /// differs from the accepted answer and a seeded share of the agreements
    Settle(audit_cli::SettleArgs),
    /// The draw's counts for the label-quality passport: frame, drawn, read,
    /// settled, wrong with its exact one-sided 95 % bound, and the readers'
    /// disagreements, by axis, vendor and acquisition year; a cell under 5
    /// stacks is held back (record 14). No codes, paths or header text
    Export {
        /// The draw (default: the newest draw by count)
        #[arg(long, value_name = "ID")]
        draw: Option<i64>,
        /// Where the JSON is written
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
enum JobsCommand {
    /// The jobs not over, newest first; --all for the finished ones too
    List {
        #[arg(long)]
        all: bool,
        /// How many to show
        #[arg(long, default_value = "50")]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    /// One job: its state, its progress, its error, its command line
    Show {
        id: i64,
        #[arg(long)]
        json: bool,
    },
    /// Ask a running job to stop at its next heartbeat, or drop a queued one
    Cancel { id: i64 },
    /// Queue a finished, failed or cancelled job again, from the command
    /// line it recorded, for the engine's worker to run; a pipeline run that
    /// did not finish goes on where it stopped (`run --resume <run>`)
    Resume { id: i64 },
    /// Put a nils command line on the queue, to be run by a worker in its
    /// turn: `nils jobs enqueue -- digest /data --name x`
    Enqueue {
        /// A name for the queued job
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// The command line, without the leading `nils`
        #[arg(trailing_var_arg = true, required = true, value_name = "ARGS")]
        command: Vec<String>,
    },
    /// Delete finished jobs older than the retention, a year by default
    /// (Wave 4a section 13.1); a running or queued job is never pruned
    Prune {
        #[arg(long, default_value = "365", value_name = "DAYS")]
        keep_days: u32,
    },
    /// Run queued jobs, oldest first, one at a time; stops when the queue
    /// is empty with --once, else waits for more
    Work {
        #[arg(long)]
        once: bool,
        /// Seconds between looks at an empty queue
        #[arg(long, default_value = "5")]
        every: u64,
        /// A registered ingest location the worker resolves for a probe
        /// (Wave 4c section 6.6), as the serve flag names it
        #[arg(long = "ingest-root", value_name = "NAME=PATH")]
        ingest_root: Vec<String>,
        /// Which jobs it takes: all, main (every job but a pipeline run or a
        /// pyramid), pipelines (runs only, record 49 A1) or pictures (the
        /// pyramids, record 55 H2); nils serve --worker runs the three
        /// lanes side by side
        #[arg(long, default_value = "all")]
        lane: String,
    },
}

/// Wave 4c §6.6: overlays as registry objects.
#[derive(Debug, Subcommand)]
enum OverlayCommand {
    /// Every overlay the registry holds, with its status
    List {
        #[arg(long)]
        json: bool,
    },
    /// One overlay: its document, its scope and the rehearsal that justified it
    Show {
        id: i64,
        #[arg(long)]
        json: bool,
    },
    /// Write an overlay's document to a directory, for a pack directory to load
    Export {
        id: i64,
        /// The directory to write into
        #[arg(long, value_name = "DIR")]
        to: PathBuf,
    },
    /// Refuse a proposed overlay (closing the review item beside it), or
    /// withdraw an adopted one: its scoped change retires and its scope is
    /// sorted again
    Refuse {
        id: i64,
        #[arg(long)]
        why: Option<String>,
        /// The packs, where a withdrawn overlay's scope is queued to be
        /// sorted again (else the usual places)
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
    },
}

/// Wave 5 §10.2: the places of a deployment.
#[derive(Debug, Subcommand)]
enum PlaceCommand {
    /// Every place with its role, its guarantees and what the engine measured
    List {
        #[arg(long)]
        json: bool,
        /// Measure every place again before listing
        #[arg(long)]
        probe: bool,
    },
    /// Declare a place: a name, a role and a path; the guarantees are what
    /// the operator declares, the probe what the engine finds. A source
    /// place is a dataset: its folder is looked at, and the dataset flags
    /// say what arrives in it and how it is read
    Add {
        /// One word, the name other places and verbs refer to
        name: String,
        /// The directory
        path: PathBuf,
        /// source, registry, working, export, share, exchange, backup or software
        #[arg(long, value_name = "ROLE")]
        role: String,
        /// The place that backs this one up (required for the registry role)
        #[arg(long, value_name = "NAME")]
        backup: Option<String>,
        /// The storage keeps snapshots
        #[arg(long)]
        snapshots: bool,
        /// The storage is protected (redundant, and elsewhere from a laptop's one disk)
        #[arg(long)]
        protected: bool,
        /// The storage is fast
        #[arg(long)]
        fast: bool,
        /// Record 43 S3: the path the place's folder is reachable at by the
        /// clients that share its volume, so a derivative's door answers
        /// with a path there instead of the bytes, when asked
        #[arg(long, value_name = "PATH")]
        share: Option<String>,
        #[command(flatten)]
        dataset: DatasetFlags,
        #[arg(long)]
        json: bool,
    },
    /// Change a place's path or guarantees, or a dataset's fields
    Set {
        id: i64,
        #[arg(long, value_name = "DIR")]
        path: Option<PathBuf>,
        #[arg(long, value_name = "NAME")]
        backup: Option<String>,
        #[arg(long)]
        snapshots: Option<bool>,
        #[arg(long)]
        protected: Option<bool>,
        #[arg(long)]
        fast: Option<bool>,
        /// The path the clients that share the place's volume reach it at (record 43 S3)
        #[arg(long, value_name = "PATH", conflicts_with = "no_share")]
        share: Option<String>,
        /// Declare no share path: derivatives come through the door alone
        #[arg(long)]
        no_share: bool,
        #[command(flatten)]
        dataset: DatasetFlags,
        #[arg(long)]
        json: bool,
    },
    /// What becomes of a dataset's originals (record 26): vault them into a
    /// backup place, or purge them. What the act would do is printed
    /// first; with neither flag that is all it does
    Originals {
        /// The dataset, by the name of its source place
        name: String,
        /// Move the originals into another place, which keeps them
        #[arg(long)]
        vault: bool,
        /// Delete the originals, which keeps nothing
        #[arg(long, conflicts_with = "vault")]
        purge: bool,
        /// The backup place a vault moves them to
        #[arg(long, value_name = "PLACE")]
        into: Option<String>,
        /// Why, in a sentence, which the audit row keeps
        #[arg(long, value_name = "TEXT")]
        why: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Look at the source places again (Wave 7a): each root, and each
    /// dataset's state read again from its structure; the one named, or a
    /// root's datasets, or all. Nothing is added
    Explore {
        /// A source place by its id or name
        place: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// A page of a root's folders, found by name (Wave 7a): whether each
    /// was added as a dataset. Nothing is looked into and nothing written
    Folders {
        /// The root, by its id or name
        root: String,
        /// Only folders whose name holds this, in any case
        #[arg(long, value_name = "Q")]
        search: Option<String>,
        /// The most folders shown, 1 to 200
        #[arg(long, value_name = "N", default_value_t = 50)]
        limit: usize,
        /// The folders after this name: the next page
        #[arg(long, value_name = "NAME")]
        after: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// One folder of a root looked at before it is added (Wave 7a): whether
    /// it holds DICOM (a bounded look), derivatives/, and the structure it
    /// would have as a dataset. Nothing is written
    Folder {
        /// The root, by its id or name
        root: String,
        /// The folder's name under the root
        name: String,
        #[arg(long)]
        json: bool,
    },
    /// Add a folder under a root as a dataset (Wave 7a): only then is its
    /// structure read and its state derived
    AddDataset {
        /// The root, by its id or name
        root: String,
        /// The folder under the root, by its name or its path
        #[arg(value_name = "FOLDER")]
        under: String,
        /// The dataset's name; the folder's by default
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        #[command(flatten)]
        dataset: DatasetFlags,
        #[arg(long)]
        json: bool,
    },
    /// What a folder holds before anything reads it (Wave 7a §5.3): its
    /// trees, the loose entries beside derivatives/, and for each way its
    /// files may arrive the tree that is read and what a confirmed
    /// declaration would move there. Nothing is written
    Layout {
        /// A source place by its id or name, or a directory
        place: String,
        #[arg(long)]
        json: bool,
    },
    /// Retire a place: it binds nothing from now on and stays as history
    Retire { id: i64 },
    /// Every place in force written to one JSON document, a source place
    /// with the dataset it is declared as (Wave 7a section 15.3), for nils
    /// place import to declare in a new registry. Nothing is changed
    Export {
        /// The file to write; the standard output where none is named
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// Declare the places of a document nils place export wrote, as they
    /// were written: no folder is looked at, moved or probed. A place this
    /// registry has by the same name, role and path is kept as it is;
    /// anything else the import cannot take is said for every place before
    /// one is declared
    Import {
        /// The document nils place export wrote
        file: PathBuf,
        /// A place of the document to leave out, by name (repeatable)
        #[arg(long, value_name = "NAME")]
        skip: Vec<String>,
        /// Say what would be declared, and declare nothing
        #[arg(long)]
        print: bool,
        #[arg(long)]
        json: bool,
    },
    /// The verbs that take a path and the role each needs, and where @name
    /// points for each dataset
    Bindings {
        #[arg(long)]
        json: bool,
    },
}

/// Record 26: the dataset a source place is, as the command line declares
/// it. A flag not given keeps what is in force, or takes its default.
#[derive(Debug, Args, Default)]
struct DatasetFlags {
    /// No longer declared: how a dataset's files arrive is read from its
    /// folder (Wave 7a); given, it is refused with what to do instead
    #[arg(long, value_name = "HOW", hide = true)]
    arrives: Option<String>,
    /// The tree an unknown dataset's entries holding DICOM go into:
    /// originals (identified data) or anon (already anonymised); moved only
    /// with --confirm-move
    #[arg(long, value_name = "originals|anon")]
    move_into: Option<String>,
    /// The identity rule its files are read under, as nils digest
    /// --identity-rule reads it; a dataset that holds identified files needs
    /// one, which says what its PatientID holds
    #[arg(long, value_name = "FILE")]
    identity: Option<PathBuf>,
    /// Forget the identity rule; refused on a dataset that holds identified
    /// files
    #[arg(long, conflicts_with = "identity")]
    no_identity: bool,
    /// What an identifier the linkage store does not know does: hold its files, or code them
    #[arg(long, value_name = "hold|code")]
    unmapped: Option<String>,
    /// What PatientID holds in the pseudonymised tree: the subject's code
    /// (subject-code, an identified dataset's default) or its value of an id
    /// type (id-type:NAME), whose files wait until the subject has one;
    /// changed only before anything is pseudonymised
    #[arg(long, value_name = "subject-code|id-type:NAME")]
    patient_id: Option<String>,
    /// How the subjects of a de-identified or coded dataset are found,
    /// which it must say: map (a map of subject codes to its ids, given or
    /// in the registry; a file no map names is held) or generated (the
    /// subject code generator makes each code from the id)
    #[arg(long, value_name = "map|generated")]
    subjects: Option<String>,
    /// What names each pseudonymised copy's folder: subject-code (the
    /// default) or id-type (the value PatientID holds, with --patient-id
    /// id-type:NAME); changed only before anything is pseudonymised
    #[arg(long, value_name = "subject-code|id-type")]
    copy_folder: Option<String>,
    /// The cohort every digest of the dataset feeds
    #[arg(long, value_name = "NAME")]
    cohort: Option<String>,
    /// Feed no cohort
    #[arg(long, conflicts_with = "cohort")]
    no_cohort: bool,
    /// Whether picking main scans follows a sort of the dataset as a
    /// pipeline step: after_sort (the default) or off
    #[arg(long, value_name = "after_sort|off")]
    picks: Option<String>,
    /// Keep sex, weight and size when pseudonymising (the default)
    #[arg(long)]
    keep_demographics: bool,
    /// Remove sex, weight and size when pseudonymising
    #[arg(long, conflicts_with = "keep_demographics")]
    no_keep_demographics: bool,
    /// A tag to remove beside the four groups always removed, as gggg,eeee (repeatable)
    #[arg(long, value_name = "TAG")]
    remove: Vec<String>,
    /// A tag to keep out of those groups, as gggg,eeee (repeatable)
    #[arg(long, value_name = "TAG")]
    keep: Vec<String>,
    /// The person's word that the entries --move-into names may move;
    /// without it the move is refused and names what would move
    #[arg(long)]
    confirm_move: bool,
    /// The name --confirm-move had for a de-identified or coded folder
    #[arg(long, hide = true)]
    move_into_anon: bool,
}

impl DatasetFlags {
    /// The fields as the declaration takes them, only those given.
    fn asked(&self) -> Result<serde_json::Value, Exit> {
        let mut asked = serde_json::Map::new();
        if let Some(a) = &self.arrives {
            asked.insert("arrives".into(), serde_json::json!(a));
        }
        if let Some(m) = &self.move_into {
            asked.insert("move_into".into(), serde_json::json!(m));
        } else if self.move_into_anon {
            // its old name: the anonymised tree, and the confirmation
            asked.insert("move_into".into(), serde_json::json!("anon"));
        }
        if let Some(file) = &self.identity {
            asked.insert(
                "identity".into(),
                dataset::identity_from_file(file).map_err(|e| usage(format!("--identity {e}")))?,
            );
        } else if self.no_identity {
            asked.insert("identity".into(), serde_json::Value::Null);
        }
        if let Some(u) = &self.unmapped {
            asked.insert("unmapped".into(), serde_json::json!(u));
        }
        if let Some(p) = &self.patient_id {
            asked.insert("patient_id".into(), serde_json::json!(p));
        }
        if let Some(s) = &self.subjects {
            asked.insert("subjects".into(), serde_json::json!(s));
        }
        if let Some(f) = &self.copy_folder {
            asked.insert("copy_folder".into(), serde_json::json!(f));
        }
        if let Some(c) = &self.cohort {
            asked.insert("cohort".into(), serde_json::json!(c));
        } else if self.no_cohort {
            asked.insert("cohort".into(), serde_json::Value::Null);
        }
        if let Some(p) = &self.picks {
            asked.insert("picks".into(), serde_json::json!(p));
        }
        let mut tags = serde_json::Map::new();
        if self.keep_demographics || self.no_keep_demographics {
            tags.insert(
                "keep_demographics".into(),
                serde_json::json!(!self.no_keep_demographics),
            );
        }
        if !self.remove.is_empty() {
            tags.insert("remove".into(), serde_json::json!(self.remove));
        }
        if !self.keep.is_empty() {
            tags.insert("keep".into(), serde_json::json!(self.keep));
        }
        if !tags.is_empty() {
            asked.insert("tags".into(), serde_json::Value::Object(tags));
        }
        if self.confirm_move || self.move_into_anon {
            asked.insert("confirm_move".into(), serde_json::json!(true));
        }
        Ok(serde_json::Value::Object(asked))
    }
}

/// Wave 4c §6.6: what is asked of a tree before it is digested.
#[derive(Debug, Subcommand)]
enum IngestCommand {
    /// Candidate identity rules over a bounded sample, side by side
    Probe(ProbeArgs),
}

#[derive(Debug, Parser)]
struct ProbeArgs {
    /// A registered location as @name or @name/relative, or a directory
    #[arg(required_unless_present = "dataset", conflicts_with = "dataset")]
    location: Option<String>,
    /// A dataset by name, whose originals are read, shapes only; the answer
    /// adds, per candidate, the subjects whose birth date and sex agree and
    /// whose visits overlap (record 55 K9)
    #[arg(long, value_name = "NAME")]
    dataset: Option<String>,
    /// The most files read
    #[arg(long, default_value_t = nils_digest::probe::SAMPLE_DEFAULT)]
    sample: usize,
    /// A candidate rule file, as `nils digest --identity-rule` reads it
    #[arg(long, value_name = "FILE")]
    rule: Vec<PathBuf>,
    /// A candidate rule as the JSON object of its `identity` block
    #[arg(long, value_name = "JSON")]
    rule_json: Vec<String>,
    /// A registered location, as the serve flag names it
    #[arg(long = "ingest-root", value_name = "NAME=PATH")]
    ingest_root: Vec<String>,
    #[arg(long, default_value = "4")]
    workers: usize,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum ClinicalCommand {
    /// The vocabulary: the diseases, their types, and the kinds of observation
    #[command(subcommand)]
    Vocabulary(VocabularyCommand),
    /// Import a CSV under a mapping: preview what would change, then apply
    /// under your name (Wave 4a section 7.2)
    Import(ClinicalImportArgs),
    /// The cohorts and how many current members each has, which is what
    /// `--cohort` and `@name` select (Wave 4a section 8)
    #[command(subcommand)]
    Cohort(CohortCommand),
}

#[derive(Debug, Subcommand)]
enum CohortCommand {
    /// Every cohort with its counts and where it came from, retired ones
    /// marked (record 26 section 9)
    List {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// One cohort in full: its joins, the sources holding its members and
    /// the releases naming it
    Show {
        /// The cohort's name
        name: String,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Make a cohort; refused when a cohort or a selection is named so
    Make {
        /// One word, without @, / or spaces
        name: String,
        /// Whose it is; you, unless said
        #[arg(long)]
        owner: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Rename a cohort: the id stays, and what recorded the old name keeps it
    Rename {
        /// The cohort's name
        name: String,
        /// The new name
        #[arg(long)]
        to: String,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Set a cohort's owner or description
    Set {
        /// The cohort's name
        name: String,
        #[arg(long)]
        owner: Option<String>,
        #[arg(long, conflicts_with = "no_description")]
        description: Option<String>,
        /// Clear the description
        #[arg(long)]
        no_description: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Retire a cohort, or bring it back with --back: the members and the
    /// history are kept, and a retired cohort leaves the lists
    Retire {
        /// The cohort's name
        name: String,
        /// Bring a retired cohort back
        #[arg(long)]
        back: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Add members by code, with a reason; a code the registry does not
    /// hold is refused before anything is written
    Add {
        /// The cohort's name
        name: String,
        /// The subjects, by code
        #[arg(required = true)]
        codes: Vec<String>,
        /// Why, on the intervals and the audit row
        #[arg(long)]
        why: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Remove members by code, with a reason; the interval closes and stays
    Remove {
        /// The cohort's name
        name: String,
        /// The subjects, by code
        #[arg(required = true)]
        codes: Vec<String>,
        /// Why, on the intervals and the audit row
        #[arg(long)]
        why: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
struct ClinicalImportArgs {
    /// The mapping: the target, how a row names its subject, the columns and
    /// their parsers, the key, and what to do with a row that exists
    #[arg(long, value_name = "FILE")]
    mapping: PathBuf,
    /// The CSV to import
    #[arg(long, value_name = "FILE")]
    file: PathBuf,
    /// Write; without it the import is a preview that changes nothing
    #[arg(long)]
    apply: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum VocabularyCommand {
    /// Load a vocabulary file into the registry, by name: what exists is
    /// updated, what is new is added, nothing is removed
    Load {
        /// The vocabulary file; by default `clinical/vocabulary.yml` in the pack directory
        #[arg(long, value_name = "FILE")]
        file: Option<PathBuf>,
        /// Where the packs are; $NILS_PACK_DIR, else `packs/` in the registry home
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// What the registry holds
    List {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum HandoverCommand {
    /// Pack a release into encrypted archives and record what was sent
    Run(Box<HandoverArgs>),
    /// Read a handover back: every archive there, its checksum, and openable
    Verify(HandoverVerifyArgs),
    /// The handovers of this registry, with what each sent
    List(HandoverListArgs),
    /// The password of a key, for the person the archives are going to
    Password(HandoverPasswordArgs),
}

#[derive(Debug, Parser)]
struct HandoverArgs {
    /// The release to hand over, by name. Its newest finished version is the
    /// one packed, because that is the one the tree is
    #[arg(long, value_name = "NAME")]
    release: String,
    /// Where the archives go, which is not where the tree is
    #[arg(long, value_name = "DIR")]
    out: PathBuf,
    /// The key this handover's own password is derived from, by name; the
    /// registry's pseudonym key when none is named. The password is the
    /// handover's alone, never stored and never in a command line
    #[arg(long, value_name = "NAME", conflicts_with_all = ["password_stdin", "no_encrypt"])]
    key: Option<String>,
    /// Read the password from standard input instead (one line) and keep it
    /// sealed under the registry's key, never in clear
    #[arg(long, conflicts_with = "no_encrypt")]
    password_stdin: bool,
    /// The typed password sealed under the registry's key, as the handover
    /// door queues it: hex, never the password in clear
    #[arg(long, hide = true, value_name = "HEX", conflicts_with_all = ["password_stdin", "no_encrypt", "key"])]
    sealed_password: Option<String>,
    /// Write the archives without encryption; needs --why, which the
    /// handover and the audit keep
    #[arg(long, requires = "why")]
    no_encrypt: bool,
    /// Why the archives are not encrypted
    #[arg(long, value_name = "TEXT", requires = "no_encrypt")]
    why: Option<String>,
    /// How big an archive may get, as a number with a unit
    #[arg(long, default_value = "100GB", value_name = "SIZE")]
    chunk: String,
    /// How the chunks are filled: in the tree's order, or largest first into
    /// the first with room
    #[arg(long, default_value = "ordered", value_name = "ordered|packed")]
    strategy: String,
    /// 7z's compression level. Low by default: a released tree is mostly
    /// already-compressed NIfTI and the time costs more than the bytes
    #[arg(long, default_value_t = 1, value_name = "0-9")]
    level: u8,
    /// Write PAR2 recovery records at this percentage. Needs par2create
    #[arg(long, value_name = "PERCENT")]
    par2: Option<u8>,
    /// Do not read the archives back after writing them
    #[arg(long)]
    no_verify: bool,
    /// The archiver
    #[arg(long = "7z", default_value = "7z", value_name = "PATH")]
    sevenzip: PathBuf,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Parser)]
struct HandoverVerifyArgs {
    /// Which handover, by its id
    #[arg(long, value_name = "ID")]
    handover: i64,
    /// Not needed: the handover names its key, and its password is found
    /// from it. Kept so an older command line still runs
    #[arg(long, value_name = "NAME")]
    key: Option<String>,
    #[arg(long = "7z", default_value = "7z", value_name = "PATH")]
    sevenzip: PathBuf,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Parser)]
struct HandoverListArgs {
    /// Only the handovers of this release
    #[arg(long, value_name = "NAME")]
    release: Option<String>,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Parser)]
struct HandoverPasswordArgs {
    /// The old scheme: the password every handover under this key was
    /// packed with before each handover had its own
    #[arg(
        long,
        value_name = "NAME",
        required_unless_present = "handover",
        conflicts_with = "handover"
    )]
    key: Option<String>,
    /// The password of one handover, by its id (record 55, ruling 35 (c))
    #[arg(long, value_name = "ID")]
    handover: Option<i64>,
}

#[derive(Debug, Subcommand)]
enum PickCommand {
    /// Choose one stack per session and role, and write why
    Run(PickArgs),
    /// The picks, with what was chosen and what was close
    List {
        /// Only this role
        #[arg(long, value_name = "ROLE")]
        role: Option<String>,
        /// Only the ones worth a person's eye
        #[arg(long)]
        borders: bool,
        /// Only this subject
        #[arg(long, value_name = "CODE")]
        subject: Option<String>,
        /// A dataset's main scans: its own once a run of its rules finished, else the pack's (the default: each subject's own dataset's)
        #[arg(long, value_name = "NAME", conflicts_with = "cohort")]
        dataset: Option<String>,
        /// A cohort's main scans: its own once a run of its rules finished, else the pack's
        #[arg(long, value_name = "NAME")]
        cohort: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// A person's pick: the stacks that stand for a role on their occasion, which a pick run leaves standing (record 42)
    Set(PickSetArgs),
    /// Withdraw a person's pick; the run's pick it overruled applies again
    Withdraw {
        /// The person's pick, from `nils pick list`
        id: i64,
        /// Why, kept on the audit row
        #[arg(long, value_name = "TEXT")]
        why: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Why one pick came out the way it did: every component, and what it read
    Explain {
        /// The pick's id, from `nils pick list`
        id: i64,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
struct PickArgs {
    /// The pack's name, looked up in the pack directory
    #[arg(long, default_value = "mri")]
    pack: String,
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// An origin-scoped amendment to it
    #[arg(long, value_name = "FILE")]
    overlay: Option<PathBuf>,
    /// The session scheme, as a file; without one, the registry's stored
    /// scheme or the default
    #[arg(long, value_name = "FILE", conflicts_with = "scheme_name")]
    scheme: Option<PathBuf>,
    /// A scheme stored in this registry, by name
    #[arg(long = "scheme-name", value_name = "NAME")]
    scheme_name: Option<String>,
    /// Only this subject, which also narrows the population scored against
    #[arg(long, value_name = "CODE")]
    subject: Option<String>,
    /// Decide the occasions of this cohort's members alone, scored against the whole registry
    #[arg(long, value_name = "NAME", conflicts_with_all = ["subject", "dataset"])]
    cohort: Option<String>,
    /// Decide the occasions of this dataset's subjects alone, scored against the whole registry
    #[arg(long, value_name = "NAME", conflicts_with = "subject")]
    dataset: Option<String>,
    /// Decide the occasions of the subjects the sort that was this job
    /// judged, but those of a dataset whose picks are off: the pipeline
    /// step a sort ends with
    #[arg(long = "after-sort", value_name = "JOB", conflicts_with_all = ["subject", "cohort", "dataset"])]
    after_sort: Option<i64>,
    /// Decide the occasions of the subjects of the stacks the re-sort that
    /// was this job sorted again, but those of a dataset whose picks are
    /// off: the pipeline step a re-sort of committed decisions ends with
    #[arg(long = "after-resort", value_name = "JOB", conflicts_with_all = ["subject", "cohort", "dataset", "after_sort"])]
    after_resort: Option<i64>,
    /// Decide the cohort's or the dataset's picks with its own saved rules
    /// alone, and nothing of the pack's: the run saving rules queues
    #[arg(long = "own-rules", conflicts_with_all = ["subject", "after_sort", "after_resort"])]
    own_rules: bool,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct PickSetArgs {
    /// The role the pick stands for, one the pack's picks declare
    #[arg(long, value_name = "ROLE")]
    role: String,
    /// A stack the pick names; more than one for the stacks of one acquisition
    #[arg(long = "stack", value_name = "ID", required = true)]
    stacks: Vec<i64>,
    /// Why this stack and not the run's, in a person's words
    #[arg(long, value_name = "TEXT")]
    why: String,
    /// The pack's pick that declares the role, when more than one does
    #[arg(long = "pick", value_name = "NAME")]
    pick: Option<String>,
    /// The pack's name, looked up in the pack directory
    #[arg(long, default_value = "mri")]
    pack: String,
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// The session scheme, as a file; without one, the default
    #[arg(long, value_name = "FILE", conflicts_with = "scheme_name")]
    scheme: Option<PathBuf>,
    /// A scheme stored in this registry, by name
    #[arg(long = "scheme-name", value_name = "NAME")]
    scheme_name: Option<String>,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum SessionCommand {
    /// Every subject's sessions under a scheme, from the cache, refreshed first for the subjects whose timeline changed
    List(SessionListArgs),
    /// Rebuild the session cache under a scheme (Wave 4b section 7): identity for every subject whose timeline changed, or every subject with --force, and the scheme's labels
    Rebuild(SessionRebuildArgs),
    /// The schemes this registry keeps
    Scheme {
        #[command(subcommand)]
        command: SchemeCommand,
    },
}

#[derive(Debug, Args)]
struct SessionListArgs {
    /// A scheme file to derive with, instead of a stored one
    #[arg(long, value_name = "FILE", conflicts_with = "name")]
    scheme: Option<PathBuf>,
    /// A scheme stored in this registry, by name
    #[arg(long = "scheme-name", value_name = "NAME")]
    name: Option<String>,
    /// Month zero per subject, as a CSV of `code,date`, for an explicit anchor
    #[arg(long, value_name = "FILE")]
    anchors: Option<PathBuf>,
    /// Only this subject
    #[arg(long, value_name = "CODE")]
    subject: Option<String>,
    /// Only the sessions worth a look
    #[arg(long)]
    flagged: bool,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct SessionRebuildArgs {
    /// A scheme file to build under, instead of a stored one
    #[arg(long, value_name = "FILE", conflicts_with = "name")]
    scheme: Option<PathBuf>,
    /// A scheme stored in this registry, by name
    #[arg(long = "scheme-name", value_name = "NAME")]
    name: Option<String>,
    /// Month zero per subject, as a CSV of `code,date`, for an explicit anchor
    #[arg(long, value_name = "FILE")]
    anchors: Option<PathBuf>,
    /// Only this subject
    #[arg(long, value_name = "CODE")]
    subject: Option<String>,
    /// Rebuild every subject, not only those whose timeline changed
    #[arg(long)]
    force: bool,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum SchemeCommand {
    /// Keep a scheme under a name, so a labelling can be reproduced
    Add {
        /// What to call it
        name: String,
        /// The scheme's YAML
        file: PathBuf,
        /// Why this scheme exists
        #[arg(long)]
        note: Option<String>,
        /// Replace a scheme of this name
        #[arg(long)]
        force: bool,
    },
    /// The schemes this registry keeps
    List,
    /// One scheme, as the resolver will read it
    Show {
        name: String,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Forget a scheme
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
enum RepairCommand {
    /// Remove the stacks and series that hold no instance, which a digest
    /// before 1.0.0-alpha.44 left where every file of a series was a
    /// duplicate of an instance held under another series. A stack a
    /// decision, a pick, a seal, a campaign, an answered review item, a
    /// release, a derivative or a measure names is kept and reported
    EmptyStacks {
        /// Say what would go and what would be kept, and write nothing
        #[arg(long)]
        dry_run: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Close the open review items about stacks of a sample sealed now,
    /// which a sealed stack never becomes (record 48): a stack's own item,
    /// or a grouped item whose members are all sealed. An item a reading
    /// campaign holds is kept, since the campaign is how the sample is read.
    /// The items are marked superseded, not deleted, and the repair is
    /// audited
    SealedReview {
        /// Say how many would be closed and kept, and write nothing
        #[arg(long)]
        dry_run: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Hold every stack's row of `stack_axis` (which a question reads a
    /// stack's axes, its series and some columns of its fingerprint from)
    /// against the axis rows, the stack and the fingerprint it is made of,
    /// look for the triggers that keep it, and set them and make every row
    /// again where a row differs or a trigger is gone. Every writer of an
    /// axis keeps its part in one transaction and the database keeps the
    /// rest, so a difference is a write that went around both. The repair
    /// is audited, and answers kept before it are not read again
    StackAxis {
        /// Say how the two stand, and write nothing
        #[arg(long)]
        dry_run: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Name the subjects that hold a dated study with series and have no
    /// session under the default scheme, which no question about sessions
    /// finds, and build their sessions, under the default scheme and every
    /// kept one. The sessions are a cache a reader builds, so a subject
    /// digested since the last read is among them through no fault; one
    /// that stays is what an engine before this left after a merge. A
    /// repair that built some is audited and moves the epoch, so answers
    /// kept before it are not read again
    Sessions {
        /// Name them, and write nothing
        #[arg(long)]
        dry_run: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Find every row of an axis, every decision and every staged answer
    /// that holds a value in another spelling than the one the pack stores
    /// (its identity, an identity or a spelling it had before, or its label
    /// where the pack stores another word), and say how many by axis. With
    /// --apply, write each in the stored form and make the stacks' rows of
    /// `stack_axis` again. No stack changes the value it holds: only the
    /// spelling moves. A row of a stack of a sample sealed now and a
    /// decision that reaches one are left and counted apart, and a label
    /// set's file keeps the spelling it was written with. Saved main-scan
    /// rules that name a kind by a technique's other spelling are written
    /// with the stored word and counted apart. The repair is audited, and
    /// answers kept before it are not read again: a staged answer is
    /// refused at its commit without --anyway. On a large registry it
    /// rewrites the read model, so run it in a maintenance window
    AxisValues {
        /// Write the stored form; without it nothing is written
        #[arg(long)]
        apply: bool,
        /// The pack whose stored forms are meant, looked up in the pack directory
        #[arg(long, default_value = "mri")]
        pack: String,
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum QuarantineCommand {
    /// The quarantined files, by batch and path
    List {
        /// Only the files of this batch
        #[arg(long, value_name = "ID")]
        batch: Option<i64>,
        /// Only this class (not_dicom, missing_uid, ...)
        #[arg(long, value_name = "CLASS")]
        class: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ReviewCommand {
    /// The review items, oldest first
    List {
        /// Only this kind (ingest.quarantine, identity.collision)
        #[arg(long, value_name = "KIND")]
        kind: Option<String>,
        /// Only this status (open, accepted, rejected, superseded)
        #[arg(long, value_name = "STATUS")]
        status: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// One review item in full
    Show {
        id: i64,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Apply a decision to one item: to a whole grouped question as one
    /// row with the group's scope, or to one member with --member, reaching
    /// as wide as --scope says; --stage writes it without putting it in
    /// force until `review commit` (Wave 4a section 10.2). The one verb
    Apply(DecideArgs),
    /// The same as `apply`, under the name Wave 2 gave it
    Decide(DecideArgs),
    /// Put staged decisions in force: one by id, every one with --all, or
    /// the part a filter names (--min-confidence, --campaign, --model,
    /// --axis with --from and --to, --stacks, --run, --dataset), leaving
    /// the rest staged. Refused when the registry moved on since they were
    /// staged, unless --anyway
    Commit {
        /// The decision to commit
        id: Option<i64>,
        #[arg(long, conflicts_with_all = ["min_confidence", "campaign", "model", "axis", "from", "to", "stacks", "run", "dataset"])]
        all: bool,
        /// Only decisions this registered model authored: its id, its
        /// digest or name@version (record 45)
        #[arg(long, value_name = "MODEL", conflicts_with = "id")]
        model: Option<String>,
        /// Only decisions on this axis; --from and --to are its values
        #[arg(long, value_name = "AXIS", conflicts_with = "id")]
        axis: Option<String>,
        /// Only where the axis holds this value now on every stack the
        /// decision reaches (a multi-valued axis's values joined by commas;
        /// empty for none); a group's decision is split to the stacks that do
        #[arg(long, value_name = "VALUE", requires = "axis", conflicts_with = "id")]
        from: Option<String>,
        /// Only decisions that set this value
        #[arg(long, value_name = "VALUE", requires = "axis", conflicts_with = "id")]
        to: Option<String>,
        /// Only on these stacks, as ids joined by commas; a group's decision
        /// is split to the ones it reaches
        #[arg(long, value_name = "IDS", value_delimiter = ',', conflicts_with = "id")]
        stacks: Option<Vec<i64>>,
        /// Only the decisions staged on the review items this pipeline run
        /// made, as its proposals card commits them
        #[arg(long, value_name = "N", conflicts_with = "id")]
        run: Option<i64>,
        /// Only on the scans this dataset holds; a group's decision is split
        /// to the ones it reaches
        #[arg(long, value_name = "NAME", conflicts_with = "id")]
        dataset: Option<String>,
        /// The pack whose names of the axis's values --from and --to are
        /// read in (identity or label alike)
        #[arg(long, default_value = "mri")]
        pack: String,
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<std::path::PathBuf>,
        /// Only decisions whose confidence is at least this: the agreement
        /// of the campaign item that closed into it, else the confidence
        /// its review item names
        #[arg(long, value_name = "P", conflicts_with = "id")]
        min_confidence: Option<f64>,
        /// Only decisions this campaign's close staged
        #[arg(long, value_name = "CAMPAIGN", conflicts_with = "id")]
        campaign: Option<String>,
        #[arg(long)]
        anyway: bool,
        /// Print the re-sort's job and return, without following it
        #[arg(long)]
        no_wait: bool,
    },
    /// Withdraw a decision, staged or committed: it stops being in force,
    /// the items it closed open again, and nothing is deleted
    Withdraw {
        /// The decision to withdraw
        id: i64,
    },
    /// What models proposed that still waits, per model and axis: the
    /// scans at or above its threshold that `commit --model M --axis A`
    /// puts in force, and the ones below it that `proposals-campaign` asks
    /// (counts only); then every run that holds proposals still waiting,
    /// newest first. --run and --dataset narrow the rows; the runs are
    /// always listed whole
    Proposals {
        /// Only what this pipeline run proposed
        #[arg(long, value_name = "N")]
        run: Option<i64>,
        /// Only the scans this dataset holds
        #[arg(long, value_name = "NAME")]
        dataset: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// A campaign of what one model proposed on one axis below its
    /// threshold and no open campaign asks: you its one rater, held back
    /// none, the model's answer suggested on each scan, closing into
    /// decisions in force
    ProposalsCampaign {
        /// The model: its id, its digest or name@version
        #[arg(long, value_name = "MODEL")]
        model: String,
        /// The axis it proposed on
        #[arg(long, value_name = "AXIS")]
        axis: String,
        /// What the campaign is called; made from the model and the axis
        /// when not given
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// How many scans at most (an item's scans are taken together), or
        /// 0 for every one
        #[arg(long, value_name = "N", default_value_t = crate::proposal_doors::DEFAULT_LIMIT)]
        limit: i64,
        /// Which scans first: least_sure, most_sure or random
        #[arg(long, value_name = "ORDER", default_value = "least_sure")]
        order: String,
        /// The seed of a random order; made when not given
        #[arg(long, value_name = "SEED")]
        seed: Option<u64>,
        /// Only what this pipeline run proposed
        #[arg(long, value_name = "N")]
        run: Option<i64>,
        /// Only the scans this dataset holds; an item the campaign takes is
        /// asked only on those
        #[arg(long, value_name = "NAME")]
        dataset: Option<String>,
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        #[arg(long, default_value = "mri")]
        pack: String,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// One page of what one model proposed on one axis, not decided yet
    /// (UX round 5): narrowed by the value proposed and the probability
    /// band, the most sure first, with each value's count and ten bands
    /// over the model's range; without pictures
    ProposalsScans {
        /// The model: its id, its digest or name@version
        #[arg(long, value_name = "MODEL")]
        model: String,
        /// The axis it proposed on
        #[arg(long, value_name = "AXIS")]
        axis: String,
        /// Only the scans it proposed this value for
        #[arg(long, value_name = "VALUE")]
        value: Option<String>,
        /// Only at this probability or above
        #[arg(long, value_name = "P")]
        min: Option<String>,
        /// Only below this probability
        #[arg(long, value_name = "P")]
        max: Option<String>,
        /// Only what this pipeline run proposed
        #[arg(long, value_name = "N")]
        run: Option<i64>,
        /// Only the scans this dataset holds
        #[arg(long, value_name = "NAME")]
        dataset: Option<String>,
        #[arg(long, default_value_t = 1)]
        page: usize,
        /// Scans a page, 500 by default, 1000 at most
        #[arg(long, default_value_t = 500)]
        size: usize,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Accept what one model proposed on the scans you saw, but the ones
    /// set apart (UX round 5): one decision a scan in your name with the
    /// model's probability beside it, the items whose scans are all decided
    /// closed, and the scans sorted again
    ProposalsAccept {
        /// The model: its id, its digest or name@version
        #[arg(long, value_name = "MODEL")]
        model: String,
        /// The axis it proposed on
        #[arg(long, value_name = "AXIS")]
        axis: String,
        /// The value proposed, which the accept writes
        #[arg(long, value_name = "VALUE")]
        value: String,
        /// The band the page was read in: at this probability or above
        #[arg(long, value_name = "P")]
        min: Option<String>,
        /// The band the page was read in: below this probability
        #[arg(long, value_name = "P")]
        max: Option<String>,
        /// The run the page was read within
        #[arg(long, value_name = "N")]
        run: Option<i64>,
        /// The dataset the page was read within
        #[arg(long, value_name = "NAME")]
        dataset: Option<String>,
        /// The scans the page showed, as ids joined by commas
        #[arg(long, value_name = "IDS", value_delimiter = ',')]
        seen: Vec<i64>,
        /// The scans set apart, not written, as ids joined by commas
        #[arg(long, value_name = "IDS", value_delimiter = ',')]
        except: Vec<i64>,
        /// A scan seen that takes your value instead of the model's, as
        /// STACK=VALUE; repeatable (UX round 6). The value is one the axis
        /// takes in the pack
        #[arg(long = "correct", value_name = "STACK=VALUE")]
        correct: Vec<String>,
        /// A word on why, kept with each decision
        #[arg(long, value_name = "TEXT")]
        why: Option<String>,
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        /// The pack a correction's value is held to, by name in the pack
        /// directory
        #[arg(long, default_value = "mri")]
        pack: String,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Accept every scan a band of one model's proposals holds, for one
    /// value, without a look at each picture (UX round 6): the decisions
    /// written in chunks as a job with its progress, the scans set apart
    /// kept as proposals, the corrected ones given your value, and the
    /// re-sort queued at the end; the worker's verb, and the keyboard's.
    /// Within --run or --dataset the band needs no --value: it holds every
    /// value, and each scan is accepted as the value proposed for it
    ProposalsAcceptBand {
        /// The model: its id, its digest or name@version
        #[arg(long, value_name = "MODEL")]
        model: String,
        /// The axis it proposed on
        #[arg(long, value_name = "AXIS")]
        axis: String,
        /// The value proposed, which the accept writes; needed unless
        /// --run or --dataset is given
        #[arg(long, value_name = "VALUE", required_unless_present_any = ["run", "dataset"])]
        value: Option<String>,
        /// The band as the page shows it: at this probability or above
        #[arg(long, value_name = "P")]
        min: Option<String>,
        /// The band as the page shows it: below this probability
        #[arg(long, value_name = "P")]
        max: Option<String>,
        /// Only what this pipeline run proposed
        #[arg(long, value_name = "N")]
        run: Option<i64>,
        /// Only the scans this dataset holds
        #[arg(long, value_name = "NAME")]
        dataset: Option<String>,
        /// The scans the page said the band holds for the value, or for
        /// every value without --value; refused when the band holds
        /// another number now
        #[arg(long, value_name = "N")]
        count: usize,
        /// The scans set apart, not written, as ids joined by commas
        #[arg(long, value_name = "IDS", value_delimiter = ',')]
        except: Vec<i64>,
        /// A scan of the band that takes your value instead of the model's,
        /// as STACK=VALUE; repeatable. The value is one the axis takes in
        /// the pack
        #[arg(long = "correct", value_name = "STACK=VALUE")]
        correct: Vec<String>,
        /// A word on why, kept with each decision
        #[arg(long, value_name = "TEXT")]
        why: Option<String>,
        /// Who asked for it, in whose name the decisions are written; the
        /// door's job carries its caller here
        #[arg(long, value_name = "WHO")]
        who: Option<String>,
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        /// The pack a correction's value is held to, by name in the pack
        /// directory
        #[arg(long, default_value = "mri")]
        pack: String,
        /// Print the re-sort's job and return, without following it
        #[arg(long)]
        no_wait: bool,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Sort the scans the committed decisions reach again, as the job a
    /// commit queues (UX round 5); run by the worker, or by hand
    Resort {
        /// The decisions, as ids joined by commas, a run of consecutive ids
        /// as first-last
        #[arg(long, value_name = "IDS", value_delimiter = ',', required = true)]
        decisions: Vec<String>,
        /// Who committed them, for the job's name
        #[arg(long, value_name = "WHO")]
        who: Option<String>,
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
    },
    /// Acknowledge one review item: the machine was right and you checked.
    /// Not a decision, and not counted as one (Wave 4a section 13.4)
    Accept {
        id: i64,
        /// A word on what was checked
        #[arg(long, value_name = "TEXT")]
        why: Option<String>,
        /// On a pick.border item, the run's pick you looked at: refused if a
        /// run has picked again since (record 51 R1)
        #[arg(long = "pick", value_name = "PICK")]
        seen: Option<i64>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// A fixture of System 1's question (record 45 R5): a classify.asked
    /// item on a stack from an evidence file, held to the shape the
    /// review-item contract fixes and to the pack's legal combinations,
    /// marked `fixture: true`; only with NILS_FIXTURES=1, on a registry
    /// kept for fixtures. Wave 44 writes the real ones
    #[command(hide = true)]
    Asked {
        #[arg(long, value_name = "ID")]
        stack: i64,
        /// The evidence, as JSON
        #[arg(long, value_name = "FILE")]
        evidence: std::path::PathBuf,
        #[arg(long, default_value = "mri")]
        pack: String,
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<std::path::PathBuf>,
    },
}

/// `nils review decide` (Wave 2 §8.3).
#[derive(Debug, Args)]
struct DecideArgs {
    /// The review item to answer
    id: i64,
    /// For a grouped question, one member (a stack id) to decide on its
    /// own; without it the decision is one row for the whole group
    #[arg(long, value_name = "STACK")]
    member: Option<i64>,
    /// How far a member's answer reaches: this stack, or everything of its
    /// series, its subject, or the machine that made it
    #[arg(
        long,
        default_value = "stack",
        value_name = "stack|series|subject|origin"
    )]
    scope: String,
    /// Write the decision without putting it in force; `review commit` does
    #[arg(long)]
    stage: bool,
    /// What the axis is, in the person's judgement
    #[arg(long, value_name = "VALUE", conflicts_with = "nothing")]
    value: Option<String>,
    /// The axis has no value on this stack
    #[arg(long)]
    nothing: bool,
    /// Who decided; the operating system's user by default
    #[arg(long, value_name = "WHO")]
    actor: Option<String>,
    /// What kind of author it is (§10.1). A model's answer must be
    /// distinguishable from a person's wherever it is read.
    #[arg(
        long = "as",
        default_value = "person",
        value_name = "person|agent|model"
    )]
    author_kind: String,
    /// The registered model that answered, required when the author is a
    /// model (D15): its id, its digest (sha256:...) or name@version. Its
    /// answer is staged until a person commits it (record 42)
    #[arg(long, value_name = "MODEL", alias = "model-version")]
    model: Option<String>,
    /// Why, in the person's own words
    #[arg(long, value_name = "TEXT")]
    why: Option<String>,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct InitArgs {
    /// sqlite (the databases in the home) or postgres (a dsn)
    #[arg(long, default_value = "sqlite", value_name = "sqlite|postgres")]
    backend: String,
    /// The Postgres connection string; NILS_DSN at run time when not written here
    #[arg(long, value_name = "DSN")]
    dsn: Option<String>,
    /// The Postgres schema of the registry; the linkage store lives in <schema>_linkage
    #[arg(long, value_name = "NAME")]
    schema: Option<String>,
    /// The pseudonym scheme: blake2b-8, the subject code generator (the keyed
    /// 8-byte BLAKE2b of the identifier as 16 hex characters; also accepted
    /// as subject-code-generator), or blake2b-32, a 32-byte digest shown as a
    /// Crockford code of --display-length characters
    #[arg(long, default_value = "blake2b-8", value_name = "blake2b-8|blake2b-32")]
    scheme: String,
    /// The name of the key in the key store the pseudonyms are derived from
    #[arg(long, value_name = "NAME")]
    key: String,
    /// Characters of the pseudonym shown (blake2b-32)
    #[arg(long, default_value_t = 12, value_name = "N")]
    display_length: usize,
    /// A JSON file with the session scheme (§12.4); the default scheme otherwise
    #[arg(long, value_name = "FILE")]
    session_scheme: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum KeyCommand {
    /// Store a key under a name, from a file or from stdin
    Add {
        name: String,
        /// Read the key from this file instead of stdin
        #[arg(long, value_name = "PATH")]
        from_file: Option<PathBuf>,
    },
    /// The keys in the store, by name, with their fingerprints
    List,
    /// Remove a key the registry does not use
    Remove { name: String },
}

#[derive(Debug, Args)]
struct DigestArgs {
    /// The directory to walk
    root: PathBuf,
    /// The batch's label; the root's basename and today's date by default
    #[arg(long)]
    name: Option<String>,
    /// Parser threads; one per core by default
    #[arg(long, value_name = "N")]
    workers: Option<usize>,
    /// Walker threads
    #[arg(long, value_name = "N")]
    walk_threads: Option<usize>,
    /// Instances per batch, one transaction each
    #[arg(long, value_name = "N")]
    batch_rows: Option<usize>,
    /// Which file names are candidates: all, dcm, no-ext, a glob, or a comma-separated union of those
    #[arg(
        long,
        default_value = "all",
        value_name = "all|dcm|no-ext|<glob>[,...]"
    )]
    files: String,
    /// A YAML file with the identity rule (§7.3); PatientID, then StudyInstanceUID, by default. A rule whose id_type is personnummer files each number as its twelve digits and skips a value that is no personnummer
    #[arg(long, value_name = "FILE")]
    identity_rule: Option<PathBuf>,
    /// The pack whose ingest list says which private elements are read into
    /// the registry (Wave 4a section 5.2)
    #[arg(long, default_value = "mri", value_name = "PACK")]
    pack: String,
    /// Where the packs are; $NILS_PACK_DIR, else `packs/` in the registry home
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// Read no private element at all, whatever the pack says
    #[arg(long)]
    no_private: bool,
    /// Read the quarantined files again
    #[arg(long)]
    retry_quarantine: bool,
    /// Read every file again, changed or not
    #[arg(long)]
    restart: bool,
    /// Read again, without a walk, only the files the registry holds for the
    /// MR series of this manufacturer, as the study names it (case and outer
    /// spaces aside); repeat for more than one. A re-read that did not finish
    /// is continued; with --restart it starts over
    #[arg(long, value_name = "MANUFACTURER", conflicts_with_all = ["dry_run", "retry_quarantine"])]
    reread: Vec<String>,
    /// As --reread, the manufacturer compared with its case (outer spaces
    /// aside): `Siemens` takes the Siemens XA11 and XA20 series and not the
    /// older `SIEMENS` ones; repeat for more than one
    #[arg(long, value_name = "MANUFACTURER", conflicts_with_all = ["dry_run", "retry_quarantine"])]
    reread_exact: Vec<String>,
    /// As --reread, every MR series whatever its manufacturer
    #[arg(long, conflicts_with_all = ["dry_run", "retry_quarantine"])]
    reread_every: bool,
    /// With a re-read: read one file of each series instead of every file,
    /// which is enough for a value the series holds once (a series column, a
    /// private element that holds still inside the series)
    #[arg(long)]
    reread_one: bool,
    /// With a re-read: take only the series whose row has no
    /// SamplesPerPixel, which every image writes: the series a binary before
    /// registry schema 79 read
    #[arg(long)]
    reread_missing: bool,
    /// Walk and read everything, print the report, write nothing
    #[arg(long)]
    dry_run: bool,
    /// Print the effective knobs and exit
    #[arg(long)]
    describe: bool,
    /// Machine-readable output: the report as one JSON document, progress as JSON lines
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct PseudonymizeArgs {
    /// The dataset, as @name: a source place whose data arrives identified
    dataset: String,
    /// The batch's label; the dataset's name and today's date by default
    #[arg(long)]
    name: Option<String>,
    /// File workers; one per core by default
    #[arg(long, value_name = "N")]
    workers: Option<usize>,
    /// Walker threads
    #[arg(long, value_name = "N")]
    walk_threads: Option<usize>,
    /// Rows per write to the registry
    #[arg(long, value_name = "N")]
    batch_rows: Option<usize>,
    /// The pack whose release list says which private elements are kept
    #[arg(long, default_value = "mri", value_name = "PACK")]
    pack: String,
    /// Where the packs are; $NILS_PACK_DIR, else `packs/` in the registry home
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// Read only the held files a map released or a person asked to code anyway
    #[arg(long)]
    held: bool,
    /// Walk, read and resolve everything, print the report, write nothing
    #[arg(long)]
    dry_run: bool,
    /// Machine-readable output: the report as one JSON document, progress as JSON lines
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct BringInArgs {
    /// The dataset, as @name
    dataset: String,
    /// The name the pseudonymise step and the digest share; the dataset's
    /// name and today's date by default
    #[arg(long)]
    name: Option<String>,
    /// The pack the classify step judges with
    #[arg(long, value_name = "PACK")]
    pack: Option<String>,
}

/// `nils cache`: the slice cache of each working place (record 55 E5).
#[derive(Debug, Subcommand)]
enum CacheCommand {
    /// What it keeps, version by version, and whether a model reads each
    Show {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Drop the versions no admitted model has read for 30 days
    Prune {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Subcommand)]
enum LinkageCommand {
    /// File the identifier map of a CSV, in any shape, creating the subjects it names
    Import(ImportArgs),
    /// The identifier types
    IdType {
        #[command(subcommand)]
        command: IdTypeCommand,
    },
    /// The identifier types with how many identifiers and subjects each holds
    Types {
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Merge an alias subject into a canonical one: every row of the alias moves
    Merge {
        /// The canonical subject's code
        canonical: String,
        /// The alias subject's code
        alias: String,
        /// Why they are one person; written to the audit
        #[arg(long, value_name = "TEXT")]
        why: String,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Decrypt the identifiers of a subject; every read is audited
    Show {
        /// The subject's code
        code: String,
        /// Why the identifiers are read; written to the audit
        #[arg(long, value_name = "TEXT")]
        why: Option<String>,
    },
    /// Record that two subjects are one person, A canonical and B the alias, and merge B into A
    Link {
        /// The canonical subject's code
        a: String,
        /// The alias subject's code
        b: String,
        /// What shows they are one person
        #[arg(long, value_name = "TEXT")]
        evidence: String,
    },
    /// Reverse a linkage by its id
    Unlink {
        /// The linkage's id, as link printed and show lists it
        id: i64,
    },
    /// Delete the identifiers and linkages of one subject, or of every subject
    Purge {
        /// The subject's code
        #[arg(long, value_name = "CODE", conflicts_with = "all")]
        subject: Option<String>,
        /// Every subject
        #[arg(long)]
        all: bool,
        /// Confirm without asking
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
struct ImportArgs {
    /// The CSV: a header row, then one subject per row
    csv: PathBuf,
    /// A column's role: HEADER=identifier:<type>, HEADER=canonical:<type> (the subject code derives from it; a column of IDs that are the same everywhere is read as twelve digits and a cell that is none refuses its row), HEADER=code or HEADER=ignore; a hospital's reserve number is an identifier:reserve-number, filed as its keyed lookup alone and never canonical; without any, the two flags below name the columns
    #[arg(long, value_name = "HEADER=ROLE")]
    column: Vec<String>,
    /// The type the identifiers are filed under, without --column
    #[arg(long, default_value = "patient-id", value_name = "NAME")]
    id_type: String,
    /// The header of the identifier column, without --column
    #[arg(long, default_value = "identifier", value_name = "HEADER")]
    id_column: String,
    /// The header of the code column, without --column
    #[arg(long, default_value = "code", value_name = "HEADER")]
    code_column: String,
    /// Make the types the columns name that the store has not got
    #[arg(long)]
    make_types: bool,
    /// Print the report and write nothing
    #[arg(long)]
    dry_run: bool,
    /// The dataset the map is for, by place name; recorded, never a filter
    #[arg(long, value_name = "NAME")]
    place: Option<String>,
    /// Machine-readable output: the report as one JSON document
    #[arg(long)]
    json: bool,
    /// Delete the CSV when the import ends, however it ends: the imports
    /// door writes one for a job and wants it gone
    #[arg(long, hide = true)]
    consume: bool,
}

#[derive(Debug, Subcommand)]
enum IdTypeCommand {
    /// Add an identifier type: lower case letters, digits and hyphens
    Add {
        name: String,
        #[arg(long, value_name = "TEXT")]
        description: Option<String>,
        /// Its IDs identify a person wherever they are met (a hospital's
        /// record number), so resolving one is a re-identification
        #[arg(long)]
        identifying: bool,
    },
    /// The identifier types, by id
    List,
}

#[derive(Debug, Args)]
struct StatusArgs {
    /// Print one batch's report instead
    #[arg(long, value_name = "ID")]
    batch: Option<i64>,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // record 55 H2: a job of the pictures lane runs below the rest, from
    // before its first thread
    if let Some(n) = std::env::var("NILS_NICE")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok())
    {
        worker::lower_priority(n);
    }
    if cli
        .unsealed_access
        .as_deref()
        .is_some_and(|r| r.trim().is_empty())
    {
        eprintln!("nils: --unsealed-access names the reason it is read, which the audit keeps");
        return ExitCode::from(USAGE);
    }
    if cli.unsealed_access.is_some()
        && matches!(cli.command, Command::Serve(_) | Command::Supervise { .. })
    {
        eprintln!(
            "nils: --unsealed-access is the keyboard's, for one command; a server reads sealed stacks only for a token that holds sealed:see"
        );
        return ExitCode::from(USAGE);
    }
    sealed::set_keyboard(cli.unsealed_access.clone());
    let home = Home::resolve(cli.registry.as_deref());
    // record 48, D1 of the move: every use of --unsealed-access is audited
    // with its reason, in the registry it reads, before the command runs
    if cli.unsealed_access.is_some()
        && let Ok(mut registry) = open(&home)
    {
        sealed::audit_keyboard(&mut registry);
    }
    // the keyboard alone may write a decision on a sealed stack, with its
    // reason audited above; a server, whatever it was started with, and a
    // queued job never
    if cli.unsealed_access.is_some()
        && std::env::var("NILS_JOB_DETAIL").is_err()
        && !matches!(
            cli.command,
            Command::Serve(_) | Command::Supervise { .. } | Command::Setup(_)
        )
    {
        nils_registry::labels::allow_sealed_writes();
    }
    let outcome = match cli.command {
        Command::Init(args) => init(&home, args),
        Command::Key { command } => key(&home, command),
        Command::Digest(args) => digest(&home, args),
        Command::Pseudonymize(args) => pseudonymize(&home, args),
        Command::BringIn(args) => bring_in(&home, args),
        Command::Score(args) => score::command(&home, args),
        Command::Step { command } => operations::command(&home, command),
        Command::Cache { command } => match command {
            CacheCommand::Show { json } => slice_cache::command(&home, false, json),
            CacheCommand::Prune { json } => slice_cache::command(&home, true, json),
        },
        Command::Fingerprint(args) => fingerprint(&home, args),
        Command::Classify(args) => classify(&home, args),
        Command::Explain {
            stack,
            pack_dir,
            header,
            pack,
            json,
        } => explain(&home, stack, pack_dir, header, &pack, json),
        Command::Pack { command } => pack_command(&home, command),
        Command::Status(args) => status(&home, args),
        Command::Backup(args) => backup_command(&home, args),
        Command::Verify(args) => verify_command(&home, args),
        Command::Restore(args) => restore_command(&home, args),
        Command::Linkage { command } => linkage_command(&home, command),
        Command::Repair { command } => repair_command(&home, command),
        Command::Quarantine { command } => quarantine_command(&home, command),
        Command::Review { command } => review_command(&home, command),
        Command::Model { command } => model_cli::model_command(&home, command),
        Command::Campaign { command } => campaigns::campaign_command(&home, command),
        Command::Labels { command } => campaigns::labels_command(&home, command),
        Command::Private(args) => private_survey(&home, args),
        Command::Release(args) => release(&home, *args),
        Command::Handover(command) => handover_command(&home, command),
        Command::Clinical(command) => clinical_command(&home, command),
        Command::Select(args) => select_preview(&home, args),
        Command::Jobs(command) => jobs_command(&home, command),
        Command::Settings { command } => settings_command(&home, command),
        Command::Pyramid { command } => pyramid_command(&home, command),
        Command::Preview { command } => preview_command(&home, command),
        Command::Derivative { command } => derivatives::command(&home, command),
        Command::Contrast { command } => contrast::command(&home, command),
        Command::Pipeline { command } => pipelines::command(&home, command),
        Command::Run(args) => run_at_the_keyboard(&home, *args),
        Command::Tools { command } => tools::command(&home, command),
        Command::Software { command } => software::command(&home, command),
        Command::Workflow { command } => workflows::command(&home, command),
        Command::Provenance(args) => provenance::command(&home, args),
        Command::Origins(args) => origins::command(&home, args),
        Command::Funnel(args) => funnel::command(&home, args),
        Command::Login(args) => login_command(args),
        Command::Logout => {
            if login::logout() {
                println!("forgotten: {}", login::token_path().display());
            } else {
                println!("no token was kept");
            }
            Ok(())
        }
        Command::Overlay(command) => overlay_command(&home, command),
        Command::Place(command) => place_command(&home, command),
        Command::Ingest(command) => ingest_command(&home, command),
        Command::Serve(args) => serve::serve(&home, *args),
        Command::Supervise { command } => supervise::command(command),
        Command::Setup(args) => setup::setup(*args),
        Command::SetupRegistry { command } => setup::registry_step(&home, command),
        Command::Update(args) => update::update(&home, args),
        Command::Uninstall(args) => setup::uninstall(args),
        Command::Audit(AuditCommand::List {
            principal,
            action,
            since,
            limit,
            json,
        }) => audit_list(&home, principal, action, since, limit, json),
        Command::Audit(AuditCommand::Draw(args)) => audit_cli::draw(&home, *args),
        Command::Audit(AuditCommand::Settle(args)) => audit_cli::settle(&home, args),
        Command::Participate(command) => participate::command(&home, command),
        Command::Audit(AuditCommand::Export { draw, out }) => audit_cli::export(&home, draw, &out),
        Command::Pick { command } => pick_command(&home, command),
        Command::Session { command } => session_command(&home, command),
        Command::Synth(args) => synth(&home, args),
        Command::Ask { command } => ask_cli::ask_command(&home, command),
        Command::AskScale { command } => ask_scale::ask_scale(&home, command),
        Command::Assist { command } => assist_cli::assist_command(command),
        Command::Custody { json, markdown } => custody(&home, json, markdown),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(Exit { code, message }) => {
            eprintln!("nils: {message}");
            ExitCode::from(code)
        }
    }
}

/// How a command ends when it does not succeed.
struct Exit {
    code: u8,
    message: String,
}

fn fail(message: impl Into<String>) -> Exit {
    Exit {
        code: FAILED,
        message: message.into(),
    }
}

fn usage(message: impl Into<String>) -> Exit {
    Exit {
        code: USAGE,
        message: message.into(),
    }
}

impl From<nils_registry::HomeError> for Exit {
    fn from(e: nils_registry::HomeError) -> Exit {
        fail(e.to_string())
    }
}

impl From<nils_registry::KeyError> for Exit {
    fn from(e: nils_registry::KeyError) -> Exit {
        fail(e.to_string())
    }
}

impl From<nils_registry::Error> for Exit {
    fn from(e: nils_registry::Error) -> Exit {
        fail(e.to_string())
    }
}

fn init(home: &Home, args: InitArgs) -> Result<(), Exit> {
    let backend: Backend = args
        .backend
        .parse()
        .map_err(|_| usage(format!("--backend {}: sqlite or postgres", args.backend)))?;
    let scheme: Scheme = args.scheme.parse().map_err(|_| {
        usage(format!(
            "--scheme {}: blake2b-8 (the subject code generator) or blake2b-32",
            args.scheme
        ))
    })?;
    let session_scheme = match &args.session_scheme {
        Some(path) => Some(
            fs::read_to_string(path)
                .map_err(|e| usage(format!("--session-scheme {}: {e}", path.display())))?,
        ),
        None => None,
    };
    let opts = InitOptions {
        backend,
        dsn: args.dsn,
        schema: args.schema,
        scheme,
        key: args.key,
        display_length: args.display_length,
        session_scheme,
    };
    let registry = home.init(&opts)?;
    let meta = registry.meta();
    println!(
        "initialised {} on {}: registry {}, schema version {}, pseudonyms {} from key {}",
        home.dir().display(),
        backend.name(),
        meta.registry_id,
        meta.schema_version,
        meta.pseudonym_scheme,
        meta.pseudonym_key
    );
    Ok(())
}

fn key(home: &Home, command: KeyCommand) -> Result<(), Exit> {
    // before init the store is where init will look for it
    let config: Option<Config> = if home.exists() {
        Some(home.read_config()?)
    } else {
        None
    };
    let keys = home.keys(config.as_ref());
    match command {
        KeyCommand::Add { name, from_file } => {
            let raw = match &from_file {
                Some(path) => fs::read(path)
                    .map_err(|e| usage(format!("--from-file {}: {e}", path.display())))?,
                None => {
                    let mut buf = Vec::new();
                    io::stdin()
                        .read_to_end(&mut buf)
                        .map_err(|e| fail(format!("stdin: {e}")))?;
                    buf
                }
            };
            let (bytes, stripped) = strip_newline(&raw);
            let info = keys.add(&name, bytes)?;
            println!(
                "added key {} ({} bytes{}, fingerprint {})",
                info.name,
                info.bytes,
                if stripped {
                    ", trailing newline dropped"
                } else {
                    ""
                },
                info.fingerprint
            );
        }
        KeyCommand::List => {
            let in_use = key_in_use(home, config.as_ref());
            let list = keys.list()?;
            if list.is_empty() {
                println!("no keys in {}", keys.dir().display());
            }
            for k in list {
                let mark = if in_use.as_deref() == Some(k.name.as_str()) {
                    "*"
                } else {
                    " "
                };
                println!(
                    "{mark} {:<24} {:>3} bytes  {}",
                    k.name, k.bytes, k.fingerprint
                );
            }
        }
        KeyCommand::Remove { name } => {
            let in_use = key_in_use(home, config.as_ref());
            keys.remove(&name, in_use.as_deref())?;
            println!("removed key {name}");
        }
    }
    Ok(())
}

/// The name of the key the registry's pseudonyms come from, when there is a
/// registry to ask.
fn key_in_use(home: &Home, config: Option<&Config>) -> Option<String> {
    config?;
    home.open().ok().map(|r| r.meta().pseudonym_key.clone())
}

/// `nils classify` (Wave 2 §9).
#[derive(Debug, Parser)]
#[command(args_conflicts_with_subcommands = true)]
struct ClassifyArgs {
    #[command(subcommand)]
    command: Option<ClassifyCommand>,
    /// The pack's name, looked up in the pack directory
    #[arg(long, default_value = "mri")]
    pack: String,
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    /// An origin-scoped amendment to it
    #[arg(long, value_name = "FILE")]
    overlay: Option<PathBuf>,
    /// An adopted overlay, by its registry id (Wave 4c section 6.6)
    #[arg(long, value_name = "ID", conflicts_with = "overlay")]
    overlay_id: Option<i64>,
    /// The run's label, recorded on the job
    #[arg(long)]
    name: Option<String>,
    /// Only stacks of this modality
    #[arg(long, value_name = "MR|CT|PT|...")]
    modality: Option<String>,
    /// Ask about every axis strictly below this confidence, whatever the pack
    /// declares; an axis exactly on it is an answer
    #[arg(long, value_name = "0..1")]
    review_below: Option<f64>,
    /// Stacks per window, one transaction each
    #[arg(long, value_name = "N")]
    window: Option<usize>,
    /// Write no votes: the verdicts are the same, and the votes a run would
    /// have replaced are removed (record 41)
    #[arg(long)]
    no_votes: bool,
    /// Queue no previews of the stacks judged (record 55 H2); `nils preview
    /// build` makes them later
    #[arg(long)]
    no_previews: bool,
    /// Judge only the stacks a scope holds (record 56, a scoped re-sort):
    /// site:NAME, dataset:NAME[,NAME], scanner:KEY=VALUE[,KEY=VALUE],
    /// batch:ID or handle:ID; repeated, their union. Nothing about any
    /// other stack is written
    #[arg(long, value_name = "SCOPE")]
    scope: Vec<String>,
    /// The adopted rule change this re-sort applies: what it did is written
    /// on the proposal when it ends (the decide door queues it)
    #[arg(long, value_name = "ID")]
    proposal: Option<i64>,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Subcommand)]
enum ClassifyCommand {
    /// The vote matrix: every clause that held on each stack, of every rule
    /// whose set was entered, and the value its rule said, as tab-separated
    /// lines (record 41): stack_id, axis, rule_set, rule, clause, value, tier
    Votes {
        /// Write to this file rather than to standard output
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// Only this axis
        #[arg(long, value_name = "AXIS")]
        axis: Option<String>,
        /// With --out, the summary as JSON
        #[arg(long)]
        json: bool,
    },
}

/// `nils classify votes` (record 41, S2).
fn classify_votes(
    home: &Home,
    out: Option<PathBuf>,
    axis: Option<String>,
    json: bool,
) -> Result<(), Exit> {
    let mut registry = open(home)?;
    // record 48, D1 of the move: the votes on a stack of a sample sealed now
    // are left out without --unsealed-access
    let filter = nils_classify::votes::Filter {
        axis,
        withhold_sealed: !sealed::keyboard_reads(),
    };
    let written = match &out {
        Some(path) => {
            let file = fs::File::create(path)
                .map_err(|e| fail(format!("{} will not open: {e}", path.display())))?;
            let mut w = std::io::BufWriter::new(file);
            nils_classify::votes::write(registry.store(), &filter, &mut w)
        }
        None => {
            let stdout = std::io::stdout();
            let mut w = std::io::BufWriter::new(stdout.lock());
            nils_classify::votes::write(registry.store(), &filter, &mut w)
        }
    }
    .map_err(|e| fail(e.to_string()))?;
    // The matrix is the output; a summary goes where it cannot mix with it.
    if let Some(path) = out {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&written)
                    .map_err(|e| fail(format!("will not serialize: {e}")))?
            );
        } else {
            println!(
                "{} votes on {} stacks over {} axes, in {}",
                written.votes,
                written.stacks,
                written.axes.len(),
                path.display()
            );
        }
    }
    Ok(())
}

fn classify(home: &Home, args: ClassifyArgs) -> Result<(), Exit> {
    if let Some(ClassifyCommand::Votes { out, axis, json }) = args.command {
        return classify_votes(home, out, axis, json);
    }
    let dir = pack_dir(home, args.pack_dir)?;
    let found = packs_in(&dir)?
        .into_iter()
        .find(|p| p.file_name().is_some_and(|f| f == args.pack.as_str()))
        .ok_or_else(|| fail(format!("no pack named {} in {}", args.pack, dir.display())))?;
    let overlay = match args.overlay_id {
        Some(id) => Some(stored_overlay(home, id)?),
        None => load_overlay(args.overlay.as_ref())?,
    };
    let pack = nils_pack::load(&found, overlay.as_ref()).map_err(|e| fail(e.to_string()))?;

    let mut settings = nils_classify::Settings {
        modality: args.modality,
        votes: !args.no_votes,
        ..nils_classify::Settings::default()
    };
    if let Some(n) = args.name {
        settings.name = n;
    }
    if let Some(w) = args.window {
        if w == 0 {
            return Err(usage("--window must be at least 1"));
        }
        settings.window = w;
    }
    if let Some(r) = args.review_below {
        if !(0.0..=1.0).contains(&r) {
            return Err(usage("--review-below is a confidence, between 0 and 1"));
        }
        settings.review_below = Some(r);
    }

    let cancel = stop_on_signal(Stopping::Batch)?;
    let mut registry = open(home)?;
    // record 56 §6.5: a scoped re-sort judges the stacks its scope holds
    if !args.scope.is_empty() {
        let stacks = classify_scope(&mut registry, &pack.modality, &args.scope)?;
        settings.stacks = nils_classify::job::Stacks::Only(std::sync::Arc::new(stacks));
        settings.scope = args.scope.clone();
    }
    // record 56 §6.5: the re-sort after an adopted rule change, which says
    // on the proposal what it did
    let watched = match args.proposal {
        Some(id) => {
            let p = nils_registry::rule_proposal::get(registry.store(), id)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| usage(format!("no proposal {id}")))?;
            if p.status != nils_registry::rule_proposal::ADOPTED {
                return Err(usage(format!(
                    "proposal {id} is {}, and only an adopted one is applied",
                    p.status
                )));
            }
            let only = match &settings.stacks {
                nils_classify::job::Stacks::Only(s) => Some(s.as_ref().clone()),
                _ => None,
            };
            let before = rule_changes::snapshot(registry.store(), only.as_ref())
                .map_err(|e| fail(e.to_string()))?;
            Some((id, only, before))
        }
        None => None,
    };
    // the job stays running until the headers step below has read what the
    // steps after the sort read, then ends done. A sort is the registry's
    // work alone (2026-10-17): the previews of what it judged are a job of
    // their own on the pictures lane, so the pictures of a large dataset
    // never hold up the pick and the score queued behind the sort
    settings.leave_open = true;
    let result = nils_classify::classify::classify(&mut registry, &pack, &settings, &cancel);
    // a sort that could not start (another holds the registry) did nothing
    // to record; the proposal says its job's state until one runs
    let started = !matches!(result, Err(nils_classify::Error::Busy { .. }));
    if let Some((id, only, before)) = watched.as_ref().filter(|_| started) {
        let (state, stacks, job) = match &result {
            Ok(r) if r.cancelled => ("cancelled", r.written, r.job_id),
            Ok(r) => ("done", r.written, r.job_id),
            Err(_) => ("failed", 0, 0),
        };
        let after = rule_changes::snapshot(registry.store(), only.as_ref())
            .map_err(|e| fail(e.to_string()))?;
        let mut m =
            rule_changes::measured(before, &after, stacks as usize, &settings.scope, job, state);
        if let Err(e) = &result {
            m["error"] = serde_json::json!(e.to_string());
        }
        nils_registry::rule_proposal::set_measured(registry.store(), *id, &m)
            .map_err(|e| fail(e.to_string()))?;
    }
    let report = result.map_err(|e| match e {
        nils_classify::Error::Busy { .. } => Exit {
            code: BUSY,
            message: e.to_string(),
        },
        other => fail(other.to_string()),
    })?;
    let printed = if args.json {
        serde_json::to_string_pretty(&report)
            .map(|text| println!("{text}"))
            .map_err(|e| fail(format!("the report will not serialize: {e}")))
    } else {
        print!("{report}");
        Ok(())
    };
    if report.cancelled {
        printed?;
        return Err(Exit {
            code: STOPPED,
            message: "stopped: what was judged is written; run again to go on".into(),
        });
    }
    // record 55, ruling 31 (c): the damaged-header flag set at ingest, for
    // each dataset holding a scan this sort judged, with this sort's pack,
    // before the steps after it (the score, System 1 and its gate) read it
    classify_headers(&mut registry, &pack, report.job_id);
    nils_classify::job::finish(registry.store(), report.job_id, "done", None)
        .map_err(|e| fail(e.to_string()))?;
    // record 55 H2: the worker that ran a queued sort queues its previews
    // and its pyramids on the pictures lane once the sort is done; a sort
    // run at the keyboard queues its previews itself
    if !args.no_previews && std::env::var_os(nils_registry::job::ADOPT_VAR).is_none() {
        classify_previews(&mut registry, report.job_id);
    }
    printed
}

/// The stacks a classify's `--scope` words hold, their union (record 56
/// §6.5): a site, a dataset, a scanner or a batch as the rehearsal reads
/// them, or a frozen handle's stacks.
/// After `nils review commit`: the scans the decisions reach are sorted
/// again by a queued job (UX round 5, 2026-11-08), as after a commit at the
/// desk, so that every page reads the value in force; the job is printed
/// and followed to its end unless `--no-wait`.
fn resort_after_commit(
    registry: &mut Registry,
    home: &nils_registry::Home,
    pack_dir: Option<PathBuf>,
    decisions: &[i64],
    no_wait: bool,
) -> Result<(), Exit> {
    if decisions.is_empty() {
        return Ok(());
    }
    let dir = crate::pack_dir(home, pack_dir).ok();
    let resort =
        crate::resort_job::queue_resort_committed(registry, dir.as_deref(), &actor(), decisions);
    println!(
        "re-sort: {}",
        resort["words"].as_str().unwrap_or("not queued")
    );
    let Some(job) = resort["job"].as_i64() else {
        return Ok(());
    };
    if no_wait {
        return Ok(());
    }
    crate::resort_job::follow(registry, job)
}

fn classify_scope(
    registry: &mut Registry,
    modality: &str,
    scopes: &[String],
) -> Result<std::collections::BTreeSet<i64>, Exit> {
    let mut out = std::collections::BTreeSet::new();
    let mut resolver: Option<nils_classify::scoped::Resolver> = None;
    for s in scopes {
        if let Some(h) = s.trim().strip_prefix("handle:") {
            let id: i64 = h
                .trim()
                .parse()
                .map_err(|_| usage(format!("--scope {s}: handle:ID names a handle by its id")))?;
            out.extend(crate::pipelines::handle_stacks(registry.store(), id)?);
            continue;
        }
        let scope =
            nils_pack::patch::Scope::parse(s).map_err(|e| usage(format!("--scope {s}: {e}")))?;
        if scope.is_pack() {
            return Err(usage(
                "--scope pack is every stack, which a classify without --scope judges",
            ));
        }
        if resolver.is_none() {
            resolver = Some(
                nils_classify::scoped::Resolver::load(registry.store(), modality)
                    .map_err(|e| fail(e.to_string()))?,
            );
        }
        let r = resolver.as_ref().expect("loaded");
        let scope = r
            .known(&scope, registry.store())
            .map_err(|e| usage(format!("--scope {s}: {e}")))?;
        out.extend(r.stacks(&scope));
    }
    Ok(out)
}

/// The headers step of a classify run (record 55, ruling 31 (c)): the
/// damaged-header signs of every dataset holding a scan the run judged, read
/// with the run's pack and kept on the dataset ([`headers::after_sort`]).
/// What it did is said on stderr and kept in the job's result as `headers`;
/// a dataset whose signs could not be read is counted there and never fails
/// the sort.
fn classify_headers(registry: &mut Registry, pack: &nils_pack::Pack, job: i64) {
    let store = registry.store();
    let done = headers::after_sort(store, pack, job);
    let datasets = done["datasets"].as_array().cloned().unwrap_or_default();
    let flagged: Vec<&str> = datasets
        .iter()
        .filter(|d| d["damaged"] == true)
        .filter_map(|d| d["dataset"].as_str())
        .collect();
    let failed = done["failed"].as_array().map_or(0, Vec::len);
    if !datasets.is_empty() || failed > 0 {
        eprintln!(
            "headers: {} {} read, {} flagged as damaged{}{}",
            datasets.len(),
            if datasets.len() == 1 {
                "dataset"
            } else {
                "datasets"
            },
            flagged.len(),
            if flagged.is_empty() {
                String::new()
            } else {
                format!(" ({})", flagged.join(", "))
            },
            if failed > 0 {
                format!(", {failed} not read")
            } else {
                String::new()
            }
        );
    }
    if let Ok(Some(row)) = nils_registry::job::show(store, job) {
        let mut result = row.result.unwrap_or_else(|| serde_json::json!({}));
        if result.is_object() {
            result["headers"] = done;
            let _ = nils_registry::job::set_result(store, job, &result);
        }
    }
}

/// The preview step of a classify run at the keyboard (record 55 H2): the
/// previews of the stacks it judged, queued as a job of their own on the
/// pictures lane (`preview build --classified JOB --place NAME`), as the
/// worker queues them after a sort it ran (2026-10-17: never made in the
/// sort's own run, which they held up for days on a large dataset); none
/// where no working place is bound or the run judged nothing. Said on
/// stderr, and never an error of the run.
fn classify_previews(registry: &mut Registry, job: i64) {
    let store = registry.store();
    let Ok(Some(ended)) = nils_registry::job::show(store, job) else {
        return;
    };
    if let Some(queued) = crate::worker::queue_previews_after(store, &ended) {
        eprintln!("previews: queued as job {queued} on the pictures lane");
    }
}

/// `nils explain` (Wave 2 §12): small, and load-bearing. It is the answer to
/// "why is this a T2w", which v0 cannot give at all. Record 26 §11: the
/// door `GET /api/explain/{stack}` answers the same document.
fn explain(
    home: &Home,
    stack: i64,
    pack_dir_given: Option<PathBuf>,
    header: bool,
    pack_name: &str,
    json: bool,
) -> Result<(), Exit> {
    let mut registry = open(home)?;
    // record 48, D1 of the move: a stack of a sample sealed now is not
    // explained at the keyboard either, without --unsealed-access
    if !sealed::keyboard_withheld(registry.store(), &[stack])
        .map_err(|e| fail(e.to_string()))?
        .is_empty()
    {
        return Err(usage(sealed::refusal(&format!("stack {stack}"))));
    }
    if header {
        // the keyboard reads at the full detail, as the pack-dir's served
        // pack shows its private elements
        let dir = match pack_dir_given {
            Some(d) => Some(d),
            None => pack_dir(home, None).ok(),
        };
        let pack = reader::served_pack(dir.as_deref(), pack_name);
        let doc = file_header::facts(registry.store(), stack, true, pack.as_deref())
            .map_err(|e| fail(e.to_string()))?
            .ok_or_else(|| fail(format!("stack {stack} is not in the registry")))?;
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&doc)
                    .map_err(|e| fail(format!("will not serialize: {e}")))?
            );
        } else {
            print!("{}", explain::header_text(&doc));
        }
        return Ok(());
    }
    // the pack, for the labels of the values; best effort, since the
    // explanation stands without it
    let dir = match pack_dir_given {
        Some(d) => Some(d),
        None => pack_dir(home, None).ok(),
    };
    let doc = explain::document(registry.store(), stack, dir.as_deref())
        .map_err(|e| fail(e.to_string()))?
        .ok_or_else(|| fail(format!("stack {stack} has not been classified")))?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&doc)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return Ok(());
    }
    print!("{}", explain::text(&doc));
    Ok(())
}

#[derive(Debug, Subcommand)]
enum PackCommand {
    /// The packs in the pack directory, with their versions
    List {
        /// Where the packs are; $NILS_PACK_DIR, else `packs/` in the registry home
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// What one pack declares: its identity, its vocabulary, its buckets
    Show {
        /// The pack's name
        name: String,
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        /// Load it under this overlay as well
        #[arg(long, value_name = "FILE")]
        overlay: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Load a pack directory and run its own corpus, saying what is wrong
    Validate {
        /// The pack directory
        dir: PathBuf,
        /// Check an overlay against it too
        #[arg(long, value_name = "FILE")]
        overlay: Option<PathBuf>,
    },
    /// What a pack directory's rules can reach: the values no rule and no
    /// valid combination of the other axes reaches, and the clauses that
    /// only restate another axis (record 41)
    Shape {
        /// The pack directory
        dir: PathBuf,
        /// Load it under this overlay
        #[arg(long, value_name = "FILE")]
        overlay: Option<PathBuf>,
        /// Machine-readable output: every value and every clause
        #[arg(long)]
        json: bool,
    },
    /// The axes a pack derives from given answers, offline (record 48): the
    /// reader's live line for answers kept anywhere, such as a settled
    /// reference or the rules' own stored answers. JSON lines in, one per
    /// stack: `{"stack", "answer": {axis: value | [values] | null |
    /// "cant_tell"}, "fields": {field: text | number}}`, where the fields
    /// are the stack as the pack sees it (the derived axes of the MRI pack
    /// read ImageType alone). JSON lines out: `{"stack", "values"}`
    Derive {
        /// The pack directory
        dir: PathBuf,
        /// The axes the answers give, comma separated
        #[arg(long, value_delimiter = ',', required = true)]
        asked: Vec<String>,
        /// The axes to derive; every axis the pack may derive beside the
        /// asked ones when not given
        #[arg(long, value_delimiter = ',')]
        derive: Vec<String>,
        /// Read the answers from this file rather than stdin
        #[arg(long, value_name = "FILE")]
        input: Option<PathBuf>,
        /// Load it under this overlay
        #[arg(long, value_name = "FILE")]
        overlay: Option<PathBuf>,
    },
    /// What a pack decides of each stack from its header packet, offline
    /// (record 53): the reader's packet, `{stack, header: {texts, sequence,
    /// physics, geometry, private}, session: [...]}` or a flat `fields`
    /// object, with the private elements the pack shows and the session
    /// list, so the rules that read a private element and the session pass
    /// act as they do in production. JSON lines out: `{stack, values,
    /// tiers, none, session, private, withheld, broken}`, where `none`
    /// names the axes a rule decided as nothing and `broken` the pack's
    /// constraints the answer breaks, as a classification reports them. The
    /// physics vote reads the whole registry and is not replayed
    Replay {
        /// The pack directory
        dir: PathBuf,
        /// A file of packets, one JSON object a line, or a directory of
        /// packet files (`*.json`, one packet each, in name order); stdin
        /// when not given
        #[arg(long, value_name = "FILE|DIR")]
        input: Option<PathBuf>,
        /// Load it under this overlay
        #[arg(long, value_name = "FILE")]
        overlay: Option<PathBuf>,
    },
    /// What a rule change does to the sorting, before anyone decides
    /// (record 56): the patch's typed operations applied to a copy of the
    /// pack, the registry in scope sorted both ways without a row written
    /// (the rules, the decisions in force, the session passes, the physics
    /// vote, the questions, the disposition, the main-scan picks), and
    /// what moves per axis from what to what, the names and picks that
    /// change, the questions that appear and go, right and wrong against
    /// the answers people settled, and what it ships as. A stack of a
    /// sealed sample is never read
    Rehearse {
        /// The patch: `patch: 1`, the pack, its operations (each with its
        /// scope, reason and evidence); or an overlay document, read as
        /// the word edits it is
        #[arg(long, value_name = "FILE", required_unless_present = "patch_json")]
        ops: Option<PathBuf>,
        /// The patch as the rehearse door takes it, in JSON: what the door
        /// queues a rehearsal with (#451)
        #[arg(long, value_name = "JSON", conflicts_with = "ops")]
        patch_json: Option<String>,
        /// The most stacks it replays; a scope holding more is refused
        #[arg(long, value_name = "N")]
        cap: Option<usize>,
        /// The stacks replayed and counted: pack, site:NAME,
        /// dataset:NAME[,NAME], scanner:KEY=VALUE[,KEY=VALUE] or batch:ID;
        /// the operations' own scopes when not given
        #[arg(long, value_name = "SCOPE")]
        scope: Option<String>,
        /// Where the packs are; $NILS_PACK_DIR, else `packs/` in the registry home
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        /// Example stacks per row of a transition table
        #[arg(long, value_name = "N", default_value_t = 5)]
        examples: usize,
        /// Threads that replay; the machine's when not given
        #[arg(long, value_name = "N", default_value_t = 0)]
        workers: usize,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
    /// Apply a patch's typed operations to a pack directory and check the
    /// result with the pack's own loader and corpus (record 56). With
    /// --out, write the patched pack there, every changed file rewritten
    /// where it changed so its comments stay, and the manifest naming its
    /// new version
    Apply {
        /// The pack directory
        dir: PathBuf,
        /// The patch, or an overlay document
        #[arg(long, value_name = "FILE")]
        ops: PathBuf,
        /// Write the patched pack here (a new directory); only a patch of
        /// pack edits is written, since a scoped one is an overlay
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// The version the written pack names: the patch's `ships`, else
        /// the next patch version
        #[arg(long, value_name = "VERSION")]
        version: Option<String>,
        /// Machine-readable output
        #[arg(long)]
        json: bool,
    },
}

/// Whether a directory is a pack directory: one that holds at least one
/// pack, which is a subdirectory with a `pack.yml` in it. An empty
/// directory is not one, so the search below walks past it.
pub(crate) fn holds_a_pack(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .filter_map(Result::ok)
            .any(|e| e.path().join("pack.yml").is_file())
    })
}

/// Where packs are looked for when `--pack-dir` is not given, in order: the
/// registry's own, this user's data directory, the two system ones, and the
/// share directory beside the binary, which is where an installer that
/// unpacked into a prefix leaves them.
pub(crate) fn pack_dir_candidates(home: &Home) -> Vec<PathBuf> {
    let mut out = vec![home.dir().join("packs")];
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(d) = data {
        out.push(d.join("nils").join("packs"));
    }
    out.push(PathBuf::from("/usr/local/share/nils/packs"));
    out.push(PathBuf::from("/usr/share/nils/packs"));
    if let Ok(exe) = std::env::current_exe()
        && let Some(prefix) = exe.parent().and_then(Path::parent)
    {
        out.push(prefix.join("share").join("nils").join("packs"));
    }
    out
}

/// Where packs live: the flag, then the environment, then the first of the
/// candidates that holds a pack. The flag and `NILS_PACK_DIR` are taken as
/// given, so a typo in either is an error and not a silent fall through.
pub(crate) fn pack_dir(home: &Home, given: Option<PathBuf>) -> Result<PathBuf, Exit> {
    if let Some(d) = given {
        return Ok(d);
    }
    if let Some(d) = std::env::var_os("NILS_PACK_DIR") {
        return Ok(PathBuf::from(d));
    }
    let candidates = pack_dir_candidates(home);
    if let Some(d) = candidates.iter().find(|d| holds_a_pack(d)) {
        return Ok(d.clone());
    }
    let looked: Vec<String> = candidates.iter().map(|d| d.display().to_string()).collect();
    Err(usage(format!(
        "no pack directory: pass --pack-dir, set NILS_PACK_DIR, or put packs in one of {}",
        looked.join(", ")
    )))
}

/// Every subdirectory that holds a `pack.yml`, in name order.
fn packs_in(dir: &Path) -> Result<Vec<PathBuf>, Exit> {
    let mut out: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| fail(format!("{}: {e}", dir.display())))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("pack.yml").is_file())
        .collect();
    out.sort();
    Ok(out)
}

/// Wave 4c §6.6: an overlay from the registry, by id, as the row stored it.
fn stored_overlay(home: &Home, id: i64) -> Result<nils_pack::Overlay, Exit> {
    let mut registry = open(home)?;
    let row = nils_registry::overlay::show(registry.store(), id)
        .map_err(|e| fail(e.to_string()))?
        .ok_or_else(|| fail(format!("no overlay {id} in the registry")))?;
    nils_pack::Overlay::parse(&format!("overlay {id}"), &row.document.to_string())
        .map_err(|e| fail(e.to_string()))
}

/// Wave 4c §6.6: `nils overlay ...`.
/// Wave 5 §10.2: places at the command line, mirroring the doors.
fn place_command(home: &Home, command: PlaceCommand) -> Result<(), Exit> {
    use nils_registry::place::{self, Role};
    let mut registry = open(home)?;
    let guarantees = |backup: Option<&str>,
                      snapshots: bool,
                      protected: bool,
                      fast: bool,
                      share: Option<&str>| {
        let mut g = serde_json::json!({
            "backup": backup,
            "snapshots": snapshots,
            "protected": protected,
            "fast": fast,
        });
        // record 43 S3: declared only where there is one
        if let Some(path) = share {
            g["share"] = serde_json::json!(path);
        }
        g
    };
    let share_checked = |share: &Option<String>| -> Result<(), Exit> {
        match share {
            Some(p) if !p.trim().starts_with('/') => Err(usage(format!(
                "--share {p}: the absolute path the clients reach the place at"
            ))),
            _ => Ok(()),
        }
    };
    // what a dataset's trees are, for the listing
    let trees_line = |p: &place::Place| -> Option<String> {
        if p.role != Role::Source {
            return None;
        }
        let d = p.dataset_doc();
        let tree = |t: &serde_json::Value| match t["files"].as_u64() {
            Some(n) => format!("{} ({n} files)", t["path"].as_str().unwrap_or("")),
            None => t["path"].as_str().unwrap_or("").to_string(),
        };
        let originals = if d["trees"]["originals"].is_object() {
            format!("originals {}", tree(&d["trees"]["originals"]))
        } else {
            "no originals".to_string()
        };
        Some(format!(
            "arrives {}, {originals}, reads {}",
            d["arrives"].as_str().unwrap_or(""),
            tree(&d["trees"]["anon"])
        ))
    };
    // Wave 7a §5.3: what is read and what is not, said
    let show_layout = |p: &place::Place, layout: &serde_json::Value| {
        if p.role != Role::Source || !layout.is_object() {
            return;
        }
        for line in dataset::layout_lines(p.id, &p.dataset, layout) {
            println!("  {line}");
        }
    };
    // the datasets found under a root, one line each and what they say
    let show_found = |found: &[dataset::Found]| {
        for f in found {
            if f.place.id == 0 {
                println!(
                    "  {}: not settled: {}",
                    f.place.name,
                    f.layout["error"].as_str().unwrap_or("")
                );
                continue;
            }
            println!(
                "  dataset {} (place {}{}) at {}",
                f.place.name,
                f.place.id,
                if f.new { ", new" } else { "" },
                f.place.path
            );
            for line in dataset::layout_lines(f.place.id, &f.place.dataset, &f.layout) {
                println!("    {line}");
            }
        }
    };
    // a refused declaration names what it would move, with --json whole
    let refused = |r: dataset::Refused, json: bool| -> Exit {
        if json && let Some(layout) = &r.layout {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"error": r.message, "layout": layout})
                )
                .unwrap_or_default()
            );
        }
        fail(r.message)
    };
    match command {
        PlaceCommand::List { json, probe } => {
            let rows = place::list(registry.store()).map_err(|e| fail(e.to_string()))?;
            let rows = if probe {
                let mut fresh = Vec::new();
                for p in rows {
                    if p.retired_at.is_some() {
                        fresh.push(p);
                        continue;
                    }
                    let probed = dataset::probe_place(&p);
                    fresh.push(
                        place::set(registry.store(), p.id, None, None, Some(&probed))
                            .map_err(|e| fail(e.to_string()))?,
                    );
                }
                fresh
            } else {
                rows
            };
            if json {
                let doc: Vec<_> = rows.iter().map(place::Place::as_json).collect();
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else if rows.is_empty() {
                println!(
                    "no places; the rules are not in force. Add one with nils place add NAME DIR --role ROLE"
                );
            } else {
                println!(
                    "{:>4}  {:<10} {:<16} {:<8} guarantees",
                    "id", "role", "name", "state"
                );
                for p in &rows {
                    println!(
                        "{:>4}  {:<10} {:<16} {:<8} {}",
                        p.id,
                        p.role.name(),
                        p.name,
                        if p.retired_at.is_some() {
                            "retired"
                        } else {
                            "active"
                        },
                        p.guarantees
                    );
                    println!("      {}", p.path);
                    if let Some(line) = trees_line(p) {
                        println!("      {line}");
                    }
                    if !p.probed.is_null() {
                        println!("      probed {}", p.probed);
                    }
                }
            }
            Ok(())
        }
        PlaceCommand::Add {
            name,
            path,
            role,
            backup,
            snapshots,
            protected,
            fast,
            share,
            dataset,
            json,
        } => {
            share_checked(&share)?;
            let role = Role::parse(&role).ok_or_else(|| {
                usage(format!(
                    "--role is one of {}, not {role}",
                    Role::ALL
                        .iter()
                        .map(|r| r.name())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?;
            let path = fs::canonicalize(&path).unwrap_or(path);
            if !path.is_absolute() {
                return Err(usage(format!(
                    "{} is not an absolute directory",
                    path.display()
                )));
            }
            // record 26: a source place is a dataset, and its folder is
            // looked at before anything reads it
            let asked = dataset.asked()?;
            if dataset::fields_given(&asked) && role != Role::Source {
                return Err(usage(format!(
                    "the dataset flags belong to a source place, not {} place",
                    nils_registry::a_or_an(role.name())
                )));
            }
            let mut found = Vec::new();
            let (probed, dataset, layout) = if role == Role::Source {
                if place::by_name(registry.store(), &name)
                    .map_err(|e| fail(e.to_string()))?
                    .is_some()
                {
                    return Err(fail(format!("a place is already named {name}")));
                }
                // Wave 7a: a root explored, a dataset settled, by its folder
                let g = guarantees(
                    backup.as_deref(),
                    snapshots,
                    protected,
                    fast,
                    share.as_deref(),
                );
                // an ID type the registry lacks is refused when it is declared, never
                // at the dataset's first run (2026-10-10)
                if let Some(why) = dataset::id_types_refused(&registry, &asked).map_err(fail)? {
                    return Err(fail(why));
                }
                let (d, under) = dataset::shape_place(
                    registry.store(),
                    &name,
                    &path,
                    &asked,
                    None,
                    &g,
                    dataset::Asks::Person,
                )
                .map_err(|r| refused(r, json))?;
                found = under;
                (d.probed, d.dataset, d.layout)
            } else {
                (
                    places::probe(&path),
                    serde_json::Value::Null,
                    serde_json::Value::Null,
                )
            };
            let id = place::add(
                registry.store(),
                &place::New {
                    name: &name,
                    role,
                    path: &path.display().to_string(),
                    guarantees: guarantees(
                        backup.as_deref(),
                        snapshots,
                        protected,
                        fast,
                        share.as_deref(),
                    ),
                    probed,
                    handling: serde_json::Value::Null,
                    dataset,
                },
            )
            .map_err(|e| fail(e.to_string()))?;
            audit(
                &mut registry,
                nils_registry::audit::Action::PlaceAdd,
                serde_json::json!({"place": id, "name": name, "role": role.name()}),
                layout
                    .is_object()
                    .then(|| serde_json::json!({"layout": dataset::entries_for_audit(&layout)})),
            )?;
            let p = place::show(registry.store(), id)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| fail(format!("no place {id}")))?;
            if json {
                let mut doc = p.as_json();
                doc["layout"] = layout;
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else {
                println!(
                    "place {}: {} ({}) at {}",
                    p.id,
                    p.name,
                    p.role.name(),
                    p.path
                );
                if let Some(line) = trees_line(&p) {
                    println!("  {line}");
                }
                show_layout(&p, &layout);
                show_found(&found);
                println!("  probed {}", p.probed);
            }
            Ok(())
        }
        PlaceCommand::Explore { place: asked, json } => {
            // Wave 7a: the roots and the datasets looked at again; nothing
            // is added, and no folder becomes a dataset here
            let tops: Vec<place::Place> = place::active(registry.store())
                .map_err(|e| fail(e.to_string()))?
                .into_iter()
                .filter(|p| p.role == Role::Source && p.dataset["root"].is_null())
                .filter(|p| p.dataset["kind"] == "root" || place::is_undeclared(&p.dataset))
                .filter(|p| match &asked {
                    Some(a) => a == &p.name || a.parse::<i64>().ok() == Some(p.id),
                    None => true,
                })
                .collect();
            let mut roots = Vec::new();
            for p in tops {
                let path = PathBuf::from(&p.path);
                let (d, _) = dataset::shape_place(
                    registry.store(),
                    &p.name,
                    &path,
                    &serde_json::json!({}),
                    Some(&p),
                    &p.guarantees,
                    dataset::Asks::Again,
                )
                .map_err(|r| refused(r, json))?;
                place::set(registry.store(), p.id, None, None, Some(&d.probed))
                    .map_err(|e| fail(e.to_string()))?;
                let p = place::set_dataset(registry.store(), p.id, &d.dataset)
                    .map_err(|e| fail(e.to_string()))?;
                roots.push((p, d.layout));
            }
            let found = dataset::refresh(registry.store(), asked.as_deref())
                .map_err(|r| refused(r, json))?;
            if roots.is_empty() && found.is_empty() {
                return Err(usage(match asked {
                    Some(a) => format!("{a} is no source place"),
                    None => "no source places; add one with nils place add NAME DIR --role source"
                        .into(),
                }));
            }
            if json {
                let doc = serde_json::json!({
                    "roots": roots.iter().map(|(p, l)| {
                        let mut doc = p.as_json();
                        doc["layout"] = l.clone();
                        doc
                    }).collect::<Vec<_>>(),
                    "datasets": dataset::found_doc(&found),
                });
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else {
                for (p, l) in &roots {
                    println!("place {}: {} at {}", p.id, p.name, p.path);
                    show_layout(p, l);
                }
                show_found(&found);
            }
            Ok(())
        }
        PlaceCommand::Folders {
            root,
            search,
            limit,
            after,
            json,
        } => {
            // Wave 7a: a page of a root's folders, found by name; nothing
            // is looked into and nothing changed
            let r = dataset::root_named(registry.store(), &root).map_err(|r| fail(r.message))?;
            if !(1..=dataset::FOLDERS_MOST).contains(&limit) {
                return Err(usage(format!("--limit is 1 to {}", dataset::FOLDERS_MOST)));
            }
            let (listed, matching, next) = dataset::folders(
                registry.store(),
                &r,
                search.as_deref(),
                limit,
                after.as_deref(),
            )
            .map_err(|r| fail(r.message))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "root": r.name, "path": r.path, "q": search, "matching": matching,
                        "count": listed.len(), "folders": listed, "next": next,
                    }))
                    .unwrap_or_default()
                );
            } else {
                println!(
                    "root {}: {} at {}: {} of {matching} folder(s)",
                    r.id,
                    r.name,
                    r.path,
                    listed.len()
                );
                for f in &listed {
                    println!(
                        "  {:<32} {}",
                        f["name"].as_str().unwrap_or(""),
                        match f["dataset"].as_str() {
                            Some(d) => format!("dataset {d}"),
                            None => "not added".to_string(),
                        }
                    );
                }
                if let Some(n) = next {
                    println!("  more: --after {n}");
                }
            }
            Ok(())
        }
        PlaceCommand::Folder { root, name, json } => {
            // Wave 7a: one folder looked at before it is added
            let r = dataset::root_named(registry.store(), &root).map_err(|r| fail(r.message))?;
            let look =
                dataset::folder_look(registry.store(), &r, &name).map_err(|r| fail(r.message))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&look).unwrap_or_default()
                );
            } else {
                println!(
                    "{} under {}: {}, DICOM {}, {}",
                    name,
                    r.name,
                    match look["dataset"].as_str() {
                        Some(d) => format!("dataset {d}"),
                        None => "not added".to_string(),
                    },
                    look["holds_dicom"].as_str().unwrap_or(""),
                    if look["has_derivatives"].as_bool() == Some(true) {
                        "holds derivatives/"
                    } else {
                        "no derivatives/"
                    }
                );
                let derived = serde_json::json!({
                    "arrives": match look["layout"]["state"].as_str() {
                        Some("identified" | "both") => "identified",
                        Some("anonymised") => "deidentified",
                        _ => "undeclared",
                    },
                    "state": look["layout"]["state"],
                    "trees": {"originals": null, "anon": "derivatives/dcm-anon"},
                });
                for line in dataset::layout_lines(
                    look["dataset_id"].as_i64().unwrap_or(0),
                    &derived,
                    &look["layout"],
                ) {
                    println!("  {line}");
                }
            }
            Ok(())
        }
        PlaceCommand::AddDataset {
            root,
            under,
            name,
            dataset,
            json,
        } => {
            // Wave 7a: a folder becomes a dataset by a person's act, and
            // only then is its structure read
            let asked = dataset.asked()?;
            // an ID type the registry lacks is refused when it is declared, never
            // at the dataset's first run (2026-10-10)
            if let Some(why) = dataset::id_types_refused(&registry, &asked).map_err(fail)? {
                return Err(fail(why));
            }
            let r = dataset::root_named(registry.store(), &root).map_err(|r| fail(r.message))?;
            let f = dataset::add_dataset(registry.store(), &r, &under, name.as_deref(), &asked)
                .map_err(|r| refused(r, json))?;
            audit(
                &mut registry,
                nils_registry::audit::Action::PlaceAdd,
                serde_json::json!({"place": f.place.id, "name": f.place.name, "role": "source", "root": r.name}),
                Some(serde_json::json!({"layout": dataset::entries_for_audit(&f.layout)})),
            )?;
            if json {
                let mut doc = f.place.as_json();
                doc["layout"] = f.layout.clone();
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else {
                show_found(std::slice::from_ref(&f));
            }
            Ok(())
        }
        PlaceCommand::Set {
            id,
            path,
            backup,
            snapshots,
            protected,
            fast,
            share,
            no_share,
            dataset,
            json,
        } => {
            share_checked(&share)?;
            let current = place::show(registry.store(), id)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| fail(format!("no place {id}")))?;
            let g = &current.guarantees;
            let next = if backup.is_some()
                || snapshots.is_some()
                || protected.is_some()
                || fast.is_some()
                || share.is_some()
                || no_share
            {
                let kept_share = if no_share {
                    None
                } else {
                    share.as_deref().or_else(|| g["share"].as_str())
                };
                Some(guarantees(
                    backup.as_deref().or_else(|| g["backup"].as_str()),
                    snapshots.unwrap_or_else(|| g["snapshots"].as_bool().unwrap_or(false)),
                    protected.unwrap_or_else(|| g["protected"].as_bool().unwrap_or(false)),
                    fast.unwrap_or_else(|| g["fast"].as_bool().unwrap_or(false)),
                    kept_share,
                ))
            } else {
                None
            };
            let path = path.map(|p| fs::canonicalize(&p).unwrap_or(p));
            // record 26: a dataset's fields, and its folder looked at again
            // when they or its path change
            let asked = dataset.asked()?;
            // an ID type the registry lacks is refused when it is declared, never
            // at the dataset's first run (2026-10-10)
            if let Some(why) = dataset::id_types_refused(&registry, &asked).map_err(fail)? {
                return Err(fail(why));
            }
            let dataset_given = dataset::fields_given(&asked);
            if dataset_given && current.role != Role::Source {
                return Err(usage(format!(
                    "the dataset flags belong to a source place; {} is {} place",
                    current.name,
                    nils_registry::a_or_an(current.role.name())
                )));
            }
            let mut found = Vec::new();
            let declared = if current.role == Role::Source && (dataset_given || path.is_some()) {
                let folder = path.clone().unwrap_or_else(|| PathBuf::from(&current.path));
                let (d, under) = dataset::shape_place(
                    registry.store(),
                    &current.name,
                    &folder,
                    &asked,
                    Some(&current),
                    &current.guarantees,
                    dataset::Asks::Person,
                )
                .map_err(|r| refused(r, json))?;
                found = under;
                Some(d)
            } else {
                None
            };
            let probed = match &declared {
                Some(d) => Some(d.probed.clone()),
                None => path.as_deref().map(places::probe),
            };
            let mut p = place::set(
                registry.store(),
                id,
                path.as_deref().map(|p| p.display().to_string()).as_deref(),
                next.as_ref(),
                probed.as_ref(),
            )
            .map_err(|e| fail(e.to_string()))?;
            if let Some(d) = &declared {
                p = place::set_dataset(registry.store(), id, &d.dataset)
                    .map_err(|e| fail(e.to_string()))?;
            }
            audit(
                &mut registry,
                nils_registry::audit::Action::PlaceSet,
                serde_json::json!({"place": id, "name": p.name}),
                declared.as_ref().map(|d| {
                    serde_json::json!({"dataset": {
                        "before": current.as_json()["dataset"],
                        "after": d.dataset,
                        "layout": dataset::entries_for_audit(&d.layout),
                    }})
                }),
            )?;
            let layout = declared
                .map(|d| d.layout)
                .unwrap_or(serde_json::Value::Null);
            if json {
                let mut doc = p.as_json();
                doc["layout"] = layout;
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else {
                println!(
                    "place {}: {} ({}) at {}",
                    p.id,
                    p.name,
                    p.role.name(),
                    p.path
                );
                if let Some(line) = trees_line(&p) {
                    println!("  {line}");
                }
                show_layout(&p, &layout);
                show_found(&found);
            }
            Ok(())
        }
        PlaceCommand::Originals {
            name,
            vault,
            purge,
            into,
            why,
            json,
        } => {
            use crate::originals::Act;
            let name = name.trim_start_matches('@').to_string();
            let dataset =
                match place::by_name(registry.store(), &name).map_err(|e| fail(e.to_string()))? {
                    Some(p) if p.role == Role::Source && p.retired_at.is_none() => p,
                    _ => {
                        return Err(usage(format!(
                            "{name} is not a dataset; nils place list shows the source places"
                        )));
                    }
                };
            // what the door answers, worked out before anything is acted on
            let surveyed =
                originals::survey(&mut registry, &dataset).map_err(|e| fail(e.to_string()))?;
            let asked = match (vault, purge) {
                (true, _) => Some(Act::Vault),
                (_, true) => Some(Act::Purge),
                _ => None,
            };
            let Some(act) = asked else {
                if json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&surveyed.as_json()).unwrap_or_default()
                    );
                } else {
                    print!("{}", originals::as_text(&dataset, &surveyed));
                }
                return Ok(());
            };
            if !json {
                print!("{}", originals::as_text(&dataset, &surveyed));
            }
            let cancel = stop_on_signal(Stopping::Batch)?;
            let done = originals::run(
                &mut registry,
                &dataset,
                act,
                into.as_deref(),
                why.as_deref().unwrap_or_default(),
                &actor(),
                &cancel,
            )
            .map_err(|r| Exit {
                code: if r.status == 400 { USAGE } else { FAILED },
                message: r.message,
            })?;
            if json {
                let doc = serde_json::json!({"survey": surveyed.as_json(), "done": done.as_json()});
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else {
                print!("{}", originals::done_text(&dataset, &done));
            }
            if done.cancelled {
                return Err(Exit {
                    code: STOPPED,
                    message: "stopped: what was done stays done; run it again to go on".into(),
                });
            }
            Ok(())
        }
        PlaceCommand::Layout { place: asked, json } => {
            let found = match asked.parse::<i64>() {
                Ok(id) => place::show(registry.store(), id),
                Err(_) => place::by_name(registry.store(), &asked),
            }
            .map_err(|e| fail(e.to_string()))?;
            let (folder, p) = match found {
                Some(p) => (PathBuf::from(&p.path), Some(p)),
                None => {
                    let dir = fs::canonicalize(&asked).unwrap_or_else(|_| PathBuf::from(&asked));
                    if !dir.is_dir() {
                        return Err(usage(format!("{asked} is neither a place nor a directory")));
                    }
                    (dir, None)
                }
            };
            // Wave 7a: a root lists each folder under it and what its
            // structure says; a dataset, its own layout. Nothing is written
            let shape = dataset::shape_of(&folder);
            let mut under = Vec::new();
            if shape == dataset::Shape::Root {
                let mut subs: Vec<PathBuf> = fs::read_dir(&folder)
                    .map_err(|e| fail(format!("{}: {e}", folder.display())))?
                    .flatten()
                    .filter(|e| {
                        !e.file_name().to_string_lossy().starts_with('.')
                            && e.file_type().is_ok_and(|t| t.is_dir())
                    })
                    .map(|e| e.path())
                    .collect();
                subs.sort();
                for sub in subs {
                    let layout = dataset::layout_doc(&sub, &dataset::detect(&sub));
                    under.push(serde_json::json!({
                        "folder": sub.file_name().map(|n| n.to_string_lossy().into_owned()),
                        "path": sub.display().to_string(),
                        "layout": layout,
                    }));
                }
            }
            let layout = match shape {
                dataset::Shape::Root => serde_json::json!({"root": true, "datasets": under.len()}),
                dataset::Shape::Legacy => {
                    serde_json::json!({"legacy": true, "state": "anonymised", "reads": ".", "question": false})
                }
                dataset::Shape::Dataset => dataset::layout_doc(&folder, &dataset::detect(&folder)),
            };
            if json {
                let doc = serde_json::json!({
                    "path": folder.display().to_string(),
                    "place": p.as_ref().map(|p| p.name.clone()),
                    "shape": match shape {
                        dataset::Shape::Root => "root",
                        dataset::Shape::Legacy => "legacy",
                        dataset::Shape::Dataset => "dataset",
                    },
                    "layout": layout,
                    "datasets": under,
                });
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
                return Ok(());
            }
            println!("{}", folder.display());
            let lines_of = |layout: &serde_json::Value| {
                let derived = serde_json::json!({
                    "arrives": match layout["state"].as_str() {
                        Some("identified" | "both") => "identified",
                        Some("anonymised") => "deidentified",
                        _ => "undeclared",
                    },
                    "state": layout["state"],
                    "trees": {"originals": null, "anon": "derivatives/dcm-anon"},
                });
                dataset::layout_lines(p.as_ref().map_or(0, |p| p.id), &derived, layout)
            };
            match shape {
                dataset::Shape::Root => {
                    println!("  a root: each folder under it is a dataset");
                    for d in &under {
                        println!("  {}", d["folder"].as_str().unwrap_or(""));
                        for line in lines_of(&d["layout"]) {
                            println!("    {line}");
                        }
                    }
                }
                dataset::Shape::Legacy => {
                    println!(
                        "  legacy: names a pseudonymised tree itself, read as an anonymised dataset"
                    );
                }
                dataset::Shape::Dataset => {
                    for line in lines_of(&layout) {
                        println!("  {line}");
                    }
                }
            }
            Ok(())
        }
        PlaceCommand::Export { out } => {
            let doc = place_transfer::export(&mut registry).map_err(fail)?;
            let text = serde_json::to_string_pretty(&doc).unwrap_or_default();
            match out {
                Some(path) => {
                    fs::write(&path, format!("{text}\n"))
                        .map_err(|e| fail(format!("{}: {e}", path.display())))?;
                    eprintln!(
                        "{} places written to {}{}",
                        doc["places"].as_array().map_or(0, Vec::len),
                        path.display(),
                        match doc["retired_left_out"].as_u64() {
                            Some(n) if n > 0 => format!(" ({n} retired left out)"),
                            _ => String::new(),
                        }
                    );
                }
                None => println!("{text}"),
            }
            Ok(())
        }
        PlaceCommand::Import {
            file,
            skip,
            print,
            json,
        } => {
            let text =
                fs::read_to_string(&file).map_err(|e| usage(format!("{}: {e}", file.display())))?;
            let doc: serde_json::Value = serde_json::from_str(&text)
                .map_err(|e| usage(format!("{}: {e}", file.display())))?;
            let done = place_transfer::import(&mut registry, &doc, &skip, print).map_err(fail)?;
            if json {
                let doc: Vec<_> = done.iter().map(place_transfer::Planned::as_json).collect();
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else {
                for p in &done {
                    let id = p.id.map(|i| format!("place {i}: ")).unwrap_or_default();
                    let what = match (&p.outcome, print) {
                        (place_transfer::Outcome::Added, true) => "would be added",
                        (place_transfer::Outcome::Added, false) => "added",
                        (place_transfer::Outcome::Kept, _) => "already here, kept as it is",
                        (place_transfer::Outcome::Skipped, _) => "skipped",
                    };
                    println!("  {id}{} ({}) at {}: {what}", p.name, p.role, p.path);
                }
                if print {
                    println!("nothing was declared");
                } else {
                    println!("measure them with nils place list --probe");
                }
            }
            Ok(())
        }
        PlaceCommand::Retire { id } => {
            let p = place::retire(registry.store(), id).map_err(|e| fail(e.to_string()))?;
            audit(
                &mut registry,
                nils_registry::audit::Action::PlaceRetire,
                serde_json::json!({"place": id, "name": p.name}),
                None,
            )?;
            println!("place {}: {} retired", p.id, p.name);
            Ok(())
        }
        PlaceCommand::Bindings { json } => {
            // where @name points for each of the registry's own source
            // places: the pseudonymised tree, and the originals beside it
            let given = dataset::place_roots(registry.store());
            let roots: Vec<_> = dataset::roots(registry.store(), &given)
                .into_values()
                .map(|r| r.as_json())
                .collect();
            if json {
                let doc = serde_json::json!({"bindings": places::bindings_doc(), "roots": roots});
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else {
                for b in places::BINDINGS {
                    println!("{:<22} {}", b.verb, b.role.name());
                }
                for r in &roots {
                    println!(
                        "@{:<21} {}",
                        r["name"].as_str().unwrap_or(""),
                        r["path"].as_str().unwrap_or("")
                    );
                    if let Some(originals) = r["originals"].as_str() {
                        println!(
                            "@{:<21} {originals}",
                            format!("{}/originals", r["name"].as_str().unwrap_or(""))
                        );
                    }
                }
            }
            Ok(())
        }
    }
}

/// The rule of §10.2 at a command line verb that takes a path: refused
/// with the sentence naming the rule, before anything is written.
fn require_place(
    registry: &mut Registry,
    role: nils_registry::place::Role,
    path: &Path,
) -> Result<(), Exit> {
    places::require(registry.store(), role, path)
        .map(|_| ())
        .map_err(|r| fail(r.message))
}

fn overlay_command(home: &Home, command: OverlayCommand) -> Result<(), Exit> {
    let mut registry = open(home)?;
    match command {
        OverlayCommand::List { json } => {
            let rows =
                nils_registry::overlay::list(registry.store()).map_err(|e| fail(e.to_string()))?;
            if json {
                let doc: Vec<_> = rows.iter().map(|o| o.as_json(false)).collect();
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else if rows.is_empty() {
                println!("no overlays");
            } else {
                println!(
                    "{:>5}  {:<10} {:<24} {:<10} {:<8} scope",
                    "id", "status", "overlay", "pack", "author"
                );
                for o in &rows {
                    println!(
                        "{:>5}  {:<10} {:<24} {:<10} {:<8} {}",
                        o.id,
                        o.status,
                        format!("{}@{}", o.name, o.version),
                        o.pack,
                        o.author_kind,
                        o.scope["over"].as_str().unwrap_or("")
                    );
                }
            }
            Ok(())
        }
        OverlayCommand::Show { id, json } => {
            let o = nils_registry::overlay::show(registry.store(), id)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| fail(format!("no overlay {id}")))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&o.as_json(true)).unwrap_or_default()
                );
            } else {
                println!(
                    "overlay {}: {}@{} for {} ({})",
                    o.id, o.name, o.version, o.pack, o.status
                );
                println!(
                    "  proposed by {} ({}) at {}",
                    o.author, o.author_kind, o.created_at
                );
                if let Some(by) = &o.decided_by {
                    println!(
                        "  {} by {} at {}",
                        o.status,
                        by,
                        o.decided_at.as_deref().unwrap_or("")
                    );
                }
                println!("  scope {}", o.scope);
                // What it amends: each bucket and each list (pack contract
                // 5), the words added with a plus and the removed with a
                // minus, as the document holds them.
                for (what, edits) in [
                    ("bucket", &o.document["buckets"]),
                    ("list", &o.document["lists"]),
                ] {
                    let Some(m) = edits.as_object() else {
                        continue;
                    };
                    for (name, e) in m {
                        let signed = |key: &str, sign: char| -> Vec<String> {
                            e[key]
                                .as_array()
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|w| w.as_str())
                                        .map(|w| format!("{sign}{w}"))
                                        .collect()
                                })
                                .unwrap_or_default()
                        };
                        let mut words = signed("add", '+');
                        words.extend(signed("remove", '-'));
                        println!("  {what} {name}: {}", words.join(" "));
                    }
                }
                let moves = o.tried["moves"].as_array().map(|m| m.len()).unwrap_or(0);
                println!(
                    "  rehearsal: {moves} move(s), review items close {} open {}, cases passed {} failed {}",
                    o.tried["review_items"]["close"],
                    o.tried["review_items"]["open"],
                    o.tried["cases"]["passed"],
                    o.tried["cases"]["failed"]
                );
                if let Some(w) = &o.why {
                    println!("  why: {w}");
                }
            }
            Ok(())
        }
        OverlayCommand::Export { id, to } => {
            let o = nils_registry::overlay::show(registry.store(), id)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| fail(format!("no overlay {id}")))?;
            std::fs::create_dir_all(&to).map_err(|e| fail(format!("{}: {e}", to.display())))?;
            // JSON is YAML, and it is the document as the registry holds it.
            let own = o.document["overlay"].as_str().unwrap_or(&o.name);
            let path = to.join(format!("{own}-{}.overlay.json", o.version));
            std::fs::write(
                &path,
                serde_json::to_string_pretty(&o.document).unwrap_or_default() + "\n",
            )
            .map_err(|e| fail(format!("{}: {e}", path.display())))?;
            println!("wrote {}", path.display());
            Ok(())
        }
        OverlayCommand::Refuse { id, why, pack_dir } => {
            // under the lock the doors adopt with, and in one transaction:
            // the decision, the scoped change's retirement and, for an
            // adopted overlay withdrawn, the re-sort of its scope
            let _one = rule_changes::adopting();
            let o = nils_registry::overlay::show(registry.store(), id)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| fail(format!("no overlay {id}")))?;
            let adopted = o.status == nils_registry::overlay::ADOPTED;
            if !adopted && o.status != nils_registry::overlay::PROPOSED {
                return Err(fail(format!(
                    "overlay {id} is {}, and only a proposed or an adopted one is refused",
                    o.status
                )));
            }
            let by = actor();
            let reason = format!("overlay {id} withdrawn");
            // an adopted overlay: what its scope holds, and what reads it
            let withdrawn = if adopted {
                let change = nils_registry::rule_proposal::of_overlay(registry.store(), &o)
                    .map_err(|e| fail(e.to_string()))?
                    .filter(|p| p.status == nils_registry::rule_proposal::ADOPTED);
                match change {
                    Some(p) => {
                        let dir = self::pack_dir(home, pack_dir.clone())?;
                        let modality = nils_pack::load(&dir.join(&o.pack), None)
                            .map_or_else(|_| "MR".to_string(), |p| p.modality);
                        let stacks =
                            rule_changes::scoped_stacks(registry.store(), &modality, &p.scopes)
                                .map_err(|r| {
                                    fail(r.body["error"].as_str().unwrap_or("scope").to_string())
                                })?;
                        let closure =
                            depends::of_stacks(&mut registry, "overlay", &id.to_string(), stacks)
                                .map_err(|r| {
                                fail(r.body["error"].as_str().unwrap_or("closure").to_string())
                            })?;
                        Some((p, dir, closure))
                    }
                    None => None,
                }
            } else {
                None
            };
            let retired = rule_changes::in_one(&mut registry, |registry| {
                let failed =
                    |e: nils_registry::store::Error| serve::Reply::error(500, e.to_string());
                // another process (the server) may have decided it since it
                // was read: what was planned holds only if the overlay is
                // still as it was, else nothing is written
                let now = nils_registry::overlay::show(registry.store(), id).map_err(failed)?;
                if now.as_ref().map(|n| n.status.as_str()) != Some(o.status.as_str()) {
                    return Err(serve::Reply::error(
                        409,
                        format!("overlay {id} was decided meanwhile; look at it and refuse again"),
                    ));
                }
                nils_registry::overlay::decide(
                    registry.store(),
                    id,
                    nils_registry::overlay::REFUSED,
                    &by,
                    None,
                    why.as_deref(),
                )
                .map_err(failed)?;
                // record 56 section 5.6: a refused overlay is applied by no
                // sort, so a scoped change made of it retires with it
                let kept = nils_registry::rule_proposal::retire_overlay(registry.store(), &o, &by)
                    .map_err(failed)?;
                if let Some((p, dir, closure)) = &withdrawn {
                    let mut command = vec!["classify".to_string(), "--pack".into(), o.pack.clone()];
                    for s in &p.scopes {
                        command.push("--scope".into());
                        command.push(s.clone());
                    }
                    command.push("--pack-dir".into());
                    command.push(dir.display().to_string());
                    let job = nils_registry::job::enqueue_with(
                        registry.store(),
                        &command,
                        Some(&format!("withdraw overlay {id}")),
                        Some(&by),
                        serde_json::json!({"overlay": id, "proposal": p.id}),
                    )
                    .map_err(|e| {
                        serve::Reply::error(
                            500,
                            format!("the re-sort could not be queued, so it is not withdrawn: {e}"),
                        )
                    })?;
                    let handles = depends::invalidate(registry, closure, &reason, &by)?;
                    nils_registry::audit::record(
                        registry,
                        &nils_registry::audit::Entry {
                            principal: &by,
                            action: nils_registry::audit::Action::OverlayWithdraw,
                            scope: serde_json::json!({"overlay": id, "scope": o.scope}),
                            policy: None,
                            job_id: Some(job),
                            details: Some(serde_json::json!({
                                "name": o.name, "version": o.version, "pack": o.pack,
                                "closure": closure.counts(),
                                "proposal": p.id,
                                "why": why,
                            })),
                        },
                    )
                    .map_err(failed)?;
                    if !handles.is_empty() {
                        nils_registry::audit::record(
                            registry,
                            &nils_registry::audit::Entry {
                                principal: &by,
                                action: nils_registry::audit::Action::HandleInvalidate,
                                scope: serde_json::json!({"overlay": id, "handles": handles.len()}),
                                policy: None,
                                job_id: Some(job),
                                details: Some(serde_json::json!({"handles": handles})),
                            },
                        )
                        .map_err(failed)?;
                    }
                    return Ok((kept, Some(job)));
                }
                Ok((kept, None))
            })
            .map_err(|r| fail(r.body["error"].as_str().unwrap_or("refused").to_string()))?;
            match retired {
                (Some((kept, true)), job) => {
                    println!("its scoped change, proposal {kept}, retired");
                    if let Some(job) = job {
                        println!("queued job {job}: its scope is sorted again");
                    }
                }
                (Some((kept, false)), _) => println!("its proposal {kept} rejected"),
                _ => {}
            }
            println!("overlay {id} refused");
            Ok(())
        }
    }
}

/// The registered locations a probe may name: the flags, then the env the
/// worker sets (Wave 4c §6.6).
fn ingest_roots(flags: &[String]) -> Result<std::collections::BTreeMap<String, PathBuf>, Exit> {
    let mut out = std::collections::BTreeMap::new();
    let env = std::env::var("NILS_INGEST_ROOTS").unwrap_or_default();
    for entry in env.split(';').chain(flags.iter().map(String::as_str)) {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let (name, path) = entry
            .split_once('=')
            .ok_or_else(|| fail(format!("--ingest-root {entry}: NAME=PATH")))?;
        out.insert(name.to_string(), PathBuf::from(path));
    }
    Ok(out)
}

/// Wave 4c §6.6: `nils ingest probe`.
fn ingest_command(home: &Home, command: IngestCommand) -> Result<(), Exit> {
    let IngestCommand::Probe(args) = command;
    use nils_registry::job::{self, Claim, State};
    let mut registry = open(home)?;
    // Where to read: a dataset's originals by the dataset's name (Wave 7a),
    // a registered name, or a directory from the keyboard. Record 26:
    // `@name` is the dataset's pseudonymised tree and `@name/originals` its
    // originals, which a probe may read, shapes only.
    let dataset = match &args.dataset {
        Some(name) => Some(dataset_named(
            &mut registry,
            &format!("@{}", name.trim().trim_start_matches('@')),
        )?),
        None => None,
    };
    let location = args.location.clone().unwrap_or_default();
    let root = if let Some(d) = &dataset {
        // what the dataset's structure says it holds: identified, or both,
        // has originals to read
        dataset::originals_to_probe(d).map_err(|r| fail(r.message))?
    } else if let Some(rest) = location.strip_prefix('@') {
        // the worker's locations, then every source place by its own name,
        // so a dataset added since the engine started is probed by its name
        let mut given = ingest_roots(&args.ingest_root)?;
        for (n, p) in dataset::place_roots(registry.store()) {
            given.entry(n).or_insert(p);
        }
        let roots = dataset::roots(registry.store(), &given);
        let (name, rel) = rest.split_once('/').unwrap_or((rest, ""));
        if rel.split('/').any(|s| s == "..") {
            return Err(fail("a location's relative part stays inside it"));
        }
        roots
            .get(name)
            .ok_or_else(|| fail(format!("no registered location named {name}")))?
            .resolve(rel)
    } else {
        PathBuf::from(&location)
    };
    let mut candidates: Vec<(String, nils_digest::Rule)> = Vec::new();
    for p in &args.rule {
        let text = std::fs::read_to_string(p).map_err(|e| fail(format!("{}: {e}", p.display())))?;
        let rule =
            nils_digest::Rule::parse(&text).map_err(|e| fail(format!("{}: {e}", p.display())))?;
        candidates.push((
            p.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
            rule,
        ));
    }
    for (i, text) in args.rule_json.iter().enumerate() {
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|e| fail(format!("--rule-json {}: {e}", i + 1)))?;
        let rule = nils_digest::Rule::parse(&serde_json::json!({"identity": value}).to_string())
            .map_err(|e| fail(format!("--rule-json {}: {e}", i + 1)))?;
        candidates.push((format!("rule {}", candidates.len() + 1), rule));
    }
    if candidates.is_empty() {
        candidates.push(("default".into(), nils_digest::Rule::default()));
    }
    let job = job::claim(
        registry.store(),
        &Claim {
            kind: "ingest",
            name: "probe",
            args: match &dataset {
                Some(d) => serde_json::json!({"dataset": d.name, "sample": args.sample, "rules": candidates.len()}),
                None => serde_json::json!({"location": location, "sample": args.sample, "rules": candidates.len()}),
            },
        },
    )
    .map_err(|e| fail(e.to_string()))?;
    let probed = nils_digest::probe::probe_with(
        &root,
        args.sample,
        &candidates,
        args.workers,
        dataset.is_some(),
    )
    .and_then(|(mut doc, pairs)| {
        if let Some(d) = &dataset {
            doc["dataset"] = serde_json::json!(d.name);
            doc["location"] = serde_json::Value::Null;
            let named = alike_named(&registry, pairs).map_err(|e| e.to_string())?;
            for (c, alike) in doc["candidates"]
                .as_array_mut()
                .into_iter()
                .flatten()
                .zip(named)
            {
                c["alike"] = alike;
            }
        } else {
            doc["location"] = serde_json::json!(location.split('/').next().unwrap_or(""));
        }
        Ok(doc)
    });
    match probed {
        Ok(mut doc) => {
            doc["job"] = serde_json::json!(job);
            job::finish(registry.store(), job, State::Done, None)
                .map_err(|e| fail(e.to_string()))?;
            job::set_result(registry.store(), job, &doc).map_err(|e| fail(e.to_string()))?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
            } else {
                println!(
                    "probed {} file(s), {} parsed",
                    doc["sample"]["files"], doc["sample"]["parsed"]
                );
                for c in doc["candidates"].as_array().into_iter().flatten() {
                    println!(
                        "  {}: {} subject(s), {} stud(ies), {} fell back, first field constant: {}",
                        c["label"].as_str().unwrap_or(""),
                        c["subjects"],
                        c["studies"],
                        c["fell_back"],
                        c["identity_constant"]["constant"]
                    );
                    for s in c["sources"].as_array().into_iter().flatten() {
                        println!(
                            "    {:<24} answered {:>6}  empty {:>6}  unparsed {:>6}",
                            s["source"].as_str().unwrap_or(""),
                            s["answered"],
                            s["empty"],
                            s["unparsed"]
                        );
                    }
                }
            }
            Ok(())
        }
        Err(e) => {
            job::finish(registry.store(), job, State::Failed, Some(&e))
                .map_err(|e| fail(e.to_string()))?;
            Err(fail(e))
        }
    }
}

/// Record 55 K9: the pairs a dataset's probe found alike, named as the
/// subjects the linkage store files them under. A pair whose two
/// identities are one subject already is counted as linked; one with an
/// identity the store does not know is counted as unmapped, since a map
/// names it and a merge cannot; the rest are proposed as `pairs`, by the
/// two subjects' codes and how many visits they share, never a value.
fn alike_named(
    registry: &Registry,
    pairs: Vec<Vec<nils_digest::probe::AlikePair>>,
) -> Result<Vec<serde_json::Value>, nils_registry::HomeError> {
    use nils_registry::linkage;
    let key = registry.pseudonym_key()?;
    let keys = linkage::Subkeys::derive(&key);
    let mut store = registry.open_linkage()?;
    let mut reg = registry.open_reader()?;
    let mut subject_of = |who: &nils_digest::probe::Who| -> Result<Option<linkage::Subject>, nils_registry::HomeError> {
        let found = linkage::identities_by_lookup(&mut store, &[keys.lookup(&who.0, &who.1)])
            .map_err(|e| nils_registry::HomeError::Message(e.to_string()))?;
        let Some(id) = found.first().map(|i| i.subject_id) else {
            return Ok(None);
        };
        let mut subject = linkage::subjects_by_id(&mut reg, &[id])
            .map_err(|e| nils_registry::HomeError::Message(e.to_string()))?
            .into_iter()
            .next();
        // a merged subject stands for the one it was merged into
        while let Some(into) = subject.as_ref().and_then(|s| s.merged_into) {
            subject = linkage::subjects_by_id(&mut reg, &[into])
                .map_err(|e| nils_registry::HomeError::Message(e.to_string()))?
                .into_iter()
                .next();
        }
        Ok(subject)
    };
    let mut out = Vec::with_capacity(pairs.len());
    for list in pairs {
        let (mut named, mut linked, mut unmapped) = (Vec::new(), 0u64, 0u64);
        for p in list {
            match (subject_of(&p.a)?, subject_of(&p.b)?) {
                (Some(a), Some(b)) if a.id == b.id => linked += 1,
                (Some(a), Some(b)) => named.push(serde_json::json!({
                    "subjects": [a.code, b.code],
                    "agree": ["birth_date", "sex"],
                    "visits": {"shared": p.shared, "of": [p.days.0, p.days.1]},
                })),
                _ => unmapped += 1,
            }
        }
        out.push(serde_json::json!({"pairs": named, "linked": linked, "unmapped": unmapped}));
    }
    key_zeroed(key);
    Ok(out)
}

fn key_zeroed(mut key: Vec<u8>) {
    key.fill(0);
}

/// `nils login` (Wave 4c §5.8).
#[derive(Debug, Parser)]
struct LoginArgs {
    /// The desk, in local mode: username and password for a token of one day
    #[arg(long, value_name = "URL", conflicts_with = "issuer")]
    desk: Option<String>,
    /// A provider: the app password over the client credentials grant
    #[arg(long, value_name = "URL", requires = "client")]
    issuer: Option<String>,
    /// The provider's client id for the command line
    #[arg(long, value_name = "ID")]
    client: Option<String>,
    #[arg(long)]
    username: String,
    /// The password (or app password) on stdin, one line; never a flag
    #[arg(long)]
    password_stdin: bool,
}

fn login_command(args: LoginArgs) -> Result<(), Exit> {
    if !args.password_stdin {
        return Err(usage(
            "the password is read from stdin: pass --password-stdin and pipe it in",
        ));
    }
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| fail(e.to_string()))?;
    let password = line.trim_end_matches(['\n', '\r']);
    if password.is_empty() {
        return Err(usage("an empty password"));
    }
    let doc = match (&args.desk, &args.issuer, &args.client) {
        (Some(d), _, _) => login::desk(d, &args.username, password),
        (None, Some(i), Some(c)) => login::exchange(i, c, &args.username, password),
        _ => return Err(usage("--desk URL, or --issuer URL --client ID")),
    }
    .map_err(fail)?;
    let path = login::login(&doc).map_err(fail)?;
    println!(
        "logged in as {}; the token is kept at {} until {}",
        args.username,
        path.display(),
        doc["expires_at"]
    );
    Ok(())
}

fn load_overlay(path: Option<&PathBuf>) -> Result<Option<nils_pack::Overlay>, Exit> {
    match path {
        None => Ok(None),
        Some(p) => nils_pack::Overlay::load(p)
            .map(Some)
            .map_err(|e| fail(e.to_string())),
    }
}

fn pack_command(home: &Home, command: PackCommand) -> Result<(), Exit> {
    match command {
        PackCommand::List { pack_dir: d, json } => {
            let dir = pack_dir(home, d)?;
            let mut rows = Vec::new();
            for p in packs_in(&dir)? {
                // A pack that will not load is listed with why, not hidden:
                // the one you need to fix is the one you cannot see.
                let (id, modality, state) = match nils_pack::load(&p, None) {
                    Ok(pack) => (
                        pack.id(),
                        pack.modality.clone(),
                        format!("{} cases", pack.cases),
                    ),
                    Err(e) => (
                        p.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned(),
                        String::new(),
                        format!("will not load: {e}"),
                    ),
                };
                rows.push((id, modality, state, p));
            }
            if json {
                let v: Vec<serde_json::Value> = rows
                    .iter()
                    .map(|(id, m, s, p)| {
                        serde_json::json!({"pack": id, "modality": m, "state": s, "dir": p})
                    })
                    .collect();
                println!(
                    "{}",
                    serde_json::to_string_pretty(&v)
                        .map_err(|e| fail(format!("the list will not serialize: {e}")))?
                );
            } else if rows.is_empty() {
                println!("no packs in {}", dir.display());
            } else {
                println!("packs in {}", dir.display());
                for (id, m, s, _) in &rows {
                    println!("  {id:24} {m:4} {s}");
                }
            }
            Ok(())
        }

        PackCommand::Show {
            name,
            pack_dir: d,
            overlay,
            json,
        } => {
            let dir = pack_dir(home, d)?;
            let found = packs_in(&dir)?
                .into_iter()
                .find(|p| p.file_name().is_some_and(|f| f == name.as_str()))
                .ok_or_else(|| fail(format!("no pack named {name} in {}", dir.display())))?;
            let ov = load_overlay(overlay.as_ref())?;
            let pack = nils_pack::load(&found, ov.as_ref()).map_err(|e| fail(e.to_string()))?;
            if json {
                // The site's adopted overlays, when this home holds a
                // registry; a pack author's directory need not.
                let adopted = open(home)
                    .ok()
                    .and_then(|mut r| nils_registry::overlay::list(r.store()).ok())
                    .unwrap_or_default();
                let v = pack_document(&pack, &adopted);
                println!(
                    "{}",
                    serde_json::to_string_pretty(&v)
                        .map_err(|e| fail(format!("the pack will not serialize: {e}")))?
                );
            } else {
                println!(
                    "{} for {}, contract {}",
                    pack.id(),
                    pack.modality,
                    pack.contract
                );
                for p in &pack.parsers {
                    println!("  parser {:20} {:3} predicates", p.name, p.preds.len());
                }
                println!("  flags   {:20} {:3}", "", pack.flags.len());
                println!("  cases   {:20} {:3}", "", pack.cases);
                println!(
                    "  private {:20} {:3} ingested, {} kept on release, dictionary of {} elements from {} creators",
                    "",
                    pack.ingest.len(),
                    pack.release.len(),
                    pack.dictionary.len(),
                    pack.dictionary.creators()
                );
                for c in &pack.private_coverage {
                    println!("          {:20} covers {c}", "");
                }
                if !pack.fields.is_empty() {
                    // Wave 4a §11.2 (C27): read by nothing yet, said here so
                    // a pack author sees what the pack declares.
                    let mut by: std::collections::BTreeMap<&str, Vec<&str>> =
                        std::collections::BTreeMap::new();
                    for (field, v) in &pack.fields {
                        by.entry(v.name()).or_default().push(field.as_str());
                    }
                    for (visibility, fields) in by {
                        println!(
                            "  fields  {:20} {:3} {visibility}: {}",
                            "",
                            fields.len(),
                            fields.join(", ")
                        );
                    }
                }
                // record 55 H3: a weak answer is noted below its threshold and
                // never asked; a missing one is asked where the axis matters
                let asks_missing = nils_pack::matters::missing_asked(&pack);
                let matters = nils_pack::matters::of(&pack);
                for a in &pack.axes {
                    let asked = if asks_missing.contains(&a.name) {
                        ", asked when missing"
                    } else if pack.review.by_model.contains(&a.name) {
                        ", left to its image model"
                    } else {
                        ""
                    };
                    let matters = if matters.contains(&a.name) {
                        ", matters"
                    } else {
                        ""
                    };
                    println!(
                        "  axis    {:20} {:3} values, weak below {:.2}{matters}{asked}",
                        a.name,
                        a.values.len(),
                        pack.review.below(&a.name)
                    );
                }
                for p in &pack.passes {
                    println!(
                        "  pass    {:20} {} against {}",
                        p.name,
                        p.kind_name(),
                        p.reference.scope
                    );
                }
                for r in &pack.rule_sets {
                    println!(
                        "  rules   {:20} {:3} rules{}",
                        r.name,
                        r.rules.len(),
                        if r.enter_when.is_some() {
                            ", entered by a condition"
                        } else {
                            ""
                        }
                    );
                }
                if pack.buckets.is_empty() {
                    println!("  buckets {:20} none open for editing", "");
                } else {
                    for (name, values) in &pack.buckets {
                        println!("  bucket  {name:20} {:3} terms", values.len());
                    }
                }
                println!(
                    "  lists   {:20} {:3} word lists a site may amend by axis.value",
                    "",
                    pack.lists.len()
                );
                if let Some(o) = &pack.overlay {
                    println!("  under overlay {o}");
                }
            }
            Ok(())
        }

        PackCommand::Validate { dir, overlay } => {
            let ov = load_overlay(overlay.as_ref())?;
            match nils_pack::load(&dir, ov.as_ref()) {
                Ok(pack) => {
                    println!(
                        "{} loads: {} predicates, {} flags, {} cases{}",
                        pack.id(),
                        pack.parsers.iter().map(|p| p.preds.len()).sum::<usize>(),
                        pack.flags.len(),
                        pack.cases,
                        match &pack.overlay {
                            Some(o) => format!(", under overlay {o}"),
                            None => String::new(),
                        }
                    );
                    let shape = pack.shape();
                    let (values, reached) = shape.counts();
                    println!(
                        "{reached} of {values} values reached by a rule, {} unreachable, {} clauses restate another axis (nils pack shape)",
                        shape.unreachable(),
                        shape.implications.len()
                    );
                    // the families, held to what a question may write: the
                    // ask's language and the fields every catalog has
                    nils_catalog::families::held_alone(&pack).map_err(|e| fail(e.to_string()))?;
                    if !pack.families.is_empty() {
                        println!(
                            "{} families: {}",
                            pack.families.len(),
                            pack.families
                                .iter()
                                .map(|f| f.family.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                    }
                    // one word for a value, in the registry and in a file's
                    // name: a name token that is not the stored word, in a
                    // group that does not say its tokens are its own
                    let drift = pack.token_drift();
                    if !drift.is_empty() {
                        let lines: Vec<String> = drift
                            .iter()
                            .map(|(axis, value, token, stored)| {
                                format!(
                                    "  {axis} {value}: the name token is {token}, a row stores {stored}"
                                )
                            })
                            .collect();
                        return Err(fail(format!(
                            "{} name token(s) of the BIDS mapping are not the word a row stores (bids.yml, acq). Spell each as the stored word, or give the group own_words with the reason its tokens are words of their own:\n{}",
                            drift.len(),
                            lines.join("\n")
                        )));
                    }
                    Ok(())
                }
                Err(e) => Err(fail(e.to_string())),
            }
        }
        PackCommand::Derive {
            dir,
            asked,
            derive,
            input,
            overlay,
        } => {
            let ov = load_overlay(overlay.as_ref())?;
            let pack = nils_pack::load(&dir, ov.as_ref()).map_err(|e| fail(e.to_string()))?;
            let text = match &input {
                Some(p) => {
                    fs::read_to_string(p).map_err(|e| fail(format!("{}: {e}", p.display())))?
                }
                None => {
                    let mut t = String::new();
                    io::stdin()
                        .read_to_string(&mut t)
                        .map_err(|e| fail(format!("stdin: {e}")))?;
                    t
                }
            };
            let (derive, lines) = pack_derive(&pack, &asked, &derive, &text).map_err(usage)?;
            for l in &lines {
                println!("{l}");
            }
            eprintln!(
                "{} stacks through {}: {} derived from {}",
                lines.len(),
                pack.id(),
                derive.join(", "),
                asked.join(", ")
            );
            Ok(())
        }
        PackCommand::Replay {
            dir,
            input,
            overlay,
        } => {
            let ov = load_overlay(overlay.as_ref())?;
            let pack = nils_pack::load(&dir, ov.as_ref()).map_err(|e| fail(e.to_string()))?;
            let packets = read_packets(input.as_deref()).map_err(fail)?;
            // The constraints once for the run, not once a packet.
            let constraints = nils_pack::legal::class_constraints(&pack);
            let mut n = 0usize;
            for (at, p) in &packets {
                let out = nils_pack::replay::replay_with(&pack, p, &constraints)
                    .map_err(|e| fail(format!("{at}: {e}")))?;
                println!("{out}");
                n += 1;
            }
            eprintln!("{n} packets replayed through {}", pack.id());
            Ok(())
        }
        PackCommand::Rehearse {
            ops,
            patch_json,
            cap,
            scope,
            pack_dir: d,
            examples,
            workers,
            json,
        } => {
            let patch = match (&ops, &patch_json) {
                (Some(ops), _) => rehearse::patch_file(ops).map_err(usage)?,
                (None, Some(text)) => {
                    let doc: serde_json::Value = serde_json::from_str(text)
                        .map_err(|e| usage(format!("--patch-json is not JSON: {e}")))?;
                    rehearse::patch_of("--patch-json", None, &doc).map_err(usage)?
                }
                (None, None) => return Err(usage("rehearse takes --ops FILE or --patch-json")),
            };
            let root = pack_dir(home, d)?;
            let dir = packs_in(&root)?
                .into_iter()
                .find(|p| p.file_name().is_some_and(|f| *f == *patch.pack))
                .ok_or_else(|| {
                    fail(format!(
                        "the patch amends {}, and {} holds no pack of that name",
                        patch.pack,
                        root.display()
                    ))
                })?;
            let scope = scope
                .as_deref()
                .map(nils_pack::patch::Scope::parse)
                .transpose()
                .map_err(usage)?;
            let mut registry = open(home)?;
            // #451: queued by the rehearse door, it runs as a job that beats
            // between its chunks, can be cancelled there, and keeps its
            // report as the job's result, shaped for the detail it was
            // queued under
            let queued = std::env::var_os(nils_registry::job::ADOPT_VAR).is_some();
            let job = if queued {
                Some(
                    nils_registry::job::claim(
                        registry.store(),
                        &nils_registry::job::Claim {
                            kind: "pack",
                            name: &format!("rehearse {}", patch.pack),
                            args: serde_json::json!({
                                "pack": patch.pack, "scope": scope.as_ref().map(|s| s.text()),
                                "cap": cap, "examples": examples,
                            }),
                        },
                    )
                    .map_err(|e| fail(e.to_string()))?,
                )
            } else {
                None
            };
            let progress: Option<nils_classify::effect::Progress> = job.map(|id| {
                let home = home.clone();
                let beat = move |done: usize, total: usize| -> bool {
                    let Ok(mut r) = home.open() else {
                        return true;
                    };
                    !matches!(
                        nils_registry::job::beat(
                            r.store(),
                            id,
                            Some(&serde_json::json!({"done": done, "total": total})),
                        ),
                        Ok(nils_registry::job::Asked::Cancel)
                    )
                };
                std::sync::Arc::new(beat) as nils_classify::effect::Progress
            });
            let settings = nils_classify::effect::Settings {
                scope,
                examples,
                workers,
                cap,
                progress,
                all_breaks: false,
            };
            let made = rehearse::report(&mut registry, &dir, &patch, &settings);
            if let Some(id) = job {
                let store = registry.store();
                let (state, error) = match &made {
                    Ok(doc) => {
                        let mut doc = doc.clone();
                        let detail = std::env::var("NILS_JOB_DETAIL")
                            .ok()
                            .map(|d| crate::grants::Detail::parse(d.trim()).unwrap_or_default());
                        // record 55 K7: below detail quasi a scanner is its shape
                        if detail.is_some_and(|d| d < crate::grants::Detail::Quasi) {
                            rehearse::shape_scanners(&mut doc);
                        }
                        nils_registry::job::set_result(store, id, &doc)
                            .map_err(|e| fail(e.to_string()))?;
                        (nils_registry::job::State::Done, None)
                    }
                    Err(nils_classify::effect::Error::Stopped) => {
                        (nils_registry::job::State::Cancelled, None)
                    }
                    Err(e) => (nils_registry::job::State::Failed, Some(e.to_string())),
                };
                nils_registry::job::finish(store, id, state, error.as_deref())
                    .map_err(|e| fail(e.to_string()))?;
            }
            let doc = made.map_err(|e| match e {
                nils_classify::effect::Error::Refused(m) => usage(m),
                other => fail(other.to_string()),
            })?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&doc)
                        .map_err(|e| fail(format!("will not serialize: {e}")))?
                );
            } else {
                print!("{}", rehearse::text(&doc));
            }
            Ok(())
        }
        PackCommand::Apply {
            dir,
            ops,
            out,
            version,
            json,
        } => {
            let patch = rehearse::patch_file(&ops).map_err(usage)?;
            let patched = nils_pack::patch::apply(&dir, &patch, &|_| true)
                .map_err(|e| fail(e.to_string()))?;
            let mut doc = serde_json::json!({
                "pack": format!("{}@{}", patched.pack.name, patched.pack.version),
                "applied": patched.applied,
                "files": patched.docs.changed(),
                "cases": {
                    "held": patched.cases.is_none(),
                    "failures": patched.cases.as_ref().map(|e| e.to_string()),
                },
            });
            if let Some(out) = &out {
                if !patch.is_pack_edit() {
                    return Err(usage(
                        "a patch with a scoped operation is an overlay, not a pack edit: rehearse it, and adopt it as one",
                    ));
                }
                if let Some(e) = &patched.cases {
                    return Err(fail(format!(
                        "the patched pack's cases do not hold, so it would not load; mend the cases or the operations first:\n{e}"
                    )));
                }
                if out.exists() {
                    return Err(usage(format!(
                        "{} exists; a patched pack is written to a new directory",
                        out.display()
                    )));
                }
                let next = version.or_else(|| patch.ships.clone()).unwrap_or_else(|| {
                    let mut v = patched.pack.version;
                    v.patch += 1;
                    v.to_string()
                });
                nils_pack::Version::parse(&next, "version").map_err(|e| usage(e.to_string()))?;
                let written = patched
                    .docs
                    .write(out, Some(&next))
                    .map_err(|e| fail(e.to_string()))?;
                let loaded = nils_pack::load(out, None)
                    .map_err(|e| fail(format!("the written pack does not load: {e}")))?;
                doc["written"] = serde_json::json!({
                    "dir": out.display().to_string(),
                    "pack": loaded.id(),
                    "files": written.iter().map(|(f, whole)| serde_json::json!({"file": f, "whole": whole})).collect::<Vec<_>>(),
                });
            }
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&doc)
                        .map_err(|e| fail(format!("will not serialize: {e}")))?
                );
                return Ok(());
            }
            println!(
                "{} with {} operation(s):",
                doc["pack"].as_str().unwrap_or(""),
                patched.applied.len()
            );
            for a in &patched.applied {
                println!("  {} {} {}: {}", a.at, a.op, a.scope, a.changes.join("; "));
            }
            match &patched.cases {
                None => println!("  the pack's own cases and the patch's hold"),
                Some(e) => println!("  cases that no longer hold:\n{e}"),
            }
            if let Some(w) = doc.get("written") {
                println!(
                    "written to {} as {}",
                    w["dir"].as_str().unwrap_or(""),
                    w["pack"].as_str().unwrap_or("")
                );
                for f in w["files"].as_array().into_iter().flatten() {
                    println!(
                        "  {}{}",
                        f["file"].as_str().unwrap_or(""),
                        if f["whole"] == true {
                            " (written whole)"
                        } else {
                            ""
                        }
                    );
                }
            }
            Ok(())
        }
        PackCommand::Shape { dir, overlay, json } => {
            let ov = load_overlay(overlay.as_ref())?;
            let pack = nils_pack::load(&dir, ov.as_ref()).map_err(|e| fail(e.to_string()))?;
            let shape = pack.shape();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&shape)
                        .map_err(|e| fail(format!("will not serialize: {e}")))?
                );
            } else {
                print!("{shape}");
            }
            Ok(())
        }
    }
}

/// `nils pack replay`'s packets, each with where it came from: the lines of
/// a file, the `*.json` files of a directory in name order, or stdin.
fn read_packets(input: Option<&Path>) -> Result<Vec<(String, serde_json::Value)>, String> {
    let lines = |text: &str, from: &str| -> Result<Vec<(String, serde_json::Value)>, String> {
        let mut out = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let at = format!("{from} line {}", n + 1);
            let v = serde_json::from_str(line).map_err(|e| format!("{at}: not JSON ({e})"))?;
            out.push((at, v));
        }
        Ok(out)
    };
    match input {
        Some(p) if p.is_dir() => {
            let mut files: Vec<PathBuf> = fs::read_dir(p)
                .map_err(|e| format!("{}: {e}", p.display()))?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|f| f.extension().is_some_and(|x| x == "json"))
                .collect();
            files.sort();
            let mut out = Vec::new();
            for f in files {
                let text = fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
                let v = serde_json::from_str(&text)
                    .map_err(|e| format!("{}: not JSON ({e})", f.display()))?;
                out.push((f.display().to_string(), v));
            }
            Ok(out)
        }
        Some(p) => {
            let text = fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
            lines(&text, &p.display().to_string())
        }
        None => {
            let mut t = String::new();
            io::stdin()
                .read_to_string(&mut t)
                .map_err(|e| format!("stdin: {e}"))?;
            lines(&t, "stdin")
        }
    }
}

/// `nils pack derive`: the derived axes of every answer in `text` (JSON
/// lines), through the pack, as JSON lines; with the axes derived. The
/// derived axes are the ones named, else every axis the pack may derive
/// beside the asked ones, and none of them may be one the pack reads off
/// the file's own numbers or words ([`nils_pack::derive::check`]).
fn pack_derive(
    pack: &nils_pack::Pack,
    asked: &[String],
    derive: &[String],
    text: &str,
) -> Result<(Vec<String>, Vec<String>), String> {
    let derive = if derive.is_empty() {
        nils_pack::derive::infer(pack, asked)?
    } else {
        derive.to_vec()
    };
    if derive.is_empty() {
        return Err(format!(
            "the {} pack derives nothing beside {}: some axis it would need is read off the file, so name the axes with --derive to see why",
            pack.name,
            asked.join(", ")
        ));
    }
    nils_pack::derive::check(pack, asked, &derive)?;
    let mut out = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let at = n + 1;
        let rec: serde_json::Value =
            serde_json::from_str(line).map_err(|e| format!("line {at}: not JSON ({e})"))?;
        let answer = rec
            .get("answer")
            .filter(|a| a.is_object())
            .ok_or_else(|| format!("line {at}: no answer object"))?;
        let mut stack = nils_pack::Stack::new();
        // the pack's own modality, unless the line says otherwise
        stack.set(
            "modality",
            nils_pack::stack::Value::Text(Some(&pack.modality)),
        )?;
        if let Some(fields) = rec.get("fields") {
            let fields = fields
                .as_object()
                .ok_or_else(|| format!("line {at}: fields is not an object"))?;
            for (name, v) in fields {
                let value = match v {
                    serde_json::Value::Null => nils_pack::stack::Value::Text(None),
                    serde_json::Value::Number(x) => nils_pack::stack::Value::Num(x.as_f64()),
                    serde_json::Value::String(t) => nils_pack::stack::Value::Text(Some(t)),
                    _ => {
                        return Err(format!(
                            "line {at}: field {name} is neither text nor a number"
                        ));
                    }
                };
                stack
                    .set(name, value)
                    .map_err(|e| format!("line {at}: {e}"))?;
            }
        }
        let private: Vec<String> = rec
            .get("private")
            .and_then(|p| p.as_array())
            .map(|p| {
                p.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let values = campaigns::derive_answer(pack, &stack, private, asked, &derive, answer);
        let stack_id = rec.get("stack").cloned().unwrap_or(serde_json::Value::Null);
        out.push(serde_json::json!({"stack": stack_id, "values": values}).to_string());
    }
    Ok((derive, out))
}

/// `nils fingerprint` (Wave 2 §4.3).
#[derive(Debug, Parser)]
struct FingerprintArgs {
    /// The run's label, recorded on the job
    #[arg(long)]
    name: Option<String>,
    /// Derive again for stacks that already have a fingerprint
    #[arg(long)]
    force: bool,
    /// Only stacks of this modality
    #[arg(long, value_name = "MR|CT|PT|...")]
    modality: Option<String>,
    /// Stacks per window, one transaction each
    #[arg(long, value_name = "N")]
    window: Option<usize>,
    /// Machine-readable output
    #[arg(long)]
    json: bool,
}

fn fingerprint(home: &Home, args: FingerprintArgs) -> Result<(), Exit> {
    let mut settings = nils_classify::Settings {
        force: args.force,
        modality: args.modality,
        ..nils_classify::Settings::default()
    };
    if let Some(name) = args.name {
        settings.name = name;
    }
    if let Some(n) = args.window {
        if n == 0 {
            return Err(usage("--window must be at least 1"));
        }
        settings.window = n;
    }
    let cancel = stop_on_signal(Stopping::Batch)?;
    let mut registry = open(home)?;
    let report = nils_classify::run(&mut registry, &settings, &cancel).map_err(|e| match e {
        nils_classify::Error::Busy { .. } => Exit {
            code: BUSY,
            message: e.to_string(),
        },
        other => fail(other.to_string()),
    })?;
    if args.json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|e| fail(format!("the report will not serialize: {e}")))?;
        println!("{text}");
    } else {
        print!("{report}");
    }
    if report.cancelled {
        return Err(Exit {
            code: STOPPED,
            message: "stopped: what was derived is written; run again to go on".into(),
        });
    }
    Ok(())
}

/// Record 26: the tree a digest reads. `@name` is the dataset's pseudonymised
/// tree, resolved against the worker's registered locations and then the
/// registry's own source places; a tree inside a dataset's originals is
/// refused, whatever names it, since the registry never points at an
/// identified file.
fn digest_tree(home: &Home, root: &Path) -> Result<PathBuf, Exit> {
    let named = root.to_str().and_then(|s| s.strip_prefix('@'));
    if named.is_none() && !home.exists() {
        return Ok(root.to_path_buf());
    }
    let mut registry = open(home)?;
    let store = registry.store();
    let path = match named {
        Some(rest) => {
            let (name, rel) = rest.split_once('/').unwrap_or((rest, ""));
            if rel.split('/').any(|s| s == "..") || rel.starts_with('/') {
                return Err(usage(format!("@{name}/{rel} steps outside its location")));
            }
            let mut given = ingest_roots(&[])?;
            for (n, p) in dataset::place_roots(store) {
                given.entry(n).or_insert(p);
            }
            let roots = dataset::roots(store, &given);
            let root = roots.get(name).ok_or_else(|| {
                usage(format!(
                    "@{name} is neither a registered ingest location nor a source place; those are {}",
                    if roots.is_empty() {
                        "none".to_string()
                    } else {
                        roots.keys().cloned().collect::<Vec<_>>().join(", ")
                    }
                ))
            })?;
            root.resolve(rel)
        }
        None => root.to_path_buf(),
    };
    if let Some(p) = dataset::originals_holding(store, &path) {
        return Err(fail(format!(
            "{} is in the originals of the dataset {}, which the pseudonymiser alone reads; a digest reads @{} (record 26)",
            path.display(),
            p.name,
            p.name
        )));
    }
    // Wave 7a §5.3: never read without the layout
    if let Some(why) = dataset::not_read(store, &path) {
        return Err(fail(why));
    }
    Ok(path)
}

fn digest(home: &Home, args: DigestArgs) -> Result<(), Exit> {
    let root = digest_tree(home, &args.root)?;
    let mut settings = Settings::new(root);
    settings.dry_run = args.dry_run;
    settings.json = args.json;
    settings.retry_quarantine = args.retry_quarantine;
    settings.restart = args.restart;
    settings.reread = args.reread.clone();
    settings.reread_exact = args.reread_exact.clone();
    settings.reread_every = args.reread_every;
    settings.reread_one = args.reread_one;
    settings.reread_missing = args.reread_missing;
    if (settings.reread_one || settings.reread_missing) && !settings.rereads() {
        return Err(usage(
            "--reread-one and --reread-missing narrow a re-read: name one with --reread, --reread-exact or --reread-every".to_string(),
        ));
    }
    if settings.reread.iter().any(|m| m.trim().is_empty()) {
        return Err(usage("--reread names a manufacturer".to_string()));
    }
    if settings.reread_exact.iter().any(|m| m.trim().is_empty()) {
        return Err(usage("--reread-exact names a manufacturer".to_string()));
    }
    if let Some(name) = args.name {
        settings.name = name;
    }
    for (flag, value, slot) in [
        ("--workers", args.workers, &mut settings.workers),
        (
            "--walk-threads",
            args.walk_threads,
            &mut settings.walk_threads,
        ),
        ("--batch-rows", args.batch_rows, &mut settings.batch_rows),
    ] {
        if let Some(n) = value {
            if n == 0 {
                return Err(usage(format!("{flag} must be at least 1")));
            }
            *slot = n;
        }
    }
    settings.filter =
        Filter::parse(&args.files).map_err(|e| usage(format!("--files {}: {e}", args.files)))?;
    if let Some(path) = &args.identity_rule {
        let text = fs::read_to_string(path)
            .map_err(|e| usage(format!("--identity-rule {}: {e}", path.display())))?;
        let mut rule = Rule::parse(&text)
            .map_err(|e| usage(format!("--identity-rule {}: {e}", path.display())))?;
        rule.source = Some(path.display().to_string());
        settings.identity = rule;
    }
    if home.exists() {
        // record 26: the rule the dataset stores, when the tree is a
        // dataset's, it stores one and the run named none of its own; and
        // what the dataset says of a file whose identifier the linkage
        // store does not know, whichever rule reads the files
        let mut registry = open(home)?;
        if args.identity_rule.is_none()
            && let Some(rule) =
                dataset::stored_rule(registry.store(), &settings.root).map_err(fail)?
        {
            settings.identity = rule;
        }
        settings.unmapped = dataset::unmapped_of(registry.store(), &settings.root);
    }
    // Wave 4a §5.2: the private elements the pack asks for are read at
    // digest time. A pack that cannot be found is not an error unless one was
    // asked for by name or by directory, because a digest has never needed a
    // pack; the report says what was read either way.
    if !args.no_private {
        let asked = args.pack_dir.is_some() || args.pack != "mri";
        match pack_dir(home, args.pack_dir.clone()) {
            Ok(dir) => {
                let found = packs_in(&dir)?
                    .into_iter()
                    .find(|p| p.file_name().is_some_and(|f| f == args.pack.as_str()));
                match found {
                    Some(found) => {
                        let pack =
                            nils_pack::load(&found, None).map_err(|e| fail(e.to_string()))?;
                        settings.ingest = pack
                            .ingest
                            .iter()
                            .map(|i| nils_dicom::private::Ingest {
                                creator: i.creator.clone(),
                                group: i.group,
                                element: i.element,
                                vr: i.vr.clone(),
                            })
                            .collect();
                        settings.ingest_from = Some(pack.id());
                    }
                    None if asked => {
                        return Err(fail(format!(
                            "no pack named {} in {}",
                            args.pack,
                            dir.display()
                        )));
                    }
                    None => {}
                }
            }
            Err(e) if asked => return Err(e),
            Err(_) => {}
        }
    }

    if args.describe {
        print!("{}", settings.describe());
        return Ok(());
    }
    let cancel = stop_on_signal(Stopping::Batch)?;
    let result = if settings.dry_run {
        nils_digest::digest_with(&settings, None, &cancel)
    } else {
        let mut registry = open(home)?;
        nils_digest::digest_with(&settings, Some(&mut registry), &cancel)
    };
    match result {
        Ok(report) => {
            print_report(&report, settings.json)?;
            match report.cancelled {
                None => Ok(()),
                Some(Cancelled::Stopped) => Err(Exit {
                    code: STOPPED,
                    message: "stopped: what was read is written; run again to go on".into(),
                }),
                Some(Cancelled::Aborted) => Err(Exit {
                    code: STOPPED,
                    message: "aborted: the batch in flight was abandoned; run again to go on"
                        .into(),
                }),
            }
        }
        Err(e @ DigestError::Busy { .. }) => Err(Exit {
            code: BUSY,
            message: e.to_string(),
        }),
        Err(e) => Err(fail(e.to_string())),
    }
}

/// A dataset named as `@name`: a source place in force.
fn dataset_named(
    registry: &mut Registry,
    given: &str,
) -> Result<nils_registry::place::Place, Exit> {
    use nils_registry::place::{self, Role};
    let Some(name) = given.strip_prefix('@') else {
        return Err(usage(format!(
            "{given}: a dataset is named as @name, the name of its source place"
        )));
    };
    match place::by_name(registry.store(), name).map_err(|e| fail(e.to_string()))? {
        Some(p) if p.role == Role::Source && p.retired_at.is_none() => Ok(p),
        _ => Err(usage(format!(
            "@{name} is not a dataset; nils place list shows the source places"
        ))),
    }
}

/// Record 26 §3: `nils pseudonymize @dataset`.
fn pseudonymize(home: &Home, args: PseudonymizeArgs) -> Result<(), Exit> {
    use nils_pseudonymize::{PseudonymizeError, Settings};
    let mut registry = open(home)?;
    let dataset = dataset_named(&mut registry, &args.dataset)?;
    let mut settings = Settings::for_dataset(&dataset).map_err(fail)?;
    if let Some(name) = args.name {
        settings.name = name;
    }
    for (flag, value, slot) in [
        ("--workers", args.workers, &mut settings.workers),
        (
            "--walk-threads",
            args.walk_threads,
            &mut settings.walk_threads,
        ),
        ("--batch-rows", args.batch_rows, &mut settings.batch_rows),
    ] {
        if let Some(n) = value {
            if n == 0 {
                return Err(usage(format!("{flag} must be at least 1")));
            }
            *slot = n;
        }
    }
    settings.held = args.held;
    settings.dry_run = args.dry_run;
    settings.json = args.json;
    // The private elements the pack keeps on release are the ones the
    // pseudonymised tree keeps (record 26 §3), as the release reads them. A
    // pack that cannot be found is not an error unless one was asked for by
    // name or by directory: every private element then goes.
    let asked = args.pack_dir.is_some() || args.pack != "mri";
    match pack_dir(home, args.pack_dir.clone()) {
        Ok(dir) => {
            let found = packs_in(&dir)?
                .into_iter()
                .find(|p| p.file_name().is_some_and(|f| f == args.pack.as_str()));
            match found {
                Some(found) => {
                    let pack = nils_pack::load(&found, None).map_err(|e| fail(e.to_string()))?;
                    settings.private = pack.release.clone();
                    settings.pack = Some(pack.id());
                }
                None if asked => {
                    return Err(fail(format!(
                        "no pack named {} in {}",
                        args.pack,
                        dir.display()
                    )));
                }
                None => {}
            }
        }
        Err(e) if asked => return Err(e),
        Err(_) => {}
    }
    let cancel = stop_on_signal(Stopping::Batch)?;
    match nils_pseudonymize::pseudonymize_with(&settings, &mut registry, &cancel) {
        Ok(report) => {
            // Wave 7a (2026-10-10): the run counts its dataset's trees again
            // when it ends, as a probe does, so Data shows the copy it wrote
            // at once and not after the next probe. A dry run wrote nothing.
            if !settings.dry_run {
                recount_dataset(&mut registry, dataset.id);
            }
            if settings.json {
                let text = serde_json::to_string_pretty(&report)
                    .map_err(|e| fail(format!("cannot render the report: {e}")))?;
                println!("{text}");
            } else {
                print!("{report}");
            }
            // a dry run claims no job of its own; run from the queue, the
            // report is the queued job's result (lab 26, defect 17)
            if settings.dry_run {
                let doc = serde_json::to_value(&report).unwrap_or_default();
                record_result(home, &doc)?;
            }
            match report.cancelled {
                None => Ok(()),
                Some(Cancelled::Stopped) => Err(Exit {
                    code: STOPPED,
                    message: "stopped: what was written stays written; run again to go on".into(),
                }),
                Some(Cancelled::Aborted) => Err(Exit {
                    code: STOPPED,
                    message: "aborted: what was written stays written; run again to go on".into(),
                }),
            }
        }
        Err(e @ PseudonymizeError::Busy { .. }) => Err(Exit {
            code: BUSY,
            message: e.to_string(),
        }),
        Err(e) => Err(fail(e.to_string())),
    }
}

/// A dataset's place measured again and the measure kept, its trees
/// counted (bounded), as `?probe=1` does. Best effort: a count that cannot
/// be kept leaves the last probe's, and the run that asked stands.
fn recount_dataset(registry: &mut Registry, place_id: i64) {
    use nils_registry::place;
    if let Ok(Some(p)) = place::show(registry.store(), place_id) {
        let probed = dataset::probe_place(&p);
        if let Err(e) = place::set(registry.store(), p.id, None, None, Some(&probed)) {
            eprintln!("nils: the dataset's trees were not counted again: {e}");
        }
    }
}

/// Record 26 §7: `nils bring-in @dataset`, the thread of a dataset queued
/// as a chain, from the keyboard with the keyboard's reach.
fn bring_in(home: &Home, args: BringInArgs) -> Result<(), Exit> {
    use nils_registry::job;
    let mut registry = open(home)?;
    let dataset = dataset_named(&mut registry, &args.dataset)?;
    if let Some(why) = dataset::undeclared_refusal(&dataset, registry.meta().pseudonym_scheme) {
        return Err(fail(why));
    }
    // a tree holding files no digest has read is digested first, so the
    // pseudonymiser knows what the tree holds (lab 26, defect 7)
    let unread = chain::unread_in_tree(registry.store(), &dataset);
    // record 55 H2: a pick run ends the thread where the dataset feeds a
    // cohort and the pack declares picks
    let packs = pack_dir(home, None).ok();
    let picks = packs
        .as_deref()
        .is_some_and(|d| chain::pack_has_picks(Some(d), args.pack.as_deref().unwrap_or("mri")));
    let (first, then) = chain::bring_in(
        &dataset,
        args.name.as_deref(),
        args.pack.as_deref(),
        packs.as_deref(),
        unread.is_some(),
        picks,
    );
    let then = chain::picks_named(then, packs.as_deref());
    let name = first
        .iter()
        .position(|w| w == "--name")
        .and_then(|i| first.get(i + 1))
        .cloned();
    let reach = crate::grants::Access::keyboard(sealed::keyboard_reads());
    let mut extra = serde_json::json!({
        "detail": reach.detail.name(),
        "grants": reach.list(),
        "then": then,
    });
    if let Some(n) = unread {
        extra["digest_first"] = serde_json::json!({
            "files": n,
            "why": "the pseudonymised tree holds files no digest has read",
        });
    }
    let id = job::enqueue_with(
        registry.store(),
        &first,
        name.as_deref(),
        Some(&actor()),
        extra,
    )
    .map_err(|e| fail(e.to_string()))?;
    if let Some(n) = unread {
        println!(
            "the pseudonymised tree holds {n} file(s) no digest has read: a digest goes first"
        );
    }
    println!("queued job {id}: nils {}", first.join(" "));
    for step in &then {
        println!("  then nils {}", step.join(" "));
    }
    println!("a worker runs them in turn: nils jobs work, or nils serve --worker");
    Ok(())
}

/// What the signal handler says it does, in the verb's own words: a batch
/// verb writes what it has read and abandons the batch in flight on a
/// second signal; a release finishes the stack in hand and, on a second
/// signal, ends the converter and gives the stack up (Wave 7b, the
/// maintenance track).
#[derive(Clone, Copy)]
enum Stopping {
    Batch,
    Release,
}

impl Stopping {
    fn first(self) -> &'static str {
        match self {
            Stopping::Batch => {
                "nils: stopping: what is read is written, then the job ends \
                 (a second signal abandons the batch in flight)"
            }
            Stopping::Release => {
                "nils: stopping: the stack in hand is finished, then the release ends \
                 (a second signal ends the converter and gives the stack up)"
            }
        }
    }

    fn second(self) -> &'static str {
        match self {
            Stopping::Batch => "nils: aborting: the batch in flight is abandoned",
            Stopping::Release => {
                "nils: aborting: the converter is ended and the stack in hand is given up"
            }
        }
    }
}

/// The token a run is asked to stop through (§10): one signal asks for a
/// stop, a second for an abort. SIGINT and SIGTERM both count. `saying`
/// is what each signal is answered with on stderr.
fn stop_on_signal(saying: Stopping) -> Result<Cancel, Exit> {
    let cancel = Cancel::new();
    let token = cancel.clone();
    let mut asked = 0u8;
    ctrlc::set_handler(move || {
        token.request();
        asked = asked.saturating_add(1);
        match asked {
            1 => eprintln!("{}", saying.first()),
            2 => eprintln!("{}", saying.second()),
            _ => {}
        }
    })
    .map_err(|e| fail(format!("cannot handle signals: {e}")))?;
    Ok(cancel)
}

fn print_report(report: &Report, json: bool) -> Result<(), Exit> {
    if json {
        let text = serde_json::to_string_pretty(report)
            .map_err(|e| fail(format!("cannot render the report: {e}")))?;
        println!("{text}");
    } else {
        print!("{report}");
    }
    Ok(())
}

/// The registry of the home, with a word about where to look when there is
/// none.
/// `nils settings`: the registry's reading of dates, shown or set. A set
/// moves the epoch, so every open catalog is rebuilt and every hash taken
/// after it carries the new locale.
/// Wave 5 §12.7: the pyramid job and its listing.
fn pyramid_command(home: &Home, command: PyramidCommand) -> Result<(), Exit> {
    let mut registry = open(home)?;
    match command {
        PyramidCommand::Build {
            stack,
            select,
            handle,
            classified,
            pack,
            pack_dir,
            place,
            workers,
            at_once,
            force,
        } => {
            let working =
                crate::pyramid::working_place(registry.store(), place.as_deref()).map_err(usage)?;
            let workers = workers.unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(4)
            });
            let Some(stack) = stack else {
                drop(registry);
                let at_once =
                    at_once.map_or_else(|| crate::pyramid::stacks_at_once(workers), |n| n as usize);
                return pyramid_many(
                    home, select, handle, classified, &pack, pack_dir, &working, workers, at_once,
                    force,
                );
            };
            let root = crate::pyramid::dir(std::path::Path::new(&working.path), stack);
            // record 55 H2: a stack that has its pyramid is skipped, as a
            // selection's are, unless it is built again with --force; a
            // build the picture door queued twice builds once
            if !force && matches!(crate::pyramid::manifest(&root), Ok(Some(_))) {
                println!(
                    "{}",
                    serde_json::json!({
                        "stack": stack, "place": working.name, "skipped": true,
                        "why": "the stack has its pyramid; --force builds it again",
                    })
                );
                return Ok(());
            }
            // The reader's words name a file's path, which can hold a
            // subject code or a series name: they are said at a terminal,
            // and a queued job's error (what the verb printed) keeps the
            // reason's class alone, since jobs are served at detail plain.
            let not_built = |why: String, reading: bool| {
                let class = crate::pyramid::reason_of(&why, reading);
                if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
                    fail(format!(
                        "stack {stack}: its pyramid was not built ({class}): {why}"
                    ))
                } else {
                    fail(format!(
                        "stack {stack}: its pyramid was not built ({class})"
                    ))
                }
            };
            let volume = crate::pyramid::read_volume(registry.store(), stack)
                .map_err(|why| not_built(why, true))?;
            let m = crate::pyramid::build(&volume, stack, &root, workers, None)
                .map_err(|why| not_built(why, false))?;
            println!(
                "{}",
                serde_json::json!({
                    "stack": stack, "place": working.name, "root": root.display().to_string(),
                    "shape": m.shape, "levels": m.levels, "codec": m.codec,
                    "bytes_per_level": m.bytes_per_level, "raw_bytes": m.precompute.raw_bytes,
                    "wall_seconds": m.precompute.wall_seconds, "workers": m.precompute.workers,
                    "orientation": m.orientation, "origin": m.origin, "frame": m.frame,
                    "plane": m.plane, "oblique": m.oblique,
                })
            );
            Ok(())
        }
        PyramidCommand::Pack { stack, all, place } => {
            let working =
                crate::pyramid::working_place(registry.store(), place.as_deref()).map_err(usage)?;
            drop(registry);
            let base = std::path::Path::new(&working.path);
            let stacks: Vec<i64> = match stack {
                Some(s) => vec![s],
                None if all => crate::pyramid::built(base).into_keys().collect(),
                None => return Err(usage("--stack or --all")),
            };
            let (mut packed, mut already, mut levels, mut removed) = (0u64, 0u64, 0u64, 0u64);
            let mut failed: Vec<i64> = Vec::new();
            let terminal = std::io::IsTerminal::is_terminal(&std::io::stderr());
            for s in &stacks {
                match crate::pyramid::repack(&crate::pyramid::dir(base, *s)) {
                    Ok(r) => {
                        if r.levels_packed > 0 || r.files_removed > 0 {
                            packed += 1;
                        } else {
                            already += 1;
                        }
                        levels += r.levels_packed as u64;
                        removed += r.files_removed;
                    }
                    Err(why) => {
                        // the words can name a path: said at a terminal only
                        if terminal {
                            eprintln!("stack {s}: not packed: {why}");
                        }
                        failed.push(*s);
                    }
                }
            }
            println!(
                "{}",
                serde_json::json!({
                    "place": working.name, "stacks": stacks.len(), "packed": packed,
                    "already": already, "failed": failed.len(),
                    "failures": failed.iter().take(20).collect::<Vec<_>>(),
                    "levels_packed": levels, "tile_files_removed": removed,
                })
            );
            if failed.is_empty() {
                Ok(())
            } else {
                Err(fail(format!("{} pyramid(s) were not packed", failed.len())))
            }
        }
        PyramidCommand::List { place, json } => {
            let working =
                crate::pyramid::working_place(registry.store(), place.as_deref()).map_err(usage)?;
            let built = crate::pyramid::built(std::path::Path::new(&working.path));
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&built).unwrap_or_default()
                );
            } else {
                for (stack, m) in &built {
                    println!(
                        "stack {stack}: {}x{}x{} at {} levels, {} bytes, built {}",
                        m.shape[0],
                        m.shape[1],
                        m.shape[2],
                        m.levels,
                        m.bytes_per_level.iter().sum::<u64>(),
                        m.built_at
                    );
                }
                if built.is_empty() {
                    println!("no pyramid under the working place {}", working.name);
                }
            }
            Ok(())
        }
    }
}

/// Record 45 E1: the pyramids of a selection's or a handle's stacks as one
/// job of kind `pyramid`, which skips the stacks built, counts the ones
/// that fail with why and goes on, and ends with built, skipped and failed
/// in its result; with `force` the ones built are built again. `at_once`
/// stacks are built at a time, the `workers` shared between them.
#[allow(clippy::too_many_arguments)]
fn pyramid_many(
    home: &Home,
    select: Option<String>,
    handle: Option<i64>,
    classified: Option<i64>,
    pack: &str,
    pack_dir: Option<std::path::PathBuf>,
    working: &nils_registry::place::Place,
    workers: usize,
    at_once: usize,
    force: bool,
) -> Result<(), Exit> {
    let handle = match (&select, handle, classified) {
        (Some(spec), _, _) => Some(
            crate::ask_cli::freeze(
                home,
                spec,
                nils_ask::ast::Grain::Stack,
                pack_dir,
                pack,
                crate::ask_cli::Freeze::Whole,
            )
            .map(|f| f.handle)?,
        ),
        (None, Some(h), _) => Some(h),
        (None, None, Some(_)) => None,
        (None, None, None) => return Err(usage("--stack, --select, --handle or --classified")),
    };
    let mut registry = open(home)?;
    let stacks: Vec<i64> = match (handle, classified) {
        (Some(handle), _) => {
            crate::campaigns::handle_keys(registry.store(), handle, nils_ask::ast::Grain::Stack)
                .map_err(crate::campaigns::rerr)?
                .into_iter()
                .map(|(k, _)| k)
                .collect()
        }
        (None, Some(job)) => crate::preview::classified_by(registry.store(), job).map_err(fail)?,
        (None, None) => Vec::new(),
    };
    let name = match (&select, classified) {
        (Some(s), _) => s.clone(),
        (None, Some(j)) => format!("classified by job {j}"),
        (None, None) => "handle".to_string(),
    };
    let job = nils_registry::job::claim(
        registry.store(),
        &nils_registry::job::Claim {
            kind: "pyramid",
            name: &name,
            args: serde_json::json!({
                "selection": select, "handle": handle, "classified": classified,
                "place": working.name, "stacks": stacks.len(), "workers": workers,
                "at_once": at_once, "force": force,
            }),
        },
    )
    .map_err(|e| fail(e.to_string()))?;
    let total = stacks.len();
    let mut go_on = |store: &mut nils_registry::Store, so_far: &crate::pyramid::Many| {
        let done = so_far.built.len() + so_far.skipped.len() + so_far.failed.len();
        let progress = serde_json::json!({
            "done": done, "total": total, "built": so_far.built.len(),
            "skipped": so_far.skipped.len(), "failed": so_far.failed.len(),
        });
        // record 55 H2: a picture a reader asked for while this build runs
        // in the background is built now, between two of its stacks, rather
        // than after all of them
        if classified.is_some() {
            crate::worker::build_asked_pyramids(store, working, workers);
        }
        !matches!(
            nils_registry::job::beat(store, job, Some(&progress)),
            Ok(nils_registry::job::Asked::Cancel)
        )
    };
    let many = crate::pyramid::build_many(
        registry.store(),
        std::path::Path::new(&working.path),
        &stacks,
        workers,
        at_once,
        None,
        force,
        &mut go_on,
    );
    let mut result = many.as_json(&working.name);
    result["handle"] = serde_json::json!(handle);
    if classified.is_some() {
        result["classified"] = serde_json::json!(classified);
    }
    result["selection"] = serde_json::json!(select);
    let store = registry.store();
    nils_registry::job::set_result(store, job, &result).map_err(|e| fail(e.to_string()))?;
    let state = if many.stopped {
        nils_registry::job::State::Cancelled
    } else {
        nils_registry::job::State::Done
    };
    nils_registry::job::finish(store, job, state, None).map_err(|e| fail(e.to_string()))?;
    println!("{result}");
    if many.stopped {
        return Err(Exit {
            code: crate::STOPPED,
            message: "stopped: what was built stays built; run it again to go on".into(),
        });
    }
    Ok(())
}

/// Record 55 H2: `nils preview build`, the previews of stacks already
/// sorted. One stack is made at the keyboard; a dataset's, a sort's
/// (`--classified JOB`, the job a sort queues on the pictures lane as it
/// ends) or every stack is one job of kind `preview`, with its progress,
/// that a cancel stops (what was made stays made) and whose result counts
/// what was made, what was current and what failed with its reason class.
fn preview_command(home: &Home, command: PreviewCommand) -> Result<(), Exit> {
    let PreviewCommand::Build {
        stack,
        dataset,
        all,
        classified,
        place,
        workers,
        at_once,
        force,
    } = command;
    let mut registry = open(home)?;
    let working =
        crate::pyramid::working_place(registry.store(), place.as_deref()).map_err(usage)?;
    let root = std::path::PathBuf::from(&working.path);
    let workers = workers.unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
    });
    if let Some(stack) = stack {
        let started = std::time::Instant::now();
        let made = crate::preview::make(registry.store(), &root, stack, force, workers).map_err(
            |(why, reading)| {
                let class = crate::pyramid::reason_of(&why, reading);
                // the reader's words can name a path: said at a terminal only
                if std::io::IsTerminal::is_terminal(&std::io::stderr()) {
                    fail(format!(
                        "stack {stack}: its preview was not made ({class}): {why}"
                    ))
                } else {
                    fail(format!("stack {stack}: its preview was not made ({class})"))
                }
            },
        )?;
        let (built, bytes) = match made {
            crate::preview::Made::Built { bytes } => (true, bytes),
            crate::preview::Made::Current => (false, 0),
        };
        println!(
            "{}",
            serde_json::json!({
                "stack": stack, "place": working.name, "built": built, "current": !built,
                "bytes": bytes, "seconds": (started.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
                "digest": crate::preview::digest_on_disk(&root, stack),
            })
        );
        return Ok(());
    }
    let store = registry.store();
    // when the build began: a prune keeps what was written after it (#456)
    let began = std::time::SystemTime::now();
    let (stacks, name) = match (&dataset, classified, all) {
        (Some(n), _, _) => {
            let p = nils_registry::place::by_name(store, n)
                .map_err(|e| fail(e.to_string()))?
                .filter(|p| p.role == nils_registry::place::Role::Source && p.retired_at.is_none())
                .ok_or_else(|| usage(format!("no dataset named {n}")))?;
            (
                crate::preview::dataset_stacks(store, &p).map_err(fail)?,
                format!("dataset {n}"),
            )
        }
        // record 55 H2: the stacks a sort judged, the job it queues as it ends
        (None, Some(job), _) => (
            crate::preview::classified_by(store, job).map_err(fail)?,
            format!("classified by job {job}"),
        ),
        (None, None, true) => (
            crate::preview::every_stack(store).map_err(fail)?,
            "every stack".to_string(),
        ),
        (None, None, false) => {
            return Err(usage(
                "preview build names --stack ID, --dataset NAME, --classified JOB or --all",
            ));
        }
    };
    let at_once = at_once.map_or_else(|| crate::preview::stacks_at_once(workers), |n| n as usize);
    let job = nils_registry::job::claim(
        store,
        &nils_registry::job::Claim {
            kind: "preview",
            name: &name,
            args: serde_json::json!({
                "dataset": dataset, "classified": classified, "all": all, "place": working.name,
                "stacks": stacks.len(), "workers": workers, "at_once": at_once, "force": force,
            }),
        },
    )
    .map_err(|e| fail(e.to_string()))?;
    let cancel = stop_on_signal(Stopping::Batch)?;
    let total = stacks.len();
    let mut go_on = |store: &mut nils_registry::Store, so_far: &crate::preview::Many| {
        let done = so_far.built.len() + so_far.current.len() + so_far.failed.len();
        // a beat every stack is a write every stack: every tenth, and the last
        if !done.is_multiple_of(10) && done != total {
            return !cancel.stop();
        }
        let progress = serde_json::json!({
            "done": done, "total": total, "built": so_far.built.len(),
            "current": so_far.current.len(), "failed": so_far.failed.len(),
        });
        !cancel.stop()
            && !matches!(
                nils_registry::job::beat(store, job, Some(&progress)),
                Ok(nils_registry::job::Asked::Cancel)
            )
    };
    let mut many =
        crate::preview::make_many(store, &root, &stacks, force, workers, at_once, &mut go_on);
    if all && !many.stopped {
        // #456: the stacks the registry holds now, not those it held when
        // the build began, and nothing written since it began
        let keep: std::collections::BTreeSet<i64> = crate::preview::every_stack(store)
            .map_err(fail)?
            .into_iter()
            .collect();
        many.pruned = crate::preview::prune(&root, &keep, began);
    }
    let result = many.as_json(&working.name);
    nils_registry::job::set_result(store, job, &result).map_err(|e| fail(e.to_string()))?;
    let state = if many.stopped {
        nils_registry::job::State::Cancelled
    } else {
        nils_registry::job::State::Done
    };
    nils_registry::job::finish(store, job, state, None).map_err(|e| fail(e.to_string()))?;
    println!("{result}");
    if many.stopped {
        return Err(Exit {
            code: crate::STOPPED,
            message: "stopped: what was made stays made; run it again to go on".into(),
        });
    }
    Ok(())
}

fn settings_command(home: &Home, command: SettingsCommand) -> Result<(), Exit> {
    let mut registry = open(home)?;
    match command {
        SettingsCommand::Show { json } => {
            let meta = registry.meta();
            if json {
                println!(
                    "{}",
                    serde_json::json!({"timezone": meta.timezone, "week_start": meta.week_start, "epoch": meta.epoch})
                );
            } else {
                println!("timezone    {}", meta.timezone);
                println!("week_start  {}", meta.week_start);
            }
            Ok(())
        }
        SettingsCommand::Set { key, value } => {
            let mut locale = nils_ask::hash::Locale {
                timezone: registry.meta().timezone.clone(),
                week_start: registry.meta().week_start.clone(),
            };
            match key.as_str() {
                "timezone" => locale.timezone = value.clone(),
                "week_start" => locale.week_start = value.to_lowercase(),
                other => {
                    return Err(usage(format!(
                        "{other} is not a setting; timezone or week_start"
                    )));
                }
            }
            // Wave 5 §10.3: a timezone the engine knows, the change audited,
            // and the epoch moved once with it
            let changed = schedule::set_calendar(&mut registry, &locale, &actor()).map_err(
                |(code, message)| {
                    if code == 400 {
                        usage(message)
                    } else {
                        fail(message)
                    }
                },
            )?;
            println!(
                "timezone {}, week_start {}; epoch {}{}",
                locale.timezone,
                locale.week_start,
                registry.meta().epoch,
                if changed { "" } else { ", unchanged" }
            );
            Ok(())
        }
    }
}

fn open(home: &Home) -> Result<Registry, Exit> {
    if !home.exists() {
        return Err(usage(format!(
            "no registry in {}; run nils init there, or point --registry or {REGISTRY_ENV} at one",
            home.dir().display()
        )));
    }
    Ok(spelling::attached(home.open()?))
}

/// A column as text on either backend, for the timestamps and the JSON.
fn text_of(store: &Store, table_name: &str, column: &str) -> String {
    let t = table(table_name);
    let c = t
        .column(column)
        .unwrap_or_else(|| panic!("{table_name}.{column} is not a column"));
    store.dialect().text_of(c)
}

fn status(home: &Home, args: StatusArgs) -> Result<(), Exit> {
    let mut registry = open(home)?;
    if let Some(id) = args.batch {
        return batch_report(&mut registry, id, args.json);
    }
    let mut doc = status_doc(home, &mut registry)?;
    // one spelling of a value in a row: the rows that hold another, by
    // axis. A probe per name of the served pack, at the keyboard only: the
    // status door is asked too often to count rows.
    let pack = spelling::pack(home);
    let astray = match &pack {
        Some(pack) => Some((
            pack.id(),
            nils_registry::spelling::count_rows(registry.store(), &spelling::of(pack))?,
        )),
        None => None,
    };
    // two grains of one answer: the stacks whose decision on a coarse axis
    // does not cover the decision on the axis it is the coarse form of,
    // which the sort leaves as they were decided and asks nothing about.
    // One statement for each form the served pack declares.
    let forms = pack
        .as_deref()
        .map(spelling::coarse_forms)
        .unwrap_or_default();
    let apart = nils_registry::coarse::count_apart(registry.store(), &forms)?;
    if let Some((pack, by_axis)) = &astray {
        let decided_apart: serde_json::Map<String, serde_json::Value> = forms
            .iter()
            .map(|f| {
                (
                    f.coarse.clone(),
                    serde_json::json!({
                        "coarse_of": f.fine,
                        "stacks": apart.get(&f.coarse).copied().unwrap_or(0),
                    }),
                )
            })
            .collect();
        doc["axis_values"] = serde_json::json!({
            "pack": pack,
            "rows_in_another_spelling": by_axis,
            "decided_apart": decided_apart,
        });
    }
    if args.json {
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        return Ok(());
    }
    let config = registry.config().clone();
    let meta = registry.meta().clone();
    let (jobs, others, batches) = (
        doc["jobs"].as_array().cloned().unwrap_or_default(),
        doc["other_jobs"].as_array().cloned().unwrap_or_default(),
        doc["batches"].as_array().cloned().unwrap_or_default(),
    );
    status_print(
        home,
        &config,
        &meta,
        &jobs,
        &others,
        &batches,
        doc["registry"]["schema"].as_str(),
    )?;
    println!("axis values");
    match &astray {
        None => println!("  no pack is installed, so no row was held against its stored form"),
        Some((pack, by_axis)) if by_axis.is_empty() => {
            println!("  every row holds the spelling {pack} stores")
        }
        Some((pack, by_axis)) => {
            for (axis, n) in by_axis {
                println!("  {axis:<16} {n} row(s) in another spelling than {pack} stores");
            }
            println!("  nils repair axis-values says which, and with --apply moves them");
        }
    }
    for f in &forms {
        let (coarse, fine) = (&f.coarse, &f.fine);
        match apart.get(coarse).copied().unwrap_or(0) {
            0 => println!("  every decided {coarse} covers the {fine} decided beside it"),
            n => println!(
                "  {coarse:<16} {n} stack(s) whose decided {fine} the decided {coarse} does not cover"
            ),
        }
    }
    Ok(())
}

/// The status document (`nils status --json`, `GET /api/status`).
fn status_doc(home: &Home, registry: &mut Registry) -> Result<serde_json::Value, Exit> {
    let meta = registry.meta().clone();
    let config = registry.config().clone();
    let store = registry.store();

    let jobs_sql = format!(
        "SELECT id, kind, name, pid, host, {}, {}, {} FROM {} WHERE state = 'running' ORDER BY id",
        text_of(store, "job", "started_at"),
        text_of(store, "job", "heartbeat_at"),
        text_of(store, "job", "progress"),
        store.qualified("job")
    );
    let jobs: Vec<serde_json::Value> = store
        .query(&jobs_sql, &[])?
        .iter()
        .map(|r| {
            Ok(serde_json::json!({
                "id": r.int(0)?,
                "kind": r.text(1)?,
                "name": r.opt_text(2)?,
                "pid": r.opt_int(3)?,
                "host": r.opt_text(4)?,
                "started_at": r.opt_text(5)?,
                "heartbeat_at": r.opt_text(6)?,
                "progress": r.opt_text(7)?.and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()),
            }))
        })
        .collect::<Result<_, nils_registry::Error>>()?;

    // what ran besides digests (a digest is its batch below): purges so far
    let others_sql = format!(
        "SELECT id, kind, name, state, host, {}, {}, {} FROM {} WHERE kind <> 'digest' AND state <> 'running' ORDER BY id DESC LIMIT 10",
        text_of(store, "job", "started_at"),
        text_of(store, "job", "finished_at"),
        text_of(store, "job", "args"),
        store.qualified("job")
    );
    let others: Vec<serde_json::Value> = store
        .query(&others_sql, &[])?
        .iter()
        .map(|r| {
            Ok(serde_json::json!({
                "id": r.int(0)?,
                "kind": r.text(1)?,
                "name": r.opt_text(2)?,
                "state": r.text(3)?,
                "host": r.opt_text(4)?,
                "started_at": r.opt_text(5)?,
                "finished_at": r.opt_text(6)?,
                "args": r.opt_text(7)?.and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok()),
            }))
        })
        .collect::<Result<_, nils_registry::Error>>()?;

    let batches_sql = format!(
        "SELECT id, name, state, {}, {}, epoch_after, {}, kind FROM {} ORDER BY id DESC LIMIT 10",
        text_of(store, "ingest_batch", "started_at"),
        text_of(store, "ingest_batch", "finished_at"),
        text_of(store, "ingest_batch", "counts"),
        store.qualified("ingest_batch")
    );
    let batches: Vec<serde_json::Value> = store
        .query(&batches_sql, &[])?
        .iter()
        .map(|r| {
            let counts = r
                .opt_text(6)?
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
            let pick = |path: &[&str]| -> Option<u64> {
                let mut v = counts.as_ref()?;
                for p in path {
                    v = v.get(p)?;
                }
                v.as_u64()
            };
            // record 26 §14: which step the batch is; a pseudonymise step
            // counts its files where a digest counts what it parsed
            let kind = r.opt_text(7)?.unwrap_or("digest");
            Ok(serde_json::json!({
                "id": r.int(0)?,
                "name": r.text(1)?,
                "state": r.text(2)?,
                "started_at": r.opt_text(3)?,
                "finished_at": r.opt_text(4)?,
                "epoch_after": r.opt_int(5)?,
                "kind": kind,
                "seen": pick(&["seen"]).or_else(|| pick(&["files", "seen"])),
                "parsed": pick(&["parsed"]).or_else(|| pick(&["files", "written"])),
                "quarantined": pick(&["quarantined"]).or_else(|| pick(&["files", "refused"])),
                "ingested": pick(&["written", "ingested"]).or_else(|| pick(&["files", "written"])),
            }))
        })
        .collect::<Result<_, nils_registry::Error>>()?;

    let doc = serde_json::json!({
        "registry": {
            "home": home.dir().display().to_string(),
            "backend": config.backend.name(),
            "schema": store.schema(),
            "registry_id": meta.registry_id,
            "schema_version": meta.schema_version,
            "epoch": meta.epoch,
            "created_at": meta.created_at,
            "pseudonym_scheme": meta.pseudonym_scheme.to_string(),
            "pseudonym_key": meta.pseudonym_key,
            "display_length": meta.display_length,
        },
        "jobs": jobs,
        "other_jobs": others,
        "batches": batches,
    });
    Ok(doc)
}

fn status_print(
    home: &Home,
    config: &nils_registry::home::Config,
    meta: &nils_registry::home::Meta,
    jobs: &[serde_json::Value],
    others: &[serde_json::Value],
    batches: &[serde_json::Value],
    schema: Option<&str>,
) -> Result<(), Exit> {
    println!(
        "nils status   registry {}   backend {}{}",
        home.dir().display(),
        config.backend.name(),
        match schema {
            Some(s) => format!("   schema {s}"),
            None => String::new(),
        }
    );
    println!("  registry id      {}", meta.registry_id);
    println!("  schema version   {}", meta.schema_version);
    println!("  epoch            {}", meta.epoch);
    println!("  created          {}", meta.created_at);
    match meta.pseudonym_scheme {
        // the subject code generator's code is the whole digest in hex; no
        // display length applies
        Scheme::Blake2b8 => println!(
            "  pseudonyms       {} (the subject code generator) from key {}, 16 hex characters",
            meta.pseudonym_scheme, meta.pseudonym_key
        ),
        Scheme::Blake2b32 => println!(
            "  pseudonyms       {} from key {}, {} characters shown",
            meta.pseudonym_scheme, meta.pseudonym_key, meta.display_length
        ),
    }
    println!("running jobs");
    if jobs.is_empty() {
        println!("  none");
    }
    for j in jobs {
        println!(
            "  job {}   {} {}   pid {} on {}   started {}   heartbeat {}",
            j["id"],
            s(&j["kind"]),
            s(&j["name"]),
            n(&j["pid"]),
            s(&j["host"]),
            s(&j["started_at"]),
            s(&j["heartbeat_at"])
        );
    }
    if !others.is_empty() {
        println!("other jobs (last {})", others.len());
    }
    for j in others {
        println!(
            "  job {}   {} {}   {} on {}   finished {}   {}",
            j["id"],
            s(&j["kind"]),
            s(&j["name"]),
            s(&j["state"]),
            s(&j["host"]),
            s(&j["finished_at"]),
            other_job_detail(s(&j["kind"]), &j["args"])
        );
    }
    println!("batches (last {})", batches.len());
    if batches.is_empty() {
        println!("  none");
    } else {
        println!(
            "  {:>5}  {:<9} {:<28} {:<21} {:<21} {:>6} {:>10} {:>10} {:>10}",
            "id", "state", "name", "started", "finished", "epoch", "seen", "parsed", "ingested"
        );
    }
    for b in batches {
        println!(
            "  {:>5}  {:<9} {:<28} {:<21} {:<21} {:>6} {:>10} {:>10} {:>10}",
            n_i64(&b["id"]),
            s(&b["state"]),
            s(&b["name"]),
            s(&b["started_at"]),
            s(&b["finished_at"]),
            n(&b["epoch_after"]),
            n(&b["seen"]),
            n(&b["parsed"]),
            n(&b["ingested"]),
        );
    }
    Ok(())
}

/// One batch's report, as `ingest_batch.counts` recorded it.
fn batch_report(registry: &mut Registry, id: i64, json: bool) -> Result<(), Exit> {
    let store = registry.store();
    let sql = format!(
        "SELECT state, {} FROM {} WHERE id = {}",
        text_of(store, "ingest_batch", "counts"),
        store.qualified("ingest_batch"),
        store.dialect().param(1, Type::Int)
    );
    let row = store
        .query_opt(&sql, &[Param::Int(id)])?
        .ok_or_else(|| fail(format!("no batch {id}")))?;
    let state = row.text(0)?.to_string();
    let Some(counts) = row.opt_text(1)? else {
        return Err(fail(format!("batch {id} is {state} and has no report yet")));
    };
    if json {
        println!("{counts}");
        return Ok(());
    }
    let report: Report = serde_json::from_str(counts)
        .map_err(|e| fail(format!("batch {id}: the report does not parse: {e}")))?;
    print!("{report}");
    Ok(())
}

/// Who runs the command, for the audit and the linkage rows: the OS user.
/// Who is acting: the principal, `user@node` (Wave 4a section 9.2, C30).
/// `nils run` as typed (UX round 3, 2026-11-08): beside an engine whose
/// worker runs pipelines for this registry, a run is queued for it rather
/// than run outside its session; a pre-flight starts nothing and is never
/// refused, nor a worker's own run, nor one asked `--here`.
fn run_at_the_keyboard(home: &Home, args: pipelines::RunArgs) -> Result<(), Exit> {
    if !args.preflight && !args.here && !job_again::run_by_a_worker() {
        let mut registry = open(home)?;
        if let Some(w) = job_again::pipeline_worker(registry.store()) {
            let own: Vec<String> = std::env::args().collect();
            return Err(Exit {
                code: BUSY,
                message: job_again::foreground_refusal(&w, &own),
            });
        }
    }
    pipelines::run_command(home, args)
}

fn actor() -> String {
    nils_registry::principal::Principal::current().to_string()
}

/// The kind of who acts at the keyboard: an agent or a model when a worker
/// says so in `NILS_ACTOR`, else a person (record 42 R6 holds a commit to
/// it).
fn actor_kind() -> &'static str {
    match nils_registry::actor::current()["kind"].as_str() {
        Some("agent") => "agent",
        Some("model") => "model",
        _ => "person",
    }
}

/// One audit row (Wave 4a section 9.2), as the command line writes it.
fn audit(
    registry: &mut Registry,
    action: nils_registry::audit::Action,
    scope: serde_json::Value,
    details: Option<serde_json::Value>,
) -> Result<(), Exit> {
    nils_registry::audit::record(
        registry,
        &nils_registry::audit::Entry {
            principal: &actor(),
            action,
            scope,
            policy: None,
            job_id: None,
            details,
        },
    )
    .map(|_| ())
    .map_err(|e| fail(e.to_string()))
}

fn linkage_command(home: &Home, command: LinkageCommand) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let mut store = registry.open_linkage()?;
    match command {
        LinkageCommand::Import(args) => import(&mut registry, &mut store, args),
        LinkageCommand::IdType { command } => match command {
            IdTypeCommand::Add {
                name,
                description,
                identifying,
            } => {
                // record 55, ruling 24: --identifying on a type that exists
                // marks it, as the types door does; without it a name that
                // exists is refused as ever
                if !identifying {
                    let t = linkage::add_id_type(&mut store, &name, description.as_deref())?;
                    println!("added id type {} (id {})", t.name, t.id);
                    return Ok(());
                }
                let (t, made) = linkage::ensure_id_type(&mut store, &name, description.as_deref())?;
                if !t.identifying {
                    linkage::set_identifying(&mut store, &t.name, true)?;
                    audit(
                        &mut registry,
                        nils_registry::audit::Action::LinkageTypeFlag,
                        serde_json::json!({"id_type": t.name, "identifying": true, "made": made}),
                        None,
                    )?;
                }
                if made {
                    println!("added id type {} (id {}), identifying", t.name, t.id);
                } else {
                    println!("id type {} (id {}) identifies a person", t.name, t.id);
                }
                Ok(())
            }
            IdTypeCommand::List => {
                for t in linkage::id_types(&mut store)? {
                    println!(
                        "{:>3}  {:<24} {}",
                        t.id,
                        t.name,
                        t.description.as_deref().unwrap_or("")
                    );
                }
                Ok(())
            }
        },
        LinkageCommand::Types { json } => {
            let types = linkage::id_type_counts(&mut store)?;
            if json {
                let doc: Vec<_> = types.iter().map(|t| t.as_json()).collect();
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
                return Ok(());
            }
            println!(
                "{:>3}  {:<24} {:>11} {:>9}  description",
                "id", "name", "identifiers", "subjects"
            );
            for t in &types {
                println!(
                    "{:>3}  {:<24} {:>11} {:>9}  {}",
                    t.id,
                    t.name,
                    t.identifiers,
                    t.subjects,
                    t.description.as_deref().unwrap_or("")
                );
            }
            Ok(())
        }
        LinkageCommand::Merge {
            canonical,
            alias,
            why,
            json,
        } => {
            let canonical_id = subject_of(&mut registry, &canonical)?;
            let alias_id = subject_of(&mut registry, &alias)?;
            let merged = merge_subjects(&mut registry, &mut store, canonical_id, alias_id, &why)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&merged.as_json()).unwrap_or_default()
                );
            } else {
                println!("{}", merged_line(&merged));
            }
            Ok(())
        }
        LinkageCommand::Show { code, why } => {
            let subject = subject_of(&mut registry, &code)?;
            let keys = Subkeys::derive(&registry.pseudonym_key()?);
            let shown = linkage::reveal(&mut store, &keys, subject, &actor(), why.as_deref())?;
            audit(
                &mut registry,
                nils_registry::audit::Action::LinkageReveal,
                serde_json::json!({ "subject": subject, "identifiers": shown.len() }),
                why.as_ref().map(|w| serde_json::json!({ "why": w })),
            )?;
            let merged_into = linkage::subjects_by_id(registry.store(), &[subject])?
                .into_iter()
                .next()
                .and_then(|s| s.merged_into);
            match merged_into {
                Some(into) => {
                    let into = linkage::subjects_by_id(registry.store(), &[into])?
                        .into_iter()
                        .next()
                        .map(|s| s.code)
                        .unwrap_or_else(|| format!("#{into}"));
                    println!("subject {code} (id {subject}), merged into {into}");
                }
                None => println!("subject {code} (id {subject})"),
            }
            if shown.is_empty() {
                println!("  no identifiers");
            }
            for r in &shown {
                println!(
                    "  {:<24} {}   (identity {}, from {})",
                    r.id_type,
                    if r.kept {
                        r.value.as_str()
                    } else {
                        "not kept; the subject's code stands for it"
                    },
                    r.identity_id,
                    r.source
                );
            }
            let links = linkage::linkages_of(&mut store, subject)?;
            if !links.is_empty() {
                let ids: Vec<i64> = links
                    .iter()
                    .flat_map(|l| [l.subject_a, l.subject_b])
                    .filter(|&id| id != subject)
                    .collect();
                let codes: std::collections::HashMap<i64, String> =
                    linkage::subjects_by_id(registry.store(), &ids)?
                        .into_iter()
                        .map(|s| (s.id, s.code))
                        .collect();
                let name = |id: i64| codes.get(&id).cloned().unwrap_or_else(|| format!("#{id}"));
                println!("linkages");
                for l in &links {
                    let (role, other) = if l.subject_a == subject {
                        ("canonical of", l.subject_b)
                    } else {
                        ("alias of", l.subject_a)
                    };
                    let state = match &l.reversed_at {
                        Some(at) => format!(
                            "reversed {at} by {}",
                            l.reversed_by.as_deref().unwrap_or("-")
                        ),
                        None => "open".to_string(),
                    };
                    println!(
                        "  {:>4}  {role} {}   {}   by {} at {}   {state}",
                        l.id,
                        name(other),
                        l.evidence,
                        l.actor.as_deref().unwrap_or("-"),
                        l.created_at
                    );
                }
            }
            Ok(())
        }
        LinkageCommand::Link { a, b, evidence } => {
            let subject_a = subject_of(&mut registry, &a)?;
            let subject_b = subject_of(&mut registry, &b)?;
            let id = linkage::link(&mut store, subject_a, subject_b, &evidence, &actor())?;
            audit(
                &mut registry,
                nils_registry::audit::Action::LinkageLink,
                serde_json::json!({ "linkage": id, "a": subject_a, "b": subject_b }),
                Some(serde_json::json!({ "evidence": evidence })),
            )?;
            println!("linked {b} to {a} (linkage {id})");
            // record 26 §6: a later link merges
            let merged =
                merge_subjects(&mut registry, &mut store, subject_a, subject_b, &evidence)?;
            println!("{}", merged_line(&merged));
            Ok(())
        }
        LinkageCommand::Unlink { id } => {
            if linkage::unlink(&mut store, id, &actor())? {
                audit(
                    &mut registry,
                    nils_registry::audit::Action::LinkageUnlink,
                    serde_json::json!({ "linkage": id }),
                    None,
                )?;
                println!("reversed linkage {id}");
                Ok(())
            } else {
                Err(fail(format!("no open linkage {id}")))
            }
        }
        LinkageCommand::Purge { subject, all, yes } => {
            purge(&mut registry, &mut store, subject.as_deref(), all, yes)
        }
    }
}

/// `nils linkage merge`, and the merge a link ends with (record 26 §6):
/// recorded as a `linkage-merge` job, adopting the queued row when a
/// worker runs it, and its report is the job's result.
fn merge_subjects(
    registry: &mut Registry,
    store: &mut Store,
    canonical: i64,
    alias: i64,
    why: &str,
) -> Result<nils_registry::merge::Merged, Exit> {
    use nils_registry::job::{self, Claim, State};
    let keys = Subkeys::derive(&registry.pseudonym_key()?);
    let job_id = job::claim(
        registry.store(),
        &Claim {
            kind: "linkage-merge",
            name: "merge",
            args: serde_json::json!({ "canonical": canonical, "alias": alias, "actor": actor() }),
        },
    )
    .map_err(|e| fail(e.to_string()))?;
    let merged = nils_registry::merge::merge(
        registry.store(),
        store,
        &keys,
        &nils_registry::merge::Ask {
            canonical,
            alias,
            why,
            actor: &actor(),
            job_id: Some(job_id),
            place_id: None,
        },
    );
    let merged = match merged {
        Ok(m) => m,
        Err(e) => {
            let _ = job::finish(
                registry.store(),
                job_id,
                State::Failed,
                Some(&e.to_string()),
            );
            return Err(fail(e.to_string()));
        }
    };
    // the merge is committed: a metadata read that fails here must not
    // leave its job running with no result, and the build below reads the
    // epoch again where it writes
    if let Err(e) = registry.refresh_meta() {
        eprintln!("nils: the registry's metadata was not read again after the merge: {e}");
    }
    // The merge dropped the sessions of both subjects; the one that is left
    // has them again before the job ends, whatever reads next. A build that
    // fails here does not undo a merge that is committed: it is said, and
    // the next question or page builds what is missing.
    if let Err(e) =
        session_schemes::rebuild_for(registry, &std::collections::BTreeSet::from([canonical]))
    {
        eprintln!("nils: the merged subject's sessions were not built again: {e}");
    }
    job::set_result(registry.store(), job_id, &merged.as_json())
        .map_err(|e| fail(e.to_string()))?;
    job::finish(registry.store(), job_id, State::Done, None).map_err(|e| fail(e.to_string()))?;
    Ok(merged)
}

fn merged_line(m: &nils_registry::merge::Merged) -> String {
    let moved: Vec<String> = m
        .moved
        .iter()
        .filter(|(_, n)| **n > 0)
        .map(|(t, n)| format!("{n} {t}"))
        .collect();
    format!(
        "merged {} into {}: {}{}{}",
        m.alias.code,
        m.canonical.code,
        if moved.is_empty() {
            "no rows to move".to_string()
        } else {
            moved.join(", ")
        },
        match (m.memberships_closed, m.memberships_dropped) {
            (0, 0) => String::new(),
            (n, 0) => format!("; {n} duplicate membership(s) closed"),
            (0, n) => format!("; {n} shared membership(s) dropped"),
            (c, d) => format!("; {c} duplicate membership(s) closed, {d} shared dropped"),
        },
        match m.provisional_closed {
            0 => String::new(),
            _ => "; the provisional item closed".to_string(),
        }
    )
}

/// `nils linkage purge`: what it would delete is said first, and nothing is
/// deleted without a yes, on the command line or at a terminal. The purge
/// is recorded as a job row, so that `custody` and the record agree. The
/// registry's subjects stay, and so does the read audit; a purged identifier
/// is filed again only when its file is parsed again (changed, or new), never
/// by a digest that finds the file unchanged.
fn purge(
    registry: &mut Registry,
    store: &mut Store,
    subject: Option<&str>,
    all: bool,
    yes: bool,
) -> Result<(), Exit> {
    let (target, id, what) = match (subject, all) {
        (Some(code), false) => {
            let id = subject_of(registry, code)?;
            let identities = linkage::identities_of_subjects(store, &[id])?.len();
            let linkages = linkage::linkages_of(store, id)?.len();
            (
                format!("subject {code}"),
                Some(id),
                format!(
                    "{identities} identifier(s) and {linkages} linkage(s), open or reversed, of subject {code}"
                ),
            )
        }
        (None, true) => {
            let h = linkage::holdings(store)?;
            (
                "every subject".to_string(),
                None,
                format!(
                    "{} identifier(s) of {} subject(s) and {} open linkage(s)",
                    h.identities, h.subjects, h.linkages
                ),
            )
        }
        _ => return Err(usage("purge takes --subject <code> or --all")),
    };
    if !yes
        && !confirm(&format!(
            "purge {what}? The read audit stays. Type yes to go on: "
        ))?
    {
        println!("nothing purged");
        return Ok(());
    }
    // record 55, ruling 35 (c): the door purges the same way
    let code = subject.map(str::to_string);
    let (purged, _) = crate::linkage_doors::purge_now(
        registry,
        store,
        &crate::linkage_doors::PurgeTarget {
            subject: code.zip(id),
        },
        &actor(),
    )
    .map_err(fail)?;
    println!(
        "purged {} identifier(s) and {} linkage(s) of {target}; the read audit and the registry's subjects stay, and a file parsed again files its identifier again (an unchanged file does not)",
        purged.identities, purged.linkages
    );
    Ok(())
}

/// A yes at a terminal; without one, a refusal that names `--yes`.
fn confirm(prompt: &str) -> Result<bool, Exit> {
    use std::io::{IsTerminal, Write as _};
    if !io::stdin().is_terminal() {
        return Err(usage("not at a terminal: add --yes to confirm"));
    }
    print!("{prompt}");
    io::stdout().flush().ok();
    let mut answer = String::new();
    io::stdin()
        .read_line(&mut answer)
        .map_err(|e| fail(format!("cannot read the answer: {e}")))?;
    Ok(answer.trim().eq_ignore_ascii_case("yes"))
}

/// `nils repair stack-axis`: every stack's row (its axes, its series and
/// the fingerprint columns it carries) held against its sources, with the
/// triggers that keep part of it, and all of it made again where a row
/// differs or a trigger is gone.
fn repair_stack_axis(home: &Home, dry_run: bool, json: bool) -> Result<(), Exit> {
    // opened as it is found: an ordinary open mends lost triggers before
    // anything else, and this is the command that says how they stood
    if !home.exists() {
        return Err(usage(format!(
            "no registry in {}; run nils init there, or point --registry or {REGISTRY_ENV} at one",
            home.dir().display()
        )));
    }
    let mut registry = home.open_as_found()?;
    let principal = actor();
    let store = registry.store();
    let found = nils_registry::stack_axis::verify(store)?;
    let rebuild = !dry_run && !found.agrees();
    if rebuild {
        store.begin()?;
        let done = (|| -> Result<(), nils_registry::store::Error> {
            nils_registry::stack_axis::rebuild(store)?;
            // an answer kept under the rows as they were is not this one
            nils_registry::home::next_epoch_in(store)?;
            nils_registry::audit::record_in(
                store,
                &nils_registry::audit::Entry {
                    principal: &principal,
                    action: nils_registry::audit::Action::RegistryRepair,
                    scope: serde_json::json!({"repair": "stack-axis"}),
                    policy: None,
                    job_id: None,
                    details: Some(serde_json::json!({
                        "missing": found.missing,
                        "extra": found.extra,
                        "different": found.different,
                        "triggers": found.triggers,
                        "triggers_missing": found.lost.missing,
                        "triggers_disabled": found.lost.disabled,
                        "triggers_astray": found.lost.astray,
                    })),
                },
            )?;
            Ok(())
        })();
        match done {
            Ok(()) => store.commit()?,
            Err(e) => {
                store.rollback().ok();
                return Err(fail(e.to_string()));
            }
        }
    }
    if json {
        let doc = serde_json::json!({
            "dry_run": dry_run,
            "agrees": found.agrees(),
            "stacks": found.stacks,
            "missing": found.missing,
            "extra": found.extra,
            "different": found.different,
            "triggers": found.triggers,
            "triggers_missing": found.lost.missing,
            "triggers_disabled": found.lost.disabled,
            "triggers_astray": found.lost.astray,
            "sample": found.sample,
            "rebuilt": rebuild,
        });
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    } else if found.agrees() {
        println!(
            "{} stacks have one row each, and every row says what its stack, its fingerprint and its axis rows say",
            found.stacks
        );
    } else {
        println!(
            "{} stacks have no row, {} rows are of a stack nothing else holds and {} say something else than their sources{}; {}",
            found.missing,
            found.extra,
            found.different,
            if found.triggers {
                String::new()
            } else {
                format!(
                    ", and of the triggers that keep a stack's series and fingerprint columns {}",
                    found.lost.in_words()
                )
            },
            if rebuild {
                "the triggers were set and every row was made again"
            } else {
                "nothing was written"
            }
        );
    }
    Ok(())
}

/// How many subjects `nils repair sessions` names on a terminal; `--json`
/// names every one.
const SESSIONLESS_SHOWN: usize = 20;

/// `nils repair sessions`: the subjects that hold a study a session is made
/// of and have no session under the default scheme, named, and their
/// sessions built. A dry run writes nothing.
fn repair_sessions(home: &Home, dry_run: bool, json: bool) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let principal = actor();
    let scheme = session::Scheme::default();
    let found = nils_session::without_sessions(registry.store(), &scheme)
        .map_err(|e| fail(e.to_string()))?;
    let mut built = None;
    let mut failed = None;
    if !dry_run && !found.is_empty() {
        let subjects = found.iter().map(|s| s.subject_id).collect();
        // A build under one scheme is committed before the next begins. A
        // kept scheme that cannot be built must not leave the default
        // scheme's sessions built with no account of them: what was built
        // is audited and said, and the failure ends the run after it.
        let done = session_schemes::rebuild_each(&mut registry, &subjects).map_err(fail)?;
        let sessions = done.sessions;
        failed = done.failed;
        let store = registry.store();
        store.begin()?;
        let moved = done.wrote;
        let failure = failed.clone();
        let done = (|| -> Result<(), nils_registry::store::Error> {
            // an answer kept while these subjects had no session is not
            // this one: the builds moved the epoch with their rows, and
            // where none wrote it moves here
            if !moved {
                nils_registry::home::next_epoch_in(store)?;
            }
            nils_registry::audit::record_in(
                store,
                &nils_registry::audit::Entry {
                    principal: &principal,
                    action: nils_registry::audit::Action::RegistryRepair,
                    scope: serde_json::json!({"repair": "sessions"}),
                    policy: None,
                    job_id: None,
                    details: Some(match &failure {
                        None => serde_json::json!({
                            "subjects": found.len(),
                            "sessions": sessions,
                        }),
                        Some(why) => serde_json::json!({
                            "subjects": found.len(),
                            "sessions": sessions,
                            "failed": why,
                        }),
                    }),
                },
            )?;
            Ok(())
        })();
        match done {
            Ok(()) => store.commit()?,
            Err(e) => {
                store.rollback().ok();
                return Err(fail(e.to_string()));
            }
        }
        registry.refresh_meta()?;
        built = Some(sessions);
    }
    // said after what was built: the sessions of the schemes that did build
    // are there and audited, and the run still ends as a failure
    let ended = |failed: Option<String>| match failed {
        Some(why) => Err(fail(format!(
            "the sessions were built under the default scheme and not under every kept one: {why}"
        ))),
        None => Ok(()),
    };
    if json {
        let mut doc = serde_json::json!({
            "dry_run": dry_run,
            "scheme_digest": scheme.digest(),
            "window_days": scheme.window_days,
            "without_sessions": found.len(),
            "subjects": found
                .iter()
                .map(|s| serde_json::json!({"code": s.code, "studies": s.studies}))
                .collect::<Vec<_>>(),
            "built": built.is_some(),
            "sessions": built,
        });
        if let Some(why) = &failed {
            doc["failed"] = serde_json::json!(why);
        }
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        return ended(failed);
    }
    if found.is_empty() {
        println!("every subject that holds a dated study with series has its sessions");
        return Ok(());
    }
    println!(
        "{} {} a dated study with series and no session under the default scheme; {}",
        found.len(),
        if found.len() == 1 {
            "subject holds"
        } else {
            "subjects hold"
        },
        match built {
            Some(n) => format!("{n} {} built", counted("sessions", n as u64)),
            None => "nothing was written".to_string(),
        }
    );
    for s in found.iter().take(SESSIONLESS_SHOWN) {
        println!(
            "  {}  {} {}",
            s.code,
            s.studies,
            counted("studies", s.studies as u64)
        );
    }
    if found.len() > SESSIONLESS_SHOWN {
        println!(
            "  and {} more; --json names every one",
            found.len() - SESSIONLESS_SHOWN
        );
    }
    ended(failed)
}

/// `nils repair axis-values`: every row, decision and staged answer that
/// holds a value in another spelling than the one the pack stores, counted
/// by axis, and with `--apply` written in the stored form
/// (`nils_registry::spelling`).
fn repair_axis_values(
    home: &Home,
    apply: bool,
    pack: &str,
    given_dir: Option<PathBuf>,
    json: bool,
) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let dir = pack_dir(home, given_dir)?;
    let pack = ask_cli::load_pack(&dir, pack)?;
    let spellings = spelling::of(&pack);
    let principal = actor();
    let store = registry.store();
    let (found, done) = if apply {
        store.begin()?;
        let done = (|| -> Result<_, nils_registry::store::Error> {
            let (found, done) = nils_registry::spelling::repair(store, &spellings)?;
            if done != nils_registry::spelling::Repaired::default() {
                // an answer kept under the rows as they were is not this one
                nils_registry::home::next_epoch_in(store)?;
                nils_registry::audit::record_in(
                    store,
                    &nils_registry::audit::Entry {
                        principal: &principal,
                        action: nils_registry::audit::Action::RegistryRepair,
                        scope: serde_json::json!({"repair": "axis-values", "pack": pack.id()}),
                        policy: None,
                        job_id: None,
                        details: Some(serde_json::json!({
                            "found": found.as_json(),
                            "written": done.as_json(),
                        })),
                    },
                )?;
            }
            Ok((found, done))
        })();
        match done {
            Ok((found, done)) => {
                store.commit()?;
                (found, Some(done))
            }
            Err(e) => {
                store.rollback().ok();
                return Err(fail(e.to_string()));
            }
        }
    } else {
        (nils_registry::spelling::find(store, &spellings)?, None)
    };
    if json {
        let mut doc = found.as_json();
        doc["pack"] = pack.id().into();
        doc["applied"] = apply.into();
        if let Some(done) = &done {
            doc["written"] = done.as_json();
        }
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        return Ok(());
    }
    if found.clean() {
        println!(
            "nils repair axis-values   every row and decision holds the spelling {} stores",
            pack.id()
        );
        return Ok(());
    }
    println!(
        "nils repair axis-values   held in another spelling than {} stores:",
        pack.id()
    );
    let line = |what: &str, s: &nils_registry::spelling::Stray| {
        println!(
            "  {:<13} {:<16} {:<22} -> {:<22} {:>9}{}",
            what,
            s.axis,
            s.text,
            s.stored,
            s.open,
            if s.sealed > 0 {
                format!("   and {} sealed, left as they are", s.sealed)
            } else {
                String::new()
            }
        );
    };
    for s in &found.rows {
        line("rows", s);
    }
    for s in &found.decisions {
        line("decisions", s);
    }
    for s in &found.in_view {
        line("rules in view", s);
    }
    if found.staged > 0 {
        println!(
            "  {} of the decisions are staged answers not yet committed",
            found.staged
        );
    }
    if found.label_sets > 0 {
        println!(
            "  {} label set(s) of these axes are files under a digest and keep the spelling they were written with",
            found.label_sets
        );
    }
    if found.pick_rules > 0 {
        println!(
            "  {} saved version(s) of main-scan rules name a kind by a technique's other spelling",
            found.pick_rules
        );
    }
    match done {
        Some(done) => println!(
            "  wrote the stored form in {} row(s) ({} more removed, their stack holding it already), {} decision(s), {} rules-in-view and {} saved version(s) of main-scan rules; {}",
            done.rows,
            done.rows_merged,
            done.decisions,
            done.in_view,
            done.pick_rules,
            if done.rebuilt {
                "every stack's row of stack_axis was made again".to_string()
            } else {
                format!(
                    "{} stack(s)' rows of stack_axis were made again",
                    done.stacks
                )
            }
        ),
        None => println!("  nothing was written; --apply writes the stored form"),
    }
    Ok(())
}

/// `nils quarantine list`: the paths a digest refused, with the class and
/// the detail, joined to the root of their source.
fn repair_command(home: &Home, command: RepairCommand) -> Result<(), Exit> {
    let (dry_run, json) = match command {
        RepairCommand::EmptyStacks { dry_run, json } => (dry_run, json),
        RepairCommand::SealedReview { dry_run, json } => {
            return repair_sealed_review(home, dry_run, json);
        }
        RepairCommand::StackAxis { dry_run, json } => {
            return repair_stack_axis(home, dry_run, json);
        }
        RepairCommand::Sessions { dry_run, json } => {
            return repair_sessions(home, dry_run, json);
        }
        RepairCommand::AxisValues {
            apply,
            pack,
            pack_dir,
            json,
        } => {
            return repair_axis_values(home, apply, &pack, pack_dir, json);
        }
    };
    let mut registry = open(home)?;
    let principal = actor();
    let store = registry.store();
    store.begin().map_err(|e| fail(e.to_string()))?;
    let done = (|| -> Result<nils_registry::empty::Swept, nils_registry::store::Error> {
        let swept = nils_registry::empty::sweep(store, None, dry_run)?;
        if !dry_run && swept.stacks + swept.series > 0 {
            nils_registry::audit::record_in(
                store,
                &nils_registry::audit::Entry {
                    principal: &principal,
                    action: nils_registry::audit::Action::RegistryRepair,
                    scope: serde_json::json!({"repair": "empty-stacks"}),
                    policy: None,
                    job_id: None,
                    details: Some(serde_json::json!({
                        "stacks_removed": swept.stacks,
                        "series_removed": swept.series,
                        "stacks_kept": swept.kept_stacks.len(),
                        "series_kept": swept.kept_series.len(),
                    })),
                },
            )?;
        }
        Ok(swept)
    })();
    let swept = match done {
        Ok(s) if !dry_run => {
            store.commit().map_err(|e| fail(e.to_string()))?;
            s
        }
        Ok(s) => {
            store.rollback().ok();
            s
        }
        Err(e) => {
            store.rollback().ok();
            return Err(fail(e.to_string()));
        }
    };
    if json {
        let mut doc = swept.as_json();
        doc["dry_run"] = dry_run.into();
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        return Ok(());
    }
    let verb = if dry_run { "would remove" } else { "removed" };
    println!(
        "nils repair empty-stacks   {verb} {} stack(s) and {} series that hold no instance",
        swept.stacks, swept.series
    );
    for (id, why) in &swept.kept_stacks {
        println!("  kept stack {id}: {why}");
    }
    for (id, why) in &swept.kept_series {
        println!("  kept series {id}: {why}");
    }
    Ok(())
}

/// `nils repair sealed-review`: the open review items on stacks of a sample
/// sealed now closed as superseded, in one transaction with one
/// `registry.repair` audit row naming every item it closed.
fn repair_sealed_review(home: &Home, dry_run: bool, json: bool) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let principal = actor();
    let store = registry.store();
    store.begin().map_err(|e| fail(e.to_string()))?;
    let done = (|| -> Result<nils_registry::review::SealedSwept, nils_registry::store::Error> {
        let swept = nils_registry::review::close_sealed_items(store, dry_run)?;
        if !dry_run && !swept.closed.is_empty() {
            nils_registry::audit::record_in(
                store,
                &nils_registry::audit::Entry {
                    principal: &principal,
                    action: nils_registry::audit::Action::RegistryRepair,
                    scope: serde_json::json!({"repair": "sealed-review"}),
                    policy: None,
                    job_id: None,
                    details: Some(serde_json::json!({
                        "items_closed": swept.closed.len(),
                        "item_ids": swept.closed,
                        "status": "superseded",
                        "kept_for_campaigns": swept.kept_for_campaigns.len(),
                    })),
                },
            )?;
        }
        Ok(swept)
    })();
    let swept = match done {
        Ok(s) if !dry_run => {
            store.commit().map_err(|e| fail(e.to_string()))?;
            s
        }
        Ok(s) => {
            store.rollback().ok();
            s
        }
        Err(e) => {
            store.rollback().ok();
            return Err(fail(e.to_string()));
        }
    };
    if json {
        let mut doc = swept.as_json();
        doc["dry_run"] = dry_run.into();
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        return Ok(());
    }
    let verb = if dry_run { "would close" } else { "closed" };
    println!(
        "nils repair sealed-review   {verb} {} open review item(s) about stacks of a sample sealed now",
        swept.closed.len()
    );
    if !swept.kept_for_campaigns.is_empty() {
        println!(
            "  kept {} item(s) a reading campaign holds",
            swept.kept_for_campaigns.len()
        );
    }
    Ok(())
}

fn quarantine_command(home: &Home, command: QuarantineCommand) -> Result<(), Exit> {
    let QuarantineCommand::List { batch, class, json } = command;
    let mut registry = open(home)?;
    let doc = quarantine_doc(&mut registry, batch, class.as_deref(), None)?;
    let files: Vec<serde_json::Value> = doc["files"].as_array().cloned().unwrap_or_default();
    if json {
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        return Ok(());
    }
    println!(
        "nils quarantine   registry {}   {} file(s){}{}",
        home.dir().display(),
        files.len(),
        batch.map(|b| format!("   batch {b}")).unwrap_or_default(),
        class.map(|c| format!("   class {c}")).unwrap_or_default()
    );
    // record 37 S9: what was set aside, by kind, before the paths
    if let Some(kinds) = doc["kinds"].as_array().filter(|k| !k.is_empty()) {
        println!(
            "  set aside   {}",
            kinds
                .iter()
                .map(|k| format!("{} {}", s(&k["kind"]), k["count"]))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if !files.is_empty() {
        println!("  {:>5}  {:<14} {:<22} path", "batch", "class", "kind");
    }
    for f in &files {
        let detail = match f["detail"].as_str() {
            Some(d) if !d.is_empty() => format!("   ({d})"),
            _ => String::new(),
        };
        println!(
            "  {:>5}  {:<14} {:<22} {}{detail}",
            n_i64(&f["batch_id"]),
            s(&f["class"]),
            f["kind"].as_str().unwrap_or("-"),
            s(&f["path"])
        );
    }
    Ok(())
}

/// `nils review list | show`: the rows of `review_item`.
/// Record 45 R5: a `classify.asked` item from a file, the fixture of what
/// wave 44 writes.
fn review_asked(
    home: &Home,
    stack: i64,
    evidence: &std::path::Path,
    pack: &str,
    pack_dir: Option<std::path::PathBuf>,
) -> Result<(), Exit> {
    let text = std::fs::read_to_string(evidence)
        .map_err(|e| usage(format!("{}: {e}", evidence.display())))?;
    let doc: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| usage(format!("{}: {e}", evidence.display())))?;
    let axes: Vec<String> = doc["axes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str().map(str::to_string))
        .collect();
    // A fixture writer: it supersedes the stack's open item and raises one
    // a person can answer, so it runs only where an operator marked the
    // registry as a fixture's, and the item says it is one.
    if std::env::var("NILS_FIXTURES").ok().as_deref() != Some("1") {
        return Err(usage(
            "nils review asked writes a fixture's classify.asked item; it runs only with NILS_FIXTURES=1, on a registry kept for fixtures",
        ));
    }
    if axes.is_empty() {
        return Err(usage("the evidence names no axes"));
    }
    let loaded = crate::pack_dir(home, pack_dir)
        .ok()
        .and_then(|d| nils_pack::load(&d.join(pack), None).ok())
        .ok_or_else(|| {
            usage(format!(
                "no pack {pack} here: the fixture is held to the pack's legal combinations; pass --pack-dir DIR"
            ))
        })?;
    let constraints =
        nils_pack::legal::constraints(&loaded, &axes, &std::collections::BTreeMap::new())
            .map_err(usage)?;
    let mut doc = doc;
    doc["fixture"] = serde_json::json!(true);
    let mut registry = open(home)?;
    let id = nils_registry::asked::raise(registry.store(), stack, &doc, Some(&constraints), None)
        .map_err(|e| usage(e.to_string()))?;
    println!(
        "{}",
        serde_json::json!({"review_item": id, "kind": nils_registry::asked::KIND, "stack": stack, "checked_against_pack": true, "fixture": true})
    );
    Ok(())
}

fn review_command(home: &Home, command: ReviewCommand) -> Result<(), Exit> {
    let command = match command {
        ReviewCommand::Asked {
            stack,
            evidence,
            pack,
            pack_dir,
        } => return review_asked(home, stack, &evidence, &pack, pack_dir),
        // UX round 1: what models proposed, per model and axis, and a
        // campaign of what one left below its threshold
        ReviewCommand::Proposals { run, dataset, json } => {
            return crate::proposal_doors::list_verb(
                &mut open(home)?,
                run,
                dataset.as_deref(),
                json,
            );
        }
        ReviewCommand::ProposalsCampaign {
            model,
            axis,
            name,
            limit,
            order,
            seed,
            run,
            dataset,
            pack_dir,
            pack,
            json,
        } => {
            return crate::proposal_doors::campaign_verb(
                home,
                &mut open(home)?,
                &model,
                &axis,
                name.as_deref(),
                limit,
                &order,
                seed,
                run,
                dataset.as_deref(),
                pack_dir,
                &pack,
                json,
            );
        }
        // UX round 5: a model's proposals as a grid, accepted in one move,
        // and the re-sort a door queues as a job
        ReviewCommand::ProposalsScans {
            model,
            axis,
            value,
            min,
            max,
            run,
            dataset,
            page,
            size,
            json,
        } => {
            return crate::proposal_grid::scans_verb(
                &mut open(home)?,
                &model,
                &axis,
                value.as_deref(),
                min.as_deref(),
                max.as_deref(),
                run,
                dataset.as_deref(),
                page,
                size,
                json,
            );
        }
        ReviewCommand::ProposalsAccept {
            model,
            axis,
            value,
            min,
            max,
            run,
            dataset,
            seen,
            except,
            correct,
            why,
            pack_dir,
            pack,
            json,
        } => {
            return crate::proposal_grid::accept_verb(
                home,
                &mut open(home)?,
                &model,
                &axis,
                &value,
                min.as_deref(),
                max.as_deref(),
                run,
                dataset.as_deref(),
                seen,
                except,
                &correct,
                why.as_deref(),
                pack_dir,
                &pack,
                json,
            );
        }
        ReviewCommand::ProposalsAcceptBand {
            model,
            axis,
            value,
            min,
            max,
            run,
            dataset,
            count,
            except,
            correct,
            why,
            who,
            pack_dir,
            pack,
            no_wait,
            json,
        } => {
            return crate::proposal_grid::accept_band_verb(
                home,
                &mut open(home)?,
                crate::proposal_grid::BandArgs {
                    model: &model,
                    axis: &axis,
                    value: value.as_deref(),
                    min: min.as_deref(),
                    max: max.as_deref(),
                    run,
                    dataset: dataset.as_deref(),
                    count,
                    except,
                    correct: &correct,
                    why: why.as_deref(),
                    who: who.as_deref(),
                    pack_dir,
                    pack_name: &pack,
                    no_wait,
                    json_out: json,
                },
            );
        }
        ReviewCommand::Resort {
            decisions,
            who,
            pack_dir,
        } => {
            let decisions = crate::resort_job::decision_ids(&decisions).map_err(usage)?;
            let dir = crate::pack_dir(home, pack_dir).ok();
            return crate::resort_job::run_verb(
                &mut open(home)?,
                dir.as_deref(),
                who.as_deref().unwrap_or("a person"),
                &decisions,
            );
        }
        other => other,
    };
    let mut registry = open(home)?;
    let store = registry.store();
    let d = store.dialect();
    let columns = format!(
        "id, kind, scope, status, actor, {}, {}, {}, {}, {}, members, group_key, accepted_by",
        text_of(store, "review_item", "created_at"),
        text_of(store, "review_item", "decided_at"),
        text_of(store, "review_item", "ref"),
        text_of(store, "review_item", "evidence"),
        text_of(store, "review_item", "decision"),
    );
    let item_of = |r: &nils_registry::Row| -> Result<serde_json::Value, nils_registry::Error> {
        let json = |i: usize| -> Result<serde_json::Value, nils_registry::Error> {
            Ok(r.opt_text(i)?
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or(serde_json::Value::Null))
        };
        Ok(serde_json::json!({
            "id": r.int(0)?,
            "kind": r.text(1)?,
            "scope": r.text(2)?,
            "status": r.text(3)?,
            "actor": r.opt_text(4)?,
            "created_at": r.opt_text(5)?,
            "decided_at": r.opt_text(6)?,
            "ref": json(7)?,
            "evidence": json(8)?,
            "decision": json(9)?,
            "members": r.opt_int(10)?,
            "group_key": r.opt_text(11)?,
            "accepted_by": r.opt_text(12)?,
        }))
    };
    match command {
        ReviewCommand::List { kind, status, json } => {
            let mut sql = format!(
                "SELECT {columns} FROM {} WHERE 1 = 1",
                store.qualified("review_item")
            );
            let mut params = Vec::new();
            if let Some(k) = &kind {
                params.push(Param::from(k.as_str()));
                sql.push_str(&format!(
                    " AND kind = {}",
                    d.param(params.len(), Type::Text)
                ));
            }
            if let Some(st) = &status {
                params.push(Param::from(st.as_str()));
                sql.push_str(&format!(
                    " AND status = {}",
                    d.param(params.len(), Type::Text)
                ));
            }
            sql.push_str(" ORDER BY id");
            let mut items: Vec<serde_json::Value> = store
                .query(&sql, &params)?
                .iter()
                .map(item_of)
                .collect::<Result<_, nils_registry::Error>>()?;
            // record 48, D1 of the move: an item about a stack of a sample
            // sealed now is not listed without --unsealed-access
            let withheld = sealed::withhold_review(store, &mut items, sealed::keyboard_reads())
                .map_err(|e| fail(e.to_string()))?;
            if withheld > 0 {
                eprintln!(
                    "nils review: {withheld} item(s) about stacks of a sealed certification sample left out (record 48)"
                );
            }
            if json {
                let doc = serde_json::json!({ "count": items.len(), "items": items });
                println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
                return Ok(());
            }
            println!(
                "nils review   registry {}   {} item(s){}{}",
                home.dir().display(),
                items.len(),
                kind.map(|k| format!("   kind {k}")).unwrap_or_default(),
                status
                    .map(|st| format!("   status {st}"))
                    .unwrap_or_default()
            );
            if !items.is_empty() {
                println!(
                    "  {:>4}  {:<20} {:<10} {:<8} {:<21} about",
                    "id", "kind", "status", "scope", "created"
                );
            }
            for it in &items {
                println!(
                    "  {:>4}  {:<20} {:<10} {:<8} {:<21} {}",
                    n_i64(&it["id"]),
                    s(&it["kind"]),
                    s(&it["status"]),
                    s(&it["scope"]),
                    s(&it["created_at"]),
                    about(it)
                );
            }
            Ok(())
        }
        ReviewCommand::Apply(args) | ReviewCommand::Decide(args) => {
            drop(columns);
            keyboard_item(&mut registry, args.id)?;
            keyboard_not_held(&mut registry, args.id)?;
            review_decide(home, &mut registry, args)
        }
        ReviewCommand::Commit {
            id,
            all,
            min_confidence,
            campaign,
            model,
            axis,
            from,
            to,
            stacks,
            run,
            dataset,
            pack,
            pack_dir,
            anyway,
            no_wait,
        } => {
            drop(columns);
            if min_confidence.is_some()
                || campaign.is_some()
                || model.is_some()
                || axis.is_some()
                || stacks.is_some()
                || run.is_some()
                || dataset.is_some()
            {
                let campaign = match campaign {
                    Some(w) => Some(
                        nils_registry::campaign::find(registry.store(), &w)
                            .map_err(|e| usage(e.to_string()))?
                            .id,
                    ),
                    None => None,
                };
                // review round, 2026-12-10: one run's staged items, the
                // scans one dataset holds
                let within =
                    crate::proposal_doors::within_verb(&mut registry, run, dataset.as_deref())?;
                let done = nils_registry::review::commit_where(
                    &mut registry,
                    &nils_registry::review::CommitFilter {
                        min_confidence,
                        campaign,
                        model,
                        names: crate::campaigns::value_names(
                            crate::pack_dir(home, pack_dir.clone())
                                .ok()
                                .and_then(|d| nils_pack::load(&d.join(&pack), None).ok())
                                .as_ref(),
                            axis.as_deref(),
                        ),
                        axis,
                        from,
                        to,
                        stacks,
                        run: within.run,
                        dataset: within.dataset,
                    },
                    anyway,
                    &actor(),
                    actor_kind(),
                )
                .map_err(|e| fail(e.to_string()))?;
                if done.left_out_sealed > 0 {
                    eprintln!(
                        "nils review commit: {} stack(s) of a sealed certification sample left out (record 48)",
                        done.left_out_sealed
                    );
                }
                if done.left_held > 0 {
                    eprintln!(
                        "nils review commit: {} decision(s) on an axis an open campaign asks left staged until it closes",
                        done.left_held
                    );
                }
                println!(
                    "committed {} decision(s), {} item(s) accepted; {} left staged{}",
                    done.decisions.len(),
                    done.items,
                    done.left,
                    if done.split.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; part of group decision(s) {} committed stack by stack",
                            done.split
                                .iter()
                                .map(i64::to_string)
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }
                );
                resort_after_commit(&mut registry, home, pack_dir, &done.decisions, no_wait)?;
                return Ok(());
            }
            if id.is_none() && !all {
                return Err(usage(
                    "name a decision to commit, --all, or a filter (--min-confidence, --campaign, --model, --axis with --from and --to, --stacks, --run, --dataset)",
                ));
            }
            let done =
                nils_registry::review::commit_as(&mut registry, id, anyway, &actor(), actor_kind())
                    .map_err(|e| fail(e.to_string()))?;
            if done.left_out_sealed > 0 {
                eprintln!(
                    "nils review commit: {} decision(s) reaching a sealed certification sample left staged (record 48)",
                    done.left_out_sealed
                );
            }
            if done.left_held > 0 {
                eprintln!(
                    "nils review commit: {} decision(s) on an axis an open campaign asks left staged until it closes",
                    done.left_held
                );
            }
            println!(
                "committed {} decision(s), {} item(s) accepted",
                done.decisions.len(),
                done.items
            );
            resort_after_commit(&mut registry, home, pack_dir, &done.decisions, no_wait)?;
            Ok(())
        }
        ReviewCommand::Withdraw { id } => {
            drop(columns);
            let reopened =
                nils_registry::review::withdraw_as(&mut registry, id, &actor(), actor_kind())
                    .map_err(|e| fail(e.to_string()))?;
            println!("withdrew decision {id}; {reopened} item(s) open again");
            Ok(())
        }
        ReviewCommand::Accept {
            id,
            why,
            seen,
            json,
        } => {
            drop(columns);
            keyboard_item(&mut registry, id)?;
            keyboard_not_held(&mut registry, id)?;
            review_accept(&mut registry, id, why, seen, json)
        }
        ReviewCommand::Asked { .. }
        | ReviewCommand::Proposals { .. }
        | ReviewCommand::ProposalsCampaign { .. }
        | ReviewCommand::ProposalsScans { .. }
        | ReviewCommand::ProposalsAccept { .. }
        | ReviewCommand::ProposalsAcceptBand { .. }
        | ReviewCommand::Resort { .. } => {
            unreachable!("answered before the registry opened")
        }
        ReviewCommand::Show { id, json } => {
            let sql = format!(
                "SELECT {columns} FROM {} WHERE id = {}",
                store.qualified("review_item"),
                d.param(1, Type::Int)
            );
            let row = store
                .query_opt(&sql, &[Param::Int(id)])?
                .ok_or_else(|| fail(format!("no review item {id}")))?;
            let mut one = vec![item_of(&row)?];
            // record 48, D1 of the move: an item about a stack of a sample
            // sealed now is not shown without --unsealed-access
            sealed::withhold_review(store, &mut one, sealed::keyboard_reads())
                .map_err(|e| fail(e.to_string()))?;
            let item = one
                .pop()
                .ok_or_else(|| usage(sealed::refusal(&format!("review item {id}"))))?;
            let hidden: std::collections::BTreeSet<i64> = if sealed::keyboard_reads() {
                Default::default()
            } else {
                let stacks: Vec<i64> = nils_registry::review::members(store, id)
                    .map_err(|e| fail(e.to_string()))?
                    .iter()
                    .map(|m| m.stack_id)
                    .collect();
                sealed::now(store, &stacks).map_err(|e| fail(e.to_string()))?
            };
            // A group's members in full, in both forms: the stacks the item
            // is about are what a person or a script came for, and a count or
            // the first twenty of them answers neither.
            let members = match s(&item["scope"]) == "group" {
                true => {
                    let mut members = nils_registry::review::members(store, id)
                        .map_err(|e| fail(e.to_string()))?;
                    members.retain(|m| !hidden.contains(&m.stack_id));
                    Some(members)
                }
                false => None,
            };
            if json {
                let mut item = item;
                if let Some(members) = &members {
                    item["member_stacks"] = members
                        .iter()
                        .map(|m| {
                            serde_json::json!({
                                "stack_id": m.stack_id,
                                "evidence": m.evidence,
                                "decided_at": m.decided_at,
                            })
                        })
                        .collect();
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&item).unwrap_or_default()
                );
                return Ok(());
            }
            println!(
                "review item {id}   {}   {}",
                s(&item["kind"]),
                s(&item["status"])
            );
            println!("  scope      {}", s(&item["scope"]));
            println!("  about      {}", about(&item));
            println!("  created    {}", s(&item["created_at"]));
            println!("  ref        {}", item["ref"]);
            println!("  evidence   {}", item["evidence"]);
            if let Some(members) = &members {
                let decided = members.iter().filter(|m| m.decided_at.is_some()).count();
                println!(
                    "  members    {} stack(s), {} decided: {}",
                    members.len(),
                    decided,
                    members
                        .iter()
                        .map(|m| m.stack_id.to_string())
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            }
            if !item["decided_at"].is_null() {
                println!(
                    "  decided    {} by {}   {}",
                    s(&item["decided_at"]),
                    s(&item["actor"]),
                    item["decision"]
                );
            }
            Ok(())
        }
    }
}

/// Record 48, D1 of the move: a review item about a stack of a sample sealed
/// now is not answered at the keyboard without `--unsealed-access`.
fn keyboard_item(registry: &mut Registry, id: i64) -> Result<(), Exit> {
    if sealed::keyboard_reads() {
        return Ok(());
    }
    let Some(item) =
        nils_registry::review::item(registry.store(), id).map_err(|e| fail(e.to_string()))?
    else {
        return Ok(());
    };
    let mut one =
        vec![serde_json::json!({"id": item.id, "scope": item.scope, "ref": item.reference})];
    if sealed::withhold_review(registry.store(), &mut one, false)
        .map_err(|e| fail(e.to_string()))?
        > 0
    {
        return Err(usage(sealed::refusal(&format!("review item {id}"))));
    }
    Ok(())
}

/// Record 51 R3: a review item an open campaign holds is answered in the
/// campaign and closed by its close; the keyboard's apply and accept refuse
/// it in the door's words before anything is written.
fn keyboard_not_held(registry: &mut Registry, id: i64) -> Result<(), Exit> {
    match nils_registry::campaign::holder(registry.store(), id).map_err(|e| fail(e.to_string()))? {
        Some((campaign, name)) => Err(usage(held_words(id, campaign, &name))),
        None => Ok(()),
    }
}

/// How a door and the keyboard refuse an item a campaign holds.
pub(crate) fn held_words(id: i64, campaign: i64, name: &str) -> String {
    format!(
        "review item {id} is asked by campaign {name} ({campaign}), which answers it and closes it; answer it there"
    )
}

/// `nils review decide`: a person's answer to one item.
///
/// The answer is written twice on purpose. The `decision` row is what the
/// classifier reads on every later run, so the judgement outlives the pack
/// version that prompted it; the review item is closed with the same words,
/// so the queue shrinks by exactly what was answered. A decision that
/// replaces an earlier one on the same axis withdraws it rather than
/// overwriting it: nothing a person said is deleted.
/// `nils review accept` (Wave 4a section 9.2 and 13.4): "the machine was
/// right and I checked" sets `accepted_by` and `accepted_at` on the item
/// and writes no decision row, because that would inflate the count of
/// human-authored values. Its own home, its own count.
///
/// Record 51 R1 and R2: on a `pick.border` item it is a decision all the
/// same, the person's pick of what the run picked (or of nothing, where the
/// run picked nothing), written through the one person's-pick writer so it
/// stands through later runs until a person withdraws it.
fn review_accept(
    registry: &mut Registry,
    id: i64,
    why: Option<String>,
    seen: Option<i64>,
    json: bool,
) -> Result<(), Exit> {
    let who = actor();
    let done = review_accept_as(registry, id, why, &who, actor_kind(), seen.map(Some))
        .map_err(|e| e.into_exit())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&done.to_json()).unwrap_or_default()
        );
        return Ok(());
    }
    match &done.pick {
        None => println!("review item {id} acknowledged by {who}; no decision was written"),
        Some(p) if p.stacks.is_empty() => println!(
            "review item {id} kept by {who}: pick {}, no stack stands for the {} of the occasion on {}, by a person",
            p.id, p.role, p.session_day
        ),
        Some(p) => println!(
            "review item {id} kept by {who}: pick {}, the run's {} of the occasion on {} ({}), now a person's",
            p.id,
            p.role,
            p.session_day,
            p.stacks
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
    Ok(())
}

/// What an accept did: nothing but the acknowledgement, or, on a
/// `pick.border` item, a person's pick (record 51 R1).
pub(crate) struct Accepted {
    pub(crate) id: i64,
    pub(crate) who: String,
    pub(crate) pick: Option<nils_classify::picking::PersonPicked>,
}

impl Accepted {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "review_item": self.id, "accepted_by": self.who,
            "pick": self.pick.as_ref().map(|p| serde_json::to_value(p).unwrap_or_default()),
        })
    }
}

/// Why an accept was not written: in the caller's words (a refusal) or
/// not (the store).
pub(crate) enum AcceptError {
    /// No such item: a 404 at the door.
    Missing(String),
    Refused(String),
    /// A pick is a person's: an agent or a model does not keep one.
    Forbidden(String),
    Failed(String),
}

impl AcceptError {
    fn into_exit(self) -> Exit {
        match self {
            AcceptError::Missing(m) | AcceptError::Refused(m) | AcceptError::Forbidden(m) => {
                usage(m)
            }
            AcceptError::Failed(m) => fail(m),
        }
    }
}

impl From<nils_registry::Error> for AcceptError {
    fn from(e: nils_registry::Error) -> Self {
        AcceptError::Failed(e.to_string())
    }
}

/// The acknowledgement by a named principal, which is how the door does it.
pub(crate) fn review_accept_as(
    registry: &mut Registry,
    id: i64,
    why: Option<String>,
    who: &str,
    author_kind: &str,
    seen: Option<Option<i64>>,
) -> Result<Accepted, AcceptError> {
    let who = who.to_string();
    let now = nils_registry::time::now_iso();
    let store = registry.store();
    let d = store.dialect();
    let sql = format!(
        "SELECT status, kind FROM {} WHERE id = {}",
        store.qualified("review_item"),
        d.param(1, Type::Int)
    );
    let Some(row) = store.query_opt(&sql, &[Param::Int(id)])? else {
        return Err(AcceptError::Missing(format!("no review item {id}")));
    };
    let status = row.text(0)?.to_string();
    let kind = row.text(1)?.to_string();
    if status != "open" {
        return Err(AcceptError::Refused(format!(
            "review item {id} is already {status}"
        )));
    }
    // record 51 R1: keeping the run's pick is a person's pick of it, which
    // closes the item as accepted and marks who accepted it
    let pick = if kind == nils_registry::review::PICK_BORDER_KIND {
        if author_kind != "person" {
            return Err(AcceptError::Forbidden(format!(
                "keeping the run's pick on review item {id} writes a person's pick, and {} acting for {who} does not write one",
                nils_registry::a_or_an(author_kind)
            )));
        }
        Some(
            nils_classify::picking::keep(registry, id, &who, why.as_deref(), seen).map_err(
                |e| match e {
                    nils_classify::picking::PersonError::Refused(m) => AcceptError::Refused(m),
                    other => AcceptError::Failed(other.to_string()),
                },
            )?,
        )
    } else {
        if matches!(seen, Some(Some(_))) {
            return Err(AcceptError::Refused(format!(
                "review item {id} is a {kind}; only a pick.border item names the run's pick it keeps"
            )));
        }
        let store = registry.store();
        let close = format!(
            "UPDATE {} SET status = 'accepted', accepted_by = {}, accepted_at = {} WHERE id = {}",
            store.qualified("review_item"),
            d.param(1, Type::Text),
            d.param(2, Type::Timestamp),
            d.param(3, Type::Int),
        );
        store.execute(
            &close,
            &[
                Param::from(who.as_str()),
                Param::from(now.as_str()),
                Param::Int(id),
            ],
        )?;
        None
    };
    audit(
        registry,
        nils_registry::audit::Action::ReviewAccept,
        serde_json::json!({
            "review_item": id, "kind": kind, "pick": pick.as_ref().map(|p| p.id),
        }),
        why.as_ref().map(|w| serde_json::json!({ "why": w })),
    )
    .map_err(|e| AcceptError::Failed(e.message))?;
    Ok(Accepted { id, who, pick })
}

fn review_decide(home: &Home, registry: &mut Registry, args: DecideArgs) -> Result<(), Exit> {
    let DecideArgs {
        id,
        member,
        scope,
        value,
        nothing,
        actor,
        author_kind,
        model,
        why,
        stage,
        json,
    } = args;
    if value.is_none() && !nothing {
        return Err(usage(
            "say what the axis is (--value) or that it has no value here (--nothing)",
        ));
    }
    // A named actor is a principal too: a bare name is a user on this host.
    let who = actor
        .as_deref()
        .and_then(nils_registry::principal::Principal::parse)
        .map(|p| p.to_string())
        .unwrap_or_else(self::actor);
    let model = match model.as_deref() {
        Some(reference) => Some(
            nils_registry::model::resolve(registry.store(), reference)?
                .ok_or_else(|| {
                    usage(format!(
                        "no registered model answers to {reference}: an id, a digest (sha256:...) or name@version"
                    ))
                })?
                .id,
        ),
        None => None,
    };
    let applied = nils_registry::review::apply(
        registry,
        &nils_registry::review::Apply {
            item: id,
            member,
            scope: &scope,
            value: value.as_deref(),
            author: nils_registry::review::Author {
                who: &who,
                kind: &author_kind,
                version: None,
                model,
            },
            stage,
            why: why.as_deref(),
            campaign: None,
        },
    )
    .map_err(|e| match e {
        nils_registry::review::Error::Refused(m) => usage(m),
        other => fail(other.to_string()),
    })?;
    // record 55 F5: a person's read of post-contrast is a T1 anchor
    let label = (applied.axis == "post_contrast").then(|| {
        let pack = pack_dir(home, None)
            .ok()
            .and_then(|dir| ask_cli::load_pack(&dir, "mri").ok());
        contrast::after_decisions(registry.store(), pack.as_ref(), &[applied.decision])
    });
    let store = registry.store();
    let open_sql = format!(
        "SELECT COUNT(*) FROM {} WHERE status = 'open'",
        store.qualified("review_item")
    );
    let open = store
        .query(&open_sql, &[])?
        .first()
        .and_then(|r| r.int(0).ok())
        .unwrap_or(0);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "review_item": id, "decision": applied.decision, "axis": applied.axis,
                "value": value, "scope": applied.scope, "ref": applied.reference,
                "closed": applied.closed, "members": applied.members,
                "staged": applied.staged, "actor": who, "open_review_items": open,
                "contrast_label": label.flatten(),
            }))
            .unwrap_or_default()
        );
        return Ok(());
    }
    println!(
        "{} {} = {} at {} {} by {}{}; {} item(s) {}, {} open",
        if applied.staged { "staged" } else { "decided" },
        applied.axis,
        value.as_deref().unwrap_or("nothing"),
        applied.scope,
        applied.reference,
        who,
        if applied.members > 0 {
            format!(", {} member(s)", applied.members)
        } else {
            String::new()
        },
        applied.closed.len(),
        if applied.staged { "staged" } else { "closed" },
        open
    );
    Ok(())
}

fn about(item: &serde_json::Value) -> String {
    let r = &item["ref"];
    let e = &item["evidence"];
    match s(&item["kind"]) {
        "ingest.quarantine" => format!(
            "batch {}, class {}, {} file(s){}",
            r["batch_id"],
            s(&r["class"]),
            e["count"],
            // record 37 S9: what those files held, by kind
            match e["kinds"].as_array() {
                Some(kinds) if !kinds.is_empty() => format!(
                    ": {}",
                    kinds
                        .iter()
                        .map(|k| format!("{} {}", s(&k["kind"]), k["count"]))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                _ => String::new(),
            }
        ),
        "identity.collision" => format!(
            "subject {} under {} ({}), batch {}",
            s(&r["code"]),
            s(&e["id_type"]),
            s(&e["reason"]),
            e["batch_id"]
        ),
        "identity.unmapped" => format!(
            "dataset {}, shape {} under {}, {} file(s) held",
            s(&r["place"]),
            s(&r["shape"]),
            s(&r["id_type"]),
            e["files"]
        ),
        "identity.provisional" => format!(
            "subject {} coded from an unmapped {} (shape {}) in dataset {}",
            s(&r["code"]),
            s(&e["id_type"]),
            s(&e["shape"]),
            s(&e["place"])
        ),
        // Record 37 S2 and Wave 7a §8.1: a BIDS name more than one stack
        // wanted where the engine sees no difference and they are not a
        // repeat. They are named with a plain number; what a person is asked
        // is what they are.
        "release.shared_name" => format!(
            "{} stack(s) share one {} name, are not repeats of one another and differ in \
             nothing the engine can see: {}; they carry a plain number",
            e["stacks"],
            s(&e["suffix"]),
            s(&e["why"])
        ),
        _ if s(&item["scope"]) == "group" => format!(
            "{} stack(s): {} = {} ({})",
            item["members"],
            s(&e["axis"]),
            s(&e["value"]),
            s(&e["tier"])
        ),
        _ => r.to_string(),
    }
}

/// `nils custody`: every store the registry keeps (C38), as the same table
/// the documentation carries, with this home's paths and counts.
fn custody(home: &Home, json: bool, markdown: bool) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let doc = custody_doc(home, &mut registry)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        return Ok(());
    }
    if markdown {
        print!("{}", custody_markdown(&doc));
        return Ok(());
    }
    custody_print(&doc)
}

/// `nils synth`: the synthetic registry of Wave 4b §13.1, into an empty
/// registry, with the manifest of what was planted.
fn synth(home: &Home, args: SynthArgs) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let plan = nils_synth::Plan {
        seed: args.seed,
        subjects: args.subjects,
    };
    let manifest = nils_synth::build(&mut registry, &plan)?;
    let json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| fail(format!("the manifest will not serialize: {e}")))?;
    match args.manifest {
        Some(path) => {
            std::fs::write(&path, format!("{json}\n"))
                .map_err(|e| fail(format!("{}: {e}", path.display())))?;
            eprintln!(
                "synthetic registry built: {} subjects, {} studies, {} stacks, {} events; the manifest is at {}",
                manifest.counts.subjects,
                manifest.counts.studies,
                manifest.counts.stacks,
                manifest.counts.events,
                path.display()
            );
        }
        None => println!("{json}"),
    }
    Ok(())
}

/// The custody document (`nils custody --json`, `GET /api/custody`).
fn custody_doc(home: &Home, registry: &mut Registry) -> Result<serde_json::Value, Exit> {
    let config = registry.config().clone();
    let meta = registry.meta().clone();
    let keys = registry.keys();
    let key_list = keys.list()?;
    let count = |store: &mut Store, sql: &str| -> Result<i64, Exit> {
        Ok(store.query(sql, &[])?[0].int(0)?)
    };
    let store = registry.store();
    let count_of = |store: &mut Store, t: &str, filter: &str| -> Result<i64, Exit> {
        let sql = format!("SELECT COUNT(*) FROM {}{filter}", store.qualified(t));
        count(store, &sql)
    };
    let fingerprints = count_of(store, "stack_fingerprint", "")?;
    let classified = count_of(store, "classification", "")?;
    let decisions = count_of(store, "decision", " WHERE withdrawn_at IS NULL")?;
    // custody is what is retained: a merged subject's row is still a row
    let subjects = count_of(store, "subject", "")?;
    let studies = count_of(store, "study", "")?;
    let series = count_of(store, "series", "")?;
    let instances = count_of(store, "instance", "")?;
    let source_files = count_of(store, "source_file", "")?;
    let quarantined = count_of(store, "source_file", " WHERE status = 'quarantined'")?;
    let classes_sql = format!(
        "SELECT COUNT(DISTINCT reason) FROM {} WHERE status = 'quarantined'",
        store.qualified("source_file")
    );
    let classes = count(store, &classes_sql)?;
    let open_items = count_of(store, "review_item", " WHERE status = 'open'")?;
    let overlays = count_of(store, "overlay", "")?;
    let overlays_proposed = count_of(store, "overlay", " WHERE status = 'proposed'")?;
    let overlays_adopted = count_of(store, "overlay", " WHERE status = 'adopted'")?;
    let models = count_of(store, "model", "")?;
    let models_promoted = count_of(store, "model", " WHERE state = 'promoted'")?;
    let jobs = count_of(store, "job", "")?;
    let batches = count_of(store, "ingest_batch", "")?;
    let cohorts = count_of(store, "cohort", "")?;
    let audit_rows = count_of(store, "audit", "")?;
    let members = count_of(store, "cohort_member", " WHERE left_at IS NULL")?;
    let diseases = count_of(store, "disease", "")?;
    let kinds = count_of(store, "observation_type", "")?;
    let events = count_of(store, "event", " WHERE superseded_by IS NULL")?;
    let with_birth_date = count_of(store, "subject", " WHERE birth_date IS NOT NULL")?;
    let sessions_cached = count_of(store, "session_cache", "")?;
    let handles = count_of(store, "handle", " WHERE withdrawn_at IS NULL")?;
    let handle_rows = count_of(store, "handle_member", "")?;
    let selections = count_of(store, "selection", "")?;
    let selection_versions = count_of(store, "selection_version", "")?;
    let values_sources = count_of(store, "values_source", "")?;
    let curated = count_of(store, "catalog_curation", "")?;
    let identifier_reads = count_of(store, "handle_read_audit", "")?;
    let documents = count_of(store, "ask_document", "")?;
    let campaigns = count_of(store, "campaign", "")?;
    let campaign_items = count_of(store, "campaign_item", "")?;
    let campaign_answers = count_of(store, "campaign_answer", "")?;
    let label_sets = count_of(store, "label_set", "")?;
    let sealed_stacks = count_of(store, "sealed_stack", "")?;
    let certificates = count_of(store, "certificate", "")?;
    // Wave 7a's stores (record 55): where a scan's files are, what the
    // pseudonymiser saw, System 1's opinions, the review rounds, the blind
    // reads, the post-contrast labels, the main scans, the rule proposals
    let locations = count_of(store, "source_file", " WHERE instance_id IS NOT NULL")?;
    let files_gone = count_of(store, "source_file", " WHERE status = 'gone'")?;
    let sources_holding = count_of(store, "source_stack", "")?;
    let hashed_files = count_of(store, "file_content", "")?;
    let pseudonym_files = count_of(store, "pseudonym_file", "")?;
    let files_held = count_of(
        store,
        "pseudonym_file",
        " WHERE state = 'held' AND released_at IS NULL",
    )?;
    let opinions = count_of(store, "opinion", "")?;
    let rounds = count_of(store, "review_round", "")?;
    let gate_outcomes = count_of(store, "gate_outcome", "")?;
    let audit_draws = count_of(store, "audit_draw", "")?;
    let audit_draw_stacks = count_of(store, "audit_draw_stack", "")?;
    let provisional_answers = count_of(store, "review_provisional", "")?;
    let questions_opened = count_of(store, "review_read", "")?;
    let suggestions_revealed = count_of(store, "campaign_reveal", "")?;
    let contrast_labels = count_of(store, "contrast_label", "")?;
    let picks = count_of(store, "pick", "")?;
    let pick_rule_versions = count_of(store, "pick_rules", "")?;
    let rule_proposals = count_of(store, "rule_proposal", "")?;
    let rule_proposals_adopted = count_of(store, "rule_proposal", " WHERE status = 'adopted'")?;
    let schema = store.schema().map(str::to_string);
    let (derivative_rows, derivative_bytes) = nils_registry::derivative::totals(store)?;
    let (pipeline_rows, pipeline_runs) = nils_registry::pipeline::totals(store)?;
    let runs_where = match pipelines::run_places(store) {
        Ok(p) => format!(
            "rows of pipeline and pipeline_run in the registry; each run's input, manifest and container log under {}/<run> in the working place {} ({}), and its outputs under {}/<pipeline>/<run> in the working place {} ({})",
            pipelines::RUNS,
            p.scratch.name,
            p.scratch.path,
            nils_registry::derivative::TREE,
            p.output.name,
            p.output.path,
        ),
        Err(_) => format!(
            "rows of pipeline and pipeline_run in the registry; a run's folders go under {}/<run> in a working place, and none is bound now, so no pipeline can run",
            pipelines::RUNS
        ),
    };
    let derivatives_where = match derivatives::working(store) {
        Ok(p) => format!(
            "files under {} in the working place {} ({}), and rows of derivative in the registry",
            nils_registry::derivative::TREE,
            p.name,
            Path::new(&p.path)
                .join(nils_registry::derivative::TREE)
                .display()
        ),
        Err(_) => format!(
            "files under {} in a working place, and none is bound now, so none can be added; rows of derivative in the registry",
            nils_registry::derivative::TREE
        ),
    };
    // the folders the engine's pictures and caches live in, under the first
    // working place (record 55 E5 and H2)
    let working_place = derivatives::working(store).ok();
    let in_working = |trees: &[&str]| -> String {
        match &working_place {
            Some(p) => format!(
                "files under {} in the working place {} ({})",
                trees.join(" and "),
                p.name,
                trees
                    .iter()
                    .map(|t| Path::new(&p.path).join(t).display().to_string())
                    .collect::<Vec<_>>()
                    .join(" and ")
            ),
            None => format!(
                "files under {} in a working place, and none is bound now, so none can be made",
                trees.join(" and ")
            ),
        }
    };
    let slice_cache_where = in_working(&[slice_cache::DIR]);
    let pictures_where = in_working(&["previews", "pyramids"]);
    let linkage_holdings = linkage::holdings(&mut registry.open_linkage()?)?;

    let dir = home.dir();
    let sqlite = config.backend == Backend::Sqlite;
    let db_files = |name: &str| -> Vec<serde_json::Value> {
        [
            String::new(),
            "-wal".into(),
            "-shm".into(),
            "-journal".into(),
        ]
        .iter()
        .map(|suffix| dir.join(format!("{name}{suffix}")))
        .filter(|p| p.exists())
        .map(|p| file_entry(&p))
        .collect()
    };
    let dsn_note = match config.backend {
        Backend::Sqlite => None,
        Backend::Postgres => Some(match std::env::var(DSN_ENV) {
            Ok(v) if !v.is_empty() => format!("{} (from {DSN_ENV})", redact_dsn(&v)),
            _ => match &config.dsn {
                Some(v) => format!("{} (from nils.toml)", redact_dsn(v)),
                None => "no dsn set".to_string(),
            },
        }),
    };
    let where_db = |file: &str, schema: &str| -> String {
        if sqlite {
            format!(
                "{}, mode 600 (SQLite keeps {file}-wal and {file}-shm beside it while a connection is open)",
                dir.join(file).display()
            )
        } else {
            format!(
                "postgres schema {schema} in the database of {}",
                dsn_note.as_deref().unwrap_or("-")
            )
        }
    };
    let delete_db = |file: &str, schema: &str| -> String {
        if sqlite {
            format!(
                "remove {} (nils has no command for it)",
                dir.join(file).display()
            )
        } else {
            format!("DROP SCHEMA {schema} CASCADE (nils has no command for it)")
        }
    };
    let linkage_schema = config.linkage_schema();
    let registry_schema = schema.clone().unwrap_or_else(|| config.schema.clone());

    let stores = vec![
        serde_json::json!({
            "store": "configuration",
            "owner": "the registry's operator",
            "what": "nils.toml: the backend, the Postgres dsn if written there, the schema, the key store path",
            "where": home.config_path().display().to_string(),
            "files": [file_entry(&home.config_path())],
            "holds": ["technical", "secret: a password in the dsn, when one is written there instead of NILS_DSN"],
            "counts": {},
            "kept": "until removed",
            "commands": { "read": ["nils status"], "change": ["edit the file"], "export": [], "delete": "remove the file" },
        }),
        serde_json::json!({
            "store": "registry",
            "owner": "the registry's operator, for the research group that owns the archive",
            "what": "the pseudonymous catalogue: subjects, studies, series, stacks, instances, source files, diagnostics, review items, jobs and batches",
            "where": where_db(REGISTRY_DB, &registry_schema),
            "files": if sqlite { db_files(REGISTRY_DB) } else { Vec::new() },
            "holds": [
                "quasi-identifying: birth dates, sex, study dates and times, station and institution names, study descriptions and comments, source paths",
                "technical: everything else the catalogue declares, the series description and the protocol name among them",
                "secret, sealed: a handover's password a person typed, under the registry's key and never in clear; a password NILS made for a handover is not kept, since it is derived again (record 55, ruling 35 (c))",
                "an ID in clear, only where a release names its subjects by an ID type: the name each subject was written under, the ID's value cleaned to letters and digits, kept with the release beside the type it came from so that what comes back under the name is linked to its subject; the same name stands in the released tree and in a handover's rows",
            ],
            "counts": { "subjects": subjects, "studies": studies, "series": series, "instances": instances, "source_files": source_files },
            "kept": "until deleted; nothing expires on its own, and a run marks files that vanished as gone instead of deleting their rows; a stack or series that holds no instance, because every file of it was a duplicate, is removed",
            "commands": {
                "read": ["nils status [--batch <id>]", "nils quarantine list", "nils review list"],
                "change": ["nils digest <root>", "nils repair empty-stacks", "nils repair sealed-review"],
                "export": ["none in Wave 1: the file (or the schema) is the export"],
                "delete": delete_db(REGISTRY_DB, &registry_schema),
            },
        }),
        serde_json::json!({
            "store": "linkage store",
            "owner": "the registry's operator; the identifiers are the clinic's",
            "what": "the identifiers behind the codes, encrypted under the registry's key; the linkages between subjects; the audit of every read; a personnummer is never kept here, not even sealed, nor is a hospital's reserve number, which identifies a person as a personnummer does: the identity of either is its keyed lookup alone and its subject is shown by its code (record 55, the rulings of 2026-10-08 and 2026-10-16)",
            "where": where_db(LINKAGE_DB, &linkage_schema),
            "files": if sqlite { db_files(LINKAGE_DB) } else { Vec::new() },
            "holds": [
                "identifying: the identifiers (encrypted), except a personnummer or a reserve number, which is never kept, and their keyed lookups",
                "technical: the linkages, the id types, the read audit (actor, time, why, identity id)",
            ],
            "counts": {
                "identities": linkage_holdings.identities,
                "subjects": linkage_holdings.subjects,
                "open_linkages": linkage_holdings.linkages,
                "audited_reads": linkage_holdings.reads,
            },
            "kept": "until purged; a purged identifier is filed again only when its file is parsed again (changed, or new), not by a digest that finds the file unchanged",
            "commands": {
                "read": ["nils linkage show <code> [--why <text>] (every read is audited)", "POST /api/linkage/show, an admin's: types and counts, and the kept values with a why, never one that reads as a personnummer (every read is audited)", "a list of subjects shown by an ID type: the values of the page's subjects, each read audited; where the list is in the order of those values (`order=id`, for a caller who is shown them as they are), the values of the whole list are opened to compare them and none of them is answered, audited as one `linkage.sort` row of the registry's audit a request (who, the list, the type, how many subjects and how many values opened; no value)"],
                "change": ["nils digest <root>", "nils linkage import <csv>", "nils linkage link | unlink | merge", "nils linkage id-type add", "POST /api/linkage/links and /links/{id}/unlink, an admin's"],
                "export": ["none in Wave 1"],
                "delete": "nils linkage purge --subject <code> | --all, or POST /api/linkage/purge with the code typed, an admin's (the read audit and the id types stay)",
            },
        }),
        serde_json::json!({
            "store": "key store",
            "owner": "the registry's operator",
            "what": format!("the pseudonym key ({} for this registry) and any other key added", meta.pseudonym_key),
            "where": format!("{}, mode 700, one file per key, mode 600", keys.dir().display()),
            "files": key_files(&keys, &key_list),
            "holds": ["secret: the key bytes; whoever holds the registry's key can derive its codes and read its linkage store"],
            "counts": { "keys": key_list.len(), "in_use": meta.pseudonym_key },
            "kept": "until removed; the key the registry names cannot be removed while it names it",
            "commands": {
                "read": ["nils key list (names, lengths and fingerprints, never the bytes)", "GET /api/keys (the same)", "nils handover password --handover <id>, or POST /api/handovers/{id}/password for a holder of handover-password:see or the release's maker: one handover's password, derived from its key (audited)"],
                "change": ["nils key add <name>", "POST /api/keys, an admin's: the passphrase in the body alone, never stored elsewhere, logged or audited"],
                "export": ["copy the file (that is the backup the key needs)"],
                "delete": "nils key remove <name>, or POST /api/keys/{name}/remove with the name typed, an admin's",
            },
        }),
        serde_json::json!({
            "store": "quarantine list",
            "owner": "the registry's operator",
            "what": "the files a digest refused, each with its class and detail, and one review item per batch and class; and the files it set aside by policy (an unsupported SOP class such as a screen capture, a presentation state or a report, or another modality), which are rows of the same list with their class and file no review item, only a count on the batch's report and the dataset's summary (record 56, 2026-10-11)",
            "where": "rows of source_file (status quarantined) and review_item (kind ingest.quarantine) in the registry",
            "files": [],
            "holds": ["quasi-identifying: the file paths", "technical: the class, the detail, the counts"],
            "counts": { "files": quarantined, "classes": classes, "open_review_items": open_items },
            "kept": "a file's row until the file changes or a run reads it again with --retry-quarantine; the review items until decided (review apply is Wave 4's)",
            "commands": {
                "read": ["nils quarantine list [--batch <id>] [--class <c>]", "nils review list [--kind ingest.quarantine]", "nils review show <id>"],
                "change": ["nils digest <root> --retry-quarantine"],
                "export": ["nils quarantine list --json"],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "classifications",
            "owner": "the pack's author for the rules, the reviewers for the decisions",
            "what": "what a pack decided about each stack, one row per axis, with the evidence that made it, every rule's vote on it and any decision a person recorded",
            "where": "rows of stack_fingerprint (five of its columns again in the stack's row of stack_axis), classification, classification_axis (and the same values a row a stack in stack_axis), classification_evidence, classification_voter, classification_vote and decision in the registry",
            "files": [],
            "holds": ["technical: the fields a pack reads, the axes, the tiers and confidences, the rule that fired, every clause that held and the value its rule said", "a person's words: the why on a decision"],
            "counts": { "fingerprints": fingerprints, "classified": classified, "decisions": decisions },
            "kept": "until the next run of that job replaces it; a decision until withdrawn, and a withdrawn one for good",
            "commands": {
                "read": ["nils explain <stack>", "nils review list", "nils pack show <name>"],
                "change": ["nils fingerprint", "nils classify", "nils classify --no-votes", "nils review decide <id> --value <v>", "nils repair axis-values [--apply]"],
                "export": ["nils explain <stack> --json", "nils classify votes [--out <file>] [--axis <axis>]"],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "overlays",
            "owner": "the reviewer who proposed each, the operator who adopted it",
            "what": "a site's amendments to a pack as registry objects: the document, its scope, the rehearsal that justified it, and who proposed, adopted or refused it (Wave 4c section 6.6)",
            "where": "rows of overlay in the registry, with a review item beside each proposal",
            "files": [],
            "holds": ["a site's words for a pack's buckets and the cases that show what they change", "who proposed and who adopted, with the actor"],
            "counts": { "overlays": overlays, "proposed": overlays_proposed, "adopted": overlays_adopted },
            "kept": "for good; an adopted overlay is what the rows it judged cite",
            "commands": {
                "read": ["nils overlay list", "nils overlay show <id>"],
                "change": ["nils overlay refuse <id>", "POST /api/overlays", "POST /api/overlays/<id>/adopt"],
                "export": ["nils overlay export <id> --to <dir>"],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "models",
            "owner": "the operator who registered, admitted and promoted each",
            "what": "the models whose answers become registry facts (record 42, D15): each by the digest of its artifact, with its card, the check that admitted it, its state and every transition, and the model a site chose for each task (record 55 D4); never the artifact itself",
            "where": "rows of model, model_event and model_choice in the registry",
            "files": [],
            "holds": ["technical: names, versions, digests, tasks and slots, the metrics, speeds and equivalence a card states, the checks", "who registered, admitted, promoted, chose and retired each"],
            "counts": { "models": models, "promoted": models_promoted },
            "kept": "for good; a retired model is what the decisions it answered name",
            "commands": {
                "read": ["nils model list", "nils model show <model>", "nils model chosen"],
                "change": ["nils model register --card <file>", "nils model add-claims <model> --claims <file>", "nils model admit <model> --check <file>", "nils model promote <model>", "nils model choose <model>", "nils model retire <model>"],
                "export": ["nils model show <model> --json"],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "clinical layer",
            "owner": "the research group that owns the cohort",
            "what": "what v0 kept in a second database, in the one registry (Wave 4a section 7.1): cohorts and their members, the vocabulary of diseases and observation kinds, each subject's diseases, the events, and the subject's demographics",
            "where": where_db(REGISTRY_DB, &registry_schema),
            "files": if sqlite { db_files(REGISTRY_DB) } else { Vec::new() },
            "holds": [
                "quasi-identifying: birth dates, sex, dates of death, the dates of diagnoses, onsets, treatments and every observation",
                "clinical: diagnoses and their types, the scales and their values, the treatments",
            ],
            "counts": { "cohorts": cohorts, "members": members, "diseases": diseases, "observation_types": kinds, "events": events, "subjects_with_birth_date": with_birth_date },
            "kept": "for ever; a correction supersedes the old row and the old row stays (section 13.2)",
            "commands": {
                "read": ["nils clinical vocabulary list", "nils clinical cohort list", "nils clinical cohort show <name>", "nils custody", "the desk's Data > Clinical (GET /api/clinical/vocabulary)"],
                "change": ["nils clinical vocabulary load", "nils clinical import", "nils clinical cohort make | rename | set | retire | add | remove", "nils ask promote", "a digest of a dataset that feeds a cohort", "the desk's Data > Clinical (POST /api/clinical/vocabulary, POST /api/clinical/import)"],
                "export": ["nils release"],
                "delete": delete_db(REGISTRY_DB, &registry_schema),
            },
        }),
        serde_json::json!({
            "store": "campaigns and label sets",
            "owner": "the research group that runs the campaign; each answer is its rater's",
            "what": "campaigns (record 42): the question, the frozen item list, each item's review item, the raters' leases, every answer with who gave it, and what each item came to; and the label sets written out of the decisions or a campaign, with the digest of each and where it went; and the stacks of the samples an operator sealed for certification, which make a set that holds any of them sealed (record 40 R3) until the certificate recorded for the sample unseals it (record 48 R2); and how long each answer took, the suggestion it had and whether it changed it (record 48 R1); and the axes derived from each answer through the pack (record 48)",
            "where": "rows of campaign, campaign_item, campaign_assignment, campaign_answer, label_set, sealed_stack and certificate in the registry; a label set's labels.tsv and provenance.json in the export place it was written to",
            "files": [],
            "holds": ["quasi-identifying: the day a session opened, on a pick campaign's items and its labels", "a person's words: the why and the form of an answer", "technical: stack, subject and derivative ids, values, the principals, the times, the digests"],
            "counts": { "campaigns": campaigns, "items": campaign_items, "answers": campaign_answers, "label_sets": label_sets, "sealed_stacks": sealed_stacks, "certificates": certificates },
            "kept": "for good: an answer is never deleted or overwritten, and a closed campaign keeps every answer; a label set's row stays after its files are removed; a seal's row stays when a certificate unseals it, naming the certificate",
            "commands": {
                "read": ["nils campaign list", "nils campaign show <campaign> [--answers]", "nils campaign stats <campaign>", "nils labels list", "nils labels show <id>", "nils labels certificates"],
                "change": ["nils campaign create | claim | answer | release | metric | requestion | repack | raters | close", "POST /api/campaigns/<id>/answers/<answer>/amend", "nils labels import-v0 --tsv <file>", "nils labels seal --select selection:<name>@<v>", "POST /api/certificates", "nils model certify <model> --server <url> --evidence <manifest>", "POST /api/certificates/<id>/unseal"],
                "export": ["nils campaign export <campaign> --to <dir> [--answers]", "nils labels export --axis <axis> --to <dir>", "nils labels export --for-training --to <dir>"],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "claims cache",
            "owner": "the registry's operator",
            "what": "what nils serve keeps of a token it verified (Wave 4c section 5.9): the subject, the grants and the detail, the display name and the mail the token carried, and who acted for the subject; in memory, for the token's lifetime",
            "where": "the memory of nils serve; nothing on disk",
            "files": [],
            "holds": ["quasi-identifying: the subject, the display name, the mail", "technical: the grants and the detail, the expiry, the actor"],
            "counts": {},
            "kept": "until the token expires, at most its lifetime; gone at restart",
            "commands": {
                "read": ["GET /api/capabilities, for the caller's own entry"],
                "change": [],
                "export": [],
                "delete": "restart nils serve",
            },
        }),
        serde_json::json!({
            "store": "backups",
            "owner": "the registry's operator",
            "what": "an archive of the registry and the linkage store with a manifest (Wave 4c section 6.5), written by nils backup or the backup job; the key store is never in one and is copied on its own",
            "where": "the directory nils backup --dir or nils serve --backup-dir names; <home>/backups by default; <home>/backups-before-restore before a restore",
            "files": [],
            "holds": ["everything the registry and the linkage store hold, at the moment of the archive", "technical: the manifest, with sizes and digests, and the last check of the archive"],
            "counts": {},
            "kept": "until removed; the newest N of the registry when a backup runs with --keep N, as a scheduled backup does",
            "commands": {
                "read": ["nils verify <archive> [--rehearse]", "GET /api/backups"],
                "change": ["nils backup [--dir <dir>] [--keep N] [--rehearse]", "PUT /api/backups/schedule", "nils restore <archive> --yes (with nils serve stopped)"],
                "export": ["copy the archive directory"],
                "delete": "remove the archive directory",
            },
        }),
        serde_json::json!({
            "store": "job records",
            "owner": "the registry's operator",
            "what": "every verb that runs longer than a second, and the queue (Wave 4a section 9.1): its command line and arguments, host and pid, heartbeat, progress, counts and outcome",
            "where": "rows of job and ingest_batch in the registry",
            "files": [],
            "holds": ["quasi-identifying: the root path in a run's arguments and command line", "technical: the counts, the host name, the pid, the times, the outcome"],
            "counts": { "jobs": jobs, "batches": batches },
            "kept": "one year of finished jobs (Wave 4a section 13.1); a running or queued one until it is over",
            "commands": {
                "read": ["nils status [--batch <id>]", "nils jobs list [--all]", "nils jobs show <id>"],
                "change": ["nils jobs cancel <id>", "nils jobs enqueue -- <command>", "nils jobs work", "nils jobs resume <id>"],
                "export": ["nils status --json", "nils status --batch <id> --json", "nils jobs list --all --json"],
                "delete": "nils jobs prune [--keep-days <n>]",
            },
        }),
        serde_json::json!({
            "store": "audit log",
            "owner": "the registry's operator; read by whoever answers for the archive",
            "what": "who did what, to which scope, when, under which policy (Wave 4a section 9.2): every decision, acknowledgement, import, vocabulary load, linkage change, release and handover, as the principal user@node",
            "where": "rows of audit in the registry",
            "files": [],
            "holds": ["quasi-identifying: the principal, a release's root path", "technical: the action, the scope's ids and counts, the policy, the time; never an identifier"],
            "counts": { "rows": audit_rows },
            "kept": "for ever (Wave 4a section 13.1); nobody deletes an audit row",
            "commands": {
                "read": ["nils audit list [--principal <who>] [--action <action>] [--since <stamp>]"],
                "change": [],
                "export": ["nils audit list --json"],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "session cache",
            "owner": "the registry's operator",
            "what": "each subject's sessions under each window, built by the one resolver over the subject's whole timeline (Wave 4b section 7), with the labels a scheme gives them beside the identity",
            "where": "rows of session_cache, session_cache_study and session_label in the registry",
            "files": [],
            "holds": ["quasi-identifying: the first and last study day of each session", "technical: the surrogate id, the window, the timeline digest, the labels"],
            "counts": { "sessions": sessions_cached },
            "kept": "no retention: rebuildable, and dropped on rebuild (Wave 4b section 14.1)",
            "commands": {
                "read": ["nils session list"],
                "change": ["nils session rebuild", "nils repair sessions"],
                "export": [],
                "delete": "with the registry, or by the next rebuild",
            },
        }),
        serde_json::json!({
            "store": "questions and their answers",
            "owner": "the research group that asks; the data controller sets the retention",
            "what": "a saved question (a selection) with its immutable versions, the handle a question left behind with the keys it named and the pages it was read by, and an uploaded identifier list by reference (Wave 4b section 8)",
            "where": "rows of selection, selection_version, handle, handle_member, handle_page, values_source, values_member and ask_document in the registry",
            "files": [],
            "holds": ["quasi-identifying: the subject keys a handle named, the dates and ages its pages carry", "technical: the question itself, its hash, its provenance (who, when, node, pack, epoch, scheme)"],
            "counts": { "selections": selections, "selection_versions": selection_versions, "handles": handles, "handle_rows": handle_rows, "values_sources": values_sources, "documents": documents },
            "kept": "handle, its question and its hash: for ever, withdrawable with a reason; handle_member and handle_page: 90 days after the last read, longer while a cohort or a selection names the handle; values_member: the lifetime of the handle that cites it, the upload itself gone on resolution; selection and selection_version: for ever, they hold the question and never subject data (Wave 4b section 14.1)",
            "retention": {
                "handle": "for ever",
                "handle_member": "90 days after the last read unless pinned",
                "handle_page": "90 days after the last read unless pinned",
                "values_source": "the lifetime of the handle that cites it",
                "values_member": "the lifetime of the handle that cites it",
                "selection": "for ever",
                "selection_version": "for ever",
                "ask_document": "90 days after the last use; a document under authoring holds the question and never subject data",
            },
            "commands": {
                "read": ["nils custody"],
                "change": [],
                "export": [],
                "delete": "the rows by nils ask handles prune (slice 10 of Wave 4b); the record with the registry",
            },
        }),
        serde_json::json!({
            "store": "catalog curation",
            "owner": "the research group",
            "what": "what a person wrote about a catalog path: a description, a caveat, guidance for an assistant, a visibility or a class, keyed by the path so a re-sync never overwrites it (Wave 4b section 9)",
            "where": "rows of catalog_curation in the registry",
            "files": [],
            "holds": ["technical: prose about fields and kinds; never a subject's data"],
            "counts": { "paths": curated },
            "kept": "for ever (Wave 4b section 14.1)",
            "commands": {
                "read": ["nils custody"],
                "change": [],
                "export": [],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "identifier read audit",
            "owner": "the registry's operator; read by whoever answers for the archive",
            "what": "who read which handle, when, which columns and how many rows, and for what purpose: every page read and every export at every detail (Wave 4c section 6.1), and every identifier projection (Wave 4b section 9), with who acted for the principal",
            "where": "rows of handle_read_audit in the registry",
            "files": [],
            "holds": ["quasi-identifying: the principal", "technical: the handle, the columns, the row count, the epoch, the time; never an identifier"],
            "counts": { "rows": identifier_reads },
            "kept": "for ever, like the rest of the audit (Wave 4b section 14.1)",
            "commands": {
                "read": ["nils custody"],
                "change": [],
                "export": [],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "derivatives",
            "owner": "the research group that owns the archive",
            "what": "files made from the archive that are not the archive, a mask, an embedding, a pipeline's output, each named by its sha256 and kept in a working place, with a row saying what it is, what it belongs to, where it lives, its bytes and digest, and who registered it (record 42); and a registered model's artifact kept where a run finds it, which belongs to the model and to no subject (record 50)",
            "where": derivatives_where,
            "files": [],
            "holds": ["quasi-identifying: drawn from the pixels of a subject's stacks, and the stack, series or subject each belongs to", "technical: the kind, the digest, the size, the media type, the place and the path, who registered it"],
            "counts": { "derivatives": derivative_rows, "bytes": derivative_bytes },
            "kept": "for ever; a newer file supersedes an older one by a link and both stay",
            "commands": {
                "read": ["nils derivative list", "nils derivative show <id>", "GET /api/derivatives/{id}/content", "GET /api/derivatives/{id}/content?transport=share, where the place declares a share path"],
                "change": ["nils derivative add <file>", "nils model keep <model> --artifact <file>"],
                "export": ["GET /api/derivatives/{id}/content"],
                "delete": "with the registry and the working place; nils has no command for one",
            },
        }),
        serde_json::json!({
            "store": "pipelines",
            "owner": "the operator who added each pipeline; each run is its principal's",
            "what": "the pipeline catalog (record 43): each descriptor (nils.job.yml) kept whole with its digest, its image pinned by a registry manifest digest; and each run over a frozen selection: every parameter, the runtime and its version, the host and the device, the models and the label set it read, the handle it pinned, its status, its summary and the digest of its results; each unit of a run as the pipeline lane scheduled it (record 49); the lane's budget, card and places, and the path of each secret input the site set; in the lane's scratch place, the input it was given (a release in the BIDS layout, or stacks.json, and each unit's own where units run apart), its manifest, its containers' logs and apptainer's copies of images, by digest",
            "where": runs_where,
            "files": [],
            "holds": ["quasi-identifying: a run's input folder is a release of its selection (pixels and dates), and its log is what the pipeline printed", "technical: names, versions, digests, parameters, the runtime, host and device, the principals and the times", "secret: none; a secret input's path is kept, never its bytes, and what a container left is swept of it"],
            "counts": { "pipelines": pipeline_rows, "runs": pipeline_runs },
            "kept": "the rows for good, since a derivative names the run that made it; a run's folder under runs until an operator removes it",
            "commands": {
                "read": ["nils pipeline list", "nils pipeline show <pipeline>", "nils pipeline runs [<run>]"],
                "change": ["nils pipeline add <nils.job.yml>", "nils pipeline runtime --set <choice>", "nils pipeline lane --cores <n> --memory-gb <n> --gpu-card <n|none> --output-place <place> --scratch-place <place>", "nils pipeline secret set <id> --file <path>", "nils run <pipeline> --select selection:<name>@<v>", "nils run --resume <run>"],
                "export": ["nils pipeline show <pipeline> --json", "nils pipeline runs <run> --json"],
                "delete": "with the registry and the working place; nils has no command for one",
            },
        }),
        serde_json::json!({
            "store": "locations and content hashes",
            "owner": "the registry's operator",
            "what": "where each scan's files are and what their bytes hash to (record 55, the duplicate policy of 2026-10-10 and E5): every file the digest reads is a location of its instance, the instance's own or another copy of it whose subject, study, series and instance UIDs are all the instance's, and a copy is never read as a new instance; the stacks each source holds a file of, whoever read the stack first; and the sha256 of a file's bytes, learnt only when a pipeline's image read the file whole, never by a pass over the archive",
            "where": "rows of source_file (its instance, its status, when it was first and last seen), source_stack and file_content in the registry",
            "files": [],
            "holds": [
                "quasi-identifying: the file paths",
                "technical: the sizes, the modification times, the statuses, when each file was first and last seen, the sha256 of a file's bytes",
            ],
            "counts": { "locations": locations, "gone_files": files_gone, "source_stacks": sources_holding, "hashed_files": hashed_files },
            "kept": "a location's row stays for good: a file that vanished is marked gone and its scan stays with the dataset; a file's hash holds only while source_file says the size and time the file had when the hash was learnt, and a newer hash replaces the older",
            "commands": {
                "read": ["nils status [--batch <id>]", "GET /api/datasets/{name}/summary"],
                "change": ["nils digest <root>", "nils run <pipeline> --select selection:<name>@<v> (a pipeline whose image reports the hash of each file it read whole)"],
                "export": [],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "pseudonymise records",
            "owner": "the registry's operator, for the research group that owns the dataset",
            "what": "what the pseudonymiser last saw of each file of a dataset's originals (record 26 sections 3 and 4), and what the digest holds of a dataset it reads in place: the file's path under the originals, its size and modification time, whether its copy was written, still stands, is held for want of a map, or was refused, where the copy was written with its size and digest, and the digest of the original as it was read; for a held file the shape of its identifier and its keyed lookup, so that a map naming the identifier releases the file, the ID type, when a map released it, whether a person asked to code it anyway, and the subject and the ID type it waits for",
            "where": "rows of pseudonym_file in the registry",
            "files": [],
            "holds": [
                "identifying: the identifier of a held file, sealed under the registry's key for the reveal door alone (detail sensitive, audited), except a personnummer or a reserve number, which is never kept, not even sealed: its keyed lookup is all there is (record 55, the rulings of 2026-10-08 and 2026-10-16)",
                "quasi-identifying: the paths of the originals, which a raw export may name after the patient",
                "technical: the states, the sizes, the times, the digests, the identifier shapes and keyed lookups",
            ],
            "counts": { "files": pseudonym_files, "held_files": files_held },
            "kept": "for good while the dataset stands: a run writes a file's row again, and a purge of the originals removes the files after proving each by its digest, and leaves the rows",
            "commands": {
                "read": ["GET /api/linkage/held", "GET /api/linkage/held/ids", "POST /api/linkage/held/reveal (detail sensitive; one audit row for each identifier opened)", "GET /api/datasets/{name}/summary"],
                "change": ["nils pseudonymize @<dataset> [--held] [--dry-run]", "nils linkage import <csv> (a map releases the held files it names)", "POST /api/linkage/held/code", "nils place originals <dataset> --vault | --purge"],
                "export": [],
                "delete": "with the registry; nils place originals <dataset> --purge removes the originals themselves, not these rows",
            },
        }),
        serde_json::json!({
            "store": "System 1's opinions",
            "owner": "the operator who chose the model",
            "what": "System 1's answer on a stack and axis, a second opinion beside the rules' and never a decision (record 55 D3, record 56): its value, its calibrated probability, the rules' reliability on that header, the fields that mattered most with each one's effect measured by leaving it out, and how the model read the rules' answer; written when System 1's run ends, at a dataset's arrival and over the archive on request",
            "where": "rows of opinion in the registry",
            "files": [],
            "holds": ["technical: the answers, the probabilities, the reliability, the names of the header fields that mattered and their effect; no value of a field"],
            "counts": { "opinions": opinions },
            "kept": "for good: a newer run of a model writes newer rows, and the newest is read",
            "commands": {
                "read": ["GET /api/review/{id}/suggestions", "GET /api/review/settings"],
                "change": ["nils score @<dataset> --name <batch> --step system1", "POST /api/review/system1/run"],
                "export": [],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "review rounds and audit draws",
            "owner": "the registry's operator",
            "what": "a round, the pair of a rules version and a System 1 version, with the gate's thresholds as the model's card set them (record 55 D3, record 56 section 3); the gate's outcome on each stack and axis of a dataset flagged as having damaged headers: accepted, disagree or unsure; and each blind audit draw (record 55 D7): its seed and share, the frame it was drawn from, the stacks drawn by their DICOM identity with the rules' answer each was accepted with, the audit campaign that reads them, and the grade of its settled answers",
            "where": "rows of review_round, gate_outcome, audit_draw and audit_draw_stack in the registry",
            "files": [],
            "holds": [
                "quasi-identifying: the study and series instance UIDs of a drawn stack",
                "technical: the packs, the versions, the thresholds, the outcomes, the answers and probabilities, the seeds, the shares, the digests and the grades",
            ],
            "counts": { "rounds": rounds, "gate_outcomes": gate_outcomes, "audit_draws": audit_draws, "drawn_stacks": audit_draw_stacks },
            "kept": "for good: a round and a draw are what a result cites; a stack's outcome in a round is written again by the gate's next run, and dropped where the gate leaves it to a person's staged answer",
            "commands": {
                "read": ["GET /api/review/rounds", "GET /api/review/rounds/{id}", "GET /api/audit/draws", "GET /api/audit/draws/{id}"],
                "change": ["POST /api/review/gate", "POST /api/audit/draws", "POST /api/audit/draws/{id}/grade", "POST /api/audit/draws/{id}/rule-review"],
                "export": [],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "blind-first reads",
            "owner": "the registry's operator",
            "what": "what says whether an answer was given blind (record 55 D6): when a person first opened a review question and when its suggestions were first shown to them, a provisional answer given before the suggestions showed with the seconds it took, and when a rater of a blind-first campaign was first shown an item's suggestion",
            "where": "rows of review_read, review_provisional and campaign_reveal in the registry",
            "files": [],
            "holds": [
                "quasi-identifying: the principal who opened, answered or was shown",
                "a person's words: a provisional answer",
                "technical: the item, the times and the seconds",
            ],
            "counts": { "opened_questions": questions_opened, "provisional_answers": provisional_answers, "revealed_suggestions": suggestions_revealed },
            "kept": "for good: only an answer given blind becomes a training label, and these rows are what say which was",
            "commands": {
                "read": ["nils custody"],
                "change": ["POST /api/review/{id}/provisional"],
                "export": [],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "post-contrast labels",
            "owner": "the registry's operator",
            "what": "the post-contrast label of each stack (record 55 F2 and F5): its state, pre, post, by definition or undetermined, the minutes since the injection and what they are counted from, where the label came from, the 72-hour flag, ASL after contrast, the reason and every check that fired, whether the session holds a certified T1 answer, and the version of the rule; written again whole for a subject each time its sessions are labelled",
            "where": "rows of contrast_label in the registry",
            "files": [],
            "holds": ["technical: the state, the minutes since injection (counted from acquisition times within a visit, never a date), the source, the flags, the checks, the rule's version and when it ran"],
            "counts": { "contrast_labels": contrast_labels },
            "kept": "one row a stack, written again whole for a subject each time its sessions are labelled",
            "commands": {
                "read": ["nils contrast show <stack>"],
                "change": ["nils contrast label"],
                "export": ["nils contrast show <stack> --json"],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "main scans",
            "owner": "the research group; a person's pick is theirs",
            "what": "which stack stands for a session's role (Wave 3 section 10, record 55 decision 6): for each role and occasion the stacks picked, the score, the margin to the next candidate, the borders, every component and what it read, every candidate considered, the pack and its version, who made the pick and, for a person's, why; and a dataset's or a cohort's own main-scan rules, one row for each version with its reason and author, and each run of a version",
            "where": "rows of pick, pick_stack, pick_rules and pick_rules_run in the registry",
            "files": [],
            "holds": [
                "quasi-identifying: the day a session opened",
                "a person's words: why a person picked, and why the rules were changed",
                "technical: the roles, the scores, the margins, the borders, the components, the candidates, the rules as stored with their digest, the principals and the times",
            ],
            "counts": { "picks": picks, "rule_versions": pick_rule_versions },
            "kept": "for good: a pick that a person overruled or withdrew stays and stops applying, and a saved version of a scope's rules is never changed, so that every release names rules it can still read",
            "commands": {
                "read": ["nils pick list", "nils pick explain <pick>", "GET /api/picks/rules", "GET /api/picks/rules/text"],
                "change": ["nils pick run", "nils pick set", "nils pick withdraw <pick>", "POST /api/picks/rules"],
                "export": ["nils pick list --json", "GET /api/picks/rules/text"],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "rule proposals",
            "owner": "the person who proposed each, the operator who decided it",
            "what": "the changes proposed to a pack's rules (record 56): typed operations with their scope, reason and evidence, kept with the effect report they were rehearsed into and the approval card a person decided on, who proposed and who decided and why, the rules version an adopted pack edit wrote, the re-sort an adoption queued and what it did",
            "where": "rows of rule_proposal in the registry",
            "files": [],
            "holds": [
                "quasi-identifying: the stations and scanners a report's rows name, and the stacks and datasets it cites",
                "a person's words: the title, the reason and the why of a decision",
                "technical: the operations, the scopes, the counts, the transitions, the cases, the versions, the principals and the times",
            ],
            "counts": { "proposals": rule_proposals, "adopted_proposals": rule_proposals_adopted },
            "kept": "for good: a decided proposal stays with its card and what its re-sort did; an adopted scoped change that a later version of its overlay replaced is retired, not deleted",
            "commands": {
                "read": ["GET /api/packs/{name}/proposals", "GET /api/packs/{name}/proposals/{id}"],
                "change": ["POST /api/packs/{name}/proposals", "POST /api/packs/{name}/proposals/{id}/rehearse", "POST /api/packs/{name}/proposals/{id}/decide", "POST /api/overlays/<id>/adopt (an overlay is adopted through its proposal)"],
                "export": ["GET /api/packs/{name}/proposals/{id}"],
                "delete": "with the registry",
            },
        }),
        serde_json::json!({
            "store": "slice cache",
            "owner": "the registry's operator",
            "what": "the small pictures a model reads of a scan, kept per session so that a re-score after a model update reads them instead of the files (record 55 E5): one folder for each model input's version, whose files are the image's own, keyed by the SOP Instance UIDs of the files they came from, the sha256 of their bytes and the input's version, never by a registry id",
            "where": slice_cache_where,
            "files": [],
            "holds": [
                "quasi-identifying: pictures drawn from the pixels of a subject's scans, which are clinical and never leave the site",
                "technical: the input version, the UIDs and digests that key an entry, and retention.json",
            ],
            "counts": {},
            "kept": "a version an admitted or promoted model reads is kept; one no such model reads is dropped once it has gone unread for 30 days (retention.json keeps when each went unread), looked at after each run that used the cache and by nils cache prune",
            "commands": {
                "read": ["nils cache show"],
                "change": ["nils run <pipeline> --select selection:<name>@<v> (a pipeline that declares the versions it keeps is given the folder)"],
                "export": [],
                "delete": "nils cache prune (the versions no admitted model has read for 30 days); otherwise remove the folder",
            },
        }),
        serde_json::json!({
            "store": "pictures",
            "owner": "the registry's operator",
            "what": "the pictures of a scan, made so that no page waits for a job queue or a whole volume (Wave 5 section 12.7, record 55 H2): a preview for each stack, its three middle planes and every plane at display size as JPEG frames, with a second file for a stack whose files carry burned-in annotation, and the viewing pyramid, every slice at four in-plane levels of 256 by 256 HTJ2K tiles, with its manifest",
            "where": pictures_where,
            "files": [],
            "holds": [
                "quasi-identifying: pictures drawn from the pixels of a subject's scans, which can carry burned-in annotation (a stack's second preview has the top and bottom eighths of its plane blank, which a caller below detail sensitive is served)",
                "technical: the manifests, the windows, the offsets and the digests",
            ],
            "counts": {},
            "kept": "a preview is made again only when its stack's files change (its content digest), and nils preview build --all removes the previews of stacks the registry no longer holds; a pyramid stays until it is built again with --force",
            "commands": {
                "read": ["nils pyramid list", "GET /api/instances/{stack}/manifest"],
                "change": ["nils preview build [--stack <id> | --dataset <name> | --classified <job> | --all]", "nils pyramid build --stack <id>", "nils pyramid pack --all"],
                "export": ["GET /api/instances/{stack}/preview (to a caller who may see pixels: detail quasi, and detail sensitive for a stack with burned-in annotation)"],
                "delete": "remove the folders; nils has no command for one pyramid",
            },
        }),
        serde_json::json!({
            "store": "places export",
            "owner": "the registry's operator",
            "what": "the document nils place export writes: every place in force with its name, role and path, the guarantees its operator declared and its handling, and, for a source place, the dataset it is declared as (its state and trees and its settings: what its PatientID holds, how its subjects are found, its ID type and its cohort), so that a site starting again from an empty registry declares them again (Wave 7a section 15.3); it is written where the operator asks and read by nothing but nils place import",
            "where": "the file nils place export --out names, or its standard output",
            "files": [],
            "holds": ["technical: each place's name, role and path, its guarantees and handling, each dataset's declaration, the registry's id and when the document was made; never a subject's data"],
            "counts": {},
            "kept": "until removed",
            "commands": {
                "read": ["nils place export"],
                "change": ["nils place import <file>"],
                "export": ["nils place export --out <file>"],
                "delete": "remove the file",
            },
        }),
        serde_json::json!({
            "store": "logs",
            "owner": "the registry's operator",
            "what": "none: progress is printed to stderr and not stored; the counts of a run are its batch record",
            "where": "nowhere",
            "files": [],
            "holds": [],
            "counts": {},
            "kept": "not kept",
            "commands": { "read": [], "change": [], "export": [], "delete": "nothing to delete" },
        }),
    ];

    let doc = serde_json::json!({
        "home": dir.display().to_string(),
        "backend": config.backend.name(),
        "registry_id": meta.registry_id,
        "stores": stores,
    });
    Ok(doc)
}

fn custody_print(doc: &serde_json::Value) -> Result<(), Exit> {
    println!(
        "nils custody   registry {}   backend {}",
        doc["home"].as_str().unwrap_or(""),
        doc["backend"].as_str().unwrap_or("")
    );
    println!("every store this registry keeps; nothing is retained that is not listed here");
    for st in doc["stores"].as_array().unwrap() {
        println!();
        println!("{}", s(&st["store"]));
        println!("  what      {}", s(&st["what"]));
        let files = st["files"].as_array().unwrap();
        if files.is_empty() {
            println!("  where     {}", s(&st["where"]));
        }
        for (i, f) in files.iter().enumerate() {
            let label = if i == 0 { "where" } else { "" };
            let size = if f["kind"] == "directory" {
                "directory".to_string()
            } else {
                format!(
                    "{} bytes",
                    f["bytes"]
                        .as_u64()
                        .map(nils_digest::report::thousands)
                        .unwrap_or_default()
                )
            };
            let mode = f["mode"]
                .as_str()
                .map(|m| format!(", mode {m}"))
                .unwrap_or_default();
            println!("  {label:<9} {}   {size}{mode}", s(&f["path"]));
        }
        for h in st["holds"].as_array().unwrap() {
            println!("  holds     {}", s(h));
        }
        let counts = st["counts"].as_object().unwrap();
        if !counts.is_empty() {
            let parts: Vec<String> = counts
                .iter()
                .map(|(k, v)| match v.as_u64() {
                    Some(n) => format!("{} {}", nils_digest::report::thousands(n), counted(k, n)),
                    None => format!("{} {}", k.replace('_', " "), s(v)),
                })
                .collect();
            println!("  now       {}", parts.join(", "));
        }
        println!("  owner     {}", s(&st["owner"]));
        println!("  kept      {}", s(&st["kept"]));
        let c = &st["commands"];
        for (label, key) in [("read", "read"), ("change", "change"), ("export", "export")] {
            let list = c[key].as_array().unwrap();
            if !list.is_empty() {
                println!(
                    "  {label:<9} {}",
                    list.iter().map(s).collect::<Vec<_>>().join("; ")
                );
            }
        }
        println!("  delete    {}", s(&c["delete"]));
    }
    Ok(())
}

/// The custody table as a Markdown page: the record a deployment keeps
/// (C38), without the live counts and sizes that would date it by the hour.
fn custody_markdown(doc: &serde_json::Value) -> String {
    use std::fmt::Write as _;
    let mut page = String::new();
    let _ = writeln!(page, "# Custody\n");
    let _ = writeln!(
        page,
        "Every store the registry at `{}` keeps (backend {}), rendered by `nils custody --markdown`: \
         where it lives, which classes of data it holds (§4.3 of the Wave 1 specification), how long \
         it is kept, and the command that reads, changes, exports or deletes it. Every command named \
         here exists, and nothing is retained that this page does not show. `nils custody` prints the \
         same table with the files and counts of the moment; `--json` is the machine-readable form.\n",
        s(&doc["home"]),
        s(&doc["backend"])
    );
    let home = s(&doc["home"]);
    // a table cell: commands and paths in code font, the column bar escaped
    let cell = |text: &str| -> String {
        let mut out = match text.strip_prefix("nils ") {
            Some(_) => match text.split_once(" (") {
                Some((cmd, note)) => format!("`{cmd}` ({note}"),
                None => format!("`{text}`"),
            },
            None => text.to_string(),
        };
        if !home.is_empty() && out.contains(home) && !out.starts_with('`') {
            let mut fenced = String::new();
            let mut rest = out.as_str();
            while let Some(at) = rest.find(home) {
                fenced.push_str(&rest[..at]);
                let path = &rest[at..];
                let end = path.find([',', ' ', ')']).unwrap_or(path.len());
                fenced.push('`');
                fenced.push_str(&path[..end]);
                fenced.push('`');
                rest = &path[end..];
            }
            fenced.push_str(rest);
            out = fenced;
        }
        out.replace('|', "\\|")
    };
    for st in doc["stores"].as_array().unwrap() {
        let _ = writeln!(page, "## {}\n", s(&st["store"]));
        let _ = writeln!(page, "| | |\n|---|---|");
        let _ = writeln!(page, "| what | {} |", cell(s(&st["what"])));
        let _ = writeln!(page, "| where | {} |", cell(s(&st["where"])));
        let holds: Vec<String> = st["holds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| cell(s(v)))
            .collect();
        let _ = writeln!(
            page,
            "| holds | {} |",
            if holds.is_empty() {
                "nothing".to_string()
            } else {
                holds.join("<br>")
            }
        );
        let _ = writeln!(page, "| owner | {} |", cell(s(&st["owner"])));
        let _ = writeln!(page, "| kept | {} |", cell(s(&st["kept"])));
        let c = &st["commands"];
        for key in ["read", "change", "export"] {
            let list: Vec<String> = c[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| cell(s(v)))
                .collect();
            let _ = writeln!(
                page,
                "| {key} | {} |",
                if list.is_empty() {
                    "no command".to_string()
                } else {
                    list.join("<br>")
                }
            );
        }
        let _ = writeln!(page, "| delete | {} |\n", cell(s(&c["delete"])));
    }
    page
}

/// A count's noun, singular when the count is one: `source_files` is one
/// source file, `studies` one study, `series` stays.
fn counted(key: &str, n: u64) -> String {
    let words = key.replace('_', " ");
    if n == 1 {
        let (head, last) = match words.rsplit_once(' ') {
            Some((h, l)) => (format!("{h} "), l),
            None => (String::new(), words.as_str()),
        };
        let one = if last == "series" {
            last.to_string()
        } else if let Some(stem) = last.strip_suffix("ies") {
            format!("{stem}y")
        } else if last.ends_with("ches") || last.ends_with("sses") {
            last[..last.len() - 2].to_string()
        } else {
            last.strip_suffix('s').unwrap_or(last).to_string()
        };
        return format!("{head}{one}");
    }
    words
}

/// One file of a store: its path, size and mode.
fn file_entry(path: &std::path::Path) -> serde_json::Value {
    let meta = fs::metadata(path).ok();
    let mode = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.as_ref()
                .map(|m| format!("{:o}", m.permissions().mode() & 0o777))
        }
        #[cfg(not(unix))]
        {
            None::<String>
        }
    };
    let directory = meta.as_ref().is_some_and(|m| m.is_dir());
    serde_json::json!({
        "path": path.display().to_string(),
        "kind": if directory { "directory" } else { "file" },
        "bytes": if directory { None } else { meta.as_ref().map(|m| m.len()) },
        "mode": mode,
    })
}

/// The key store's files: one per key.
fn key_files(
    keys: &nils_registry::KeyStore,
    list: &[nils_registry::keys::KeyInfo],
) -> Vec<serde_json::Value> {
    let mut files = vec![file_entry(keys.dir())];
    files.extend(list.iter().map(|k| file_entry(&keys.dir().join(&k.name))));
    files
}

/// A connection string with its password replaced.
fn redact_dsn(dsn: &str) -> String {
    let Some(scheme_end) = dsn.find("://") else {
        return "<dsn>".to_string();
    };
    let rest = &dsn[scheme_end + 3..];
    let Some(at) = rest.rfind('@') else {
        return dsn.to_string();
    };
    let userinfo = &rest[..at];
    let user = userinfo.split(':').next().unwrap_or("");
    let redacted = if userinfo.contains(':') {
        format!("{user}:***")
    } else {
        user.to_string()
    };
    format!("{}://{redacted}{}", &dsn[..scheme_end], &rest[at..])
}

fn n_i64(v: &serde_json::Value) -> String {
    match v.as_i64() {
        Some(n) => n.to_string(),
        None => "-".to_string(),
    }
}

/// The subject a code names.
fn subject_of(registry: &mut Registry, code: &str) -> Result<i64, Exit> {
    linkage::subjects_by_code(registry.store(), &[code.to_string()])?
        .into_iter()
        .next()
        .map(|s| s.id)
        .ok_or_else(|| fail(format!("no subject with code {code}")))
}

/// `nils linkage import`: the CSV read whole, checked whole, then filed,
/// in any shape (record 26 §5). Recorded as a `linkage-import` job whose
/// result is the report; under a worker it adopts the queued row. A CSV
/// the imports door wrote is removed when the import ends, however it ends.
fn import(registry: &mut Registry, store: &mut Store, args: ImportArgs) -> Result<(), Exit> {
    let outcome = import_map(registry, store, &args);
    if args.consume {
        let _ = fs::remove_file(&args.csv);
    }
    outcome
}

fn import_map(registry: &mut Registry, store: &mut Store, args: &ImportArgs) -> Result<(), Exit> {
    use nils_registry::identity_map::{self, Column, Derive, Map, Role, Row};
    use nils_registry::job::{self, Claim, State};
    let mut reader = csv::ReaderBuilder::new()
        .trim(csv::Trim::All)
        .flexible(true)
        .from_path(&args.csv)
        .map_err(|e| usage(format!("{}: {e}", args.csv.display())))?;
    let headers = reader
        .headers()
        .map_err(|e| usage(format!("{}: {e}", args.csv.display())))?
        .clone();
    let column = |name: &str, flag: &str| -> Result<usize, Exit> {
        headers.iter().position(|h| h == name).ok_or_else(|| {
            // the header row of a file without one is values: never echoed
            usage(format!(
                "{}: no column {name:?} in the header, which has {} columns; {flag} names it",
                args.csv.display(),
                headers.len()
            ))
        })
    };
    // the roles, by column: --column names them, else the first shape's
    // three flags do
    let mut roles: Vec<Role> = vec![Role::Ignore; headers.len()];
    if args.column.is_empty() {
        roles[column(&args.id_column, "--id-column")?] = Role::Identifier(args.id_type.clone());
        roles[column(&args.code_column, "--code-column")?] = Role::Code;
    } else {
        for spec in &args.column {
            let (header, role) = spec
                .split_once('=')
                .ok_or_else(|| usage(format!("--column {spec}: HEADER=ROLE")))?;
            let role = Role::parse(role).map_err(|e| usage(format!("--column {spec}: {e}")))?;
            let i = column(header.trim(), "--column")?;
            if roles[i] != Role::Ignore {
                return Err(usage(format!(
                    "--column {spec}: {} was given a role already",
                    header.trim()
                )));
            }
            roles[i] = role;
        }
    }
    let columns: Vec<Column> = headers
        .iter()
        .zip(roles)
        .map(|(h, role)| Column {
            header: h.to_string(),
            role,
        })
        .collect();
    let mut rows = Vec::new();
    for (i, record) in reader.records().enumerate() {
        let line = i + 2;
        let record =
            record.map_err(|e| usage(format!("{} line {line}: {e}", args.csv.display())))?;
        rows.push(Row {
            line,
            cells: record.iter().map(str::to_string).collect(),
        });
    }
    let place_id = match &args.place {
        Some(name) => Some(
            nils_registry::place::by_name(registry.store(), name)?
                .ok_or_else(|| usage(format!("no place named {name}")))?
                .id,
        ),
        None => None,
    };
    let key = registry.pseudonym_key()?;
    let keys = Subkeys::derive(&key);
    let derive = Derive {
        scheme: registry.meta().pseudonym_scheme,
        key: &key,
        display_length: registry.meta().display_length,
    };
    // a dry run is not a job: it writes nothing, so nothing records it
    let job_id = if args.dry_run {
        None
    } else {
        Some(
            job::claim(
                registry.store(),
                &Claim {
                    kind: "linkage-import",
                    name: args.place.as_deref().unwrap_or("identifier map"),
                    args: serde_json::json!({
                        "rows": rows.len(), "columns": columns.iter().map(|c| c.role.name()).collect::<Vec<_>>(),
                        "make_types": args.make_types, "place": args.place, "actor": actor(),
                    }),
                },
            )
            .map_err(|e| fail(e.to_string()))?,
        )
    };
    let report = identity_map::import(
        registry.store(),
        store,
        &keys,
        Some(&derive),
        &Map {
            columns: &columns,
            rows: &rows,
            dry_run: args.dry_run,
            make_types: args.make_types,
            place_id,
            actor: &actor(),
            job_id,
        },
    );
    let report = match report {
        Ok(r) => r,
        Err(e) => {
            if let Some(job) = job_id {
                let _ = job::finish(registry.store(), job, State::Failed, Some(&e.to_string()));
            }
            return Err(fail(e.to_string()));
        }
    };
    registry.refresh_meta()?;
    // a map that merged subjects dropped their sessions: built again here,
    // as after `nils linkage merge`
    if report.written()
        && !report.merges.is_empty()
        && let Err(e) = session_schemes::rebuild_after_merges(registry, &report.merges)
    {
        eprintln!("nils: the merged subjects' sessions were not built again: {e}");
    }
    if let Some(job) = job_id {
        job::set_result(registry.store(), job, &report.as_json())
            .map_err(|e| fail(e.to_string()))?;
        let (state, error) = if report.conflicts.is_empty() {
            (State::Done, None)
        } else {
            (
                State::Failed,
                Some(format!(
                    "{} row(s) refused; nothing was written",
                    report.conflicts.len()
                )),
            )
        };
        job::finish(registry.store(), job, state, error.as_deref())
            .map_err(|e| fail(e.to_string()))?;
    }
    if !report.conflicts.is_empty() {
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&report.as_json()).unwrap_or_default()
            );
        }
        return Err(fail(report.to_string().trim_end().to_string()));
    }
    if report.written() {
        audit(
            registry,
            nils_registry::audit::Action::LinkageImport,
            serde_json::json!({
                "rows": report.rows, "place": place_id,
                "subjects": { "named": report.subjects.named, "known": report.subjects.known, "new": report.subjects.new },
                "identifiers": { "filed": report.identifiers.filed, "known": report.identifiers.known, "new": report.identifiers.new, "types_new": report.identifiers.types_new },
                "held_released": report.held_released,
                "merges": report.merges.len(),
            }),
            job_id.map(|j| serde_json::json!({ "job": j })),
        )?;
    }
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report.as_json()).unwrap_or_default()
        );
    } else if args.column.is_empty() && !args.dry_run {
        // the first shape's line, as it has always read
        println!(
            "imported {} row(s) as {}: {} subject(s) created, {} identifier(s) filed, {} already filed{}",
            report.rows,
            args.id_type,
            report.subjects.new,
            report.identifiers.new,
            report.identifiers.known,
            match report.further {
                0 => String::new(),
                n => format!("; {n} of them a further identifier of a subject that had one"),
            }
        );
        if report.held_released > 0 {
            println!(
                "  {} held file(s) released for the next pseudonymise",
                report.held_released
            );
        }
    } else {
        print!("{report}");
    }
    Ok(())
}

fn s(v: &serde_json::Value) -> &str {
    v.as_str().unwrap_or("-")
}

/// What `nils status` says of a finished job beside its kind: a worker's
/// row says its lane and that the engine starts it again (its arguments
/// are a long command line and no news), any other job the first 80
/// characters of its arguments.
fn other_job_detail(kind: &str, args: &serde_json::Value) -> String {
    if nils_registry::job::is_worker(kind) {
        let lane = args["lane"].as_str().unwrap_or("-");
        return format!("lane {lane}, restarted with the engine");
    }
    let text = args.to_string();
    if text.chars().count() <= 80 {
        return text;
    }
    let cut: String = text.chars().take(80).collect();
    format!("{cut}...")
}

fn n(v: &serde_json::Value) -> String {
    match v.as_u64() {
        Some(n) => nils_digest::report::thousands(n),
        None => "-".to_string(),
    }
}

// --------------------------------------------------------------------------
// Sessions (Wave 3 §5)
// --------------------------------------------------------------------------

fn session_command(home: &Home, command: SessionCommand) -> Result<(), Exit> {
    match command {
        SessionCommand::List(args) => session_list(home, args),
        SessionCommand::Rebuild(args) => session_rebuild(home, args),
        SessionCommand::Scheme { command } => scheme_command(home, command),
    }
}

fn read_scheme(path: &Path) -> Result<session::Scheme, Exit> {
    let text =
        fs::read_to_string(path).map_err(|e| usage(format!("--scheme {}: {e}", path.display())))?;
    session::Scheme::parse(&text).map_err(|e| usage(format!("{}: {e}", path.display())))
}

pub(crate) fn stored_scheme(registry: &mut Registry, name: &str) -> Result<session::Scheme, Exit> {
    kept_scheme(registry, name)?.ok_or_else(|| {
        fail(format!(
            "no scheme called {name}; `nils session scheme list` says what there is"
        ))
    })
}

/// The session scheme a door names (#453): 404 `no scheme called NAME`
/// where the registry keeps none, 500 only where the store fails.
pub(crate) fn scheme_named(
    registry: &mut Registry,
    name: &str,
) -> Result<session::Scheme, crate::serve::Reply> {
    kept_scheme(registry, name)
        .map_err(crate::serve::Reply::from)?
        .ok_or_else(|| {
            crate::serve::Reply::error(
                404,
                format!("no scheme called {name}; GET /api/session-schemes says what there is"),
            )
        })
}

/// The session scheme the registry keeps under a name, or none where it
/// keeps none.
pub(crate) fn kept_scheme(
    registry: &mut Registry,
    name: &str,
) -> Result<Option<session::Scheme>, Exit> {
    let store = registry.store();
    let row = store
        .query_opt(
            &format!(
                "SELECT definition FROM {} WHERE name = {}",
                store.qualified("session_scheme"),
                store.dialect().param(1, Type::Text)
            ),
            &[Param::Text(name.to_string())],
        )
        .map_err(|e| fail(e.to_string()))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let text = row.text(0).map_err(|e| fail(e.to_string()))?.to_string();
    session::Scheme::from_json(&text)
        .map(Some)
        .map_err(|e| fail(e.to_string()))
}

fn scheme_command(home: &Home, command: SchemeCommand) -> Result<(), Exit> {
    let mut registry = open(home)?;
    match command {
        SchemeCommand::Add {
            name,
            file,
            note,
            force,
        } => {
            let scheme = read_scheme(&file)?;
            match crate::session_schemes::keep(
                &mut registry,
                &name,
                &scheme,
                note.as_deref(),
                force,
            )? {
                crate::session_schemes::Kept::Replaced => println!("scheme {name} replaced"),
                crate::session_schemes::Kept::New => println!("scheme {name} kept"),
            }
            Ok(())
        }
        SchemeCommand::List => {
            let store = registry.store();
            let rows = store
                .query(
                    &format!(
                        "SELECT name, created_at, note FROM {} ORDER BY name",
                        store.qualified("session_scheme")
                    ),
                    &[],
                )
                .map_err(|e| fail(e.to_string()))?;
            if rows.is_empty() {
                println!("no schemes kept; `nils session list` uses the default");
                return Ok(());
            }
            for r in &rows {
                let name = r.text(0).unwrap_or_default();
                let when = r.text(1).unwrap_or_default();
                let note = r.opt_text(2).ok().flatten().unwrap_or("");
                println!("{name:20} {when:20} {note}");
            }
            Ok(())
        }
        SchemeCommand::Show { name, json } => {
            let scheme = stored_scheme(&mut registry, &name)?;
            let text = if json {
                serde_json::to_string_pretty(&scheme)
            } else {
                serde_json::to_string_pretty(&serde_json::json!({ "session": scheme }))
            }
            .map_err(|e| fail(format!("will not serialize: {e}")))?;
            println!("{text}");
            Ok(())
        }
        SchemeCommand::Remove { name } => {
            let store = registry.store();
            let n = store
                .execute(
                    &format!(
                        "DELETE FROM {} WHERE name = {}",
                        store.qualified("session_scheme"),
                        store.dialect().param(1, Type::Text)
                    ),
                    &[Param::Text(name.clone())],
                )
                .map_err(|e| fail(e.to_string()))?;
            if n == 0 {
                return Err(fail(format!("no scheme called {name}")));
            }
            println!("scheme {name} forgotten");
            Ok(())
        }
    }
}

/// The scheme a session verb works under, and its anchors from outside the
/// timeline.
fn scheme_and_anchors(
    registry: &mut Registry,
    scheme_file: Option<&Path>,
    scheme_name: Option<&str>,
    anchors_file: Option<&Path>,
) -> Result<(session::Scheme, nils_session::Anchors), Exit> {
    let scheme = match (scheme_file, scheme_name) {
        (Some(path), _) => read_scheme(path)?,
        (None, Some(name)) => stored_scheme(registry, name)?,
        (None, None) => session::Scheme::default(),
    };
    let explicit = match anchors_file {
        Some(path) => read_anchors(path)?,
        None => BTreeMap::new(),
    };
    if scheme.anchor == session::Anchor::Explicit && explicit.is_empty() {
        return Err(usage(
            "anchor `explicit` needs --anchors FILE, a CSV of `code,date`",
        ));
    }
    let anchors = nils_session::Anchors::resolve(registry, &scheme, explicit)
        .map_err(|e| usage(e.to_string()))?;
    Ok((scheme, anchors))
}

fn session_rebuild(home: &Home, args: SessionRebuildArgs) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let (scheme, anchors) = scheme_and_anchors(
        &mut registry,
        args.scheme.as_deref(),
        args.name.as_deref(),
        args.anchors.as_deref(),
    )?;
    let done = nils_session::ensure(
        &mut registry,
        &scheme,
        &anchors,
        args.subject.as_deref(),
        args.force,
    )
    .map_err(|e| fail(e.to_string()))?;
    if args.json {
        let doc = serde_json::json!({
            "scheme": scheme,
            "digest": scheme.digest(),
            "window_days": scheme.window_days,
            "rebuilt": done,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return Ok(());
    }
    println!(
        "{} {}: {} unchanged, {} rebuilt; {} {} under scheme {}, {} labelled; \
         {} spans moved, {} gone; {} picks re-keyed, {} withdrawn; {} review items",
        done.subjects,
        counted("subjects", done.subjects as u64),
        done.unchanged,
        done.rebuilt,
        done.sessions,
        counted("sessions", done.sessions as u64),
        scheme.digest(),
        done.relabelled,
        done.moved,
        done.vanished,
        done.picks_rekeyed,
        done.picks_withdrawn,
        done.items
    );
    // Record 35 finding 7: what no timeline could take, named rather than
    // made into a session with nothing in it.
    if done.empty_studies > 0 || done.without_a_study > 0 {
        println!(
            "  {} {} hold no series and made no session; {} {} own series and no study",
            done.empty_studies,
            counted("studies", done.empty_studies as u64),
            done.without_a_study,
            counted("subjects", done.without_a_study as u64),
        );
    }
    Ok(())
}

fn session_list(home: &Home, args: SessionListArgs) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let (scheme, anchors) = scheme_and_anchors(
        &mut registry,
        args.scheme.as_deref(),
        args.name.as_deref(),
        args.anchors.as_deref(),
    )?;
    // Wave 4b §7: the cache is what every reader reads; a list refreshes it
    // for the subjects whose timeline changed, then reads it.
    nils_session::ensure(
        &mut registry,
        &scheme,
        &anchors,
        args.subject.as_deref(),
        false,
    )
    .map_err(|e| fail(e.to_string()))?;
    let cached = nils_session::sessions_of(registry.store(), &scheme, args.subject.as_deref())
        .map_err(|e| fail(e.to_string()))?;

    let mut out: Vec<serde_json::Value> = Vec::new();
    let (mut n_sessions, mut n_flagged) = (0u64, 0u64);
    let mut codes: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    for s in &cached {
        codes.insert(s.code.as_str());
        n_sessions += 1;
        if s.flagged {
            n_flagged += 1;
        }
        if args.flagged && !s.flagged {
            continue;
        }
        out.push(serde_json::json!({
            "subject": s.code,
            "session": s.id,
            "label": s.label,
            "first": s.first.to_string(),
            "last": s.last.to_string(),
            "studies": s.studies.len(),
            "months": s.months,
            "nominal": s.nominal,
            "offset_months": s.offset_months.map(|m| (m * 100.0).round() / 100.0),
            "flagged": s.flagged,
            "reason": s.reason,
            "has_primary": s.has_primary,
        }));
    }
    let n_subjects = codes.len();

    if args.json {
        let doc = serde_json::json!({
            "scheme": scheme,
            "subjects": n_subjects,
            "sessions": n_sessions,
            "flagged": n_flagged,
            "rows": out,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return Ok(());
    }

    // The code's length is the pseudonym scheme's, which differs per registry,
    // so the column is as wide as the codes rather than a guess that truncates.
    let wide = out
        .iter()
        .filter_map(|r| r["subject"].as_str().map(str::len))
        .max()
        .unwrap_or(0)
        .max("subject".len());
    println!(
        "{:<wide$} {:<8} {:<11} {:<11} {:>7} {:>8}  note",
        "subject", "label", "from", "to", "studies", "months"
    );
    for row in &out {
        let text = |k: &str| row[k].as_str().unwrap_or("-").to_string();
        let months = match row["offset_months"].as_f64() {
            Some(m) => format!("{m:.1}"),
            None => "-".into(),
        };
        let mut note = match row["reason"].as_str() {
            Some(r) => r.to_string(),
            None if row["months"].is_number() && row["nominal"].is_null() => "off schedule".into(),
            None => String::new(),
        };
        // §6. Said here because it is a property of the occasion, and this is
        // the command that derives occasions: a session with no primary
        // anywhere is one whose secondaries are all it has.
        if let Some(what) = match row["has_primary"].as_bool() {
            Some(false) => Some("rescue"),
            None => Some("primary unknown"),
            Some(true) => None,
        } {
            if !note.is_empty() {
                note.push_str(", ");
            }
            note.push_str(what);
        }
        let line = format!(
            "{:<wide$} {:<8} {:<11} {:<11} {:>7} {:>8}  {}",
            text("subject"),
            row["label"].as_str().unwrap_or("-"),
            text("first"),
            text("last"),
            row["studies"].as_u64().unwrap_or(0),
            months,
            note
        );
        println!("{}", line.trim_end());
    }
    let subjects = n_subjects as u64;
    println!(
        "{subjects} {}, {n_sessions} {}, {n_flagged} worth a look",
        counted("subjects", subjects),
        counted("sessions", n_sessions)
    );
    Ok(())
}

/// Month zero per subject, from a CSV of `code,date`.
fn read_anchors(path: &Path) -> Result<BTreeMap<String, Day>, Exit> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_path(path)
        .map_err(|e| usage(format!("--anchors {}: {e}", path.display())))?;
    let mut out = BTreeMap::new();
    for (i, record) in reader.records().enumerate() {
        let record = record.map_err(|e| usage(format!("--anchors line {}: {e}", i + 1)))?;
        let (Some(code), Some(date)) = (record.get(0), record.get(1)) else {
            return Err(usage(format!(
                "--anchors line {}: a row is `code,date`",
                i + 1
            )));
        };
        let code = code.trim();
        // A header, if there is one.
        if i == 0 && code.eq_ignore_ascii_case("code") {
            continue;
        }
        let Some(day) = Day::parse(date) else {
            return Err(usage(format!(
                "--anchors line {}: {date} is not a date",
                i + 1
            )));
        };
        out.insert(code.to_string(), day);
    }
    Ok(out)
}

// --------------------------------------------------------------------------
// Picks (Wave 3 §10)
// --------------------------------------------------------------------------

fn pick_command(home: &Home, command: PickCommand) -> Result<(), Exit> {
    match command {
        PickCommand::Run(args) => pick_run(home, args),
        PickCommand::List {
            role,
            borders,
            subject,
            dataset,
            cohort,
            json,
        } => pick_list(
            home,
            role,
            borders,
            subject,
            (dataset.as_deref(), cohort.as_deref()),
            json,
        ),
        PickCommand::Explain { id, json } => pick_explain(home, id, json),
        PickCommand::Set(args) => pick_set(home, args),
        PickCommand::Withdraw { id, why, json } => pick_withdraw(home, id, why, json),
    }
}

/// Record 42 S3: `nils pick set`, a person's pick.
fn pick_set(home: &Home, args: PickSetArgs) -> Result<(), Exit> {
    let dir = pack_dir(home, args.pack_dir)?;
    let found = packs_in(&dir)?
        .into_iter()
        .find(|p| p.file_name().is_some_and(|f| f == args.pack.as_str()))
        .ok_or_else(|| fail(format!("no pack named {} in {}", args.pack, dir.display())))?;
    let pack = nils_pack::load(&found, None).map_err(|e| fail(e.to_string()))?;
    let mut registry = open(home)?;
    let scheme = match (&args.scheme, &args.scheme_name) {
        (Some(path), _) => read_scheme(path)?,
        (None, Some(name)) => stored_scheme(&mut registry, name)?,
        (None, None) => session::Scheme::default(),
    };
    let who = actor();
    let picked = nils_classify::picking::set_person(
        &mut registry,
        &pack,
        &scheme,
        &nils_classify::picking::PersonPick {
            role: &args.role,
            stacks: &args.stacks,
            model: args.pick.as_deref(),
            why: &args.why,
            actor: &who,
            campaign: None,
            occasion: None,
            scope: None,
            made_in: None,
        },
    )
    .map_err(|e| match e {
        nils_classify::picking::PersonError::Refused(m) => usage(m),
        other => fail(other.to_string()),
    })?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&picked)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return Ok(());
    }
    println!(
        "pick {}: the {} of the occasion on {}, by a person",
        picked.id, picked.role, picked.session_day
    );
    println!(
        "  stacks           {}",
        picked
            .stacks
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "  overrules        {} run's pick(s)",
        picked.overruled.len()
    );
    if !picked.replaced.is_empty() {
        println!(
            "  replaces         {} earlier person's pick(s)",
            picked.replaced.len()
        );
    }
    println!("  answers          {} review item(s)", picked.answered);
    Ok(())
}

/// Record 42 S3: `nils pick withdraw`, a person's pick withdrawn.
fn pick_withdraw(home: &Home, id: i64, why: Option<String>, json: bool) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let done =
        nils_classify::picking::withdraw_person(&mut registry, id, &actor(), why.as_deref(), None)
            .map_err(|e| match e {
                nils_classify::picking::PersonError::Refused(m) => usage(m),
                other => fail(other.to_string()),
            })?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&done)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return Ok(());
    }
    println!(
        "pick {id} withdrawn; {} run's pick(s) apply again",
        done.restored.len()
    );
    Ok(())
}

fn pick_run(home: &Home, args: PickArgs) -> Result<(), Exit> {
    let dir = pack_dir(home, args.pack_dir)?;
    let found = packs_in(&dir)?
        .into_iter()
        .find(|p| p.file_name().is_some_and(|f| f == args.pack.as_str()))
        .ok_or_else(|| fail(format!("no pack named {} in {}", args.pack, dir.display())))?;
    let overlay = load_overlay(args.overlay.as_ref())?;
    let pack = nils_pack::load(&found, overlay.as_ref()).map_err(|e| fail(e.to_string()))?;
    if pack.picks.is_empty() {
        // record 55 H2 (round 4): the step after a sort with a pack that
        // picks nothing has nothing to do, which is not a failure
        if args.after_sort.is_some() || args.after_resort.is_some() {
            println!(
                "{} declares no picks, so there is nothing to choose",
                pack.id()
            );
            return Ok(());
        }
        return Err(fail(format!(
            "{} declares no picks, so there is nothing to choose",
            pack.id()
        )));
    }

    let mut registry = open(home)?;
    // A pick is made under a session scheme, because a session is derived and
    // the same studies are one occasion or two depending on it. The row says
    // which, so a pick made under one scheme is not mistaken for one made
    // under another.
    let scheme = match (&args.scheme, &args.scheme_name) {
        (Some(path), _) => read_scheme(path)?,
        (None, Some(name)) => stored_scheme(&mut registry, name)?,
        (None, None) => session::Scheme::default(),
    };

    // record 55 H2: a run for a cohort or a dataset decides their subjects'
    // occasions, scored against the whole registry
    let only = match (&args.cohort, &args.dataset) {
        // record 55 H2 (round 4): the subjects a sort judged, as the step
        // after it
        _ if args.after_sort.is_some() => {
            let job = args.after_sort.unwrap_or_default();
            let sorted = crate::pick_after::sorted_by(registry.store(), job)
                .map_err(|e| fail(e.to_string()))?;
            Some(nils_classify::picking::Only {
                label: format!("sort:{job}"),
                subjects: sorted.subjects,
                datasets: sorted.datasets,
            })
        }
        // 2026-12-10: the subjects a re-sort sorted again, as the step after
        // it (the sorts it ran are kept in its result)
        _ if args.after_resort.is_some() => {
            let job = args.after_resort.unwrap_or_default();
            let ran = nils_registry::job::show(registry.store(), job)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| usage(format!("no job {job}")))?;
            let sorts = crate::pick_after::resort_jobs(ran.result.as_ref());
            let sorted = crate::pick_after::sorted_by_jobs(registry.store(), &sorts)
                .map_err(|e| fail(e.to_string()))?;
            Some(nils_classify::picking::Only {
                label: crate::pick_after::resort_name(job),
                subjects: sorted.subjects,
                datasets: sorted.datasets,
            })
        }
        (Some(name), _) => {
            let subjects = nils_registry::cohort::open_members_of(registry.store(), name)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| usage(format!("no cohort named {name}")))?;
            Some(nils_classify::picking::Only {
                label: format!("cohort:{name}"),
                subjects,
                datasets: Vec::new(),
            })
        }
        (None, Some(name)) => {
            let name = name.trim_start_matches('@');
            let place = dataset_named(&mut registry, &format!("@{name}"))?;
            let subjects = crate::chain::dataset_subjects(registry.store(), &place)
                .map_err(|e| fail(e.to_string()))?;
            Some(nils_classify::picking::Only {
                label: format!("dataset:{name}"),
                subjects,
                datasets: vec![name.to_string()],
            })
        }
        (None, None) => None,
    };
    // record 55, decision 6: the scopes the run decides
    let scopes = crate::pick_scopes::of_run(
        registry.store(),
        args.own_rules,
        args.cohort.as_deref(),
        args.dataset.as_deref().map(|d| d.trim_start_matches('@')),
        only.as_ref().map(|o| &o.subjects),
        args.subject.as_deref(),
    )
    .map_err(|e| match e {
        crate::pick_scopes::Error::Usage(m) => usage(m),
        crate::pick_scopes::Error::Store(e) => fail(e.to_string()),
    })?;
    let report = nils_classify::picking::run_scopes(
        &mut registry,
        &pack,
        &scheme,
        args.subject.as_deref(),
        only.as_ref(),
        &scopes,
        &format!("pick:{}", pack.id()),
    )
    .map_err(|e| fail(e.to_string()))?;

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return Ok(());
    }
    println!("pick with {} against {}", pack.id(), report.reference);
    if let (Some(only), Some(n)) = (&report.only, report.subjects) {
        println!("  for              {only} ({n} subject(s))");
    }
    // 2026-10-12: what was written, or why nothing was
    println!("  {}", report.said);
    println!("  occasions        {:>12}", report.sessions);
    println!("  picked           {:>12}", report.written);
    println!("  nothing eligible {:>12}", report.empty);
    println!("  {:<16} {:>12}", "person's stands", report.standing);
    println!("  {:<16} {:>12}", "for review", report.raised);
    for (why, n) in &report.borders {
        println!("  {why:<16} {n:>12}   worth a person's eye");
    }
    for r in &report.rules {
        let scope = r.scope.as_ref().map_or("the pack's".to_string(), |s| {
            format!(
                "{} {}",
                s["kind"].as_str().unwrap_or(""),
                s["name"].as_str().unwrap_or("")
            )
        });
        println!(
            "  rules            {scope}, version {}: {} picked of {} occasions",
            r.version, r.written, r.sessions
        );
    }
    if report.settled > 0 {
        println!(
            "  {:<16} {:>12}   settled by the rules",
            "borders closed", report.settled
        );
    }
    println!("  {:.1} s", report.seconds);
    Ok(())
}

fn pick_list(
    home: &Home,
    role: Option<String>,
    borders: bool,
    subject: Option<String>,
    scope: (Option<&str>, Option<&str>),
    json: bool,
) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let store = registry.store();
    // one place of truth (2026-10-11): the main scans as every reader reads
    // them, a scope's named or each subject's own dataset's
    let named = match scope {
        (Some(d), _) => Some(
            nils_registry::pick_rules::Scope::dataset(store, d)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| usage(format!("no dataset named {d}")))?,
        ),
        (None, Some(c)) => Some(
            nils_registry::pick_rules::Scope::cohort(store, c)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| usage(format!("no cohort named {c}")))?,
        ),
        (None, None) => None,
    };
    let picks = nils_registry::pick_truth::Of::of_scope(store, named.as_ref())
        .map_err(|e| fail(e.to_string()))?
        .picks(store);
    let mut where_parts = vec!["1 = 1".to_string()];
    if let Some(r) = &role {
        where_parts.push(format!("p.role = '{}'", r.replace('\'', "''")));
    }
    if borders {
        where_parts.push("p.borders IS NOT NULL".to_string());
    }
    if let Some(c) = &subject {
        where_parts.push(format!("su.code = '{}'", c.replace('\'', "''")));
    }
    let sql = format!(
        "SELECT p.id, su.code, p.role, {}, p.score, p.margin, p.borders, p.actor, \
                p.author_kind, COUNT(ps.stack_id), p.why \
         FROM {picks} p JOIN {} su ON su.id = p.subject_id \
         LEFT JOIN {} ps ON ps.pick_id = p.id \
         WHERE {} \
         GROUP BY p.id, su.code, p.role, {}, p.score, p.margin, p.borders, p.actor, p.author_kind, p.why \
         ORDER BY su.code, {}, p.role",
        text_of(store, "pick", "session_day"),
        store.qualified("subject"),
        store.qualified("pick_stack"),
        where_parts.join(" AND "),
        text_of(store, "pick", "session_day"),
        text_of(store, "pick", "session_day"),
    );
    let mut rows = store.query(&sql, &[]).map_err(|e| fail(e.to_string()))?;
    // record 48, D1 of the move: a pick of a stack of a sample sealed now is
    // not listed without --unsealed-access
    if !sealed::keyboard_reads() {
        let sql = format!(
            "SELECT DISTINCT ps.pick_id FROM {} ps WHERE EXISTS (SELECT 1 FROM {} ss \
             WHERE ss.stack_id = ps.stack_id AND ss.unsealed_at IS NULL)",
            store.qualified("pick_stack"),
            store.qualified("sealed_stack")
        );
        let held: std::collections::BTreeSet<i64> = store
            .query(&sql, &[])
            .map_err(|e| fail(e.to_string()))?
            .iter()
            .filter_map(|r| r.int(0).ok())
            .collect();
        let before = rows.len();
        rows.retain(|r| !r.int(0).is_ok_and(|id| held.contains(&id)));
        if rows.len() < before {
            eprintln!(
                "nils pick: {} pick(s) of stacks of a sealed certification sample left out (record 48)",
                before - rows.len()
            );
        }
    }

    if json {
        let out: Vec<serde_json::Value> = rows
            .iter()
            .map(|r| {
                serde_json::json!({
                    "id": r.int(0).unwrap_or(0),
                    "subject": r.text(1).unwrap_or_default(),
                    "role": r.text(2).unwrap_or_default(),
                    "session": r.text(3).unwrap_or_default(),
                    "score": r.double(4).unwrap_or(0.0),
                    "margin": r.double(5).unwrap_or(0.0),
                    "borders": r.opt_text(6).ok().flatten(),
                    "actor": r.text(7).unwrap_or_default(),
                    "author_kind": r.text(8).unwrap_or_default(),
                    "stacks": r.int(9).unwrap_or(0),
                    "why": r.opt_text(10).ok().flatten(),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&out)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return Ok(());
    }
    let wide = rows
        .iter()
        .filter_map(|r| r.text(1).ok().map(str::len))
        .max()
        .unwrap_or(0)
        .max("subject".len());
    println!(
        "{:>6}  {:<wide$} {:<6} {:<11} {:>6} {:>7} {:>7}  note",
        "id", "subject", "role", "session", "score", "margin", "stacks"
    );
    for r in &rows {
        let note = match r.opt_text(6).ok().flatten() {
            Some(b) => b.to_string(),
            None => String::new(),
        };
        // §10.1: whose pick it is, said here because a person's overrules the
        // agent's and a reader should not have to guess which they are seeing.
        let who = r.text(8).unwrap_or_default();
        let note = if who == "agent" {
            note
        } else {
            format!(
                "{note}{}by a {who}",
                if note.is_empty() { "" } else { ", " }
            )
        };
        // record 51 R2: a person's pick of no stack says nothing stands here
        let note = if r.int(9).unwrap_or(0) == 0 {
            format!("no stack stands here, {note}")
        } else {
            note
        };
        println!(
            "{:>6}  {:<wide$} {:<6} {:<11} {:>6.3} {:>7.3} {:>7}  {}",
            r.int(0).unwrap_or(0),
            r.text(1).unwrap_or_default(),
            r.text(2).unwrap_or_default(),
            r.text(3).unwrap_or_default(),
            r.double(4).unwrap_or(0.0),
            r.double(5).unwrap_or(0.0),
            r.int(9).unwrap_or(0),
            note.trim_end()
        );
    }
    println!("{}", counted_line(rows.len() as u64, "picks"));
    Ok(())
}

/// Every stack id a document names, under a `stack` or `stack_id` key at
/// any depth.
fn stacks_named(v: &serde_json::Value, out: &mut Vec<i64>) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, x) in m {
                if (k == "stack" || k == "stack_id")
                    && let Some(id) = x.as_i64()
                {
                    out.push(id);
                }
                stacks_named(x, out);
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| stacks_named(x, out)),
        _ => {}
    }
}

fn counted_line(n: u64, noun: &str) -> String {
    format!("{n} {}", counted(noun, n))
}

/// Why one pick came out the way it did: every component, and what it read.
///
/// v0 computes the same breakdown and keeps it only in the response of the
/// request that asked, so a pick made last year cannot be explained at all.
fn pick_explain(home: &Home, id: i64, json: bool) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let store = registry.store();
    let d = store.dialect();
    let sql = format!(
        "SELECT p.role, su.code, {}, p.score, p.margin, p.runner_up_score, p.borders, \
                {}, {}, p.reference, p.scheme, p.pack, p.pack_version, p.actor, p.author_kind \
         FROM {} p JOIN {} su ON su.id = p.subject_id WHERE p.id = {}",
        text_of(store, "pick", "session_day"),
        text_of(store, "pick", "parts"),
        text_of(store, "pick", "considered"),
        store.qualified("pick"),
        store.qualified("subject"),
        d.param(1, Type::Int),
    );
    let row = store
        .query_opt(&sql, &[Param::Int(id)])
        .map_err(|e| fail(e.to_string()))?
        .ok_or_else(|| fail(format!("no pick {id}")))?;
    let parts: serde_json::Value = row
        .opt_text(7)
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or(serde_json::Value::Null);
    let considered: serde_json::Value = row
        .opt_text(8)
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str(t).ok())
        .unwrap_or(serde_json::Value::Null);
    let stacks = store
        .query(
            &format!(
                "SELECT stack_id FROM {} WHERE pick_id = {} ORDER BY stack_id",
                store.qualified("pick_stack"),
                store.dialect().param(1, Type::Int)
            ),
            &[Param::Int(id)],
        )
        .map_err(|e| fail(e.to_string()))?;
    let chosen: Vec<i64> = stacks.iter().filter_map(|r| r.int(0).ok()).collect();
    // record 48, D1 of the move: a pick that chose or weighed a stack of a
    // sample sealed now is not explained without --unsealed-access
    let mut weighed = chosen.clone();
    stacks_named(&considered, &mut weighed);
    if !sealed::keyboard_withheld(store, &weighed)
        .map_err(|e| fail(e.to_string()))?
        .is_empty()
    {
        return Err(usage(sealed::refusal(&format!("pick {id}"))));
    }

    if json {
        let v = serde_json::json!({
            "id": id,
            "role": row.text(0).unwrap_or_default(),
            "subject": row.text(1).unwrap_or_default(),
            "session": row.text(2).unwrap_or_default(),
            "score": row.double(3).unwrap_or(0.0),
            "margin": row.double(4).unwrap_or(0.0),
            "runner_up_score": row.double(5).unwrap_or(0.0),
            "borders": row.opt_text(6).ok().flatten(),
            "reference": row.text(9).unwrap_or_default(),
            "scheme": row.text(10).unwrap_or_default(),
            "pack": format!("{}@{}", row.text(11).unwrap_or_default(), row.text(12).unwrap_or_default()),
            "actor": row.text(13).unwrap_or_default(),
            "author_kind": row.text(14).unwrap_or_default(),
            "stacks": chosen,
            "parts": parts,
            "considered": considered,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&v)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return Ok(());
    }

    println!(
        "pick {id}: the {} of {} on {}",
        row.text(0).unwrap_or_default(),
        row.text(1).unwrap_or_default(),
        row.text(2).unwrap_or_default()
    );
    if chosen.is_empty() {
        // record 51 R2: a person's pick of no stack
        println!("  chosen           no stack stands for the role here");
    } else {
        println!(
            "  chosen           {}   scored {:.3}, ahead by {:.1}%",
            chosen
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            row.double(3).unwrap_or(0.0),
            row.double(4).unwrap_or(0.0) * 100.0
        );
    }
    println!(
        "  by               {} ({})",
        row.text(13).unwrap_or_default(),
        row.text(14).unwrap_or_default()
    );
    // The two things v0 does not record, and without which a pick cannot be
    // reproduced: which population the cohort-relative components read, and
    // which scheme decided what the occasion was.
    println!("  against          {}", row.text(9).unwrap_or_default());
    println!("  session scheme   {}", row.text(10).unwrap_or_default());
    if let Some(b) = row.opt_text(6).ok().flatten() {
        println!("  worth a look     {b}");
        // Record 51: what each border found (the retake's variant, the
        // twin's stacks, the slice count and its bounds).
        if let Some(notes) = parts["notes"].as_object() {
            for (k, v) in notes {
                println!("      {k}: {}", v.as_str().unwrap_or(""));
            }
        }
    }
    if let Some(list) = parts["parts"].as_array() {
        println!("  what decided it");
        for p in list {
            println!(
                "      {:<9} {:.2} x {:.2} = {:.3}   {}",
                p["name"].as_str().unwrap_or(""),
                p["score"].as_f64().unwrap_or(0.0),
                p["weight"].as_f64().unwrap_or(0.0),
                p["score"].as_f64().unwrap_or(0.0) * p["weight"].as_f64().unwrap_or(0.0),
                p["saw"].as_str().unwrap_or("")
            );
        }
        if let Some(m) = parts["penalty"].as_f64()
            && m != 1.0
        {
            println!("      {:<9} x{m}", "penalty");
        }
    }
    if let Some(list) = considered.as_array()
        && list.len() > 1
    {
        println!("  what else was there");
        for c in list.iter().skip(1) {
            println!(
                "      {:.3}   stacks {}",
                c["score"].as_f64().unwrap_or(0.0),
                c["stacks"]
            );
        }
    }
    Ok(())
}

// --------------------------------------------------------------------------
/// The selection's items, from the flags and from `--select`, in the one
/// grammar `nils select` and `nils release` share (Wave 4a section 8).
///
/// A release takes a selection and does not compute one: what a study means
/// by its cohort is a query, and the query AST is the door for that. So this
/// reads lists, from flags or from a file, and `-` is standard input so the
/// answer to a query can be piped in rather than typed.
fn selection_items(
    subjects: &[String],
    sessions: &[String],
    stacks: &[i64],
    cohorts: &[String],
    axes: &[String],
    select: Option<&str>,
) -> Result<Vec<nils_release::select::Item>, Exit> {
    use nils_release::select;
    let mut out: Vec<select::Item> = Vec::new();
    for name in cohorts {
        out.push(select::Item::Cohort(name.clone()));
    }
    for s in subjects {
        out.push(select::Item::Subject(s.clone()));
    }
    for text in sessions {
        match select::Item::parse(text).map_err(usage)? {
            Some(item @ select::Item::Session(..)) => out.push(item),
            _ => {
                return Err(usage(format!(
                    "{text} is not a session; those are <subject>:<label>, as `nils session list` prints them"
                )));
            }
        }
    }
    for id in stacks {
        out.push(select::Item::Stack(*id));
    }
    for text in axes {
        match select::Item::parse(text).map_err(usage)? {
            Some(item @ select::Item::Axis(..)) => out.push(item),
            _ => {
                return Err(usage(format!(
                    "{text} is not an axis; those are <axis>=<value>"
                )));
            }
        }
    }
    let Some(from) = select else {
        return Ok(out);
    };
    let text = match from {
        "-" => {
            let mut buffer = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                .map_err(|e| fail(format!("standard input: {e}")))?;
            buffer
        }
        path => std::fs::read_to_string(path).map_err(|e| fail(format!("{path}: {e}")))?,
    };
    out.extend(select::Item::parse_all(&text).map_err(|e| usage(format!("the selection: {e}")))?);
    Ok(out)
}

/// Resolve the items, and refuse if any did not: a release that releases
/// less than it was asked for, silently, is the failure mode this exists
/// to prevent.
fn resolve_or_refuse(
    registry: &mut Registry,
    items: &[nils_release::select::Item],
    pack: Option<&nils_pack::pack::Pack>,
) -> Result<nils_release::select::Resolved, Exit> {
    use nils_release::{run, select};
    let resolved = select::resolve(registry, items, pack).map_err(|e| match e {
        run::Error::Refused(m) => usage(m),
        other => fail(other.to_string()),
    })?;
    if !resolved.unresolved.is_empty() {
        let mut lines = vec![format!(
            "{} item(s) of the selection did not resolve:",
            resolved.unresolved.len()
        )];
        for (item, why) in &resolved.unresolved {
            lines.push(format!("  {:<24} {why}", item.describe()));
        }
        lines
            .push("nothing was released; `nils select` shows what a selection reaches".to_string());
        return Err(usage(lines.join("\n")));
    }
    Ok(resolved)
}

/// `nils audit list` (Wave 4a section 9.2).
fn audit_list(
    home: &Home,
    principal: Option<String>,
    action: Option<String>,
    since: Option<String>,
    limit: usize,
    json: bool,
) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let rows = nils_registry::audit::list(
        registry.store(),
        &nils_registry::audit::Filter {
            principal,
            action,
            since,
            limit,
        },
    )?;
    if json {
        let doc: Vec<serde_json::Value> = rows.iter().map(|r| r.as_json()).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).map_err(|e| fail(e.to_string()))?
        );
        return Ok(());
    }
    if rows.is_empty() {
        println!("no audit rows");
        return Ok(());
    }
    for r in &rows {
        println!(
            "  {:>6}  {:<20} {:<24} {:<18} {}",
            r.id,
            &r.at[..r.at.len().min(19)],
            r.principal,
            r.action,
            r.scope
        );
    }
    Ok(())
}

/// `nils jobs`: the one job model at the command line (Wave 4a section 9.1).
fn jobs_command(home: &Home, command: JobsCommand) -> Result<(), Exit> {
    use nils_registry::job::{self, State};
    let mut registry = open(home)?;
    let store = registry.store();
    let err = |e: job::Error| fail(e.to_string());
    match command {
        JobsCommand::List { all, limit, json } => {
            let jobs = job::list(store, all, limit).map_err(err)?;
            if json {
                let mut doc: Vec<serde_json::Value> =
                    jobs.iter().map(crate::failures::job_doc).collect();
                crate::made::jobs(store, &mut doc);
                // record 48, D1 of the move: no unit's QC of a sealed stack,
                // unless --unsealed-access says why
                if !sealed::keyboard_reads() {
                    for d in &mut doc {
                        pipelines::job_unsealed(store, d).map_err(fail)?;
                    }
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&doc).map_err(|e| fail(e.to_string()))?
                );
                return Ok(());
            }
            if jobs.is_empty() {
                println!(
                    "{}",
                    if all {
                        "no jobs"
                    } else {
                        "no job is queued or running; --all lists the finished ones"
                    }
                );
                return Ok(());
            }
            println!(
                "  {:>6}  {:<16} {:<11} {:<20} {:<20} name",
                "id", "kind", "state", "started", "last heard"
            );
            for j in &jobs {
                println!(
                    "  {:>6}  {:<16} {:<11} {:<20} {:<20} {}",
                    j.id,
                    j.kind,
                    j.state.name(),
                    &j.started_at[..j.started_at.len().min(19)],
                    j.heartbeat_at
                        .as_deref()
                        .map(|t| &t[..t.len().min(19)])
                        .unwrap_or(""),
                    j.name.as_deref().unwrap_or("")
                );
            }
            Ok(())
        }
        JobsCommand::Show { id, json } => {
            let Some(j) = job::show(store, id).map_err(err)? else {
                return Err(usage(format!("no job {id}")));
            };
            let mut doc = crate::failures::job_doc(&j);
            crate::made::jobs(store, std::slice::from_mut(&mut doc));
            if json {
                if !sealed::keyboard_reads() {
                    pipelines::job_unsealed(store, &mut doc).map_err(fail)?;
                }
                println!(
                    "{}",
                    serde_json::to_string_pretty(&doc).map_err(|e| fail(e.to_string()))?
                );
                return Ok(());
            }
            println!("job {}  {}  {}", j.id, j.kind, j.state.name());
            if let Some(n) = &j.name {
                println!("  name        {n}");
            }
            println!("  started     {}", j.started_at);
            if let Some(t) = &j.heartbeat_at {
                println!("  last heard  {t}");
            }
            if let Some(t) = &j.finished_at {
                println!("  finished    {t}");
            }
            if let (Some(p), Some(h)) = (j.pid, &j.host) {
                println!("  process     {p} on {h}");
            }
            if let Some(e) = &j.error {
                println!("  error       {e}");
            }
            if let Some(f) = crate::failures::line(&doc["failure"]) {
                println!("  failure     {f}");
            }
            // 2026-10-12: what a run's job made, and the job that took its
            // run up again
            if let Some(m) = doc["made"]["line"].as_str() {
                println!("  made        {m}");
            }
            // 2026-10-12: a pick run's words, what it wrote or why nothing
            if let Some(said) = doc["result"]["said"].as_str() {
                println!("  said        {said}");
            }
            if doc["taken_up"].is_object() {
                println!(
                    "  taken up    again as job {} ({})",
                    doc["taken_up"]["job"],
                    doc["taken_up"]["state"].as_str().unwrap_or_default()
                );
            }
            if let Some(p) = &j.progress {
                println!("  progress    {p}");
            }
            if let Some(words) = j.queued() {
                println!("  command     nils {}", words.join(" "));
            }
            Ok(())
        }
        JobsCommand::Cancel { id } => match job::request_cancel(store, id).map_err(err)? {
            None => Err(usage(format!("no job {id}"))),
            Some(State::Cancelling) => {
                println!("job {id} is asked to stop; it does at its next heartbeat");
                Ok(())
            }
            Some(State::Cancelled) => {
                println!("job {id} was queued and is cancelled");
                Ok(())
            }
            Some(other) => {
                println!("job {id} is {}; nothing to cancel", other.name());
                Ok(())
            }
        },
        JobsCommand::Resume { id } => {
            // UX round 3 (2026-11-08): the job goes back on the queue and
            // the engine's worker takes it, as `nils jobs enqueue` queues;
            // nothing runs in this shell. A job that recorded no reach was
            // started at the keyboard, and goes again with the keyboard's
            // reach, as `jobs enqueue` records it.
            let queued = job_again::requeue(
                store,
                id,
                |_, mut extra| {
                    if extra.get("detail").is_none() && extra.get("roles").is_none() {
                        let reach = crate::grants::Access::keyboard(sealed::keyboard_reads());
                        extra["detail"] = serde_json::json!(reach.detail.name());
                        extra["grants"] = serde_json::json!(reach.list());
                    }
                    extra
                },
                &actor(),
            )
            .map_err(|r| match r {
                job_again::Refused::Registry(e) => fail(e),
                other => usage(other.words()),
            })?;
            println!(
                "queued as job {}: nils {}",
                queued.job,
                queued.words.join(" ")
            );
            match queued.worker {
                Some(w) => println!(
                    "  the engine's worker (job {w}) takes it in its turn; nils jobs show {} follows it",
                    queued.job
                ),
                None => println!(
                    "  no engine worker runs pipelines for this registry now: it waits until the engine's service, or nils jobs work, takes it"
                ),
            }
            Ok(())
        }
        JobsCommand::Prune { keep_days } => {
            let gone = job::prune(store, keep_days).map_err(err)?;
            // record 55 H2, round 5: a pruned job's log goes with it
            let mut kept = |id: i64| !matches!(job::show(store, id), Ok(None));
            let logs = crate::logs::prune(home.dir(), &mut kept)
                .map_err(|e| fail(format!("could not prune the jobs' logs: {e}")))?;
            audit(
                &mut registry,
                nils_registry::audit::Action::JobsPrune,
                serde_json::json!({ "pruned": gone, "logs": logs, "keep_days": keep_days }),
                None,
            )?;
            println!("pruned {gone} finished job(s) older than {keep_days} day(s)");
            Ok(())
        }
        JobsCommand::Enqueue { name, command } => {
            // queued at the keyboard, the verb keeps the keyboard's reach,
            // every class and every grant (the certificate's only with
            // --unsealed-access), as `nils bring-in` records it: a worker
            // runs a job that recorded no detail as plain (the suite
            // contract, version 2), and a score or a chain's next step is
            // checked against the grants the job recorded (2026-10-17: a
            // score queued here recorded none, and skipped System 1)
            let reach = crate::grants::Access::keyboard(sealed::keyboard_reads());
            let id = job::enqueue_with(
                store,
                &command,
                name.as_deref(),
                Some(&actor()),
                serde_json::json!({ "detail": reach.detail.name(), "grants": reach.list() }),
            )
            .map_err(err)?;
            println!("queued job {id}: nils {}", command.join(" "));
            Ok(())
        }
        JobsCommand::Work {
            once,
            every,
            ingest_root,
            lane,
        } => {
            let lane = job::Lane::parse(&lane).ok_or_else(|| {
                usage(format!(
                    "--lane is all, main, pipelines or pictures, not {lane}"
                ))
            })?;
            let queue = crate::worker::claim(store, once, lane).map_err(|e| match e {
                job::Error::Busy { .. } => Exit {
                    code: BUSY,
                    message: e.to_string(),
                },
                other => fail(other.to_string()),
            })?;
            let cancel = stop_on_signal(Stopping::Batch)?;
            crate::worker::run(
                home,
                store,
                queue,
                &crate::worker::Options {
                    once,
                    every,
                    ingest_roots: &ingest_root,
                    // a worker started by hand names no workers of its own:
                    // each verb's default stands, as it does on the command
                    // line
                    workers: None,
                    quiet: false,
                    lane,
                    pack_dir: None,
                },
                &|| cancel.stop(),
            )
            .map(|_| ())
        }
    }
}

/// `nils select`: what a selection reaches, without releasing it.
fn select_preview(home: &Home, args: SelectArgs) -> Result<(), Exit> {
    use nils_release::{run, select};
    let items = selection_items(
        &args.subject,
        &args.session,
        &args.stack,
        &args.cohort,
        &args.axis,
        args.select.as_deref(),
    )?;
    let pack = match args.pack_dir.clone().or_else(|| pack_dir(home, None).ok()) {
        Some(dir) => packs_in(&dir)
            .ok()
            .and_then(|found| {
                found
                    .into_iter()
                    .find(|p| p.file_name().is_some_and(|f| f == args.pack.as_str()))
            })
            .and_then(|found| nils_pack::load(&found, None).ok()),
        None => None,
    };
    let mut registry = open(home)?;
    let resolved = select::resolve(&mut registry, &items, pack.as_ref()).map_err(|e| match e {
        run::Error::Refused(m) => usage(m),
        other => fail(other.to_string()),
    })?;
    let preview =
        run::preview(registry.store(), &resolved.selection).map_err(|e| fail(e.to_string()))?;
    if args.json {
        let mut doc = resolved.as_json();
        doc["reaches"] = serde_json::json!({
            "subjects": preview.subjects, "studies": preview.studies,
            "stacks": preview.stacks, "files": preview.files, "bytes": preview.bytes,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&doc).map_err(|e| fail(e.to_string()))?
        );
        return if resolved.unresolved.is_empty() {
            Ok(())
        } else {
            Err(fail(format!(
                "{} item(s) did not resolve",
                resolved.unresolved.len()
            )))
        };
    }
    if items.is_empty() {
        println!("no items: the selection is the whole registry");
    }
    for (item, how) in &resolved.items {
        println!("  {:<24} {}", item.describe(), how.describe());
    }
    for (item, why) in &resolved.unresolved {
        println!("  {:<24} NOT RESOLVED: {why}", item.describe());
    }
    if !resolved.selection.sessions.is_empty() {
        println!(
            "  {} session(s) are matched by label once the sessions are derived under the release's scheme",
            resolved.selection.sessions.len()
        );
    }
    println!(
        "reaches  subjects {}   studies {}   stacks {}   files {}   {}",
        preview.subjects,
        preview.studies,
        preview.stacks,
        preview.files,
        size_text(preview.bytes)
    );
    if resolved.unresolved.is_empty() {
        Ok(())
    } else {
        Err(fail(format!(
            "{} item(s) did not resolve",
            resolved.unresolved.len()
        )))
    }
}

/// A size a person reads.
fn size_text(bytes: i64) -> String {
    let b = bytes as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{bytes} B")
    }
}

/// `nils clinical cohort list`: what `GET /api/cohorts` answers.
fn cohort_list(home: &Home, json: bool) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let rows = nils_registry::cohort::list(registry.store()).map_err(|e| fail(e.to_string()))?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).map_err(|e| fail(e.to_string()))?
        );
        return Ok(());
    }
    if rows.is_empty() {
        println!(
            "no cohorts; `nils clinical cohort make`, a dataset that feeds one, `nils ask promote` or `nils clinical import` with a cohort mapping makes one"
        );
        return Ok(());
    }
    for c in &rows {
        println!(
            "  {:<24} {:>6} subject(s)   {:>6} stack(s)   {}   {}{}",
            c["name"].as_str().unwrap_or_default(),
            c["subjects"].as_i64().unwrap_or(0),
            c["stacks"].as_i64().unwrap_or(0),
            c["owner"].as_str().unwrap_or_default(),
            c["description"].as_str().unwrap_or(""),
            if c["retired_at"].is_string() {
                "   (retired)"
            } else {
                ""
            }
        );
    }
    Ok(())
}

/// One cohort as the door shows it, printed or as JSON.
fn cohort_print(doc: &serde_json::Value, json: bool) -> Result<(), Exit> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(doc).map_err(|e| fail(e.to_string()))?
        );
        return Ok(());
    }
    println!(
        "cohort {}   owner {}   subjects {}   sessions {}   stacks {}{}",
        doc["name"].as_str().unwrap_or_default(),
        doc["owner"].as_str().unwrap_or_default(),
        doc["subjects"].as_i64().unwrap_or(0),
        doc["sessions"].as_i64().unwrap_or(0),
        doc["stacks"].as_i64().unwrap_or(0),
        match doc["retired_at"].as_str() {
            Some(at) => format!("   retired {at}"),
            None => String::new(),
        }
    );
    if let Some(d) = doc["description"].as_str() {
        println!("  {d}");
    }
    println!(
        "  from {}   fed by {}   waiting {}   releases {}",
        doc["from"]["kind"].as_str().unwrap_or("manual"),
        match doc["feeds"].as_array() {
            Some(f) if !f.is_empty() => f
                .iter()
                .filter_map(|v| v.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            _ => "no dataset".to_string(),
        },
        doc["waiting"].as_i64().unwrap_or(0),
        match &doc["releases"] {
            serde_json::Value::Array(a) => a.len() as i64,
            other => other.as_i64().unwrap_or(0),
        }
    );
    for j in doc["joins"].as_array().into_iter().flatten() {
        println!(
            "  {}   {:<10} {:>6} subject(s)   {}{}",
            j["when"].as_str().unwrap_or_default(),
            j["what"].as_str().unwrap_or_default(),
            j["subjects"].as_i64().unwrap_or(0),
            j["by"].as_str().unwrap_or(""),
            match (
                j["batch"].as_i64(),
                j["handle"].as_i64(),
                j["reason"].as_str()
            ) {
                (Some(b), _, _) => format!("   batch {b}"),
                (_, Some(h), _) => format!("   handle {h}"),
                (_, _, Some(r)) => format!("   {r}"),
                _ => String::new(),
            }
        );
    }
    Ok(())
}

/// The cohort verbs beside `list` (record 26 section 9), each what its
/// door does, under your name.
fn cohort_command(home: &Home, command: CohortCommand) -> Result<(), Exit> {
    use nils_registry::cohort;
    let who = actor();
    let mut registry = open(home)?;
    let err = |e: cohort::Error| match e {
        cohort::Error::Store(e) => fail(e.to_string()),
        other => usage(other.to_string()),
    };
    match command {
        CohortCommand::List { json } => cohort_list(home, json),
        CohortCommand::Show { name, json } => {
            let doc = cohort::show(registry.store(), &name)
                .map_err(|e| fail(e.to_string()))?
                .ok_or_else(|| usage(format!("no cohort named {name}")))?;
            cohort_print(&doc, json)
        }
        CohortCommand::Make {
            name,
            owner,
            description,
            json,
        } => {
            let made = cohort::create(
                &mut registry,
                &name,
                owner.as_deref().unwrap_or(&who),
                description.as_deref(),
                &who,
            )
            .map_err(err)?;
            let doc = cohort::show(registry.store(), &made.name)
                .map_err(|e| fail(e.to_string()))?
                .unwrap_or_default();
            cohort_print(&doc, json)
        }
        CohortCommand::Rename { name, to, json } => {
            let change = cohort::Change {
                name: Some(&to),
                ..cohort::Change::default()
            };
            let set = cohort::set(&mut registry, &name, &change, &who).map_err(err)?;
            let doc = cohort::show(registry.store(), &set.name)
                .map_err(|e| fail(e.to_string()))?
                .unwrap_or_default();
            cohort_print(&doc, json)
        }
        CohortCommand::Set {
            name,
            owner,
            description,
            no_description,
            json,
        } => {
            let change = cohort::Change {
                owner: owner.as_deref(),
                description: if no_description {
                    Some(None)
                } else {
                    description.as_deref().map(Some)
                },
                ..cohort::Change::default()
            };
            let set = cohort::set(&mut registry, &name, &change, &who).map_err(err)?;
            let doc = cohort::show(registry.store(), &set.name)
                .map_err(|e| fail(e.to_string()))?
                .unwrap_or_default();
            cohort_print(&doc, json)
        }
        CohortCommand::Retire { name, back, json } => {
            let change = cohort::Change {
                retired: Some(!back),
                ..cohort::Change::default()
            };
            let set = cohort::set(&mut registry, &name, &change, &who).map_err(err)?;
            let doc = cohort::show(registry.store(), &set.name)
                .map_err(|e| fail(e.to_string()))?
                .unwrap_or_default();
            cohort_print(&doc, json)
        }
        CohortCommand::Add {
            name,
            codes,
            why,
            json,
        } => cohort_members(
            &mut registry,
            &name,
            &codes,
            &[],
            why.as_deref(),
            &who,
            json,
        ),
        CohortCommand::Remove {
            name,
            codes,
            why,
            json,
        } => cohort_members(
            &mut registry,
            &name,
            &[],
            &codes,
            why.as_deref(),
            &who,
            json,
        ),
    }
}

/// `nils clinical cohort add|remove`: what `POST /api/cohorts/{name}/members`
/// does, the counts printed.
fn cohort_members(
    registry: &mut Registry,
    name: &str,
    add: &[String],
    remove: &[String],
    why: Option<&str>,
    who: &str,
    json: bool,
) -> Result<(), Exit> {
    use nils_registry::cohort;
    let done = cohort::members(registry, name, add, remove, why, who).map_err(|e| match e {
        cohort::Error::Store(e) => fail(e.to_string()),
        other => usage(other.to_string()),
    })?;
    registry.refresh_meta().map_err(|e| fail(e.to_string()))?;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "cohort": name,
                "added": done.added,
                "already": done.already,
                "removed": done.removed,
                "not_members": done.not_members,
                "epoch": registry.meta().epoch,
            })
        );
        return Ok(());
    }
    println!(
        "cohort {name}   added {}   already {}   removed {}   not members {}   epoch {}",
        done.added,
        done.already,
        done.removed,
        done.not_members,
        registry.meta().epoch
    );
    Ok(())
}

/// What private elements an archive carries (§8.4).
///
/// A private element means whatever its vendor decided, and nothing in the file
/// says what. So a release drops them all and an allowlist brings back the ones
/// a pack names, and this is how that list is chosen: from the archive, by
/// counting what is in it.
///
/// **Shapes, never values.** A creator, a block, an element, how many files
/// carry it, how long it is, whether it is printable and how much it varies.
/// Enough to judge whether an element is worth keeping, and safe to carry out
/// of a private host, which a survey that quoted values would not be.
fn private_survey(home: &Home, args: PrivateArgs) -> Result<(), Exit> {
    // The pack, when there is one: its dictionary names what the survey
    // found, and its ingest list says what is read already. A survey with
    // no pack at hand still counts, it just cannot name.
    let pack = match pack_dir(home, args.pack_dir.clone()) {
        Ok(dir) => packs_in(&dir)?
            .into_iter()
            .find(|p| p.file_name().is_some_and(|f| f == args.pack.as_str()))
            .map(|found| nils_pack::load(&found, None).map_err(|e| fail(e.to_string())))
            .transpose()?,
        Err(e) if args.pack_dir.is_some() => return Err(e),
        Err(_) => None,
    };
    if args.measured {
        return private_measured(home, pack.as_ref(), args.json);
    }
    let root = args
        .root
        .as_deref()
        .ok_or_else(|| usage("a ROOT to survey"))?;
    let survey = nils_dicom::survey::walk(root, args.files, args.workers);
    let rows = survey.rows();
    let name_of = |r: &nils_dicom::survey::Row| -> Option<String> {
        pack.as_ref()
            .and_then(|p| p.dictionary.lookup(&r.creator, r.group, r.element))
            .map(|e| e.name.clone())
    };
    let ingested = |r: &nils_dicom::survey::Row| -> Option<String> {
        pack.as_ref().and_then(|p| {
            p.ingest
                .iter()
                .find(|i| {
                    i.group == r.group
                        && i.element == r.element
                        && i.creator.trim().eq_ignore_ascii_case(r.creator.trim())
                })
                .map(|i| i.name.clone())
        })
    };

    if args.suggest {
        // Pack entries, under the rule of §5.3, for what the pack does not
        // read yet. Copied into a pack's `private.yml` by a person, who
        // writes the `why`: a survey can say that an element varies, and
        // only a person can say what it is.
        let mut out = String::new();
        out.push_str("# Suggested by `nils private --suggest` (Wave 4a section 5.3): every\n");
        out.push_str("# element that varied per acquisition, was printable and was short in\n");
        out.push_str(&format!(
            "# a survey of {} file(s). Each `why` is to be written by a person.\n",
            survey.files
        ));
        out.push_str("private:\n  ingest:\n");
        let mut n = 0;
        for r in &rows {
            if !r.suggested() || ingested(r).is_some() {
                continue;
            }
            n += 1;
            out.push_str(&format!("    - creator: {}\n", yaml_text(&r.creator)));
            out.push_str(&format!("      group: 0x{:04X}\n", r.group));
            out.push_str(&format!("      element: 0x{:02X}\n", r.element));
            out.push_str(&format!("      name: {}\n", r.field_name()));
            match name_of(r) {
                Some(name) => out.push_str(&format!(
                    "      why: \"varies per acquisition in {} of {} files; the dictionary calls it {}\"\n",
                    r.files,
                    survey.files,
                    name.replace('"', "'")
                )),
                None => out.push_str(&format!(
                    "      why: \"varies per acquisition in {} of {} files; the dictionary has no name for it\"\n",
                    r.files, survey.files
                )),
            }
        }
        if n == 0 {
            out.push_str("    []\n");
        }
        print!("{out}");
        return Ok(());
    }

    if args.json {
        let out: Vec<serde_json::Value> = rows
            .iter()
            .map(|r| {
                serde_json::json!({
                    "creator": r.creator,
                    "group": format!("{:04X}", r.group),
                    "element": format!("{:02X}", r.element),
                    "address": r.address(),
                    "name": name_of(r),
                    "ingested_as": ingested(r),
                    "files": r.files,
                    "vr": r.vrs,
                    "shortest": r.shortest,
                    "longest": r.longest,
                    "printable": r.printable,
                    "distinct": r.distinct,
                    "varied": r.varied,
                    "suggested": r.suggested(),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "files": survey.files,
                "with_private": survey.with_private,
                "orphans": survey.orphans,
                "orphans_by_group": survey.orphans_by_group.iter()
                    .map(|(g, n)| (format!("{g:04X}"), *n))
                    .collect::<std::collections::BTreeMap<_, _>>(),
                "pack": pack.as_ref().map(|p| p.id()),
                "elements": out,
            }))
            .map_err(|e| fail(e.to_string()))?
        );
        return Ok(());
    }

    println!(
        "{} file(s) read, {} with private elements, {} distinct element(s){}",
        survey.files,
        survey.with_private,
        rows.len(),
        match &pack {
            Some(p) => format!(", named by {}", p.id()),
            None => ", no pack at hand to name them".to_string(),
        }
    );
    if survey.orphans > 0 {
        // Nothing can be done with these, and saying so is the point: an
        // element in a block no creator reserved cannot be addressed by name.
        println!(
            "  {} private element(s) in a block no creator reserved, which no allowlist can keep:",
            survey.orphans
        );
        let mut groups: Vec<(&u16, &u64)> = survey.orphans_by_group.iter().collect();
        groups.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        for (g, n) in groups.iter().take(12) {
            println!("    group {g:04X}  {n}");
        }
    }
    let mut creator = String::new();
    for r in &rows {
        if r.creator != creator {
            println!("\n{}", r.creator);
            creator = r.creator.clone();
        }
        // `varies` is most of what decides whether an element is worth
        // keeping: one value across an archive is a property of the scanner,
        // and one per file is a property of the acquisition.
        println!(
            "  ({:04X},xx{:02X})  {:>8} files  {:<6}  {:>4}-{:<6} bytes  {}  {:<10} {}{}",
            r.group,
            r.element,
            r.files,
            r.vrs,
            r.shortest,
            r.longest,
            match r.printable {
                true => "text  ",
                false => "binary",
            },
            match (r.varied, r.distinct) {
                (true, _) => "varies".to_string(),
                (false, 1) => "one value".to_string(),
                (false, n) => format!("{n} values"),
            },
            name_of(r).unwrap_or_default(),
            match ingested(r) {
                Some(field) => format!("  [ingested as {field}]"),
                None if r.suggested() => "  [suggested]".to_string(),
                None => String::new(),
            }
        );
    }
    Ok(())
}

/// One address as the registry measured it (Wave 4a §5.3).
struct Measured {
    address: String,
    /// Series that hold it.
    series: i64,
    /// Series whose files disagreed on it.
    varied: i64,
    /// Distinct values across series, counted by hash: shapes, never values.
    distinct: usize,
}

/// What the digests kept per series, read back as shapes: which addresses,
/// in how many series, varied within how many, distinct across how many.
///
/// This is the second half of the method that chooses the list. A survey
/// says what varies across an archive; only a digest can say whether it
/// varies **inside** a series, and an element that does is a per-image value
/// (a slice position, a window) and not a parameter of the acquisition,
/// however much it varies across the archive.
fn private_measured(home: &Home, pack: Option<&nils_pack::Pack>, json: bool) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let store = registry.store();
    let series: i64 = store
        .query(
            &format!("SELECT COUNT(*) FROM {}", store.qualified("series")),
            &[],
        )
        .map_err(|e| fail(e.to_string()))?
        .first()
        .and_then(|r| r.int(0).ok())
        .unwrap_or(0);
    let t = nils_registry::schema::table("series_private");
    let elements = store
        .dialect()
        .text_of(t.column("elements").expect("series_private.elements"));
    let sql = format!(
        "SELECT {elements}, varied FROM {}",
        store.qualified("series_private")
    );
    let rows = store.query(&sql, &[]).map_err(|e| fail(e.to_string()))?;
    let mut held: std::collections::BTreeMap<String, Measured> = std::collections::BTreeMap::new();
    let mut seen: std::collections::HashMap<String, std::collections::HashSet<u64>> =
        std::collections::HashMap::new();
    for r in &rows {
        let map: std::collections::BTreeMap<String, String> = r
            .text(0)
            .ok()
            .and_then(|t| serde_json::from_str(t).ok())
            .unwrap_or_default();
        for (address, value) in &map {
            let m = held.entry(address.clone()).or_insert_with(|| Measured {
                address: address.clone(),
                series: 0,
                varied: 0,
                distinct: 0,
            });
            m.series += 1;
            use std::hash::{Hash, Hasher};
            let mut h = std::hash::DefaultHasher::new();
            value.hash(&mut h);
            seen.entry(address.clone()).or_default().insert(h.finish());
        }
        if let Ok(Some(varied)) = r.opt_text(1) {
            for address in varied.split(',').filter(|a| !a.is_empty()) {
                if let Some(m) = held.get_mut(address) {
                    m.varied += 1;
                }
            }
        }
    }
    for (address, set) in seen {
        if let Some(m) = held.get_mut(&address) {
            m.distinct = set.len();
        }
    }
    let mut out: Vec<&Measured> = held.values().collect();
    out.sort_by(|a, b| b.series.cmp(&a.series).then(a.address.cmp(&b.address)));
    // The address is `GGGGxxEE CREATOR`; the pack names it from the creator.
    let split = |address: &str| -> Option<(u16, u8, String)> {
        let (tag, creator) = address.split_once(' ')?;
        let group = u16::from_str_radix(tag.get(0..4)?, 16).ok()?;
        let element = u8::from_str_radix(tag.get(6..8)?, 16).ok()?;
        Some((group, element, creator.to_string()))
    };
    let named = |address: &str| -> (Option<String>, Option<String>) {
        let Some((group, element, creator)) = split(address) else {
            return (None, None);
        };
        let Some(p) = pack else {
            return (None, None);
        };
        (
            p.dictionary
                .lookup(&creator, group, element)
                .map(|e| e.name.clone()),
            p.ingest
                .iter()
                .find(|i| {
                    i.group == group
                        && i.element == element
                        && i.creator.trim().eq_ignore_ascii_case(creator.trim())
                })
                .map(|i| i.name.clone()),
        )
    };
    if json {
        let items: Vec<serde_json::Value> = out
            .iter()
            .map(|m| {
                let (name, ingested) = named(&m.address);
                serde_json::json!({
                    "address": m.address,
                    "name": name,
                    "ingested_as": ingested,
                    "series": m.series,
                    "varied_within": m.varied,
                    "distinct_across": m.distinct,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "series": series,
                "series_with_private": rows.len(),
                "pack": pack.map(|p| p.id()),
                "elements": items,
            }))
            .map_err(|e| fail(e.to_string()))?
        );
        return Ok(());
    }
    println!(
        "{} series, {} with private elements, {} address(es) measured{}",
        series,
        rows.len(),
        out.len(),
        match pack {
            Some(p) => format!(", named by {}", p.id()),
            None => String::new(),
        }
    );
    println!(
        "  {:<40} {:>8} {:>14} {:>9}  reading",
        "address", "series", "varied within", "distinct"
    );
    for m in &out {
        let (name, ingested) = named(&m.address);
        let share = match m.series {
            0 => 0.0,
            n => 100.0 * m.varied as f64 / n as f64,
        };
        // The reading is the rule of §5.3 applied: what the numbers say an
        // element is, for a person to confirm.
        let reading = if share >= 50.0 {
            "per image, not a parameter"
        } else if m.distinct <= 3 {
            "a constant of the scanner or the site"
        } else if share >= 5.0 {
            "mostly a parameter, varies inside some series"
        } else {
            "a parameter of the acquisition"
        };
        println!(
            "  {:<40} {:>8} {:>7} {:>5.1}% {:>9}  {}{}{}",
            m.address,
            m.series,
            m.varied,
            share,
            m.distinct,
            reading,
            match name {
                Some(n) => format!("  [{n}]"),
                None => String::new(),
            },
            match ingested {
                Some(f) => format!("  ingested as {f}"),
                None => String::new(),
            }
        );
    }
    Ok(())
}

/// A YAML scalar for a creator string, quoted when it needs to be.
fn yaml_text(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '_' || c == '.')
        && !s.starts_with(' ')
        && !s.ends_with(' ')
    {
        s.to_string()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

// The clinical layer (Wave 4a §7.1)
// --------------------------------------------------------------------------

fn clinical_command(home: &Home, command: ClinicalCommand) -> Result<(), Exit> {
    match command {
        ClinicalCommand::Import(args) => clinical_import(home, args),
        ClinicalCommand::Cohort(command) => cohort_command(home, command),
        ClinicalCommand::Vocabulary(VocabularyCommand::Load {
            file,
            pack_dir: dir,
            json,
        }) => {
            let path = match file {
                Some(f) => f,
                None => pack_dir(home, dir)?.join("clinical").join("vocabulary.yml"),
            };
            let text =
                fs::read_to_string(&path).map_err(|e| fail(format!("{}: {e}", path.display())))?;
            let vocabulary = nils_registry::clinical::Vocabulary::parse(&text)
                .map_err(|e| fail(format!("{}: {e}", path.display())))?;
            let mut registry = open(home)?;
            let loaded = nils_registry::clinical::load(registry.store(), &vocabulary)
                .map_err(|e| fail(e.to_string()))?;
            audit(
                &mut registry,
                nils_registry::audit::Action::VocabularyLoad,
                serde_json::json!({
                    "file": path.display().to_string(),
                    "diseases": {"added": loaded.diseases_added, "updated": loaded.diseases_updated},
                    "disease_types": {"added": loaded.disease_types_added, "updated": loaded.disease_types_updated},
                    "observation_types": {"added": loaded.observation_types_added, "updated": loaded.observation_types_updated},
                }),
                None,
            )?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "file": path.display().to_string(),
                        "diseases": {"added": loaded.diseases_added, "updated": loaded.diseases_updated},
                        "disease_types": {"added": loaded.disease_types_added, "updated": loaded.disease_types_updated},
                        "observation_types": {"added": loaded.observation_types_added, "updated": loaded.observation_types_updated},
                        "changed": loaded.changed(),
                    }))
                    .map_err(|e| fail(e.to_string()))?
                );
                return Ok(());
            }
            println!(
                "vocabulary {}: diseases {} added, {} updated; disease types {} added, {} updated; observation types {} added, {} updated{}",
                path.display(),
                loaded.diseases_added,
                loaded.diseases_updated,
                loaded.disease_types_added,
                loaded.disease_types_updated,
                loaded.observation_types_added,
                loaded.observation_types_updated,
                match loaded.changed() {
                    0 => "; nothing changed",
                    _ => "",
                }
            );
            Ok(())
        }
        ClinicalCommand::Vocabulary(VocabularyCommand::List { json }) => {
            let mut registry = open(home)?;
            let diseases = nils_registry::clinical::diseases(registry.store())
                .map_err(|e| fail(e.to_string()))?;
            let kinds = nils_registry::clinical::observation_types(registry.store())
                .map_err(|e| fail(e.to_string()))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "diseases": diseases.iter().map(|(id, d)| serde_json::json!({
                            "id": id, "name": d.name, "code": d.code, "description": d.description,
                            "types": d.types.iter().map(|t| serde_json::json!({
                                "name": t.name, "description": t.description,
                            })).collect::<Vec<_>>(),
                        })).collect::<Vec<_>>(),
                        "observation_types": kinds.iter().map(|k| serde_json::json!({
                            "id": k.id, "name": k.name, "category": k.category,
                            "value_type": k.value_type, "unit": k.unit, "primary": k.primary,
                            "sensitive": k.sensitive,
                        })).collect::<Vec<_>>(),
                    }))
                    .map_err(|e| fail(e.to_string()))?
                );
                return Ok(());
            }
            println!(
                "{} disease(s), {} observation kind(s)",
                diseases.len(),
                kinds.len()
            );
            for (_, d) in &diseases {
                println!(
                    "  {:24} {:8} {}",
                    d.name,
                    d.code.as_deref().unwrap_or(""),
                    d.types
                        .iter()
                        .map(|t| t.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            for k in &kinds {
                println!(
                    "  {:24} {:20} {:8} {}{}",
                    k.name,
                    k.category,
                    k.value_type.as_deref().unwrap_or("date"),
                    k.unit.as_deref().unwrap_or(""),
                    match (k.primary, k.sensitive) {
                        (true, true) => "  (primary, sensitive)",
                        (true, false) => "  (primary)",
                        (false, true) => "  (sensitive)",
                        (false, false) => "",
                    }
                );
            }
            Ok(())
        }
    }
}

/// One declarative importer (§7.2): a mapping and a file, previewed and then
/// applied under a principal, idempotent on the key the mapping names.
fn clinical_import(home: &Home, args: ClinicalImportArgs) -> Result<(), Exit> {
    let mapping_text = fs::read_to_string(&args.mapping)
        .map_err(|e| usage(format!("--mapping {}: {e}", args.mapping.display())))?;
    let mapping = nils_registry::import::Mapping::parse(&mapping_text)
        .map_err(|e| usage(format!("--mapping {}: {e}", args.mapping.display())))?;
    let csv_text = fs::read_to_string(&args.file)
        .map_err(|e| usage(format!("--file {}: {e}", args.file.display())))?;
    let mut registry = open(home)?;
    let who = actor();
    let report = match args.apply {
        true => nils_registry::import::apply(&mut registry, &mapping, &csv_text, &who),
        false => nils_registry::import::preview(&mut registry, &mapping, &csv_text, &who),
    }
    .map_err(|e| fail(e.to_string()))?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "target": report.target,
                "applied": report.applied,
                "rows": report.rows,
                "added": report.added,
                "skipped": report.skipped,
                "updated": report.updated,
                "superseded": report.superseded,
                "reviewed": report.reviewed,
                "refused": report.refused,
                "changes": report.changes(),
                "samples": report.samples.iter().map(|o| serde_json::json!({
                    "row": o.row,
                    "subject": o.subject,
                    "verdict": o.verdict.name(),
                    "detail": match &o.verdict {
                        nils_registry::import::Verdict::Refused(why) => Some(why.clone()),
                        nils_registry::import::Verdict::Reviewed { field } => Some(field.clone()),
                        _ => None,
                    },
                })).collect::<Vec<_>>(),
            }))
            .map_err(|e| fail(e.to_string()))?
        );
        return Ok(());
    }
    println!(
        "{} {} rows into {}: {} added, {} skipped, {} updated, {} superseded, {} for review, {} refused{}",
        match report.applied {
            true => "applied",
            false => "would apply",
        },
        report.rows,
        report.target,
        report.added,
        report.skipped,
        report.updated,
        report.superseded,
        report.reviewed,
        report.refused_total(),
        match (report.applied, report.changes()) {
            (true, 0) => "; nothing changed",
            (false, 0) => "; nothing would change",
            _ => "",
        }
    );
    for (why, n) in &report.refused {
        println!("  refused {n}: {why}");
    }
    if !report.applied {
        for o in &report.samples {
            println!(
                "  row {:>5}  {:<12} {}{}",
                o.row,
                o.subject.as_deref().unwrap_or("-"),
                o.verdict.name(),
                match &o.verdict {
                    nils_registry::import::Verdict::Refused(why) => format!(": {why}"),
                    nils_registry::import::Verdict::Reviewed { field } =>
                        format!(": {field} disagrees with the registry"),
                    _ => String::new(),
                }
            );
        }
        if report.samples.len() < report.rows {
            println!("  ... and {} more", report.rows - report.samples.len());
        }
        println!("  (a preview; add --apply to write under {who})");
    }
    Ok(())
}

// The handover (Wave 3 §11)
// --------------------------------------------------------------------------

fn handover_command(home: &Home, command: HandoverCommand) -> Result<(), Exit> {
    match command {
        HandoverCommand::Run(args) => handover_run(home, *args),
        HandoverCommand::Verify(args) => handover_verify(home, args),
        HandoverCommand::List(args) => handover_list(home, args),
        HandoverCommand::Password(args) => {
            // Reading a password out is a deliberate act, so it is its own
            // verb rather than a line of some other command's output.
            if let Some(key) = &args.key {
                let key = home.keys(None).read(key).map_err(|e| fail(e.to_string()))?;
                eprintln!(
                    "the old scheme: this opens the archives of a handover made before each had its own password; a newer handover's is `nils handover password --handover ID`"
                );
                println!("{}", nils_release::handover::password(&key));
                return Ok(());
            }
            let id = args.handover.unwrap_or_default();
            let mut registry = open(home)?;
            let kept = nils_release::handover::run::kept(registry.store(), None, Some(id))
                .map_err(|e| fail(e.to_string()))?
                .into_iter()
                .next()
                .ok_or_else(|| usage(format!("no handover {id}")))?;
            match nils_release::handover::run::password_of(&registry, &kept)
                .map_err(|e| fail(e.to_string()))?
            {
                Some(p) => {
                    audit(
                        &mut registry,
                        nils_registry::audit::Action::HandoverPassword,
                        serde_json::json!({ "handover": id }),
                        None,
                    )?;
                    println!("{p}");
                    Ok(())
                }
                None => Err(usage(format!(
                    "handover {id} was handed over unencrypted: {}",
                    kept.why.as_deref().unwrap_or("no reason kept")
                ))),
            }
        }
    }
}

/// A size with a unit, because a chunk is quoted in gigabytes and typed once.
fn size_of(text: &str) -> Result<i64, Exit> {
    let cleaned = text.trim().to_ascii_uppercase().replace(' ', "");
    let (number, scale) = match cleaned.as_str() {
        t if t.ends_with("TB") || t.ends_with("TIB") => {
            (t.trim_end_matches(['T', 'I', 'B']), 1i64 << 40)
        }
        t if t.ends_with("GB") || t.ends_with("GIB") => {
            (t.trim_end_matches(['G', 'I', 'B']), 1i64 << 30)
        }
        t if t.ends_with("MB") || t.ends_with("MIB") => {
            (t.trim_end_matches(['M', 'I', 'B']), 1i64 << 20)
        }
        t if t.ends_with("KB") || t.ends_with("KIB") => {
            (t.trim_end_matches(['K', 'I', 'B']), 1i64 << 10)
        }
        t => (t.trim_end_matches('B'), 1),
    };
    let value: f64 = number
        .parse()
        .map_err(|_| usage(format!("{text} is not a size; try 100GB")))?;
    let bytes = (value * scale as f64) as i64;
    match bytes > 0 {
        true => Ok(bytes),
        false => Err(usage(format!("{text} is not a size a chunk can be"))),
    }
}

fn handover_run(home: &Home, args: HandoverArgs) -> Result<(), Exit> {
    use nils_release::handover::{archive, plan, run};

    let strategy = plan::Strategy::parse(&args.strategy).ok_or_else(|| {
        usage(format!(
            "--strategy is ordered or packed, not {}",
            args.strategy
        ))
    })?;
    if args.level > 9 {
        return Err(usage("--level is 0 to 9".to_string()));
    }
    let cap = size_of(&args.chunk)?;
    // §11, before anything is packed: the archiver, and the recovery records
    // if they were asked for. A handover that discovers a missing archiver
    // after writing 400 GB has written 400 GB for nothing.
    let archiver = archive::Archiver::find(&args.sevenzip).map_err(usage)?;
    let par2 = match args.par2 {
        Some(percent) => Some(archive::Par2::find(percent).map_err(usage)?),
        None => None,
    };
    let mut registry = open(home)?;
    // Wave 5 section 10.2: a handover writes only to an exchange place.
    require_place(
        &mut registry,
        nils_registry::place::Role::Exchange,
        &args.out,
    )?;
    // Record 55, ruling 35 (c): a password of the handover's own, made from a
    // key or typed and kept sealed; or none, with the reason kept.
    let registry_key = registry.meta().pseudonym_key.clone();
    let typed: Option<(String, Vec<u8>)> = if args.password_stdin {
        let mut line = String::new();
        io::stdin()
            .read_line(&mut line)
            .map_err(|e| fail(format!("stdin: {e}")))?;
        let given = line.trim_end_matches(['\n', '\r']).to_string();
        if let Some(why) = nils_release::handover::typed_refusal(&given) {
            return Err(usage(why));
        }
        let sealed = Subkeys::derive(&registry.pseudonym_key()?).seal(&given);
        Some((given, sealed))
    } else if let Some(hex) = &args.sealed_password {
        let sealed = hex::decode(hex.trim())
            .map_err(|_| usage("--sealed-password is the door's sealed password, in hex"))?;
        let given = Subkeys::derive(&registry.pseudonym_key()?)
            .open(&sealed)
            .map_err(|_| usage("--sealed-password does not open under the registry's key"))?;
        Some((given, sealed))
    } else {
        None
    };
    let made_key = match (&typed, args.no_encrypt) {
        (None, false) => {
            let name = args.key.clone().unwrap_or_else(|| registry_key.clone());
            let bytes = registry
                .keys()
                .read(&name)
                .map_err(|e| fail(e.to_string()))?;
            Some((name, bytes))
        }
        _ => None,
    };
    let why = args.why.as_deref().map(str::trim).unwrap_or_default();
    if args.no_encrypt && why.chars().count() < 4 {
        return Err(usage(
            "--why: why the archives go unencrypted, a few words; the handover and the audit keep it",
        ));
    }
    let protection = match (&typed, &made_key) {
        (Some((given, sealed)), _) => run::Protection::Typed {
            key_name: &registry_key,
            password: given,
            sealed,
        },
        (None, Some((name, bytes))) => run::Protection::Made {
            key_name: name,
            key: bytes,
        },
        (None, None) => run::Protection::None { why },
    };

    let settings = run::Settings {
        release: &args.release,
        out: &args.out,
        archiver: &archiver,
        protection,
        cap,
        strategy,
        level: args.level,
        par2,
        verify: !args.no_verify,
        actor: &actor(),
    };
    let report = run::run(&mut registry, &settings).map_err(|e| match e {
        run::Error::Refused(m) => usage(m),
        other => fail(other.to_string()),
    })?;

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return finish(&report);
    }
    println!(
        "handover {} version {} ({})",
        report.release, report.version, report.strategy
    );
    println!("  from             {}", report.root);
    println!("  into             {}", report.out);
    println!("  packed by        {}", report.tool);
    println!("  subjects         {:>12}", report.subjects);
    println!("  files            {:>12}", report.files);
    println!("  archives         {:>12}", report.archives);
    println!(
        "  password         {}",
        match report.password.as_str() {
            "made" => format!(
                "its own, made by NILS: nils handover password --handover {}",
                report.handover_id
            ),
            "typed" => "the one typed, kept sealed".to_string(),
            _ => "none: not encrypted".to_string(),
        }
    );
    println!(
        "  {:>9.2} GiB of tree into {:.2} GiB of archives",
        report.bytes as f64 / (1u64 << 30) as f64,
        report.packed_bytes as f64 / (1u64 << 30) as f64
    );
    if report.verified > 0 {
        println!("  read back        {:>12}", report.verified);
    }
    // A file the record names and the disk does not: a handover of a tree
    // somebody edited is not a handover of the release.
    if report.missing > 0 {
        println!(
            "  {:>10}   file(s) the release wrote and the tree no longer holds",
            report.missing
        );
    }
    for why in &report.failed {
        println!("  failed           {why}");
    }
    println!("  {:.1} s", report.seconds);
    finish(&report)
}

/// A handover with a failed archive is a failed handover, whatever it wrote.
fn finish(report: &nils_release::handover::run::Report) -> Result<(), Exit> {
    match report.failed.is_empty() {
        true => Ok(()),
        false => Err(fail(format!(
            "{} archive(s) did not come out right",
            report.failed.len()
        ))),
    }
}

fn handover_verify(home: &Home, args: HandoverVerifyArgs) -> Result<(), Exit> {
    use nils_release::handover::{archive, run};

    let archiver = archive::Archiver::find(&args.sevenzip).map_err(usage)?;
    let mut registry = open(home)?;
    // the handover names its key and how it is kept closed (record 55,
    // ruling 35 (c)); a key named here must be that one
    let kept = run::kept(registry.store(), None, Some(args.handover))
        .map_err(|e| fail(e.to_string()))?
        .into_iter()
        .next()
        .ok_or_else(|| usage(format!("no handover {}", args.handover)))?;
    if let Some(k) = &args.key
        && kept.kind != nils_release::handover::Kind::Typed
        && kept.kind != nils_release::handover::Kind::None
        && *k != kept.key_name
    {
        return Err(usage(format!(
            "handover {} was packed under key {}, not {k}",
            args.handover, kept.key_name
        )));
    }
    let password = run::password_of(&registry, &kept).map_err(|e| fail(e.to_string()))?;
    let report = run::verify(&mut registry, args.handover, &archiver, password.as_deref())
        .map_err(|e| match e {
            run::Error::Refused(m) => usage(m),
            other => fail(other.to_string()),
        })?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return finish(&report);
    }
    println!("handover {}", report.handover_id);
    println!("  in               {}", report.out);
    println!("  kept closed      {}", kept.kind.words());
    println!("  archives         {:>12}", report.archives);
    println!("  read back        {:>12}", report.verified);
    for why in &report.failed {
        println!("  failed           {why}");
    }
    println!("  {:.1} s", report.seconds);
    finish(&report)
}

/// How a listed handover is kept closed, from its tenth column.
fn handover_kind(r: &nils_registry::store::Row) -> Result<nils_release::handover::Kind, Exit> {
    Ok(nils_release::handover::Kind::read(
        r.opt_text(10).map_err(|e| fail(e.to_string()))?,
    ))
}

fn handover_list(home: &Home, args: HandoverListArgs) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let store = registry.store();
    // Qualified, because `release` has a `started_at` too and an unqualified
    // one is ambiguous the moment the two are joined.
    let started = store.dialect().text_of_qualified(
        Some("h"),
        nils_registry::schema::table("handover")
            .column("started_at")
            .expect("handover.started_at is a column"),
    );
    let mut wheres = String::new();
    let mut params: Vec<nils_registry::store::Param> = Vec::new();
    if let Some(name) = &args.release {
        wheres = format!(
            " WHERE r.name = {}",
            store.dialect().param(1, nils_registry::schema::Type::Text)
        );
        params.push(nils_registry::store::Param::from(name.as_str()));
    }
    let sql = format!(
        "SELECT h.id, r.name, r.version, h.root, {started}, h.archives, h.files, \
                h.packed_bytes, h.key_name, h.error, h.password, h.unencrypted_why \
         FROM {} h JOIN {} r ON r.id = h.release_id{wheres} ORDER BY h.id",
        store.qualified("handover"),
        store.qualified("release"),
    );
    let rows = store
        .query(&sql, &params)
        .map_err(|e| fail(e.to_string()))?;
    if rows.is_empty() {
        println!("no handover yet");
        return Ok(());
    }
    if args.json {
        let mut out = Vec::new();
        for r in &rows {
            out.push(serde_json::json!({
                "id": r.int(0).map_err(|e| fail(e.to_string()))?,
                "release": r.text(1).map_err(|e| fail(e.to_string()))?,
                "version": r.text(2).map_err(|e| fail(e.to_string()))?,
                "archives": r.int(5).map_err(|e| fail(e.to_string()))?,
                "files": r.int(6).map_err(|e| fail(e.to_string()))?,
                "bytes": r.int(7).map_err(|e| fail(e.to_string()))?,
                "key": r.text(8).map_err(|e| fail(e.to_string()))?,
                // record 55, ruling 35 (c): how it is kept closed
                "encrypted": handover_kind(r)? != nils_release::handover::Kind::None,
                "password": match handover_kind(r)? {
                    nils_release::handover::Kind::Key => "key",
                    k => k.word(),
                },
                "unencrypted_why": r.opt_text(11).map_err(|e| fail(e.to_string()))?,
            }));
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(|e| fail(e.to_string()))?
        );
        return Ok(());
    }
    for r in &rows {
        let id = r.int(0).map_err(|e| fail(e.to_string()))?;
        let name = r.text(1).map_err(|e| fail(e.to_string()))?;
        let version = r.text(2).map_err(|e| fail(e.to_string()))?;
        let when = r.text(4).map_err(|e| fail(e.to_string()))?;
        let when = when.split('T').next().unwrap_or(when);
        println!("{id:>4}  {name} {version}  {when}");
        let kind = handover_kind(r)?;
        println!(
            "        {} archive(s), {} file(s), {:.2} GiB, {}{}",
            r.int(5).map_err(|e| fail(e.to_string()))?,
            r.int(6).map_err(|e| fail(e.to_string()))?,
            r.int(7).map_err(|e| fail(e.to_string()))? as f64 / (1u64 << 30) as f64,
            kind.words(),
            match kind {
                nils_release::handover::Kind::Key | nils_release::handover::Kind::Made => {
                    format!(", key {}", r.text(8).map_err(|e| fail(e.to_string()))?)
                }
                nils_release::handover::Kind::None => format!(
                    ": {}",
                    r.opt_text(11)
                        .map_err(|e| fail(e.to_string()))?
                        .unwrap_or("no reason kept")
                ),
                nils_release::handover::Kind::Typed => String::new(),
            }
        );
        println!(
            "        into {}",
            r.text(3).map_err(|e| fail(e.to_string()))?
        );
        // The first, and how many more: a set of a hundred archives that all
        // failed for one reason is one line, not a hundred.
        if let Ok(Some(error)) = r.opt_text(9) {
            let mut parts = error.split("; ");
            let first = parts.next().unwrap_or(error);
            match parts.count() {
                0 => println!("        failed: {first}"),
                more => println!("        failed: {first}, and {more} more"),
            }
        }
    }
    Ok(())
}

// The release (Wave 3 §8)
// --------------------------------------------------------------------------

/// The pack a release classifies under, by its name in the pack directory.
fn release_pack(dir: &Path, name: &str) -> Result<nils_pack::pack::Pack, Exit> {
    let found = packs_in(dir)?
        .into_iter()
        .find(|p| p.file_name().is_some_and(|f| f == name))
        .ok_or_else(|| fail(format!("no pack named {name} in {}", dir.display())))?;
    nils_pack::load(&found, None).map_err(|e| fail(e.to_string()))
}

/// What a release under these arguments selects, resolved: the same for the
/// release and for the rehearsal of its names, so the rehearsal answers for
/// the subjects the release would write.
fn release_selection(
    registry: &mut Registry,
    pack: &nils_pack::pack::Pack,
    args: &ReleaseArgs,
    items: &[nils_release::select::Item],
) -> Result<nils_release::run::Selection, Exit> {
    // record 26 section 13: a dataset named is a source place in force
    for name in &args.dataset {
        let found = nils_registry::place::by_name(registry.store(), name)
            .map_err(|e| fail(e.to_string()))?
            .filter(|p| p.role == nils_registry::place::Role::Source && p.retired_at.is_none());
        if found.is_none() {
            return Err(usage(format!(
                "--dataset {name}: no source place in force is named so; `nils place list` shows them"
            )));
        }
    }
    // Wave 4a section 8: every item resolved up front, and a refusal that
    // names what did not, rather than a smaller release.
    let chosen = resolve_or_refuse(registry, items, Some(pack))?.selection;
    // record 55: the picks a run's frozen list of main scans was resolved
    // from, the list taken as it was frozen
    let picks = match &args.picks_read {
        Some(file) => Some(
            std::fs::read_to_string(file)
                .map_err(|e| usage(format!("--picks-read {}: {e}", file.display())))
                .and_then(|text| {
                    serde_json::from_str::<serde_json::Value>(&text).map_err(|e| {
                        usage(format!("--picks-read {}: not JSON: {e}", file.display()))
                    })
                })?,
        ),
        None => None,
    };
    Ok(nils_release::run::Selection {
        subjects: chosen.subjects,
        sessions: chosen.sessions,
        stacks: chosen.stacks,
        dispositions: args.disposition.clone(),
        roles: args.role.clone(),
        picked_only: args.picked,
        modality: args.modality.clone(),
        axes: chosen.axes,
        cohorts: chosen.cohorts,
        datasets: args.dataset.clone(),
        picks,
    })
}

/// The ID types a release was asked to name its subjects by, in order, and
/// the choices given with them, from the flags and the file.
fn names_asked(
    args: &ReleaseArgs,
) -> Result<(Vec<String>, Vec<nils_release::name_by::Choice>), Exit> {
    use nils_release::name_by::{Choice, choices_of_file};
    let by: Vec<String> = args
        .name_by
        .iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let mut choices = Vec::new();
    for text in &args.name_choice {
        choices.push(Choice::parse(text).map_err(|e| usage(format!("--name-choice: {e}")))?);
    }
    if let Some(file) = &args.name_choices {
        let text = fs::read_to_string(file)
            .map_err(|e| usage(format!("--name-choices {}: {e}", file.display())))?;
        choices.extend(
            choices_of_file(&text)
                .map_err(|e| usage(format!("--name-choices {}: {e}", file.display())))?,
        );
    }
    Ok((by, choices))
}

/// How a release under these arguments would name its subjects, worked out
/// and nothing written; none where it names by no ID type. The values read
/// are audited in the linkage store under `actor`.
pub(crate) fn release_name_plan(
    registry: &mut Registry,
    packs: &Path,
    args: &ReleaseArgs,
    actor: &str,
) -> Result<Option<nils_release::name_by::Plan>, Exit> {
    use nils_release::{policy, run};
    let (name_by, name_choices) = names_asked(args)?;
    let items = selection_items(
        &args.subject,
        &args.session,
        &args.stack,
        &args.cohort,
        &args.axis,
        args.select.as_deref(),
    )?;
    let pack = release_pack(packs, &args.pack)?;
    let selection = release_selection(registry, &pack, args, &items)?;
    // A release without a name is named by the moment it runs, so it has no
    // version before it and no choice kept: the rehearsal reads none either.
    let name = args.name.clone().unwrap_or_default();
    // Only the name, the selection, the pack and the names asked for decide
    // the plan; the rest is what a release would default to, and is not read.
    let policy = policy::Policy::default();
    let scheme = session::Scheme::default();
    let settings = run::Settings {
        name: &name,
        root: Path::new(""),
        policy: &policy,
        policy_from: policy::Source::Datasets,
        categories: Vec::new(),
        selection,
        scheme: &scheme,
        private: &[],
        on_unknown: nils_release::burned::OnUnknown::Write,
        actor,
        key: &[],
        pack: &pack,
        layout: run::Layout::Descriptive,
        naming: nils_release::name::Naming::Full,
        places: nils_release::bids::place::Options::default(),
        converter: None,
        compress: true,
        authors: &[],
        observations: &[],
        workers: 0,
        name_by: &name_by,
        name_choices: &name_choices,
    };
    run::name_plan(registry, &settings).map_err(|e| match e {
        run::Error::Refused(m) => usage(m),
        other => fail(other.to_string()),
    })
}

/// The same for a door: the command it would queue, read as the job would
/// read it, so the rehearsal and the release cannot disagree about a flag.
pub(crate) fn release_name_plan_of_command(
    registry: &mut Registry,
    packs: &Path,
    command: &[String],
    actor: &str,
) -> Result<Option<nils_release::name_by::Plan>, Exit> {
    let asked = std::iter::once("nils".to_string())
        .chain(command.iter().cloned())
        .chain(std::iter::once("--name-plan".to_string()));
    let cli = Cli::try_parse_from(asked).map_err(|e| usage(e.to_string()))?;
    match cli.command {
        Command::Release(args) => release_name_plan(registry, packs, &args, actor),
        _ => Err(usage("the command is not a release")),
    }
}

/// `nils release --name-plan`: the rehearsal, said. The values of the
/// subjects that need a choice are printed, because the person at the host
/// is the one who chooses; each read is in the linkage store's audit.
fn release_name_plan_said(home: &Home, args: &ReleaseArgs) -> Result<(), Exit> {
    let dir = pack_dir(home, args.pack_dir.clone())?;
    let mut registry = open(home)?;
    let plan = release_name_plan(&mut registry, &dir, args, &actor())?
        .ok_or_else(|| usage("--name-plan needs --name-by, the ID types to name by"))?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "names": plan.doc(true) }))
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return Ok(());
    }
    println!(
        "subjects named by {}: {} in the selection",
        plan.by.join(", then "),
        plan.subjects
    );
    for t in &plan.types {
        println!("  {:<24} {}", t.name, t.subjects);
    }
    println!("  {:<24} {}", "the subject code", plan.code);
    if plan.chosen > 0 {
        println!("  {:<24} {}", "of them by a choice", plan.chosen);
    }
    if !plan.passed_over.is_empty() {
        println!(
            "  {} hold a value shaped like a personnummer, which names nobody: {}",
            plan.passed_over.len(),
            plan.passed_over.join(", ")
        );
    }
    if !plan.needs_choice.is_empty() {
        println!(
            "needs a choice ({}): pass --name-choice CODE=VALUE for each, or a --name-choices file",
            plan.needs_choice.len()
        );
        for n in &plan.needs_choice {
            println!("  {}  {}: {}", n.subject, n.id_type, n.values.join(" | "));
        }
    }
    if !plan.collisions.is_empty() {
        println!(
            "names two subjects would share ({}): correct the values, name by another type \
             first, or release the subjects apart",
            plan.collisions.len()
        );
        for c in &plan.collisions {
            let who: Vec<String> = c
                .subjects
                .iter()
                .map(|(code, by)| match by {
                    Some(t) => format!("{code} (by {t})"),
                    None => format!("{code} (by its code)"),
                })
                .collect();
            println!("  {}: {}", c.name, who.join(" and "));
        }
    }
    println!(
        "{}",
        if plan.ready() {
            "ready: a release with these arguments would start. Nothing was written."
        } else {
            "not ready: a release with these arguments would be refused. Nothing was written."
        }
    );
    Ok(())
}

/// The counts a release's names are reported by, on one line.
fn names_line(names: &serde_json::Value) -> String {
    let mut parts: Vec<String> = names["types"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| {
            format!(
                "{} by {}",
                t["subjects"].as_i64().unwrap_or(0),
                t["type"].as_str().unwrap_or_default()
            )
        })
        .collect();
    parts.push(format!(
        "{} by the subject code",
        names["code"].as_i64().unwrap_or(0)
    ));
    let mut line = parts.join(", ");
    let chosen = names["chosen"].as_i64().unwrap_or(0);
    if chosen > 0 {
        line.push_str(&format!("; {chosen} by a choice"));
    }
    let passed = names["passed_over"].as_i64().unwrap_or(0);
    if passed > 0 {
        line.push_str(&format!(
            "; {passed} with a value shaped like a personnummer, passed over"
        ));
    }
    line
}

fn release(home: &Home, args: ReleaseArgs) -> Result<(), Exit> {
    use nils_release::{policy, run, tags, uid};

    if args.history {
        return history(home, &args);
    }
    if let Some(version) = &args.withdraw {
        let name = args.name.as_deref().ok_or_else(|| {
            usage("--withdraw needs --name, the release to withdraw a version of")
        })?;
        return release_withdraw(home, name, version, args.why.as_deref().unwrap_or(""));
    }
    if args.name_plan {
        return release_name_plan_said(home, &args);
    }
    let (name_by, name_choices) = names_asked(&args)?;
    let out = args.out.clone().expect("--out, or --history");
    // record 26 section 13: without the flags each dataset's leaving policy
    // applies to its own files, and the run's defaults elsewhere
    let policy_from = match (&args.dates, &args.uids) {
        (None, None) => policy::Source::Datasets,
        _ => policy::Source::Flags,
    };
    // Record 38 S3: the date is the date. `keep` is taken from a caller
    // from before; anything else is refused in words saying what to do.
    if let Some(text) = &args.dates
        && text != "keep"
    {
        return Err(usage(format!(
            "--dates {text}: {}",
            nils_registry::place::DATES_ARE_KEPT
        )));
    }
    let uids = match &args.uids {
        Some(text) => policy::Uids::parse(text)
            .ok_or_else(|| usage(format!("--uids is remap or preserve, not {text}")))?,
        None => policy::Uids::default(),
    };
    let root = match &args.uid_root {
        Some(text) => uid::Root::new(text).map_err(|e| usage(e.to_string()))?,
        None => uid::Root::default(),
    };
    let policy = policy::Policy { uids, root };

    let categories = match &args.categories {
        None => tags::Category::every(),
        Some(text) => {
            let mut out = Vec::new();
            for name in text.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                out.push(tags::Category::parse(name).ok_or_else(|| {
                    usage(format!(
                        "{name} is not a category: patient, trial, provider, institution, times, ids"
                    ))
                })?);
            }
            out
        }
    };

    let on_unknown = nils_release::burned::OnUnknown::parse(&args.on_unknown).ok_or_else(|| {
        usage(format!(
            "--on-unknown is write or hold, not {}",
            args.on_unknown
        ))
    })?;

    let layout = run::Layout::parse(&args.layout).ok_or_else(|| {
        usage(format!(
            "--layout is descriptive or bids, not {}",
            args.layout
        ))
    })?;
    // Record 37 S7: what a name carries. Unasked, it follows the layout,
    // because a descriptive tree has no entities and a BIDS tree is written
    // for a validator first; asked for, it is the release's own answer and is
    // recorded on the row, so a re-run writes the same names.
    let naming = match &args.naming {
        None => nils_release::name::Naming::Full,
        Some(text) => {
            let asked = nils_release::name::Naming::parse(text)
                .ok_or_else(|| usage(format!("--naming is full or minimal, not {text}")))?;
            if asked == nils_release::name::Naming::Minimal && layout == run::Layout::Descriptive {
                return Err(usage(
                    "--naming minimal needs --layout bids: the descriptive tree is v0's \
                     grammar and spells every slot",
                ));
            }
            asked
        }
    };
    let places = nils_release::bids::place::Options {
        localizers: nils_release::bids::place::Localizers::parse(&args.localizers).ok_or_else(
            || {
                usage(format!(
                    "--localizers is sourcedata, datatype, anat or drop, not {}",
                    args.localizers
                ))
            },
        )?,
        synthetic: nils_release::bids::place::Synthetic::parse(&args.synthetic).ok_or_else(
            || {
                usage(format!(
                    "--synthetic is folder, anat or derivatives, not {}",
                    args.synthetic
                ))
            },
        )?,
        dicom: nils_release::bids::place::Dicom::parse(&args.dicom).ok_or_else(|| {
            usage(format!(
                "--dicom is all, folders or none, not {}",
                args.dicom
            ))
        })?,
    };
    // §9.6. Found once, before anything is written, and recorded on the run and
    // in `GeneratedBy`. v0 discovers a missing converter per stack, in a worker
    // process, as N identical failures.
    // 2026-10-12: the default name is looked for on the search path, beside
    // this binary, where the setup record names it and in the registry's
    // tools folder; a path is taken as given. Which one ran is reported.
    let (converter, converter_found_by) = match layout {
        run::Layout::Bids => {
            let (path, by) = crate::tools::dcm2niix_for(&args.dcm2niix, Some(home.dir()));
            (
                Some(nils_release::bids::convert::Converter::find(&path).map_err(usage)?),
                by,
            )
        }
        run::Layout::Descriptive => (None, None),
    };

    // Before the pack directory is taken out of `args`.
    let items = selection_items(
        &args.subject,
        &args.session,
        &args.stack,
        &args.cohort,
        &args.axis,
        args.select.as_deref(),
    )?;
    let dir = pack_dir(home, args.pack_dir.clone())?;
    let pack = release_pack(&dir, &args.pack)?;

    let mut registry = open(home)?;
    // Wave 5 section 10.2: a release writes only to an export place; a
    // pipeline run's bids input (record 43 R4) into the run's own folder.
    match args.into_run {
        Some(run) => pipelines::release_target(registry.store(), run, &out).map_err(usage)?,
        None => require_place(&mut registry, nils_registry::place::Role::Export, &out)?,
    }
    let selection = release_selection(&mut registry, &pack, &args, &items)?;
    let scheme = match (&args.scheme, &args.scheme_name) {
        (Some(path), _) => read_scheme(path)?,
        (None, Some(name)) => stored_scheme(&mut registry, name)?,
        (None, None) => session::Scheme::default(),
    };
    // The same key the pseudonyms were derived from: the release does not
    // choose a pseudonym of its own (§8.1), and its UID remapping hangs off a
    // domain of the same key so that neither can be used to reason about the
    // other.
    let key = registry.pseudonym_key().map_err(|e| fail(e.to_string()))?;

    let name = args
        .name
        .clone()
        .unwrap_or_else(nils_registry::time::now_iso);
    let settings = run::Settings {
        name: &name,
        root: &out,
        policy: &policy,
        policy_from,
        categories,
        selection,
        scheme: &scheme,
        // §8.4: dropped by default, and back only by name. The pack declares
        // the list, because which vendor element carries a gradient is
        // knowledge about scanners.
        private: &pack.release,
        on_unknown,
        actor: &actor(),
        key: &key,
        pack: &pack,
        layout,
        naming,
        places,
        converter: converter.as_ref(),
        compress: !args.no_compress,
        authors: &args.author,
        observations: &args.observation,
        workers: args.workers.map_or(0, usize::from),
        name_by: &name_by,
        name_choices: &name_choices,
    };
    // Wave 7b (the maintenance track): Ctrl-C or a termination stops the
    // release as a cancel on its job does, at the top of the next stack,
    // with the stack in hand whole; a second signal aborts, and the stack
    // in hand is given up too.
    let cancel = stop_on_signal(Stopping::Release)?;
    let stop = || {
        if cancel.abort() {
            run::Asked::Abort
        } else if cancel.stop() {
            run::Asked::Stop
        } else {
            run::Asked::Nothing
        }
    };
    let report = run::run_with(&mut registry, &settings, Some(&stop), &mut |_, _, _| {}).map_err(
        |e| match e {
            run::Error::Refused(m) => usage(m),
            other => fail(other.to_string()),
        },
    )?;

    let converter_path = converter.as_ref().map(|c| c.path.display().to_string());
    // Wave 7b (the maintenance track): a release asked to stop printed its
    // report and exits as every stopped verb does, so the worker and the
    // keyboard read it as stopped and not as failed.
    let stopped = || {
        report.stopped_after.map(|_| Exit {
            code: STOPPED,
            message: run::STOPPED.to_string(),
        })
    };
    if args.json {
        let mut doc =
            serde_json::to_value(&report).map_err(|e| fail(format!("will not serialize: {e}")))?;
        doc["converter_path"] = serde_json::json!(converter_path);
        doc["converter_found_by"] = serde_json::json!(converter_found_by);
        println!(
            "{}",
            serde_json::to_string_pretty(&doc)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return stopped().map_or(Ok(()), Err);
    }
    println!(
        "release {} version {} ({}, {})",
        report.name, report.version, report.layout, report.policy
    );
    println!("  into             {}", report.root);
    if let Some(line) = &report.lock_taken_over {
        println!("  lock             {line}");
    }
    if let Some(n) = report.stopped_after {
        println!(
            "  stopped          {}; run the release again to go on",
            run::stopped_words(n, &report)
        );
    }
    // Record 37 S7: what the names carry, which the row records too.
    println!(
        "  names            {}",
        match report.naming.as_str() {
            "minimal" => "minimal: 2D or 3D, the modifiers and the technique in acq-",
            _ => "full: every slot without an entity in acq-, in v0's order",
        }
    );
    // What stands after `sub-`, where an ID type was asked to name: the
    // counts, never a value.
    if let Some(names) = &report.names {
        println!("  subjects named   {}", names_line(names));
    }
    // record 26 section 13: what each dataset's files left under
    for p in &report.policies {
        println!(
            "  dataset          {:<24} uids {}   from {}",
            p["dataset"].as_str().unwrap_or("(none)"),
            p["uids"].as_str().unwrap_or_default(),
            p["from"].as_str().unwrap_or_default()
        );
    }
    // Record 42 S2: a value a model decided is traceable from the report to
    // the model, by name, version and digest.
    for m in &report.models {
        println!("  model            {}@{}   {}", m.name, m.version, m.digest);
    }
    // Record 35: under what rule the file was de-identified. The row has
    // recorded the categories since they existed and nothing a person reads
    // printed them, so the report said which tags moved and never why.
    println!(
        "  categories       {}",
        if report.categories.is_empty() {
            "none; no element was removed by category".to_string()
        } else {
            report.categories.join(", ")
        }
    );
    let left: Vec<&str> = tags::Category::every()
        .into_iter()
        .map(tags::Category::name)
        .filter(|name| !report.categories.iter().any(|c| c == name))
        .collect();
    if !left.is_empty() {
        println!(
            "  not removed      {}; those elements leave the file unchanged",
            left.join(", ")
        );
    }
    // Wave 7b (3.x6): how many stacks were written at once, and where
    // their seconds went, summed over them; the report's JSON has them
    // stack by stack
    println!("  workers          {}", report.workers);
    if let Some(line) = phases_line(&report.phases) {
        println!("  phases           {line}");
    }
    if let Some(c) = &report.converter {
        println!("  converted by     {c}");
        if converter_older_than_pin(c) {
            println!(
                "                   older than the build this version pins ({}): \
                 a newer one is advised",
                tools::DCM2NIIX_VERSION
            );
        }
        if let Some(path) = &converter_path {
            println!(
                "                   {path} ({})",
                match converter_found_by {
                    Some("given") => "as given",
                    Some("setup-given") => "as the site gave it to setup",
                    Some("path") => "on the search path",
                    Some("beside") => "beside nils",
                    Some("setup") => "where the setup record names it",
                    Some("tools") => "in the registry's tools folder",
                    _ => "as named",
                }
            );
        }
    }
    match &report.previous {
        Some(before) => println!("  since            {before}"),
        // The first version of a tree writes all of it, and saying so is
        // better than a line of counts that all read as "everything new".
        None => println!("  since            nothing; this is the first"),
    }
    println!("  subjects         {:>12}", report.subjects);
    println!("  stacks           {:>12}", report.stacks);
    // §9.3 with lab 26b, finding 5: a layout that has no place for a stack
    // leaves it out, and the tree then holds fewer stacks than the archive
    // does. The reasons are under "where they went" below.
    if report.left_out > 0 {
        println!(
            "  left out         {:>12}   stacks the layout has no name for",
            report.left_out
        );
    }
    // Record 55 C3: what the selection reached and the default left out, so
    // a display composite missing from the tree is never a silent absence.
    for (disposition, n) in &report.left_out_unless_asked {
        let what = match disposition.as_str() {
            "display_composite" => {
                "display composites, pictures made to be looked at; --disposition names them"
            }
            "excluded" => "stacks the pack ruled out; --disposition names them",
            other => other,
        };
        println!("  not asked for    {n:>12}   {what}");
    }
    println!(
        "  files            {:>12}{}",
        report.files,
        match report.layout.as_str() {
            "bids" => "   NIfTI and its sidecars, with DICOM under sourcedata/",
            _ => "",
        }
    );
    println!(
        "  in the tree      {:>9.2} GiB",
        report.bytes as f64 / (1u64 << 30) as f64
    );
    // §8.6, and the first number is the one worth reading: a re-run after a
    // QC decision or a renamed technique should leave nearly everything alone.
    if report.previous.is_some() {
        println!("  this version");
        // A stack whose files were gone from the tree is counted in
        // `rewritten` and in `restored` both; it is said once, as restored
        // (Wave 7b agenda 3.8, a partner site's report said "written again"
        // twice with two numbers).
        for (n, what) in [
            (report.unchanged, "stacks left alone"),
            (report.moved, "renamed, not rewritten"),
            (report.rewritten - report.restored, "written again"),
            (
                report.restored,
                "restored: their files were gone from the tree",
            ),
            (report.added, "new"),
            (report.removed, "no longer in the release"),
        ] {
            if n > 0 {
                println!("      {n:>10}   {what}");
            }
        }
        println!("      {:>10}   files written", report.written);
    }
    // §8.4. The first number is what was held; the second is what the file
    // would not say either way, which the release counts whether it wrote it
    // or held it, because "no tag" is not "no text" and an archive full of
    // stacks nobody can judge is a fact a release should have to print.
    if report.burned_in > 0 {
        println!("  held back");
        println!(
            "      {:>10}   stacks the file says carry text in their pixels, each a review item",
            report.burned_in
        );
    }
    if report.unjudged > 0 {
        println!("  could not judge");
        println!(
            "      {:>10}   stacks the file will not say either way, {}",
            report.unjudged,
            match report.on_unknown.as_str() {
                "hold" => "held back and each a review item, as --on-unknown hold asked",
                _ => "written; --on-unknown hold holds them instead",
            }
        );
    }
    if !report.refused.is_empty() {
        println!("  not written");
        for (why, n) in &report.refused {
            println!("      {n:>10}   {why}");
        }
    }
    // Record 37 S6: the entities the standard would not give the suffix that
    // wanted them. The fact is in `acq-` instead of being lost, and a number
    // here is a place BIDS has no slot for something the archive states.
    if !report.refused_entities.is_empty() {
        println!("  said in acq- instead, the standard having no slot on that suffix");
        for (entity, n) in &report.refused_entities {
            println!("      {n:>10}   stacks whose {entity} the suffix would not take");
        }
    }
    // Record 35 finding 1: a subject the session layer derived no session for
    // is refused rather than written under a ses- no scheme produced, and it
    // is named, because a number alone leaves nobody anything to look at.
    if !report.without_a_session.is_empty() {
        println!(
            "  no session       {:>12}   subject(s) that own series and no study, so they are \
             on no timeline and were refused; identity.no_study says why",
            report.without_a_session.len()
        );
        for (code, n) in &report.without_a_session {
            println!("      {n:>10}   stacks of {code}");
        }
    }
    // §9.3. Less than half of a clinical archive has a BIDS name, and where
    // the rest went is the thing a reader of the tree has to be told.
    if !report.routes.is_empty() && report.layout == "bids" {
        println!("  where they went");
        for (route, n) in &report.routes {
            let what = match route.as_str() {
                "raw" => "in the tree, under a name the standard admits",
                "sourcedata" => "sourcedata/dicom/, as DICOM",
                "derivatives" => "derivatives/nils/, which BIDS has no word for",
                "beside" => "a directory of their own, in .bidsignore",
                "unofficial" => "the raw tree under a suffix BIDS lacks, in .bidsignore",
                "nowhere" => "nowhere",
                _ => route.as_str(),
            };
            println!("      {n:>10}   {what}");
        }
        for (why, n) in &report.nowhere {
            println!("      {n:>10}   nowhere: {why}");
        }
        // Record 37 S2. A `run-` index is a claim that one acquisition was
        // made twice, and the three numbers behind every one of them are
        // printed because the failure they replace was silent: a counter
        // looks the same whether it is true or invented.
        // Wave 7b (agenda 3.4b): one acquisition written twice is written once
        if report.written_twice > 0 {
            println!(
                "  {:>10}   stack(s) written once for two paths: one acquisition written twice (not counted as left out)",
                report.written_twice
            );
        }
        if report.shared_names > 0 {
            println!("  one name, more than one stack");
            println!(
                "      {:>10}   name(s) two or more stacks of one session and datatype built",
                report.shared_names
            );
            println!(
                "      {:>10}   stack(s) measurably one acquisition made again, told apart by run-",
                report.repeats
            );
            println!(
                "      {:>10}   stack(s) that are not, named by what differs",
                report.not_repeats - report.numbered
            );
            println!(
                "      {:>10}   stack(s) nothing spellable separates, named by a plain number",
                report.numbered
            );
        }
        for (why, n) in &report.unconvertible {
            println!("      {n:>10}   written as DICOM instead: {why}");
        }
        // Wave 4a §7.4: what the clinical layer put in the tree, counted.
        for (what, n) in &report.clinical {
            println!("      {n:>10}   clinical: {what}");
        }
        for (what, choice) in &report.placements {
            println!("  {what:<16} {choice}");
        }
    }
    // What was changed, by tag and action, and never what it was: an audit
    // that records what was removed is a copy of the identifiers in clear. A
    // version that wrote no file changed no tag, and says nothing here.
    if report.changes.is_empty() {
        println!("  {:.1} s", report.seconds);
        return stopped().map_or(Ok(()), Err);
    }
    println!("  what changed");
    let mut changes: Vec<(&String, &i64)> = report.changes.iter().collect();
    changes.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    for (what, n) in changes.iter().take(8) {
        println!("      {n:>10}   {what}");
    }
    if changes.len() > 8 {
        println!("      {:>10}   more, in release_change", changes.len() - 8);
    }
    println!("  {:.1} s", report.seconds);
    stopped().map_or(Ok(()), Err)
}

/// `nils release --withdraw VERSION --why TEXT` (Wave 4a section 13.1): the
/// row stays, marked withdrawn by whom and why; the tree on disk is the
/// operator's to remove, and the handovers that shipped it stay recorded.
fn release_withdraw(home: &Home, name: &str, version: &str, why: &str) -> Result<(), Exit> {
    if why.trim().is_empty() {
        return Err(usage("--withdraw needs --why: a withdrawal has a reason"));
    }
    let who = actor();
    let mut registry = open(home)?;
    let store = registry.store();
    let d = store.dialect();
    // a release that stopped or died left its row unfinished under the
    // version number its next run goes on with: the version is the finished
    // row
    let sql = format!(
        "SELECT id, withdrawn_at IS NOT NULL FROM {} WHERE name = {} AND version = {} \
         AND finished_at IS NOT NULL",
        store.qualified("release"),
        d.param(1, Type::Text),
        d.param(2, Type::Text)
    );
    let Some(row) = store.query_opt(&sql, &[Param::from(name), Param::from(version)])? else {
        return Err(usage(format!(
            "no release {name} version {version}; --history lists them"
        )));
    };
    let id = row.int(0)?;
    if row.int(1)? != 0 {
        return Err(fail(format!(
            "release {name} version {version} is already withdrawn"
        )));
    }
    let now = nils_registry::time::now_iso();
    store.update_by_id(
        table("release"),
        &[
            ("withdrawn_at", Param::from(now.as_str())),
            ("withdrawn_by", Param::from(who.as_str())),
            ("withdrawn_why", Param::from(why)),
        ],
        "id",
        id,
    )?;
    audit(
        &mut registry,
        nils_registry::audit::Action::ReleaseWithdraw,
        serde_json::json!({ "release": name, "version": version, "id": id }),
        Some(serde_json::json!({ "why": why })),
    )?;
    println!(
        "withdrew release {name} version {version} ({why}); the row stays, and the tree on disk is yours to remove"
    );
    Ok(())
}

/// The releases the registry holds, newest first (`GET /api/releases`, and
/// `nils release --history --json`); every version of one dataset where a
/// name is given. The trees pipeline runs made of their bids inputs (record
/// 43) are left out unless `runs` asks for them or the name is theirs.
fn releases_doc(
    registry: &mut Registry,
    limit: usize,
    name: Option<&str>,
    runs: bool,
) -> Result<serde_json::Value, Exit> {
    let store = registry.store();
    let started = text_of(store, "release", "started_at");
    let withdrawn = text_of(store, "release", "withdrawn_at");
    let policy = text_of(store, "release", "policy");
    let policies = text_of(store, "release", "policies");
    let scheme = text_of(store, "release", "session_scheme");
    let pick_rules = text_of(store, "release", "pick_rules");
    let finished = text_of(store, "release", "finished_at");
    let phases = text_of(store, "release", "phases");
    let name_by = text_of(store, "release", "name_by");
    let mut wheres = String::new();
    let mut params: Vec<Param> = Vec::new();
    if let Some(name) = name {
        wheres = format!(" WHERE name = {}", store.dialect().param(1, Type::Text));
        params.push(Param::from(name));
    } else if !runs {
        wheres = format!(
            " WHERE (purpose IS NULL OR purpose <> '{}')",
            nils_registry::pipeline::RUN_INPUT
        );
    }
    let sql = format!(
        "SELECT id, name, version, root, {started}, files, subjects, unchanged, moved, rewritten, \
         added, removed, layout, actor, {withdrawn}, withdrawn_by, withdrawn_why, {policy}, \
         {policies}, {scheme}, session_naming, categories, naming, purpose, {pick_rules}, \
         {finished}, error, stopped, {phases}, {name_by} \
         FROM {}{wheres} ORDER BY id DESC LIMIT {}",
        store.qualified("release"),
        limit.max(1)
    );
    let json = |s: Option<&str>| {
        s.and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok())
            .unwrap_or(serde_json::Value::Null)
    };
    let found = store.query(&sql, &params)?;
    let ids: Vec<i64> = found
        .iter()
        .map(|r| r.int(0))
        .collect::<Result<_, nils_registry::Error>>()?;
    let sessions = sessions_of(store, &ids)?;
    let mut named_by: BTreeMap<i64, Vec<String>> = BTreeMap::new();
    for r in &found {
        if let Some(by) = r
            .opt_text(29)?
            .and_then(|t| serde_json::from_str::<Vec<String>>(t).ok())
            .filter(|by| !by.is_empty())
        {
            named_by.insert(r.int(0)?, by);
        }
    }
    let names = names_kept(store, &named_by)?;
    let rows: Vec<serde_json::Value> = found
        .iter()
        .map(|r| {
            let id = r.int(0)?;
            Ok(serde_json::json!({
                "id": id,
                "name": r.text(1)?,
                "version": r.text(2)?,
                "root": r.text(3)?,
                "started_at": r.opt_text(4)?,
                "files": r.opt_int(5)?,
                "subjects": r.opt_int(6)?,
                "unchanged": r.opt_int(7)?,
                "moved": r.opt_int(8)?,
                "rewritten": r.opt_int(9)?,
                "added": r.opt_int(10)?,
                "removed": r.opt_int(11)?,
                "layout": r.opt_text(12)?,
                "actor": r.opt_text(13)?,
                "withdrawn_at": r.opt_text(14)?,
                "withdrawn_by": r.opt_text(15)?,
                "withdrawn_why": r.opt_text(16)?,
                // record 26 section 13: the run's policy, where it came
                // from, and what each dataset's files left under
                "policy": json(r.opt_text(17)?),
                "policies": json(r.opt_text(18)?),
                // How many sessions the release holds, the scheme that named
                // them, and, on a release from before record 38 where §4.3
                // numbered them in date order under a dataset's declared
                // shift, the engine's own sentence for why; null on every
                // release since.
                "sessions": sessions.get(&id).copied(),
                "session_scheme": json(r.opt_text(19)?),
                "session_naming": r.opt_text(20)?,
                // Record 35: the categories of element the version removed,
                // which is the rule its files were de-identified under.
                "categories": r
                    .opt_text(21)?
                    .unwrap_or_default()
                    .split(',')
                    .filter(|name| !name.is_empty())
                    .collect::<Vec<&str>>(),
                // Record 37 S7: what its names carried. Null on a version
                // written before there were two modes, which is honest: it
                // was written when there was one and calling it either now
                // would be a claim nobody made.
                "naming": r.opt_text(22)?,
                // Record 43: run_input for a pipeline run's bids input.
                "purpose": r.opt_text(23)?,
                // Record 55, decision 6: the main scans it read, a scope's
                // rules at their version or the pack's defaults, null where
                // it read none; and since the rulings of 2026-10-12, item
                // 6, carried to releases, `frozen`, what it kept of them,
                // which every reader of its picks after it reads
                "picks": json(r.opt_text(24)?),
                // Wave 7b (the maintenance track): a row without a finish is
                // no version. One whose `error` begins with the stopped words
                // was asked to stop and did, after some of its stacks; the
                // next run of the release goes on with it under the same
                // number. One whose error says the converter could not be
                // run failed (the next run goes on with it too), and one
                // without a word died: neither is `stopped`.
                "finished_at": r.opt_text(25)?,
                "error": r.opt_text(26)?,
                // the column where the run wrote it, the stopped words in
                // `error` for a row from before the column
                "stopped": r.opt_text(25)?.is_none()
                    && match r.get(27) {
                        nils_registry::store::Cell::Null => {
                            r.opt_text(26)?.is_some_and(nils_release::run::is_stopped)
                        }
                        nils_registry::store::Cell::Bool(b) => *b,
                        nils_registry::store::Cell::Int(n) => *n != 0,
                        _ => false,
                    },
                // Wave 7b (3.x6): the seconds its stacks spent in each
                // phase, summed; null on a row from before
                "phases": json(r.opt_text(28)?),
                // The ID types its subjects are named by, in the order they
                // were tried, and how many each named, how many kept their
                // subject code and how many a person chose the value for:
                // counts, never a name. Both null on a release that names
                // every subject by its code.
                "name_by": named_by.get(&id),
                "names": names.get(&id),
            }))
        })
        .collect::<Result<_, nils_registry::Error>>()?;
    Ok(serde_json::json!({ "count": rows.len(), "releases": rows }))
}

/// The seconds a release's stacks spent in each phase, summed over them,
/// as `--history` and the report's head print them (Wave 7b, 3.x6); none
/// where nothing was measured.
fn phases_line(p: &nils_release::run::Phases) -> Option<String> {
    (!p.is_empty()).then(|| {
        format!(
            "staging {:.1} s, conversion {:.1} s, digest {:.1} s, sidecar {:.1} s",
            p.staging, p.conversion, p.digest, p.sidecar
        )
    })
}

/// Whether a converter's version line names a build dated before the pinned one.
/// A line without a date in it says nothing, and gets no warning.
fn converter_older_than_pin(line: &str) -> bool {
    fn date_of(text: &str) -> Option<u32> {
        let at = text.find("v1.0.")? + 5;
        let digits: String = text[at..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        (digits.len() == 8).then(|| digits.parse().ok()).flatten()
    }
    match (date_of(line), date_of(tools::DCM2NIIX_VERSION)) {
        (Some(found), Some(pinned)) => found < pinned,
        _ => false,
    }
}

/// How each of these releases named its subjects, by the names it kept:
/// per ID type of its list, in the list's order, how many subjects the
/// type named, then how many kept their subject code and how many are
/// named by a person's choice. Counts over the subjects the release's
/// selection reached; no name and no value.
fn names_kept(
    store: &mut Store,
    lists: &BTreeMap<i64, Vec<String>>,
) -> Result<BTreeMap<i64, serde_json::Value>, nils_registry::Error> {
    let mut tally: BTreeMap<i64, (BTreeMap<String, i64>, i64, i64)> = BTreeMap::new();
    // The ids are the ones just read out of the release table, so the list is
    // the rows' own integers and never a caller's text.
    let ids: Vec<String> = lists.keys().map(|id| id.to_string()).collect();
    for chunk in ids.chunks(500) {
        let sql = format!(
            "SELECT release_id, id_type, chosen, COUNT(*) FROM {} WHERE release_id IN ({}) \
             GROUP BY release_id, id_type, chosen",
            store.qualified("release_name"),
            chunk.join(", ")
        );
        for r in store.query(&sql, &[])? {
            let (by_type, code, chosen) = tally.entry(r.int(0)?).or_default();
            let n = r.int(3)?;
            match r.opt_text(1)? {
                Some(t) => *by_type.entry(t.to_string()).or_default() += n,
                None => *code += n,
            }
            let picked = match r.get(2) {
                nils_registry::store::Cell::Bool(b) => *b,
                nils_registry::store::Cell::Int(i) => *i != 0,
                _ => false,
            };
            if picked {
                *chosen += n;
            }
        }
    }
    Ok(lists
        .iter()
        .map(|(id, by)| {
            let (by_type, code, chosen) = tally.remove(id).unwrap_or_default();
            let types: Vec<serde_json::Value> = by
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "type": t,
                        "subjects": by_type.get(t).copied().unwrap_or(0),
                    })
                })
                .collect();
            (
                *id,
                serde_json::json!({ "types": types, "code": code, "chosen": chosen }),
            )
        })
        .collect())
}

/// How many sessions each of these releases holds.
///
/// A release records its sessions nowhere but in the places of its stacks:
/// every place of §9 begins `sub-<code>/ses-<label>`, whatever the layout put
/// in front of it, so the distinct pairs are the sessions of the tree. A state
/// row says which version last wrote it, so a release a later version has
/// written over holds none of them and answers nothing at all, rather than a
/// count that is really its successor's.
fn sessions_of(store: &mut Store, ids: &[i64]) -> Result<BTreeMap<i64, i64>, nils_registry::Error> {
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    // The ids are the ones just read out of the release table, so the list is
    // the rows' own integers and never a caller's text.
    let list: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    let sql = format!(
        "SELECT release_id, dir FROM {} WHERE release_id IN ({})",
        store.qualified("release_stack"),
        list.join(", ")
    );
    let mut seen: BTreeMap<i64, std::collections::BTreeSet<String>> = BTreeMap::new();
    store.query_stream(&sql, &[], |r| {
        if let Some(session) = session_of(r.text(1)?) {
            seen.entry(r.int(0)?).or_default().insert(session);
        }
        Ok(true)
    })?;
    Ok(seen
        .into_iter()
        .map(|(id, sessions)| (id, sessions.len() as i64))
        .collect())
}

/// The session a released stack's directory is in: the `sub-…/ses-…` pair
/// every layout of §9 puts in the path, whatever it puts in front of it.
fn session_of(dir: &str) -> Option<String> {
    dir.split('/')
        .collect::<Vec<&str>>()
        .windows(2)
        .find_map(|pair| {
            let (subject, session) = (pair[0], pair[1]);
            (subject.starts_with("sub-") && session.starts_with("ses-"))
                .then(|| format!("{subject}/{session}"))
        })
}

/// One row of the version history.
struct Version {
    id: i64,
    name: String,
    version: String,
    root: String,
    started: String,
    files: i64,
    /// Unchanged, moved, rewritten, added, removed, in that order.
    counts: [i64; 5],
    /// Record 55, decision 6: the main scans it read, where it read any.
    picks: Option<serde_json::Value>,
    /// Whether the row finished: an unfinished one is no version.
    finished: bool,
    /// What the row says went wrong, or that it stopped.
    error: Option<String>,
    /// Wave 7b (3.x6): the seconds its stacks spent in each phase, summed.
    phases: Option<nils_release::run::Phases>,
    /// The ID types its subjects are named by, where it names by any.
    name_by: Vec<String>,
}

/// What a release read of the main scans, in words, for its history: the
/// rules it read, and what it kept of the picks (record 55, rulings of
/// 2026-10-12, item 6, carried to releases).
fn picks_line(doc: &serde_json::Value) -> String {
    let scope = &doc["scope"];
    let read = match (
        scope["kind"].as_str(),
        scope["name"].as_str(),
        doc["version"].as_i64(),
    ) {
        (Some(kind), Some(name), Some(v)) => format!("{kind} {name}'s rules, version {v}"),
        _ => match doc["datasets"].as_array().map(Vec::len) {
            Some(n) if n > 0 => format!(
                "each subject's own dataset's rules ({n} with rules of their own), else the pack's defaults"
            ),
            _ => "the pack's defaults".to_string(),
        },
    };
    // of a list over several roles (2026-10-12), each named
    let read = match doc["main"].as_str() {
        Some(role) => format!(
            "a run's list of main {} scans, read under {read}",
            role.replace('+', " and ")
        ),
        None => read,
    };
    match doc["frozen"].as_object() {
        Some(f) => format!(
            "{read}; kept: {} picks of {} visits, {} stacks",
            f.get("picks").cloned().unwrap_or_default(),
            f.get("visits").cloned().unwrap_or_default(),
            f.get("stacks").cloned().unwrap_or_default()
        ),
        None => format!("{read}; not kept (made before releases kept the picks they read)"),
    }
}

/// Every version of one dataset, and what each did (§8.6).
///
/// The point of recording the changes rather than diffing two trees: a
/// recipient who took version 3 can be told what to fetch, and a version that
/// left everything alone says so.
fn history(home: &Home, args: &ReleaseArgs) -> Result<(), Exit> {
    let mut registry = home.open().map_err(|e| fail(e.to_string()))?;
    // Asked for by machine, the history is the document the door answers, so
    // that a caller reads one shape of a release row and not two.
    if args.json {
        let doc = releases_doc(
            &mut registry,
            i64::MAX as usize,
            args.name.as_deref(),
            args.runs,
        )?;
        println!(
            "{}",
            serde_json::to_string_pretty(&doc)
                .map_err(|e| fail(format!("will not serialize: {e}")))?
        );
        return Ok(());
    }
    let store = registry.store();
    let mut wheres = String::new();
    let mut params: Vec<nils_registry::store::Param> = Vec::new();
    if let Some(name) = &args.name {
        wheres = format!(
            " WHERE name = {}",
            store.dialect().param(1, nils_registry::schema::Type::Text)
        );
        params.push(nils_registry::store::Param::from(name.as_str()));
    } else if !args.runs {
        wheres = format!(
            " WHERE (purpose IS NULL OR purpose <> '{}')",
            nils_registry::pipeline::RUN_INPUT
        );
    }
    // `started_at` through the dialect's own rendering: Postgres hands a
    // timestamp back in a type the store does not read as text, and a select
    // that forgets the cast fails only once a row exists.
    let started = store.dialect().text_of(
        nils_registry::schema::table("release")
            .column("started_at")
            .expect("release.started_at is a column"),
    );
    let pick_rules = text_of(store, "release", "pick_rules");
    let finished = text_of(store, "release", "finished_at");
    let phases = text_of(store, "release", "phases");
    let name_by = text_of(store, "release", "name_by");
    let sql = format!(
        "SELECT id, name, version, root, {started}, files, unchanged, moved, rewritten, added, \
         removed, {pick_rules}, {finished}, error, {phases}, {name_by} FROM {}{wheres} ORDER BY id",
        store.qualified("release"),
    );
    let rows = store
        .query(&sql, &params)
        .map_err(|e| fail(e.to_string()))?;
    if rows.is_empty() {
        println!("no release yet");
        return Ok(());
    }
    let mut versions: Vec<Version> = Vec::new();
    for r in &rows {
        let mut counts = [0i64; 5];
        for (i, into) in counts.iter_mut().enumerate() {
            *into = r.int(6 + i).map_err(|e| fail(e.to_string()))?;
        }
        versions.push(Version {
            id: r.int(0).map_err(|e| fail(e.to_string()))?,
            name: r.text(1).map_err(|e| fail(e.to_string()))?.to_string(),
            version: r.text(2).map_err(|e| fail(e.to_string()))?.to_string(),
            root: r.text(3).map_err(|e| fail(e.to_string()))?.to_string(),
            started: r.text(4).map_err(|e| fail(e.to_string()))?.to_string(),
            files: r.int(5).map_err(|e| fail(e.to_string()))?,
            counts,
            picks: r
                .opt_text(11)
                .map_err(|e| fail(e.to_string()))?
                .and_then(|t| serde_json::from_str(t).ok()),
            finished: r.opt_text(12).map_err(|e| fail(e.to_string()))?.is_some(),
            error: r
                .opt_text(13)
                .map_err(|e| fail(e.to_string()))?
                .map(str::to_string),
            phases: r
                .opt_text(14)
                .map_err(|e| fail(e.to_string()))?
                .and_then(|t| serde_json::from_str(t).ok()),
            name_by: r
                .opt_text(15)
                .map_err(|e| fail(e.to_string()))?
                .and_then(|t| serde_json::from_str(t).ok())
                .unwrap_or_default(),
        });
    }
    let named_by: BTreeMap<i64, Vec<String>> = versions
        .iter()
        .filter(|v| !v.name_by.is_empty())
        .map(|v| (v.id, v.name_by.clone()))
        .collect();
    let names = names_kept(store, &named_by).map_err(|e| fail(e.to_string()))?;
    let mut last_name = String::new();
    for v in &versions {
        if v.name != last_name {
            println!("{}", v.name);
            println!("  into             {}", v.root);
            last_name = v.name.clone();
        }
        let when = v.started.split('T').next().unwrap_or(&v.started);
        let (version, files) = (&v.version, v.files);
        // Wave 7b (the maintenance track): a row without a finish is no
        // version, and says why it is not (stopped, failed, or no word)
        match (v.finished, &v.error) {
            (true, _) => println!("  {version:<16} {when}   {files:>9} files in the tree"),
            (false, Some(why)) => match nils_release::run::why_failed(why) {
                Some(failed) => {
                    println!("  {version:<16} {when}   not a version: failed ({failed})")
                }
                None => println!("  {version:<16} {when}   not a version: {why}"),
            },
            (false, None) => println!("  {version:<16} {when}   not a version: did not finish"),
        }
        if let Some(p) = &v.picks {
            println!("      main scans   {}", picks_line(p));
        }
        if let Some(n) = names.get(&v.id) {
            println!("      named        {}", names_line(n));
        }
        let mut said = false;
        for (n, what) in [
            (v.counts[0], "left alone"),
            (v.counts[1], "renamed"),
            (v.counts[2], "written again or restored"),
            (v.counts[3], "new"),
            (v.counts[4], "dropped"),
        ] {
            if n > 0 {
                println!("      {n:>10}   stacks {what}");
                said = true;
            }
        }
        if !said {
            println!("      nothing changed");
        }
        if let Some(line) = v.phases.as_ref().and_then(phases_line) {
            println!("      seconds      {line}");
        }
        let store = registry.store();
        let sql = format!(
            "SELECT action, was, now FROM {} WHERE release_id = {} ORDER BY id",
            store.qualified("release_move"),
            store.dialect().param(1, nils_registry::schema::Type::Int),
        );
        let moves = store
            .query(&sql, &[nils_registry::store::Param::Int(v.id)])
            .map_err(|e| fail(e.to_string()))?;
        // The renames and the drops, which are the ones a recipient of an
        // earlier version has to act on. A first version's list is every
        // stack in it and worth nobody's screen.
        let interesting: Vec<&nils_registry::store::Row> = moves
            .iter()
            .filter(|r| !matches!(r.text(0), Ok("added")))
            .collect();
        for r in interesting.iter().take(6) {
            let action = r.text(0).unwrap_or("");
            let was = r.opt_text(1).ok().flatten().unwrap_or("");
            match r.opt_text(2).ok().flatten() {
                Some(now) => println!("          {action:<10} {was}  ->  {now}"),
                None => println!("          {action:<10} {was}"),
            }
        }
        if interesting.len() > 6 {
            println!("          {} more, in release_move", interesting.len() - 6);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mri_pack() -> nils_pack::Pack {
        nils_pack::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../packs/mri"),
            None,
        )
        .expect("the MRI pack loads")
    }

    #[test]
    fn status_names_a_worker_by_its_lane_and_cuts_any_other_job_s_arguments() {
        let long = serde_json::json!({"command": "x".repeat(300)});
        for kind in ["worker", "pipeline-worker", "picture-worker"] {
            let said = other_job_detail(
                kind,
                &serde_json::json!({"once": false, "lane": "pictures"}),
            );
            assert_eq!(said, "lane pictures, restarted with the engine");
            assert!(!other_job_detail(kind, &long).contains("xxx"));
        }
        let cut = other_job_detail("sort", &long);
        assert_eq!(cut.chars().count(), 83, "{cut}");
        assert!(cut.ends_with("..."), "{cut}");
        let short = serde_json::json!({"a": 1});
        assert_eq!(other_job_detail("sort", &short), "{\"a\":1}");
    }

    #[test]
    fn an_older_converter_is_warned_about_and_a_dateless_line_is_not() {
        let line = |v: &str| format!("Chris Rorden's dcm2niiX version {v}  (JP2:OpenJPEG)");
        assert!(converter_older_than_pin(&line("v1.0.20220720")));
        assert!(!converter_older_than_pin(&line(tools::DCM2NIIX_VERSION)));
        assert!(!converter_older_than_pin(&line("v1.0.20991231")));
        assert!(!converter_older_than_pin("dcm2niix, some other build"));
    }

    /// `nils pack derive` carries answers kept anywhere through the pack
    /// as the reader does live: the six the seven asked axes leave, a
    /// value named by its label as well as its identity, can't tell
    /// carried to what reads it, and quality from ImageType alone.
    #[test]
    fn pack_derive_carries_given_answers_through_the_pack() {
        let pack = mri_pack();
        let asked: Vec<String> = [
            "provenance",
            "technique",
            "modifier",
            "construct",
            "base",
            "body_part",
            "post_contrast",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let text = [
            r#"{"stack": "1", "answer": {"provenance": "RawRecon", "technique": "MPRAGE", "modifier": [], "construct": [], "base": "T1w", "body_part": "brain", "post_contrast": "not_given"}, "fields": {"image_type": "ORIGINAL\\PRIMARY\\M\\ND"}}"#,
            r#"{"stack": 2, "answer": {"provenance": "RawRecon", "technique": "TSE", "modifier": ["FLAIR"], "construct": [], "base": "T2w", "body_part": "brain", "post_contrast": "cant_tell"}}"#,
            "",
            r#"{"stack": "3", "answer": {"provenance": "RawRecon", "technique": "TSE", "modifier": [], "construct": [], "base": "cant_tell", "body_part": "brain", "post_contrast": "not_given"}, "fields": {"image_type": "DERIVED\\SECONDARY\\SCREEN SAVE"}}"#,
            r#"{"stack": "4", "answer": {"provenance": "RawRecon", "technique": "ME-GRE", "modifier": [], "construct": [], "base": "T2*w", "body_part": "brain", "post_contrast": "not_given"}}"#,
        ]
        .join("\n");
        let (derive, lines) = pack_derive(&pack, &asked, &[], &text).unwrap();
        let mut d = derive.clone();
        d.sort();
        assert_eq!(
            d,
            [
                "base_basis",
                "body_region",
                "contrast_mix",
                "convertible",
                "directory_type",
                "disposition",
                "quality",
                "role"
            ]
        );
        let got: Vec<serde_json::Value> = lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(got.len(), 4);
        assert_eq!(got[0]["stack"], "1");
        assert_eq!(got[0]["values"]["directory_type"], "anat");
        assert_eq!(got[0]["values"]["role"], serde_json::json!(["t1w"]));
        assert_eq!(got[0]["values"]["quality"], serde_json::json!([]));
        // MRI pack 0.13.0: the body part's coarse mode, folded from it
        assert_eq!(got[0]["values"]["body_region"], "head");
        assert_eq!(got[1]["stack"], 2);
        assert_eq!(got[1]["values"]["role"], serde_json::json!(["flair"]));
        assert_eq!(got[2]["values"]["directory_type"], "cant_tell");
        assert_eq!(got[2]["values"]["role"], "cant_tell");
        assert_ne!(got[2]["values"]["quality"], serde_json::json!("cant_tell"));
        // T2*w is the label of T2starw, and reads as it
        assert_eq!(got[3]["values"]["directory_type"], "anat");

        // what the reader shows live for the same answer
        let mut s = nils_pack::Stack::new();
        s.set("modality", nils_pack::stack::Value::Text(Some("MR")))
            .unwrap();
        s.set(
            "image_type",
            nils_pack::stack::Value::Text(Some("ORIGINAL\\PRIMARY\\M\\ND")),
        )
        .unwrap();
        let first: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        let live =
            campaigns::derive_answer(&pack, &s, Vec::new(), &asked, &derive, &first["answer"]);
        assert_eq!(live, got[0]["values"]);

        // a field the pack has no name for, and an axis the pack reads off
        // the file, are refused
        let e = pack_derive(
            &pack,
            &asked,
            &[],
            r#"{"stack": "5", "answer": {}, "fields": {"no_such_field": "x"}}"#,
        )
        .unwrap_err();
        assert!(e.contains("line 1") && e.contains("no_such_field"), "{e}");
        let e = pack_derive(&pack, &asked, &["base".to_string()], "").unwrap_err();
        assert!(e.contains("asked"), "{e}");
    }

    #[test]
    fn a_released_stack_says_which_session_it_is_in() {
        // Every layout of §9 writes the pair; what differs is only what it
        // puts in front of it, which is why the pair is looked for anywhere.
        assert_eq!(
            session_of("sub-a/ses-20220115/t1-mprage").as_deref(),
            Some("sub-a/ses-20220115")
        );
        assert_eq!(
            session_of("sourcedata/sub-a/ses-01/misc/stack-00000001").as_deref(),
            Some("sub-a/ses-01")
        );
        assert_eq!(
            session_of("derivatives/nils/sub-b/ses-M06/anat").as_deref(),
            Some("sub-b/ses-M06")
        );
        // and a directory in no session is in none, rather than in a guess
        assert_eq!(session_of("misc/stack-00000001"), None);
        assert_eq!(session_of("sub-a/anat"), None);
    }

    #[test]
    fn a_count_names_its_noun() {
        assert_eq!(counted("subjects", 1), "subject");
        assert_eq!(counted("subjects", 2), "subjects");
        assert_eq!(counted("studies", 1), "study");
        assert_eq!(counted("series", 1), "series");
        assert_eq!(counted("batches", 1), "batch");
        assert_eq!(counted("classes", 1), "class");
        assert_eq!(counted("source_files", 1), "source file");
        assert_eq!(counted("open_review_items", 1), "open review item");
        assert_eq!(counted("open_review_items", 0), "open review items");
        assert_eq!(counted("identities", 1), "identity");
    }

    #[test]
    fn a_dsn_loses_its_password_and_nothing_else() {
        assert_eq!(
            redact_dsn("postgres://nils:s3cret@localhost:5432/nils_test"),
            "postgres://nils:***@localhost:5432/nils_test"
        );
        assert_eq!(
            redact_dsn("postgres://nils@db.example/nils"),
            "postgres://nils@db.example/nils"
        );
        assert_eq!(
            redact_dsn("postgresql://u:p%40ss@h/d?sslmode=require"),
            "postgresql://u:***@h/d?sslmode=require"
        );
        assert_eq!(redact_dsn("host=db user=nils password=x"), "<dsn>");
        assert_eq!(
            redact_dsn("postgres://localhost/nils"),
            "postgres://localhost/nils"
        );
    }
}

#[derive(Debug, Args)]
struct BackupArgs {
    /// Where the archive goes; by default the backup place the registry's
    /// place names, else <home>/backups
    #[arg(long, value_name = "DIR")]
    dir: Option<PathBuf>,
    /// Keep the newest N archives of this registry in the directory and
    /// remove the others
    #[arg(long, value_name = "N")]
    keep: Option<usize>,
    /// Rehearse a restore of the archive once it is written: every file
    /// checked and every store opened, nothing applied
    #[arg(long)]
    rehearse: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct VerifyArgs {
    /// The archive directory
    archive: PathBuf,
    /// Open every store as a restore would, without applying it, as well as
    /// checking every file
    #[arg(long)]
    rehearse: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct RestoreArgs {
    /// The archive directory
    archive: PathBuf,
    /// Yes, replace the registry and the linkage store with the archive
    #[arg(long)]
    yes: bool,
    /// Who asked for it, as `user@node`, where that is not the account
    /// running this: the person the supervisor restored for (record 55
    /// ruling 35 (c))
    #[arg(long, value_name = "PRINCIPAL", hide = true)]
    by: Option<String>,
}

/// Wave 4c §6.5: the packs a directory holds, for the door. Record 26: with
/// how many word lists each opens to an overlay, by `axis.value` and by
/// bucket.
pub(crate) fn packs_doc(dir: &Path) -> Result<serde_json::Value, Exit> {
    let mut packs = Vec::new();
    for p in packs_in(dir)? {
        match nils_pack::load(&p, None) {
            Ok(pack) => packs.push(serde_json::json!({
                "name": pack.name, "version": pack.version.to_string(), "contract": pack.contract,
                "engine": pack.engine.as_ref().map(|r| r.text().to_string()),
                "modality": pack.modality, "cases": pack.cases,
                "lists": pack.lists.len(), "buckets": pack.buckets.len(),
            })),
            Err(e) => packs.push(serde_json::json!({
                "name": p.file_name().unwrap_or_default().to_string_lossy(), "error": e.to_string(),
            })),
        }
    }
    Ok(serde_json::json!({"packs": packs}))
}

/// Wave 4c §6.5: one pack, for the door: what a person tunes. The adopted
/// overlays of the registry give the site's terms per list.
pub(crate) fn pack_doc(
    dir: &Path,
    name: &str,
    overlays: &[nils_registry::overlay::Overlay],
) -> Result<Option<serde_json::Value>, Exit> {
    let Some(found) = packs_in(dir)?
        .into_iter()
        .find(|p| p.file_name().is_some_and(|f| f == name))
    else {
        return Ok(None);
    };
    let pack = nils_pack::load(&found, None).map_err(|e| fail(e.to_string()))?;
    Ok(Some(pack_document(&pack, overlays)))
}

/// One pack as a document (`nils pack show --json`, `GET /api/packs/{name}`).
/// Record 26, decision 12: every axis in the order it is decided, its values
/// in the order they are tried, each with its words after any overlay and
/// how else it is reached (a flag alone, any of several, all of several, a
/// physics window), the flags count, the review thresholds, the lists a
/// site may amend, and the terms the site's adopted overlays put on each
/// list, when a registry's overlays are at hand.
pub(crate) fn pack_document(
    pack: &nils_pack::Pack,
    overlays: &[nils_registry::overlay::Overlay],
) -> serde_json::Value {
    use serde_json::json;
    let asks_missing = nils_pack::matters::missing_asked(pack);
    // The site's adopted edits per list, named as the pack names it: a
    // bucket by name, a value as axis.identity whatever the overlay wrote.
    #[derive(Default)]
    struct Site {
        add: Vec<String>,
        remove: Vec<String>,
        overlays: Vec<i64>,
    }
    let list_of = |name: &str| -> String {
        let Some((axis, value)) = name.split_once('.') else {
            return name.to_string();
        };
        pack.axes
            .iter()
            .find(|a| a.name == axis)
            .and_then(|a| a.value_named(value).map(|i| &a.values[i]))
            .map(|v| format!("{axis}.{}", v.id))
            .unwrap_or_else(|| name.to_string())
    };
    let words = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|w| w.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut site: std::collections::BTreeMap<String, Site> = std::collections::BTreeMap::new();
    let adopted: Vec<&nils_registry::overlay::Overlay> = overlays
        .iter()
        .filter(|o| o.status == nils_registry::overlay::ADOPTED && o.pack == pack.name)
        .collect();
    for o in &adopted {
        for (key, resolve) in [("buckets", false), ("lists", true)] {
            let Some(m) = o.document[key].as_object() else {
                continue;
            };
            for (name, edit) in m {
                let list = if resolve { list_of(name) } else { name.clone() };
                let s = site.entry(list).or_default();
                for w in words(&edit["add"]) {
                    if !s.add.iter().any(|x| x.eq_ignore_ascii_case(&w)) {
                        s.add.push(w);
                    }
                }
                for w in words(&edit["remove"]) {
                    if !s.remove.iter().any(|x| x.eq_ignore_ascii_case(&w)) {
                        s.remove.push(w);
                    }
                }
                if !s.overlays.contains(&o.id) {
                    s.overlays.push(o.id);
                }
            }
        }
    }
    let site_json = |s: &Site| json!({"add": s.add, "remove": s.remove, "overlays": s.overlays});

    json!({
        "pack": pack.name,
        "version": pack.version.to_string(),
        "contract": pack.contract,
        "modality": pack.modality,
        "fields": pack.fields.iter().map(|(f, v)| (f.clone(), serde_json::Value::from(v.name()))).collect::<serde_json::Map<_, _>>(),
        "parsers": pack.parsers.iter().map(|p| json!({
            "name": p.name, "predicates": p.preds.len()
        })).collect::<Vec<_>>(),
        "flags": pack.flags.len(),
        "review": {
            "low_confidence": {
                "default": pack.review.low_confidence,
                "per_axis": pack.review.per_axis,
            },
            "missing": pack.review.missing,
            "silent_when": pack.review.silent_when.is_some(),
            // record 55 H3 (2026-10-09): the axes left to an image model, and
            // the axes where a missing answer is asked, each that matters
            // with why
            "by_model": pack.review.by_model,
            "asks_missing": asks_missing,
            "matters": nils_pack::matters::of(pack).axes,
        },
        "axes": pack.axes.iter().map(|a| json!({
            "axis": a.name,
            "multi": a.multi,
            "phase": a.phase.name(),
            "stores": if a.stores_label { "label" } else { "id" },
            "default": a.default,
            "count": a.values.len(),
            "review_below": pack.review.below(&a.name),
            "asks_when_missing": asks_missing.contains(&a.name),
            "values": a.values.iter().map(|v| {
                let list = format!("{}.{}", a.name, v.id);
                let amendable = pack.lists.contains(&list);
                json!({
                    "name": v.id,
                    "label": v.label,
                    "family": v.family,
                    "tried": v.tried,
                    "keywords": v.keywords,
                    "terms": v.terms,
                    "description": v.description,
                    "bucket": v.bucket,
                    "list": amendable.then_some(&list),
                    "detection": {
                        "exclusive": v.detection.exclusive,
                        "alternative": v.detection.alternative,
                        "combination": v.detection.combination,
                        "physics": v.detection.physics.iter().map(|w| json!({
                            "when": w.when, "confidence": w.confidence, "why": w.why,
                        })).collect::<Vec<_>>(),
                    },
                    "site": site.get(&list).map(site_json),
                })
            }).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "passes": pack.passes.iter().map(|p| {
            let mut v = json!({
                "pass": p.name, "kind": p.kind_name(),
                "phase": format!("{:?}", p.phase).to_lowercase(),
                "reference": p.reference.scope,
            });
            // record 53: what a packet's session list must carry of each
            // other stack for this pass to be replayed from it
            if let Some(s) = p.session() {
                v["sibling_fields"] = json!(nils_pack::session::sibling_reads(s)
                    .into_iter()
                    .filter_map(|f| nils_pack::reads::field_name(pack, f).map(|(n, _)| n))
                    .collect::<Vec<_>>());
                v["relations"] = json!(["same_series", "same_frame_of_reference", "series_number"]);
                v["rules"] = json!(s.rules.iter().map(|r| &r.name).collect::<Vec<_>>());
            }
            v
        }).collect::<Vec<_>>(),
        // record 53: the private elements a reader is shown and a packet
        // carries, by name, with the address a packet builder reads them at
        "shown": pack.shown.iter().filter_map(|s| {
            let i = pack.ingest.iter().find(|i| i.name == s.name)?;
            Some(json!({"name": s.name, "address": i.address(), "kind": i.kind, "why": s.why}))
        }).collect::<Vec<_>>(),
        "rule_sets": pack.rule_sets.iter().map(|r| json!({
            "rule_set": r.name, "rules": r.rules.len(),
            "decides": r.decides, "entered": r.enter_when.is_some(),
        })).collect::<Vec<_>>(),
        // record 51: the picks the pack declares and the roles each picks
        // for, so a reader offers the pack's roles rather than a list of its own
        "picks": pack.picks.iter().map(|p| json!({
            "name": p.name, "roles": p.roles,
        })).collect::<Vec<_>>(),
        "buckets": pack.buckets,
        "lists": pack.lists,
        "site": site.iter().map(|(l, s)| (l.clone(), site_json(s))).collect::<serde_json::Map<_, _>>(),
        "adopted": adopted.iter().map(|o| json!({
            "id": o.id, "name": o.name, "version": o.version, "scope": o.scope,
        })).collect::<Vec<_>>(),
        "cases": pack.cases,
        "overlay": pack.overlay,
        "mcp": pack.mcp.as_ref().map(|m| json!({"version": m.version, "tools": m.tools.len(), "examples": m.examples.len()})),
        "private": json!({
            "coverage": pack.private_coverage,
            "ingest": pack.ingest.iter().map(|i| json!({
                "name": i.name, "address": i.text(), "vr": i.vr,
                "dictionary_name": i.dictionary_name, "kind": i.kind,
            })).collect::<Vec<_>>(),
            "release": pack.release.iter().map(|a| a.text()).collect::<Vec<_>>(),
            "dictionary": {
                "creators": pack.dictionary.creators(),
                "elements": pack.dictionary.len(),
            },
        }),
    })
}

/// Wave 4c §6.5: the batches, newest first, as the status document lists them.
pub(crate) fn batches_doc(
    registry: &mut Registry,
    limit: usize,
) -> Result<serde_json::Value, Exit> {
    let store = registry.store();
    let sql = format!(
        "SELECT id, name, state, {}, {}, epoch_after, {}, kind FROM {} ORDER BY id DESC LIMIT {}",
        text_of(store, "ingest_batch", "started_at"),
        text_of(store, "ingest_batch", "finished_at"),
        text_of(store, "ingest_batch", "counts"),
        store.qualified("ingest_batch"),
        limit.clamp(1, 1000)
    );
    let batches: Vec<serde_json::Value> = store
        .query(&sql, &[])?
        .iter()
        .map(|r| {
            let counts = r
                .opt_text(6)?
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
            let pick = |path: &[&str]| -> Option<u64> {
                let mut v = counts.as_ref()?;
                for p in path {
                    v = v.get(p)?;
                }
                v.as_u64()
            };
            // record 26 §14: which step the batch is; a pseudonymise step
            // counts its files where a digest counts what it parsed
            let kind = r.opt_text(7)?.unwrap_or("digest");
            Ok(serde_json::json!({
                "id": r.int(0)?,
                "name": r.text(1)?,
                "state": r.text(2)?,
                "started_at": r.opt_text(3)?,
                "finished_at": r.opt_text(4)?,
                "epoch_after": r.opt_int(5)?,
                "kind": kind,
                "seen": pick(&["seen"]).or_else(|| pick(&["files", "seen"])),
                "parsed": pick(&["parsed"]).or_else(|| pick(&["files", "written"])),
                "quarantined": pick(&["quarantined"]).or_else(|| pick(&["files", "refused"])),
                "ingested": pick(&["written", "ingested"]).or_else(|| pick(&["files", "written"])),
            }))
        })
        .collect::<Result<_, nils_registry::Error>>()?;
    Ok(serde_json::json!({"count": batches.len(), "batches": batches}))
}

/// Wave 4c §6.5: one batch and its report; the report's samples are shapes.
pub(crate) fn batch_doc(
    registry: &mut Registry,
    id: i64,
) -> Result<Option<serde_json::Value>, Exit> {
    let store = registry.store();
    let Some(batch) = crate::batches::row(store, id)? else {
        return Ok(None);
    };
    // record 26 §14: the batch is the thread, its five stages read off
    // this row, the one it shares a name with, its jobs and its questions
    let stages = crate::batches::stages(store, &batch)?;
    let report = (!batch.counts.is_null()).then(|| batch.counts.clone());
    // Wave 5 §12.7: the pyramid is offered as a follow-on when a working place is bound
    let working = crate::pyramid::working_place(store, None).ok();
    Ok(Some(serde_json::json!({
        "id": id,
        "kind": batch.kind,
        "state": batch.state,
        "name": batch.name,
        "job_id": batch.job_id,
        "started_at": batch.started_at,
        "finished_at": batch.finished_at,
        "report": report,
        "stages": stages,
        "pyramid": working.map(|w| serde_json::json!({
            "offered": true, "place": w.name,
            "command": ["pyramid", "build", "--stack", "<stack id>"],
        })),
    })))
}

/// Wave 4c §6.5: the quarantined files, for the door and the verb.
pub(crate) fn quarantine_doc(
    registry: &mut Registry,
    batch: Option<i64>,
    class: Option<&str>,
    batches: Option<&[i64]>,
) -> Result<serde_json::Value, Exit> {
    let store = registry.store();
    let d = store.dialect();
    let mut sql = format!(
        "SELECT f.batch_id, f.reason, s.root, f.path, f.detail, {} FROM {} AS f JOIN {} AS s ON s.id = f.source_id WHERE f.status = 'quarantined'",
        text_of(store, "source_file", "seen_at").replace("seen_at", "f.seen_at"),
        store.qualified("source_file"),
        store.qualified("source")
    );
    let mut params = Vec::new();
    if let Some(id) = batch {
        params.push(Param::Int(id));
        sql.push_str(&format!(
            " AND f.batch_id = {}",
            d.param(params.len(), Type::Int)
        ));
    }
    if let Some(c) = class {
        params.push(Param::from(c));
        sql.push_str(&format!(
            " AND f.reason = {}",
            d.param(params.len(), Type::Text)
        ));
    }
    // record 26 §10: the batches that fed a cohort; none reaches nothing
    if let Some(ids) = batches {
        let list = ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        sql.push_str(&format!(
            " AND f.batch_id IN ({})",
            if list.is_empty() {
                "-1".to_string()
            } else {
                list
            }
        ));
    }
    sql.push_str(" ORDER BY f.batch_id, f.path");
    let files: Vec<serde_json::Value> = store
        .query(&sql, &params)?
        .iter()
        .map(|r| {
            let path = PathBuf::from(r.text(2)?).join(r.text(3)?);
            let class = r.opt_text(1)?.unwrap_or("-");
            let detail = r.opt_text(4)?;
            Ok(serde_json::json!({
                "batch_id": r.opt_int(0)?,
                "class": class,
                "path": path.display().to_string(),
                "detail": detail,
                // record 37 S9: what the file held, in words
                "kind": kind_of(class, detail),
                "seen_at": r.opt_text(5)?,
            }))
        })
        .collect::<Result<_, nils_registry::Error>>()?;
    // record 37 S9: the kinds the listed files hold, so a reader sees what was
    // set aside without counting lines
    let mut kinds: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    for f in &files {
        if let Some(k) = f["kind"].as_str() {
            *kinds.entry(k.to_string()).or_default() += 1;
        }
    }
    let mut by_kind: Vec<serde_json::Value> = kinds
        .iter()
        .map(|(k, n)| serde_json::json!({ "kind": k, "count": n }))
        .collect();
    by_kind.sort_by_key(|k| std::cmp::Reverse(k["count"].as_u64().unwrap_or(0)));
    Ok(serde_json::json!({ "count": files.len(), "kinds": by_kind, "files": files }))
}

/// What a quarantined file held, in words (record 37, S9): the SOP class's
/// family where the class is `unsupported_sop_class`, else what the class
/// itself means.
fn kind_of(class: &str, detail: Option<&str>) -> Option<&'static str> {
    nils_dicom::QuarantineClass::ALL
        .iter()
        .copied()
        .find(|c| c.name() == class)
        .map(|c| nils_dicom::set_aside_kind(c, detail))
}

fn backup_command(home: &Home, args: BackupArgs) -> Result<(), Exit> {
    if args.keep == Some(0) {
        return Err(usage("--keep N keeps at least one archive"));
    }
    let mut registry = open(home)?;
    let dir = match args.dir {
        Some(dir) => dir,
        None => registry_backup_place(&mut registry, home)?
            .unwrap_or_else(|| home.dir().join("backups")),
    };
    // Wave 5 section 10.2: an archive goes only to a backup place.
    require_place(&mut registry, nils_registry::place::Role::Backup, &dir)?;
    let mut manifest = backup::backup(home, &mut registry, &dir)?;
    let files = manifest["files"].as_array().map_or(0, Vec::len);
    let archive = PathBuf::from(manifest["archive"].as_str().unwrap_or_default());
    // Wave 5 section 10.3: the restore rehearsed and the check kept beside
    // the archive; the older archives are removed only once the new one
    // passes it
    let checked = match args.rehearse {
        true => {
            let doc = backup::rehearse(&archive)?;
            backup::record(&archive, &doc)?;
            Some(serde_json::json!({"ok": doc["ok"], "rehearsed": true, "opened": doc["opened"]}))
        }
        false => None,
    };
    let passed = checked.as_ref().is_none_or(|c| c["ok"] == true);
    let pruned = match args.keep {
        Some(keep) if passed => backup::prune(&dir, &registry.meta().registry_id, keep, &archive)?,
        _ => Vec::new(),
    };
    audit(
        &mut registry,
        nils_registry::audit::Action::Backup,
        serde_json::json!({
            "archive": manifest["archive"],
            "files": files,
            "rehearsed": checked.as_ref().map(|c| c["ok"].clone()),
            "pruned": pruned,
        }),
        None,
    )?;
    let secs = |key: &str| {
        manifest[key]
            .as_str()
            .and_then(nils_registry::time::secs_of)
    };
    let seconds = match (secs("started_at"), secs("created_at")) {
        (Some(a), Some(b)) if b >= a => Some(b - a),
        _ => None,
    };
    let bytes: u64 = manifest["files"]
        .as_array()
        .map_or(0, |f| f.iter().filter_map(|x| x["bytes"].as_u64()).sum());
    record_result(
        home,
        &serde_json::json!({
            "archive": archive.file_name().map(|n| n.to_string_lossy().into_owned()),
            "files": files,
            "bytes": bytes,
            "seconds": seconds,
            "checked": checked,
            "pruned": pruned,
        }),
    )?;
    manifest["checked"] = serde_json::json!(checked);
    manifest["pruned"] = serde_json::json!(pruned);
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&manifest).unwrap_or_default()
        );
    } else {
        println!(
            "nils backup   {}   epoch {}   {files} files",
            manifest["archive"].as_str().unwrap_or_default(),
            manifest["epoch"]
        );
        if checked.is_some() {
            println!(
                "  rehearsed   {}",
                if passed {
                    "every store opens"
                } else {
                    "A STORE DOES NOT OPEN"
                }
            );
        }
        if !pruned.is_empty() {
            println!("  removed     {}", pruned.join(", "));
        }
    }
    if !passed {
        return Err(Exit {
            code: FAILED,
            message:
                "the archive was written, and its rehearsal failed; no older archive was removed"
                    .into(),
        });
    }
    Ok(())
}

/// The backup place the registry's own place names, where it has one: where
/// an archive goes when no directory is given.
fn registry_backup_place(registry: &mut Registry, home: &Home) -> Result<Option<PathBuf>, Exit> {
    use nils_registry::place::{self, Role};
    let store = registry.store();
    let Some(own) =
        place::holding(store, Role::Registry, home.dir()).map_err(|e| fail(e.to_string()))?
    else {
        return Ok(None);
    };
    let Some(name) = own.guarantees["backup"].as_str() else {
        return Ok(None);
    };
    Ok(place::by_name(store, name)
        .map_err(|e| fail(e.to_string()))?
        .filter(|p| p.retired_at.is_none())
        .map(|p| PathBuf::from(p.path)))
}

/// What a verb produced, on the job row it runs under when a worker started
/// it (Wave 4c §6.1); nothing when it runs by hand.
fn record_result(home: &Home, result: &serde_json::Value) -> Result<(), Exit> {
    let Some(job) = std::env::var(nils_registry::job::ADOPT_VAR)
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
    else {
        return Ok(());
    };
    let mut registry = open(home)?;
    nils_registry::job::set_result(registry.store(), job, result).map_err(|e| fail(e.to_string()))
}

fn verify_command(home: &Home, args: VerifyArgs) -> Result<(), Exit> {
    let doc = if args.rehearse {
        backup::rehearse(&args.archive)?
    } else {
        backup::verify(&args.archive)?
    };
    // Wave 5 §10.3: the check is kept beside the archive for the list of
    // archives; an archive on a medium that takes no writes is still checked
    if let Err(e) = backup::record(&args.archive, &doc) {
        eprintln!(
            "nils verify: the check is not kept beside the archive: {}",
            e.message
        );
    }
    record_result(
        home,
        &serde_json::json!({
            "archive": args.archive.file_name().map(|n| n.to_string_lossy().into_owned()),
            "ok": doc["ok"],
            "rehearsed": args.rehearse,
        }),
    )?;
    let differs = doc["files"]
        .as_array()
        .is_some_and(|files| files.iter().any(|f| f["state"] != "ok"));
    if args.json {
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
    } else {
        let said = match (doc["ok"] == true, args.rehearse) {
            (true, true) => "ok, rehearsed",
            (true, false) => "ok",
            (false, _) if differs => "DIFFERS",
            (false, _) => "DOES NOT OPEN",
        };
        println!(
            "nils verify   {}   {said}",
            doc["archive"].as_str().unwrap_or_default()
        );
    }
    if doc["ok"] == true {
        Ok(())
    } else {
        Err(Exit {
            code: FAILED,
            message: if differs {
                "the archive does not match its manifest".into()
            } else {
                "a store in the archive does not open".into()
            },
        })
    }
}

fn restore_command(home: &Home, args: RestoreArgs) -> Result<(), Exit> {
    let mut registry = open(home)?;
    let doc = backup::restore(home, &mut registry, &args.archive, args.yes)?;
    // The row goes into the registry as it was put back, so it is there to
    // read afterwards: written before, it would be replaced with the rest.
    // The registry is opened again, since its files were replaced under the
    // one open before.
    drop(registry);
    let by = args
        .by
        .as_deref()
        .and_then(nils_registry::principal::Principal::parse)
        .map_or_else(actor, |p| p.to_string());
    let audited = open(home).and_then(|mut restored| {
        nils_registry::audit::record(
            &mut restored,
            &nils_registry::audit::Entry {
                principal: &by,
                action: nils_registry::audit::Action::Restore,
                scope: serde_json::json!({
                    "archive": args.archive.file_name().map(|n| n.to_string_lossy().into_owned()),
                    "pre_restore": doc["pre_restore"]
                        .as_str()
                        .and_then(|p| Path::new(p).file_name())
                        .map(|n| n.to_string_lossy().into_owned()),
                }),
                policy: None,
                job_id: None,
                details: None,
            },
        )
        .map_err(|e| fail(e.to_string()))
    });
    if let Err(e) = audited {
        // the archive is back either way; the missing row is said
        eprintln!("nils: the restore is not in the audit log: {}", e.message);
    }
    println!(
        "nils restore   {}   pre-restore archive {}",
        doc["restored"].as_str().unwrap_or_default(),
        doc["pre_restore"].as_str().unwrap_or_default()
    );
    Ok(())
}
