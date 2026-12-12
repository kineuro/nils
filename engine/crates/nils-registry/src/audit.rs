// SPDX-License-Identifier: AGPL-3.0-only

//! The audit log that is a table (Wave 4a §9.2): who did what, to which
//! scope, when, under which policy. Every decision, import, release,
//! handover, linkage change and acknowledgement writes one row here, in
//! the same transaction as the thing itself where there is one, and the
//! epoch advances with the ones that change a judgement (§13.5), so a
//! handle re-read after a human decision reports a different epoch.
//!
//! What a row holds is the shape of the act and never the identifiers: a
//! purge records how many, a reveal records which subject and why, a
//! release records its name, version and policy.

use crate::Registry;
use crate::schema::{Type, table};
use crate::store::{Error as StoreError, Insert, Param, Store};
use crate::time::now_iso;

/// What was done. The names are the verbs', dotted where a verb has
/// several acts, so that a filter on `linkage.` reads every linkage act.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Decision,
    ReviewAccept,
    /// A person let go the files of an `identity.same_instance` item: kept as
    /// another location of their instance, or left out of the read (record
    /// 55, the duplicate policy's defaults, 2026-10-10).
    ReviewLetGo,
    ClinicalImport,
    VocabularyLoad,
    LinkageImport,
    LinkageLink,
    LinkageUnlink,
    LinkagePurge,
    LinkageReveal,
    /// Record 55, ruling 24: an ID a caller gave turned into its subject
    /// code, or not; every lookup, found or not.
    LinkageResolve,
    /// Record 55, ruling 24: an ID type said to identify a person
    /// wherever it is met, or no longer to.
    LinkageTypeFlag,
    /// The one pass after an update that blanked what a store from before
    /// kept of a value shaped like a personnummer
    /// ([`crate::shape_sweep`]): counts, never a value.
    LinkageNeverKept,
    /// 2026-11-12: a list of subjects put in the order of their IDs of one
    /// type, for a caller who may read them. One row for the request, where
    /// a read audit row for each value would be one per subject of the
    /// whole scope at every page: the row names the scope and the type and
    /// counts the subjects and the values opened. Never a value.
    LinkageSort,
    /// Wave 4c §6.5: an archive was written.
    Backup,
    /// Wave 4c §6.6: an overlay proposed as a registry object, and one
    /// adopted, which queues the reclassify that changes judgements.
    OverlayPropose,
    OverlayAdopt,
    /// An adopted overlay withdrawn (`nils overlay refuse`): its scoped
    /// change retired, which changes what the sort answers.
    OverlayWithdraw,
    /// Record 56: a rule change proposed with its effect report, adopted
    /// by a person (a pack's next version, or a scoped change) or rejected.
    RulesPropose,
    RulesAdopt,
    RulesReject,
    Release,
    /// A release that named its subjects by an ID type: the row names the
    /// types and counts the subjects each named and those that fell back
    /// to the code. Never a value, never a name.
    ReleaseNames,
    Handover,
    ReleaseWithdraw,
    JobsPrune,
    // Wave 4b §8.1: the cohort acts and the saved ask, widened with the
    // writer and not after it, so a promotion is never a membership writer
    // with no act and no epoch bump.
    CohortCreate,
    CohortMemberAdd,
    CohortMemberRemove,
    CohortPromote,
    /// Record 26 §8 and §9: a digest of a dataset fed its cohort; a cohort
    /// was renamed, its owner or description set, retired, or brought back.
    CohortJoin,
    CohortRename,
    CohortSet,
    CohortRetire,
    CohortRestore,
    SelectionSave,
    /// Wave 5 §12.8: a handle stopped reproducing under a change the
    /// dependency door named.
    HandleInvalidate,
    /// Wave 5 §12.7: a person opened a stack's pixels through the instance
    /// door; one row per stack opened, not per tile.
    InstanceOpen,
    /// Wave 5 §12.5: a place added, changed or retired.
    PlaceAdd,
    PlaceSet,
    PlaceRetire,
    /// Wave 5 §10.3: the registry's timezone or week start changed, which
    /// moves the epoch, since every dated answer is read under them.
    SettingsSet,
    /// Wave 5 §10.3: the backup schedule set.
    BackupSchedule,
    /// Record 26 §6: an alias subject merged into a canonical one, which
    /// moves every row of the alias and so the epoch.
    SubjectMerge,
    /// Record 26 §1: a dataset's originals moved into another place, and a
    /// dataset's originals deleted. What the row holds is the shape of the
    /// act: the dataset, where they went, how many files and bytes, and
    /// the reason the person gave.
    OriginalsVault,
    OriginalsPurge,
    /// Record 42 S2: a model registered, a check recorded on it, a model
    /// promoted in its slot (retiring the one before), a model retired.
    /// None changes a judgement: a model's answer is staged until a person
    /// commits it, and the commit is the act that moves the epoch.
    ModelRegister,
    ModelAdmit,
    ModelPromote,
    ModelRetire,
    /// Record 55 D4: a site chose the model that answers a task and slot,
    /// or sent the task back to its default.
    ModelChoose,
    /// Record 55 ruling 31 (a): a registered card gained the claims it
    /// lacked (the label set it was trained on, its tested claims, its
    /// speed). Nothing it stated before changes, and no judgement does.
    ModelAddClaims,
    /// Record 42 S3: a person picked the stack that stands for a session's
    /// role, or withdrew a person's pick. The ask reads picks, so both
    /// move the epoch.
    PickSet,
    PickWithdraw,
    /// Record 42 S4: a derivative registered in a working place, and one
    /// read whole through its door. Neither changes a judgement.
    DerivativeRegister,
    DerivativeRead,
    /// Record 42 S5 and S6: a campaign made, an item claimed under a lease,
    /// answered, given back, measured by an external metric, and the
    /// campaign closed. None of them is a decision; the decisions a close
    /// writes are audited by `apply` as every decision is.
    CampaignCreate,
    CampaignClaim,
    CampaignAnswer,
    CampaignRelease,
    CampaignMetric,
    CampaignClose,
    /// Record 48, after the first real read: an open axes campaign's
    /// question moved to fewer asked axes and more derived ones.
    CampaignRequestion,
    /// An open axes campaign's frozen constraints moved to the served
    /// pack's version, its answers kept as given.
    CampaignRepack,
    /// Record 50 R3: answers suggested for a campaign's items from outside
    /// the engine, with their author, imported. A suggestion is no answer.
    CampaignSuggest,
    /// Record 48, after the first gold campaign: a rater's answer corrected
    /// by a new one that supersedes it, the earlier kept; and the raters of
    /// an open campaign changed.
    CampaignAmend,
    CampaignRaters,
    /// Record 48, the reference read by judges: an A/B campaign made from
    /// the voters' readings, and a cause given for an axis of an answer.
    CampaignAb,
    CampaignCause,
    /// Record 58 P1, amended 2026-12-12: a rater's reasons attached once to
    /// their own answer, its value unchanged.
    CampaignReasons,
    /// Post-contrast gold, pair mode: a pair campaign made, with its counts
    /// and the seed's digest.
    CampaignPair,
    /// Post-contrast gold, anchored reading: an anchored campaign made, with
    /// its counts and the seed's digest.
    CampaignAnchored,
    /// Record 42 S7: a label set written out with its digest, and labels
    /// from v0 imported as person decisions.
    LabelsExport,
    LabelsImport,
    /// Record 55 E6: a label set made outside the engine, registered with
    /// its provenance and the sha256 of every file, its rows keyed by
    /// DICOM identity.
    LabelsRegister,
    /// Record 40 R3: a sample sealed for certification, never training data.
    LabelsSeal,
    /// Record 48 R2: a certificate recorded for a sealed sample, and the
    /// sample unsealed by it, so its labels may train the next model.
    LabelsCertificate,
    LabelsUnseal,
    /// Record 48, D1 of the move: what a system said of a stack of a sample
    /// sealed now was read at the keyboard with `--unsealed-access`, and the
    /// reason given; or at the derivative content door under sealed:see,
    /// naming the derivative. It changes nothing.
    SealedRead,
    /// Record 43: a descriptor added to the pipeline catalog, a pipeline
    /// run over a frozen selection (its derivatives and review items with
    /// it), and the runtime an operator chose. None changes a judgement: a
    /// run's outputs are derivatives and its proposals evidence.
    PipelineAdd,
    PipelineRun,
    PipelineRuntime,
    /// A repair of what an older engine left in the registry: stacks and
    /// series that hold no instance removed (`nils repair empty-stacks`).
    /// The rows gone are what an ask reads, so it moves the epoch.
    RegistryRepair,
    /// 2026-10-12: a tool the engine runs beside itself installed by an
    /// admin, dcm2niix, from its pinned release. It changes no judgement.
    ToolInstall,
    /// Record 55 H2: a session scheme kept under a name at its door, as
    /// `nils session scheme add` keeps one. A new name relabels nothing.
    SessionScheme,
    /// Record 55 ruling 35 (c): an archive put back over the registry, with
    /// the pre-restore archive written first. Written into the registry as
    /// restored, so the row is there to read after it; every answer reads
    /// the registry anew, so it moves the epoch.
    Restore,
    /// Record 55 ruling 35 (c): the install changed through the supervisor:
    /// how people sign in, where the engine writes its archives, or the
    /// stations' model server. The row names what changed, never a secret.
    InstallChange,
    /// Record 55, ruling 35 (c): a key added to the key store at its door,
    /// made from a passphrase, or one taken away. The row names the key and
    /// its length; never a byte of it, nor its fingerprint.
    KeyAdd,
    KeyRemove,
    /// Record 55, ruling 35 (c): the password of a handover's key read out
    /// at its door for the person receiving the archives. The row names the
    /// key; never the password.
    HandoverPassword,
    /// Record 57 P5 (Wave 7b, section 6): the software place. A tool
    /// installed by digest, an existing install registered as the site's,
    /// an install verified again, a tool's terms accepted by an
    /// administrator (who, when, which terms, the licence file's sha256;
    /// never its content), and an install the engine made removed. None
    /// changes a judgement.
    SoftwareInstall,
    SoftwareRegister,
    SoftwareVerify,
    SoftwareAccept,
    SoftwareRemove,
    /// Site participation (2026-11-01): a report sent to the receiver, or
    /// tried. The row names the tier, the document's digest, its size and
    /// the receipt or the error; never the key, never the body.
    ParticipationSend,
}

impl Action {
    pub fn name(self) -> &'static str {
        match self {
            Action::Decision => "decision",
            Action::ReviewAccept => "review.accept",
            Action::ReviewLetGo => "review.let_go",
            Action::ClinicalImport => "clinical.import",
            Action::VocabularyLoad => "vocabulary.load",
            Action::LinkageImport => "linkage.import",
            Action::LinkageLink => "linkage.link",
            Action::LinkageUnlink => "linkage.unlink",
            Action::LinkagePurge => "linkage.purge",
            Action::LinkageReveal => "linkage.reveal",
            Action::LinkageResolve => "linkage.resolve",
            Action::LinkageTypeFlag => "linkage.type.flag",
            Action::LinkageNeverKept => "linkage.never_kept",
            Action::LinkageSort => "linkage.sort",
            Action::Backup => "backup",
            Action::OverlayPropose => "overlay.propose",
            Action::OverlayAdopt => "overlay.adopt",
            Action::OverlayWithdraw => "overlay.withdraw",
            Action::RulesPropose => "rules.propose",
            Action::RulesAdopt => "rules.adopt",
            Action::RulesReject => "rules.reject",
            Action::Release => "release",
            Action::ReleaseNames => "release.names",
            Action::Handover => "handover",
            Action::ReleaseWithdraw => "release.withdraw",
            Action::JobsPrune => "jobs.prune",
            Action::CohortCreate => "cohort.create",
            Action::CohortMemberAdd => "cohort.member.add",
            Action::CohortMemberRemove => "cohort.member.remove",
            Action::CohortPromote => "cohort.promote",
            Action::CohortJoin => "cohort.join",
            Action::CohortRename => "cohort.rename",
            Action::CohortSet => "cohort.set",
            Action::CohortRetire => "cohort.retire",
            Action::CohortRestore => "cohort.restore",
            Action::SelectionSave => "selection.save",
            Action::HandleInvalidate => "handle.invalidate",
            Action::InstanceOpen => "instance.open",
            Action::PlaceAdd => "place.add",
            Action::PlaceSet => "place.set",
            Action::PlaceRetire => "place.retire",
            Action::SettingsSet => "settings.set",
            Action::BackupSchedule => "backup.schedule",
            Action::SubjectMerge => "subject.merge",
            Action::OriginalsVault => "originals.vault",
            Action::OriginalsPurge => "originals.purge",
            Action::ModelRegister => "model.register",
            Action::ModelAdmit => "model.admit",
            Action::ModelPromote => "model.promote",
            Action::ModelRetire => "model.retire",
            Action::ModelChoose => "model.choose",
            Action::ModelAddClaims => "model.add_claims",
            Action::PickSet => "pick.set",
            Action::PickWithdraw => "pick.withdraw",
            Action::DerivativeRegister => "derivative.register",
            Action::DerivativeRead => "derivative.read",
            Action::CampaignCreate => "campaign.create",
            Action::CampaignClaim => "campaign.claim",
            Action::CampaignAnswer => "campaign.answer",
            Action::CampaignRelease => "campaign.release",
            Action::CampaignMetric => "campaign.metric",
            Action::CampaignClose => "campaign.close",
            Action::CampaignRequestion => "campaign.requestion",
            Action::CampaignRepack => "campaign.repack",
            Action::CampaignSuggest => "campaign.suggest",
            Action::CampaignAmend => "campaign.amend",
            Action::CampaignRaters => "campaign.raters",
            Action::CampaignAb => "campaign.ab",
            Action::CampaignCause => "campaign.cause",
            Action::CampaignReasons => "campaign.reasons",
            Action::CampaignPair => "campaign.pair",
            Action::CampaignAnchored => "campaign.anchored",
            Action::LabelsExport => "labels.export",
            Action::LabelsImport => "labels.import",
            Action::LabelsRegister => "labels.register",
            Action::LabelsSeal => "labels.seal",
            Action::LabelsCertificate => "labels.certificate",
            Action::LabelsUnseal => "labels.unseal",
            Action::SealedRead => "sealed.read",
            Action::PipelineAdd => "pipeline.add",
            Action::PipelineRun => "pipeline.run",
            Action::PipelineRuntime => "pipeline.runtime",
            Action::RegistryRepair => "registry.repair",
            Action::ToolInstall => "tool.install",
            Action::SessionScheme => "session.scheme",
            Action::Restore => "restore",
            Action::InstallChange => "install.change",
            Action::KeyAdd => "key.add",
            Action::KeyRemove => "key.remove",
            Action::HandoverPassword => "handover.password",
            Action::SoftwareInstall => "software.install",
            Action::SoftwareRegister => "software.register",
            Action::SoftwareVerify => "software.verify",
            Action::SoftwareAccept => "software.accept",
            Action::SoftwareRemove => "software.remove",
            Action::ParticipationSend => "participation.send",
        }
    }

    /// Whether the act changes a judgement, which is when the epoch
    /// advances (§13.5). An acknowledgement and a reveal change none.
    pub fn changes_judgement(self) -> bool {
        !matches!(
            self,
            Action::ReviewAccept
                | Action::LinkageReveal
                | Action::LinkageResolve
                | Action::LinkageTypeFlag
                | Action::LinkageNeverKept
                | Action::LinkageSort
                | Action::KeyAdd
                | Action::KeyRemove
                | Action::HandoverPassword
                | Action::ReleaseNames
                | Action::JobsPrune
                | Action::Backup
                | Action::OverlayPropose
                | Action::RulesPropose
                | Action::RulesReject
                | Action::InstanceOpen
                | Action::PlaceAdd
                | Action::PlaceSet
                | Action::PlaceRetire
                | Action::BackupSchedule
                | Action::ModelRegister
                | Action::ModelAdmit
                | Action::ModelPromote
                | Action::ModelRetire
                | Action::ModelChoose
                | Action::ModelAddClaims
                | Action::DerivativeRegister
                | Action::DerivativeRead
                | Action::CampaignCreate
                | Action::CampaignClaim
                | Action::CampaignAnswer
                | Action::CampaignRelease
                | Action::CampaignMetric
                | Action::CampaignClose
                | Action::CampaignRequestion
                | Action::CampaignRepack
                | Action::CampaignSuggest
                | Action::CampaignAmend
                | Action::CampaignRaters
                | Action::CampaignAb
                | Action::CampaignCause
                | Action::CampaignReasons
                | Action::CampaignPair
                | Action::CampaignAnchored
                | Action::LabelsExport
                | Action::LabelsRegister
                | Action::LabelsSeal
                | Action::LabelsCertificate
                | Action::LabelsUnseal
                | Action::SealedRead
                | Action::PipelineAdd
                | Action::PipelineRun
                | Action::PipelineRuntime
                | Action::ToolInstall
                | Action::SessionScheme
                | Action::InstallChange
                | Action::SoftwareInstall
                | Action::SoftwareRegister
                | Action::SoftwareVerify
                | Action::SoftwareAccept
                | Action::SoftwareRemove
                | Action::ParticipationSend
        )
    }
}

/// One act to record.
#[derive(Debug, Clone)]
pub struct Entry<'a> {
    pub principal: &'a str,
    pub action: Action,
    /// What it touched: ids, names, counts. Never an identifier.
    pub scope: serde_json::Value,
    /// The policy it ran under, where there is one (a release's).
    pub policy: Option<serde_json::Value>,
    /// The job it ran as, where there is one.
    pub job_id: Option<i64>,
    /// Anything else worth a line: the why, the counts.
    pub details: Option<serde_json::Value>,
}

/// Write the row, and advance the epoch when the act changes a judgement.
/// Returns the row's id. Runs inside the caller's transaction when there
/// is one.
pub fn record(registry: &mut Registry, entry: &Entry<'_>) -> Result<i64, StoreError> {
    record_judging(registry, entry, entry.action.changes_judgement())
}

/// [`record`], saying whether this act changes a judgement where its action
/// alone cannot: a decision written staged is not in force, so it moves no
/// epoch, and the commit that puts it in force does (record 42 R6). Were a
/// stage to move the epoch, every staged decision would drift from itself
/// and the next stage, and no commit would go through without `--anyway`.
pub fn record_judging(
    registry: &mut Registry,
    entry: &Entry<'_>,
    changes_judgement: bool,
) -> Result<i64, StoreError> {
    let epoch = if changes_judgement {
        Some(
            registry
                .next_epoch()
                .map_err(|e| StoreError::Message(e.to_string()))?,
        )
    } else {
        None
    };
    write(registry.store(), entry, epoch)
}

/// [`record`] on a registry store held without its [`Registry`]: a merge
/// run inside an import. The epoch is read from the store and bumped
/// there, so a `Registry` open beside it reads the new value on its next
/// refresh.
pub fn record_in(store: &mut Store, entry: &Entry<'_>) -> Result<i64, StoreError> {
    let epoch = if entry.action.changes_judgement() {
        Some(crate::home::next_epoch_in(store)?)
    } else {
        None
    };
    write(store, entry, epoch)
}

fn write(store: &mut Store, entry: &Entry<'_>, epoch: Option<i64>) -> Result<i64, StoreError> {
    let now = now_iso();
    let rows = store.insert(
        &Insert::new(
            table("audit"),
            &[
                "at",
                "principal",
                "action",
                "scope",
                "policy",
                "job_id",
                "epoch",
                "details",
                "actor",
            ],
        )
        .returning(&["id"]),
        &[vec![
            Param::from(now.as_str()),
            Param::from(entry.principal),
            Param::from(entry.action.name()),
            Param::from(entry.scope.to_string()),
            entry
                .policy
                .as_ref()
                .map_or(Param::Null, |p| Param::from(p.to_string())),
            entry.job_id.map_or(Param::Null, Param::Int),
            epoch.map_or(Param::Null, Param::Int),
            entry
                .details
                .as_ref()
                .map_or(Param::Null, |d| Param::from(d.to_string())),
            Param::from(crate::actor::current().to_string()),
        ]],
    )?;
    rows.first()
        .ok_or_else(|| StoreError::Message("the audit row was not written back".into()))?
        .int(0)
}

/// One row as read.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: i64,
    pub at: String,
    pub principal: String,
    pub action: String,
    pub scope: serde_json::Value,
    pub policy: Option<serde_json::Value>,
    pub job_id: Option<i64>,
    pub epoch: Option<i64>,
    pub details: Option<serde_json::Value>,
    /// Wave 4c §5.5: who acted for the principal; absent is its own value.
    pub actor: Option<serde_json::Value>,
}

impl Row {
    pub fn as_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "at": self.at,
            "principal": self.principal,
            "action": self.action,
            "scope": self.scope,
            "policy": self.policy,
            "job_id": self.job_id,
            "epoch": self.epoch,
            "details": self.details,
            "actor": self.actor,
        })
    }
}

/// What to list.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// This principal exactly.
    pub principal: Option<String>,
    /// This action, or every action under a dotted prefix (`linkage.`).
    pub action: Option<String>,
    /// From this time on (an ISO stamp; compared as text, which is right
    /// for the stamps the registry writes).
    pub since: Option<String>,
    pub limit: usize,
}

/// The rows, newest first.
pub fn list(store: &mut Store, filter: &Filter) -> Result<Vec<Row>, StoreError> {
    let d = store.dialect();
    let t = table("audit");
    let text = |c: &str| d.text_of(t.column(c).expect("audit column"));
    let mut wheres: Vec<String> = Vec::new();
    let mut params: Vec<Param> = Vec::new();
    if let Some(p) = &filter.principal {
        params.push(Param::from(p.as_str()));
        wheres.push(format!("principal = {}", d.param(params.len(), Type::Text)));
    }
    if let Some(a) = &filter.action {
        if let Some(prefix) = a.strip_suffix('.') {
            params.push(Param::from(format!("{prefix}.%")));
            wheres.push(format!("action LIKE {}", d.param(params.len(), Type::Text)));
        } else {
            params.push(Param::from(a.as_str()));
            wheres.push(format!("action = {}", d.param(params.len(), Type::Text)));
        }
    }
    if let Some(s) = &filter.since {
        params.push(Param::from(s.as_str()));
        wheres.push(format!(
            "{} >= {}",
            text("at"),
            d.param(params.len(), Type::Text)
        ));
    }
    let filter_sql = if wheres.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", wheres.join(" AND "))
    };
    let sql = format!(
        "SELECT id, {}, principal, action, {}, {}, job_id, epoch, {}, {} FROM {}{filter_sql} \
         ORDER BY id DESC LIMIT {}",
        text("at"),
        text("scope"),
        text("policy"),
        text("details"),
        text("actor"),
        store.qualified("audit"),
        filter.limit.max(1)
    );
    let json = |s: Option<&str>| s.and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
    store
        .query(&sql, &params)?
        .iter()
        .map(|r| {
            Ok(Row {
                id: r.int(0)?,
                at: r.opt_text(1)?.unwrap_or_default().to_string(),
                principal: r.text(2)?.to_string(),
                action: r.text(3)?.to_string(),
                scope: json(r.opt_text(4)?).unwrap_or(serde_json::Value::Null),
                policy: json(r.opt_text(5)?),
                job_id: r.opt_int(6)?,
                epoch: r.opt_int(7)?,
                details: json(r.opt_text(8)?),
                actor: json(r.opt_text(9)?),
            })
        })
        .collect()
}
