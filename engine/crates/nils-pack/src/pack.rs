// SPDX-License-Identifier: AGPL-3.0-only

//! Loading a pack (`docs/specs/wave2-fingerprint-and-classify.md`, §5).
//!
//! A pack is vocabulary and grammar as data, versioned and diffable. This
//! module reads one, checks it, applies an overlay to its editable buckets
//! and to its axis values' word lists (pack contract 5), compiles its
//! parsers and flags, and runs its own corpus before handing it back. A pack
//! whose corpus fails does not load: that is what makes one written
//! elsewhere safe to install.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use regex::Regex;
use serde_json::Value;

use crate::error::{Error, R};
use crate::expr::{Case, Cmp, Expr, NumOp};
use crate::normalize::{Conditional, Normalizer};
use crate::overlay::Overlay;
use crate::pass::{
    Compat, CompatRule, Cond, Emit, KeyDim, Kind, OnTie, Pass, Phase, Reference, Relaxed, Vote,
    What,
};
use crate::rules::{
    Axis, AxisPhase, AxisValue, Clause, Derive, DeriveCase, Rule, RuleSet, SetValue, Sets, Tier,
    Which,
};
use crate::stack::field_index;
use crate::version::Version;
use crate::yaml::{self, File};

/// The pack contract this engine implements. A pack declaring a higher one is
/// refused rather than half-understood. Version 2 (Wave 4a §11.2, C27) adds
/// the optional `fields` key: a visibility on a catalogue field. Version 5
/// (record 26, decision 12) changes no manifest key: it opens every axis
/// value's word list to an overlay, as `lists.<axis>.<value>` beside the
/// `buckets`, and writes the overlay document down as a schema of its own.
/// Version 6 (record 48) adds the optional `excludes` and `hints` keys:
/// constraints between axes over axis values alone, hard and soft. Version 7
/// (record 51) changes no manifest key: a pick gains v0's six other border
/// reasons and a list of families, and a role must have its own tables.
/// Those keys are refused in a pack that declares less, so that an engine at
/// 6 refuses a pack using them instead of picking without them. Version 8
/// (record 53) changes no manifest key: a pass may be of the kind
/// `session_context`, whose rules read the other stacks of a stack's
/// session; a pick's `fallback` border may name several values; and a
/// private file may list the ingested elements a reader is shown
/// (`shown`). Each is refused in a pack that declares less, so an engine
/// at 7 refuses such a pack instead of reading it without them. Version 9
/// (the 2026-10-10 study of the pick borders) changes no manifest key: a
/// pick may say which stacks holding a role compete for it (`candidates`)
/// and how a near tie is decided (`near_tie`), each refused in a pack that
/// declares less, so an engine at 8 refuses such a pack instead of picking
/// without them. Version 10 (record 55 B5, rules releases) adds the optional
/// `engine` key: the range of engine versions the pack works with
/// (`">=1.0.0-alpha.80, <2.0.0"`, [`crate::engines`]). An engine outside it
/// refuses the pack, and the update path never installs one it would refuse.
/// It is refused in a pack that declares less, so an engine at 9, which
/// would load the pack without reading the range, refuses it by its contract.
/// Version 11 (record 56 §3; record 55, ruling 31 (c)) adds one key under
/// `review`: `damaged_headers`, the thresholds at which a dataset's signs
/// flag its headers as damaged, the makers the rules were built on and the
/// text a series' names are folded into words by. It is refused in a pack
/// that declares less, so an engine at 10, which would flag a dataset by its
/// nameless scans alone, refuses the pack by its contract.
pub const CONTRACT: u32 = 11;

/// What a field may be shown to (Wave 4a §11.2, C27): `local` (this node
/// only: free text, paths, exact dates, identifiers), `federated` (on the
/// allowlist a peer may read) or `sensitive` (never released, never read
/// by a peer). Declared by the pack, read by nothing in this wave; the
/// catalog of the question wave and the federation of Wave 8 read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    Local,
    Federated,
    Sensitive,
}

impl Visibility {
    pub fn parse(text: &str) -> Option<Visibility> {
        Some(match text {
            "local" => Visibility::Local,
            "federated" => Visibility::Federated,
            "sensitive" => Visibility::Sensitive,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Visibility::Local => "local",
            Visibility::Federated => "federated",
            Visibility::Sensitive => "sensitive",
        }
    }
}

#[derive(Clone)]
pub struct ParserDef {
    pub name: String,
    pub field: usize,
    pub case: Case,
    pub strip: Option<Regex>,
    pub split: Option<Regex>,
    pub pred_names: Vec<String>,
    pub preds: Vec<Expr>,
}

/// A loaded pack.
#[derive(Clone)]
pub struct Pack {
    /// How each acquisition family is filed (`families/<id>.yml`), in the
    /// order of the files' names; none where the pack has no such folder.
    pub families: Vec<crate::families::Family>,
    pub name: String,
    pub version: Version,
    pub contract: u32,
    /// The engines the pack works with, where it names them (pack contract
    /// 10); the running engine is inside it, or the pack did not load.
    pub engine: Option<crate::engines::Range>,
    pub modality: String,
    pub dir: PathBuf,
    /// The editable lists, after any overlay.
    pub buckets: BTreeMap<String, Vec<String>>,
    /// The word lists a site may amend by `axis.value` (pack contract 5),
    /// in the order the axes are decided and their values tried: every
    /// value the axis's own rules try, and every value a longhand rule
    /// reaches by a word. The buckets are the other lists.
    pub lists: Vec<String>,
    pub parsers: Vec<ParserDef>,
    pub flag_names: Vec<String>,
    pub flags: Vec<Expr>,
    /// Flags in an order where every reference is already computed.
    pub flag_order: Vec<usize>,
    pub regexes: Vec<Regex>,
    /// Text the pack derives for itself, published as fields of its own: the
    /// semantic normalizer of §6.4 is one.
    pub derived: Vec<Normalizer>,
    /// The axes this pack decides, in declaration order.
    pub axes: Vec<Axis>,
    /// Wave 4b §6: the comparability levels, what "the same acquisition"
    /// means at each named level.
    pub levels: Vec<crate::level::Level>,
    /// Wave 4b §12.3: what the MCP door tells a model, and which doors it
    /// opts in as tools. A pack that says nothing opts nothing in.
    pub mcp: Option<crate::mcp::Model>,
    /// The rule sets, in the order they run.
    pub rule_sets: Vec<RuleSet>,
    /// The keyword clauses' words, one automaton per text they search, so a
    /// stack's text is read once for all of them.
    pub keywords: crate::keywords::Index,
    /// §10: how one stack per session and role is chosen. A pack that
    /// declares none picks nothing, which is what every pack before Wave 3
    /// does.
    pub picks: Vec<crate::pick::Model>,
    /// Wave 4a §5.2: the private elements the digest reads into the
    /// registry, each published as a field of this pack under its `name`, so
    /// a rule reads a vendor's parameter the way it reads a standard one.
    pub ingest: Vec<crate::private::Ingest>,
    /// §8.4: the private elements a release keeps. A pack that declares none
    /// keeps none, which is the safe answer and the one a pack has to change
    /// deliberately. Narrow where `ingest` is broad: the registry is the
    /// private thing, and a release is not.
    pub release: Vec<crate::private::Allowed>,
    /// Wave 4a §11.2 (C27): the visibility the pack puts on a field, by
    /// field name. Read by nothing yet.
    pub fields: BTreeMap<String, Visibility>,
    /// Wave 4a §5.3: the private dictionary, as pack data, so an element
    /// has its vendor's name and a VR.
    pub dictionary: crate::private::Dictionary,
    /// Wave 4a §5.3: which vendors the private lists were measured on,
    /// stated rather than implied by a count of entries.
    pub private_coverage: Vec<String>,
    /// Record 53 S3: the ingested elements a person reading a stack is
    /// shown and a replay over header packets reads, by name. An allowlist:
    /// nothing else of `ingest` is shown.
    pub shown: Vec<crate::private::Shown>,
    /// §9.2: how this pack's vocabulary maps onto BIDS. A pack that declares
    /// none cannot be released in the BIDS layout, and says so rather than
    /// writing a tree of stacks it could not name.
    pub bids: crate::bids::Mapping,
    /// The passes: the phases that read more than one stack (§7). A pack that
    /// declares none gets none.
    pub passes: Vec<Pass>,
    /// The overlay applied, when one was, for the classified row to record.
    pub overlay: Option<String>,
    /// The terms that overlay added, for `overlay_unused` (Wave 4c §6.6):
    /// a term never cited over a batch is a site word that matched nothing.
    pub overlay_terms: Vec<String>,
    /// How many cases its own corpus holds, all of which passed.
    pub cases: usize,
    /// When a person is asked about an axis. The pack's call, not the
    /// engine's (§8.2): what counts as doubt is knowledge about the domain.
    pub review: Review,
    /// Record 48 (pack contract 6): a value on one axis ruling values of
    /// another out, hard, frozen into a campaign with the implications.
    pub excludes: Vec<crate::rules::Exclude>,
    /// Record 48 (pack contract 6): what is usual and never enforced, which
    /// a reader shows with its reason.
    pub hints: Vec<crate::rules::Hint>,
}

/// How near a confidence has to be to a threshold to be on it.
///
/// A confidence is a number a pack wrote, or an average of numbers a pack
/// wrote, so the distance between two different ones is hundredths; anything
/// closer than this is the same number arrived at by two routes. Without it
/// a tier of 0.7 and a threshold of 0.7 would answer differently depending
/// on which arithmetic produced the tier, which is the one thing a stated
/// boundary must not do.
pub const THRESHOLD_TOLERANCE: f64 = 1e-9;

/// Whether `confidence` is **strictly below** `threshold`, as every
/// threshold this engine states in words is read (§8.2).
///
/// A value that sits exactly on the threshold is not below it, so it is an
/// answer and not a question: `below 0.65` and 0.65 is the rule's own
/// answer. The rounding tolerance is what makes "exactly" mean what a reader
/// means by it.
pub fn weaker_than(confidence: f64, threshold: f64) -> bool {
    confidence < threshold - THRESHOLD_TOLERANCE
}

/// Whether `confidence` sits exactly on `threshold`, within the rounding
/// tolerance: the population that is not asked about and is one hundredth
/// from being asked about. Counted rather than asked (§8.2), because a
/// threshold set at the confidence a rule always writes decides a whole
/// axis by its boundary, and that is a fact about the pack worth printing.
pub fn at_threshold(confidence: f64, threshold: f64) -> bool {
    (confidence - threshold).abs() <= THRESHOLD_TOLERANCE
}

/// The pack's emission thresholds for review items.
///
/// v0 asks a person about 84 percent of its stacks, mostly because a keyword
/// was missing rather than because anything was in doubt, and a queue that
/// long is read by nobody. So the thresholds are declared, per axis, by the
/// pack that knows what a weak answer means, and a run reports the size of
/// the queue it produced.
#[derive(Debug, Clone, Default)]
pub struct Review {
    /// An axis resolved strictly below this confidence is asked about. An
    /// axis resolved exactly on it is not: the threshold is a floor the
    /// answers stand on, and the run counts how many of them do.
    pub low_confidence: f64,
    /// Per-axis overrides of it.
    pub per_axis: BTreeMap<String, f64>,
    /// The axes whose absence the pack called a question before record 55
    /// H3. Read and checked, and no longer what decides: since 2026-10-09 an
    /// axis with no answer is asked about where it matters
    /// ([`crate::matters`]).
    pub missing: Vec<String>,
    /// Record 55 H3 (2026-10-09): the axes an image model answers, in its own
    /// run with its own review of what it is unsure of, about which sorting
    /// raises no question at all. The MRI pack names the body part.
    pub by_model: Vec<String>,
    /// Stacks nobody is asked about at all. An excluded localizer is a
    /// decided outcome, and a queue that carries it is v0's queue.
    pub silent_when: Option<Expr>,
    /// Record 56 §3 (pack contract 11): when a dataset's headers read as
    /// damaged or foreign by its signs, so its scans go through the full
    /// gate. None in a pack before contract 11.
    pub damaged_headers: Option<DamagedHeaders>,
}

/// When a dataset's headers read as damaged or foreign by its signs (record
/// 56 §3; record 55, ruling 31 (c); pack contract 11). A dataset is flagged
/// when one sign's share reaches its threshold; a sign the pack gives no
/// threshold is read and shown, and flags nothing. The thresholds are the
/// pack's because what counts as names the rules cannot read is knowledge
/// about the rules, as when a person is asked is (§8.2), and a rules
/// release changes them with no engine release.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DamagedHeaders {
    /// The derived text whose fold turns a series' names into words
    /// ([`crate::words`]); none, the first the pack derives from the series
    /// description.
    pub words: Option<String>,
    /// The share of a dataset's MR scans that carry neither a series
    /// description nor a protocol name.
    pub nameless: Option<f64>,
    /// The share of its named MR scans none of whose words the pack knows.
    pub unknown_words: Option<f64>,
    /// The share of its MR scans by a maker the pack does not name and no
    /// dataset brought in before it holds, or by none.
    pub unseen_maker: Option<f64>,
    /// The makers the rules were built on, as a person names them
    /// ([`crate::words::maker_of`]): never unseen.
    pub makers: Vec<String>,
}

impl Review {
    /// The confidence strictly below which this axis is asked about.
    pub fn below(&self, axis: &str) -> f64 {
        *self.per_axis.get(axis).unwrap_or(&self.low_confidence)
    }

    /// Whether an answer of this confidence on this axis is weak enough to
    /// ask a person about. Exactly on the threshold is not.
    pub fn asks_about(&self, axis: &str, confidence: f64) -> bool {
        weaker_than(confidence, self.below(axis))
    }

    /// Whether an axis with no value at all is a question for a person.
    pub fn asks_when_missing(&self, axis: &str) -> bool {
        self.missing.iter().any(|a| a == axis)
    }
}

impl Pack {
    /// `name@version`, which is how a classified row names what judged it.
    pub fn id(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }

    pub fn flag_index(&self, name: &str) -> Option<usize> {
        self.flag_names.iter().position(|f| f == name)
    }

    pub fn parser_index(&self, name: &str) -> Option<usize> {
        self.parsers.iter().position(|p| p.name == name)
    }

    pub fn axis_index(&self, name: &str) -> Option<usize> {
        self.axes.iter().position(|a| a.name == name)
    }

    /// An axis by its name.
    pub fn axis(&self, name: &str) -> Option<&Axis> {
        self.axes.iter().find(|a| a.name == name)
    }

    /// What a row of an axis stores for a text ([`Axis::stored_text`]); the
    /// text as it is where the pack has no such axis.
    pub fn stored_text(&self, axis: &str, text: &str) -> String {
        match self.axis(axis) {
            Some(a) => a.stored_text(text),
            None => text.to_string(),
        }
    }

    /// The identity of the value a row's text names on an axis
    /// ([`Axis::id_of`]); none where the pack has no such axis or the text
    /// names no value of it.
    pub fn id_of(&self, axis: &str, text: &str) -> Option<&str> {
        self.axis(axis).and_then(|a| a.id_of(text))
    }

    /// The name tokens that are not the word a row stores: for every group
    /// of the BIDS mapping's `acq` that reads an axis and does not say its
    /// tokens are words of their own (`own_words`), each (axis, value,
    /// token, stored word) where the two differ. A registry and a release
    /// say one word for a value, so `nils pack validate` refuses a pack
    /// that has any; loading does not, since a pack written before the
    /// rule must still load where it is pinned.
    pub fn token_drift(&self) -> Vec<(String, String, String, String)> {
        let mut out = Vec::new();
        for group in &self.bids.acq {
            if group.own_words.is_some() {
                continue;
            }
            let Some(axis) = self.axis(&group.from) else {
                continue;
            };
            for (value, token) in &group.tokens {
                let Some(stored) = axis.stored_of(value) else {
                    continue;
                };
                if stored != token {
                    out.push((
                        axis.name.clone(),
                        value.clone(),
                        token.clone(),
                        stored.to_string(),
                    ));
                }
            }
        }
        out
    }

    /// Every name of every value of every axis as the resolver reads it,
    /// as (axis, text, stored, identity): [`Axis::names`] over the pack.
    /// What a store that holds no pack is given to write, read and repair
    /// by.
    pub fn names(&self) -> Vec<(String, String, String, String)> {
        self.axes
            .iter()
            .flat_map(|a| {
                a.names()
                    .into_iter()
                    .map(|(text, stored, id)| (a.name.clone(), text, stored, id))
            })
            .collect()
    }
}

/// Load a pack, with an overlay when one is given.
///
/// The pack's own corpus judges the **pack**, always, and an overlay's cases
/// judge the **overlay**. Running the author's cases against a site's
/// amendment would make the author's claim a constraint on the site, which is
/// the opposite of what an overlay is for: a site that adds a word to a bucket
/// would break a case that says the word is not there.
pub fn load(dir: &Path, overlay: Option<&Overlay>) -> R<Pack> {
    let (pack, failures) = load_judged(dir, overlay)?;
    if let Some(f) = failures {
        return Err(f);
    }
    Ok(pack)
}

/// Load a pack under an overlay and answer with the overlay's case failures
/// beside it rather than refusing (Wave 4c §6.6): a rehearsal wants the
/// amended pack and the pass or fail of the cases, both, writing nothing.
/// Without an overlay the failures are `None`.
pub fn load_judged(dir: &Path, overlay: Option<&Overlay>) -> R<(Pack, Option<Error>)> {
    let bare = crate::cache::load(dir, || build(dir, None))?;
    let Some(o) = overlay else {
        return Ok((bare, None));
    };
    let mut amended = build(dir, Some(o))?;
    amended.cases = bare.cases;
    let failures = crate::corpus::run(&amended, &o.cases, "the overlay's cases").err();
    Ok((amended, failures))
}

/// Record 56 §5.5: the pack in `dir` with some of its files replaced or
/// added, built by the pack's own loader as any pack is, and judged rather
/// than refused: the pack's own corpus and `cases` (a patch's own) are run
/// against it, and their failures come back beside it, as an overlay's
/// rehearsal answers them. A pack that does not load at all is refused,
/// with the loader's own why. `sources` is keyed by the path relative to
/// `dir`; nothing is written and nothing is kept.
pub fn load_patched(
    dir: &Path,
    sources: &BTreeMap<String, String>,
    cases: &[(PathBuf, crate::corpus::Case)],
) -> R<(Pack, Option<Error>)> {
    let texts: HashMap<PathBuf, String> = sources
        .iter()
        .map(|(rel, text)| (dir.join(rel), text.clone()))
        .collect();
    crate::cache::with_sources(texts, || {
        let mut pack = build_unjudged(dir, None)?;
        let corpus = crate::corpus::read(dir)?;
        pack.cases = corpus.len();
        let mut failures: Vec<String> = Vec::new();
        if let Err(e) = crate::corpus::run(&pack, &corpus, "the pack's own cases") {
            failures.push(e.to_string());
        }
        if !cases.is_empty()
            && let Err(e) = crate::corpus::run(&pack, cases, "the patch's own cases")
        {
            failures.push(e.to_string());
        }
        let failed = (!failures.is_empty()).then(|| Error::at("cases", failures.join("\n")));
        Ok((pack, failed))
    })
}

/// [`build`], for the cache's tests.
#[cfg(test)]
pub(crate) fn build_for_tests(dir: &Path) -> R<Pack> {
    build(dir, None)
}

fn build(dir: &Path, overlay: Option<&Overlay>) -> R<Pack> {
    let mut pack = build_unjudged(dir, overlay)?;
    // The pack's own corpus is the last thing between it and use, and it
    // judges the pack as its author wrote it.
    if overlay.is_none() {
        pack.cases = crate::corpus::check(&pack, dir)?;
    }
    Ok(pack)
}

/// The pack, loaded and checked in every way but its corpus.
fn build_unjudged(dir: &Path, overlay: Option<&Overlay>) -> R<Pack> {
    let manifest = File::read(&dir.join("pack.yml"))?;
    let m = manifest.blame(yaml::obj(&manifest.value, "pack.yml"))?;
    let at = "pack.yml";
    let name = manifest.blame(yaml::text(yaml::get(m, "pack", at)?, "pack"))?;
    let version = manifest.blame(Version::parse(
        &yaml::text(yaml::get(m, "version", at)?, "version")?,
        "version",
    ))?;
    let contract = manifest.blame(yaml::number(yaml::get(m, "contract", at)?, "contract"))? as u32;
    if contract > CONTRACT {
        return Err(Error::at(
            "contract",
            format!(
                "the pack wants contract {contract}; this engine implements {CONTRACT}, so it would be half-understood"
            ),
        )
        .in_file(&manifest.path, Some(&manifest.source)));
    }
    // Pack contract 10: the engines the pack works with, refused in a pack
    // that declares less, and this engine outside them refuses the pack.
    let engine = match m.get("engine") {
        None => None,
        Some(v) => {
            let text = manifest.blame(yaml::text(v, "engine"))?;
            let refuse = |why: String| {
                Error::at("engine", why).in_file(&manifest.path, Some(&manifest.source))
            };
            if contract < 10 {
                return Err(refuse(format!(
                    "engine is pack contract 10's; this pack declares contract {contract}, and \
                     an engine of {contract} would load it without reading the range"
                )));
            }
            let range = crate::engines::Range::parse(&text).map_err(refuse)?;
            if !range.admits(crate::engines::ENGINE_VERSION) {
                return Err(refuse(format!(
                    "the pack works with engines {range}, and this engine is {}",
                    crate::engines::ENGINE_VERSION
                )));
            }
            Some(range)
        }
    };
    let modality = manifest.blame(yaml::text(yaml::get(m, "modality", at)?, "modality"))?;

    // --- buckets, then the overlay on top of them
    let mut buckets: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(b) = m.get("buckets") {
        for (k, v) in manifest.blame(yaml::obj(b, "buckets"))? {
            buckets.insert(
                k.clone(),
                manifest.blame(yaml::texts(v, &format!("buckets.{k}")))?,
            );
        }
    }
    let mut overlay_id = None;
    let mut overlay_terms = Vec::new();
    if let Some(o) = overlay {
        o.check_against(&name, &buckets)?;
        for (bucket, edit) in &o.buckets {
            let base = buckets.get(bucket).cloned().unwrap_or_default();
            buckets.insert(bucket.clone(), crate::overlay::merge(&base, edit));
        }
        overlay_id = Some(o.id.clone());
        overlay_terms = o.added_terms();
    }

    // --- when a person is asked about an axis
    let mut review = Review {
        low_confidence: 0.0,
        ..Review::default()
    };
    if let Some(r) = m.get("review") {
        let rm = manifest.blame(yaml::obj(r, "review"))?;
        if let Some(v) = rm.get("low_confidence") {
            match yaml::obj(v, "review.low_confidence") {
                Ok(per) => {
                    for (axis, value) in per {
                        let at = format!("review.low_confidence.{axis}");
                        let n = manifest.blame(yaml::number(value, &at))?;
                        if axis == "default" {
                            review.low_confidence = n;
                        } else {
                            review.per_axis.insert(axis.clone(), n);
                        }
                    }
                }
                Err(_) => {
                    review.low_confidence =
                        manifest.blame(yaml::number(v, "review.low_confidence"))?;
                }
            }
        }
        if let Some(v) = rm.get("missing") {
            review.missing = manifest.blame(yaml::texts(v, "review.missing"))?;
        }
        if let Some(v) = rm.get("by_model") {
            review.by_model = manifest.blame(yaml::texts(v, "review.by_model"))?;
        }
    }

    // --- the visibility of fields (Wave 4a §11.2, C27): an attribute the
    // pack may put on a catalogue field, read by nothing in this wave.
    let mut fields: BTreeMap<String, Visibility> = BTreeMap::new();
    if let Some(v) = m.get("fields") {
        let fm = manifest.blame(yaml::obj(v, "fields"))?;
        for (field, spec) in fm {
            let at = format!("fields.{field}");
            let sm = manifest.blame(yaml::obj(spec, &at))?;
            let vis = sm
                .get("visibility")
                .map(|v| manifest.blame(yaml::text(v, &format!("{at}.visibility"))))
                .transpose()?
                .unwrap_or_default();
            let Some(vis) = Visibility::parse(&vis) else {
                return Err(Error::at(
                    &at,
                    format!("visibility is local, federated or sensitive, not {vis:?}"),
                )
                .in_file(&manifest.path, Some(&manifest.source)));
            };
            fields.insert(field.clone(), vis);
        }
    }

    // --- the private dictionary and the two private lists (Wave 4a §5).
    // Before anything else, because an ingested element is a field of the
    // pack and a normalizer, a flag or a rule may name it.
    // The dictionary is tab-separated, not YAML: ten thousand lines of one
    // shape read faster and diff better as a table.
    let mut dictionary = crate::private::Dictionary::default();
    if let Some(v) = m.get("dictionary") {
        for name in manifest.blame(yaml::texts(v, "dictionary"))? {
            let path = dir.join(&name);
            let text = crate::cache::read_to_string(&path).map_err(|e| {
                Error::at("dictionary", format!("{}: {e}", path.display()))
                    .in_file(&manifest.path, Some(&manifest.source))
            })?;
            let d = crate::private::Dictionary::parse(&text)
                .map_err(|e| Error::at("dictionary", e).in_file(&path, None))?;
            dictionary.extend(d);
        }
    }
    let mut ingest: Vec<crate::private::Ingest> = Vec::new();
    let mut release: Vec<crate::private::Allowed> = Vec::new();
    let mut private_coverage: Vec<String> = Vec::new();
    let mut shown: Vec<crate::private::Shown> = Vec::new();
    for f in files_of(m, &manifest, dir, "private")? {
        load_private(
            &f,
            &dictionary,
            &mut ingest,
            &mut release,
            &mut private_coverage,
            &mut shown,
            contract,
        )?;
        // Record 53 S3: every name shown is an ingested element of a
        // technical kind at an address the engine may show, checked once
        // every list so far is read.
        for (i, s) in shown.iter().enumerate() {
            let at = format!("private.shown[{i}]");
            let Some(e) = ingest.iter().find(|x| x.name == s.name) else {
                return Err(Error::at(
                    at,
                    format!(
                        "{} is not an ingested element; only those can be shown",
                        s.name
                    ),
                )
                .in_file(&f.path, Some(&f.source)));
            };
            if !e
                .kind
                .as_deref()
                .is_some_and(|k| crate::private::SHOWN_KINDS.contains(&k))
            {
                return Err(Error::at(
                    at,
                    format!(
                        "{} is of kind {}; only {} are shown",
                        s.name,
                        e.kind.as_deref().unwrap_or("none"),
                        crate::private::SHOWN_KINDS.join(", ")
                    ),
                )
                .in_file(&f.path, Some(&f.source)));
            }
            if crate::private::never_shown(&e.creator, e.group, e.element) {
                return Err(Error::at(
                    at,
                    format!(
                        "{} is at {}, which this engine never shows: an identification block",
                        s.name,
                        e.text()
                    ),
                )
                .in_file(&f.path, Some(&f.source)));
            }
        }
    }

    // --- text the pack derives for itself. Early, because a parser, a flag
    // or an axis may read it, and it reads only the fingerprint.
    let mut derived: Vec<Normalizer> = Vec::new();
    for f in files_of(m, &manifest, dir, "normalize")? {
        let n = load_normalizer(&f)?;
        if ingest.iter().any(|i| i.name == n.into) {
            return Err(Error::at(
                "into",
                format!(
                    "{} is already a field: a private element is ingested under that name",
                    n.into
                ),
            )
            .in_file(&f.path, Some(&f.source)));
        }
        derived.push(n);
    }

    // --- parsers
    let mut regexes: Vec<Regex> = Vec::new();
    let mut parsers: Vec<ParserDef> = Vec::new();
    let mut parser_ix: HashMap<String, usize> = HashMap::new();
    let parser_files = files_of(m, &manifest, dir, "parsers")?;
    let mut parser_bodies: Vec<(File, Vec<(String, Value)>)> = Vec::new();
    for f in parser_files {
        let root = f.blame(yaml::obj(&f.value, "parsers"))?;
        let list = f.blame(yaml::obj(yaml::get(root, "parsers", "parsers")?, "parsers"))?;
        let mut bodies = Vec::new();
        for (pname, def) in list {
            let at = format!("parsers.{pname}");
            let d = f.blame(yaml::obj(def, &at))?;
            let field_name = f.blame(yaml::text(yaml::get(d, "field", &at)?, &at))?;
            let field = field_index(&field_name).ok_or_else(|| {
                Error::at(
                    format!("{at}.field"),
                    format!("no field named {field_name}"),
                )
                .in_file(&f.path, Some(&f.source))
            })?;
            let case = Case::parse(&f.blame(yaml::text(yaml::get(d, "case", &at)?, &at))?)
                .ok_or_else(|| {
                    Error::at(format!("{at}.case"), "expected raw, lower or upper")
                        .in_file(&f.path, Some(&f.source))
                })?;
            let (mut strip, mut split) = (None, None);
            if let Some(t) = d.get("tokenize") {
                let t = f.blame(yaml::obj(t, &format!("{at}.tokenize")))?;
                if let Some(s) = t.get("strip") {
                    strip = Some(compile_re(
                        &f.blame(yaml::text(s, &at))?,
                        &format!("{at}.tokenize.strip"),
                        &f,
                    )?);
                }
                let sp = f.blame(yaml::get(t, "split", &format!("{at}.tokenize")))?;
                split = Some(compile_re(
                    &f.blame(yaml::text(sp, &at))?,
                    &format!("{at}.tokenize.split"),
                    &f,
                )?);
            }
            if parser_ix.contains_key(pname) {
                return Err(Error::at(&at, "is declared twice").in_file(&f.path, Some(&f.source)));
            }
            parser_ix.insert(pname.clone(), parsers.len());
            parsers.push(ParserDef {
                name: pname.clone(),
                field,
                case,
                strip,
                split,
                pred_names: Vec::new(),
                preds: Vec::new(),
            });
            bodies.push((
                pname.clone(),
                f.blame(yaml::get(d, "predicates", &at))?.clone(),
            ));
        }
        parser_bodies.push((f, bodies));
    }

    // Predicates compile in a second pass, so one parser may name another.
    for (f, bodies) in &parser_bodies {
        for (pname, body) in bodies {
            let at = format!("parsers.{pname}.predicates");
            let preds = f.blame(yaml::obj(body, &at))?;
            let pi = parser_ix[pname];
            parsers[pi].pred_names = preds.keys().cloned().collect();
            let mut out = Vec::with_capacity(preds.len());
            for (n, e) in preds {
                let mut sc = Scope {
                    derived: &derived,
                    ingest: &ingest,
                    // Parsers and flags are read before any axis is decided,
                    // so an axis atom in one has nothing to name.
                    axes: &[],
                    parsers: &parsers,
                    parser_ix: &parser_ix,
                    buckets: &buckets,
                    within: Some(pi),
                    flags: None,
                    regexes: &mut regexes,
                    deps: HashSet::new(),
                };
                out.push(f.blame(compile(e, &format!("{at}.{n}"), &mut sc))?);
            }
            parsers[pi].preds = out;
        }
    }

    // --- flags
    let mut flag_names: Vec<String> = Vec::new();
    let mut flag_bodies: Vec<(usize, Value, String)> = Vec::new();
    let mut flag_files: Vec<File> = Vec::new();
    for f in files_of(m, &manifest, dir, "flags")? {
        let root = f.blame(yaml::obj(&f.value, "flags"))?;
        let list = f.blame(yaml::obj(yaml::get(root, "flags", "flags")?, "flags"))?;
        let which = flag_files.len();
        for (n, body) in list {
            if flag_names.contains(n) {
                return Err(Error::at(format!("flags.{n}"), "is declared twice")
                    .in_file(&f.path, Some(&f.source)));
            }
            flag_names.push(n.clone());
            flag_bodies.push((which, body.clone(), n.clone()));
        }
        flag_files.push(f);
    }
    let flag_ix: HashMap<String, usize> = flag_names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i))
        .collect();
    let mut flags = Vec::with_capacity(flag_bodies.len());
    let mut deps: Vec<HashSet<usize>> = Vec::with_capacity(flag_bodies.len());
    for (which, body, n) in &flag_bodies {
        let f = &flag_files[*which];
        let mut sc = Scope {
            derived: &derived,
            ingest: &ingest,
            axes: &[],
            parsers: &parsers,
            parser_ix: &parser_ix,
            buckets: &buckets,
            within: None,
            flags: Some(&flag_ix),
            regexes: &mut regexes,
            deps: HashSet::new(),
        };
        flags.push(f.blame(compile(body, &format!("flags.{n}"), &mut sc))?);
        deps.push(std::mem::take(&mut sc.deps));
    }
    let flag_order = topological(&deps, &flag_names)?;

    // --- axes, each of which is a rule set written compactly (§6.3)
    let mut axes: Vec<Axis> = Vec::new();
    let mut rule_sets: Vec<RuleSet> = Vec::new();
    for f in files_of(m, &manifest, dir, "axes")? {
        let loaded = load_axis(
            &f,
            axes.len(),
            &axes,
            &derived,
            &ingest,
            &flag_ix,
            &parsers,
            &parser_ix,
            &buckets,
            overlay,
            &mut regexes,
        )?;
        if axes.iter().any(|a| a.name == loaded.axis.name) {
            return Err(
                Error::at(format!("axis {}", loaded.axis.name), "is declared twice")
                    .in_file(&f.path, Some(&f.source)),
            );
        }
        axes.push(loaded.axis);
        // An axis with no rules of its own is vocabulary: a longhand rule set
        // decides it, and that set carries the name.
        if !loaded.set.rules.is_empty() {
            rule_sets.push(loaded.set);
        }
    }

    // --- the comparability levels (Wave 4b §6), after the axes they name
    let axis_names: Vec<String> = axes.iter().map(|a| a.name.clone()).collect();
    let mut levels: Vec<crate::level::Level> = Vec::new();
    for f in files_of(m, &manifest, dir, "levels")? {
        let level = crate::level::load(&f, &axis_names)?;
        if levels.iter().any(|l| l.name == level.name) {
            return Err(
                Error::at(format!("level {}", level.name), "is declared twice")
                    .in_file(&f.path, Some(&f.source)),
            );
        }
        levels.push(level);
    }

    // --- what the pack tells a model (Wave 4b §12.3), one file
    let mcp = match files_of(m, &manifest, dir, "mcp")?.first() {
        Some(f) => Some(crate::mcp::load(f)?),
        None => None,
    };

    // --- rule sets written longhand, after the axes they decide
    for f in files_of(m, &manifest, dir, "rules")? {
        let set = load_rule_set(
            &f,
            &axes,
            &derived,
            &ingest,
            &flag_ix,
            &parsers,
            &parser_ix,
            &buckets,
            overlay,
            &mut regexes,
        )?;
        if rule_sets.iter().any(|r| r.name == set.name) {
            return Err(
                Error::at(format!("rules {}", set.name), "is declared twice")
                    .in_file(&f.path, Some(&f.source)),
            );
        }
        rule_sets.push(set);
    }

    // The order the rule sets run in, when the pack states one. Without it
    // they run as declared: the axes, then the longhand sets.
    if let Some(o) = m.get("order") {
        let want = manifest.blame(yaml::texts(o, "order"))?;
        for n in &want {
            if !rule_sets.iter().any(|r| r.name == *n) {
                return Err(Error::at("order", format!("no rule set named {n}"))
                    .in_file(&manifest.path, Some(&manifest.source)));
            }
        }
        for r in &rule_sets {
            if !want.contains(&r.name) {
                return Err(Error::at(
                    "order",
                    format!("{} is not in the order, so it would never run", r.name),
                )
                .in_file(&manifest.path, Some(&manifest.source)));
            }
        }
        rule_sets.sort_by_key(|r| want.iter().position(|n| *n == r.name).unwrap_or(usize::MAX));
    }

    // Pack contract 5: the word lists a site may amend, and what each value
    // is reached by, gathered now that every rule set is loaded. An overlay
    // naming a list nothing reaches is refused here, once the rules can
    // say which values a word reaches at all.
    let lists = crate::rules::amendable(&axes, &rule_sets);
    if let Some(o) = overlay {
        o.check_lists(&axes, &lists)?;
    }
    crate::rules::describe(&mut axes, &rule_sets);

    // §9.2. The pack's half of BIDS: which of its values means `T1w`. The
    // other half, the standard itself, is the engine's.
    let mut bids = crate::bids::Mapping::default();
    for f in files_of(m, &manifest, dir, "bids")? {
        load_bids(&f, &axes, &mut bids)?;
    }

    let mut picks = Vec::new();
    for f in files_of(m, &manifest, dir, "picks")? {
        let model = load_pick(&f, &axes, contract)?;
        if picks
            .iter()
            .any(|p: &crate::pick::Model| p.name == model.name)
        {
            return Err(
                Error::at(format!("pick {}", model.name), "is declared twice")
                    .in_file(&f.path, Some(&f.source)),
            );
        }
        picks.push(model);
    }

    // Wave 3 §7. A rule that runs before the passes may not read an axis that
    // is decided after them: nothing stops it at run time, because an axis
    // nothing has decided reads as empty, so the rule would quietly take the
    // wrong branch rather than fail.
    for set in &rule_sets {
        if set.phase != AxisPhase::Class {
            continue;
        }
        for a in set.axes_read() {
            if axes[a].phase == AxisPhase::Disposition {
                return Err(Error::at(
                    &set.name,
                    format!(
                        "reads {}, which is decided after the passes; a rule of the class phase \
                         would read it as empty",
                        axes[a].name
                    ),
                )
                .in_file(&manifest.path, Some(&manifest.source)));
            }
        }
    }

    // The one part of `review` that is an expression, compiled here because
    // it may read an axis and the axes exist only now. A stack it holds for
    // raises no question at all: an excluded localizer is a decided outcome
    // and not a gap in anybody's knowledge.
    if let Some(r) = m.get("review")
        && let Some(w) = manifest.blame(yaml::obj(r, "review"))?.get("silent_when")
    {
        let mut sc = Scope {
            derived: &derived,
            ingest: &ingest,
            axes: &axes,
            parsers: &parsers,
            parser_ix: &parser_ix,
            buckets: &buckets,
            within: None,
            flags: Some(&flag_ix),
            regexes: &mut regexes,
            deps: HashSet::new(),
        };
        review.silent_when = Some(manifest.blame(compile(w, "review.silent_when", &mut sc))?);
    }

    // Record 56 §3 (pack contract 11): the thresholds of the damaged-header
    // flag, read once the derived texts exist, since `words` names one.
    // Refused in a pack that declares less, so an engine at 10, which would
    // flag by the nameless share alone, refuses the pack instead.
    if let Some(r) = m.get("review")
        && let Some(d) = manifest
            .blame(yaml::obj(r, "review"))?
            .get("damaged_headers")
    {
        if contract < 11 {
            return Err(Error::at(
                "review.damaged_headers",
                format!(
                    "damaged_headers is pack contract 11's; this pack declares contract {contract}, \
                     and an engine of {contract} would flag a dataset by its nameless scans alone"
                ),
            )
            .in_file(&manifest.path, Some(&manifest.source)));
        }
        review.damaged_headers = Some(manifest.blame(damaged_headers(d, &derived))?);
    }

    // A threshold for an axis the pack does not decide is a name that names
    // nothing: it would sit in the file looking like policy and do nothing.
    for axis in review
        .per_axis
        .keys()
        .chain(review.missing.iter())
        .chain(review.by_model.iter())
    {
        if !axes.iter().any(|a| a.name == *axis) {
            return Err(
                Error::at(format!("review.{axis}"), format!("no axis named {axis}"))
                    .in_file(&manifest.path, Some(&manifest.source)),
            );
        }
    }

    // --- record 48: what one axis rules out on another, and what is usual,
    // both over axis values alone, once every axis exists
    let mut excludes: Vec<crate::rules::Exclude> = Vec::new();
    let mut hints: Vec<crate::rules::Hint> = Vec::new();
    for f in files_of(m, &manifest, dir, "excludes")? {
        load_cross(
            &f,
            "excludes",
            &axes,
            &derived,
            &ingest,
            &flag_ix,
            &parsers,
            &parser_ix,
            &buckets,
            &mut regexes,
            &mut excludes,
            &mut hints,
        )?;
    }
    for f in files_of(m, &manifest, dir, "hints")? {
        load_cross(
            &f,
            "hints",
            &axes,
            &derived,
            &ingest,
            &flag_ix,
            &parsers,
            &parser_ix,
            &buckets,
            &mut regexes,
            &mut excludes,
            &mut hints,
        )?;
    }

    // --- passes, last: a pass may name an axis and a flag, and both exist now
    let mut passes: Vec<Pass> = Vec::new();
    for pf in files_of(m, &manifest, dir, "passes")? {
        let ctx = PassContext {
            ingest: &ingest,
            flag_ix: &flag_ix,
            parsers: &parsers,
            parser_ix: &parser_ix,
            contract,
        };
        let pass = load_pass(&pf, &axes, &derived, &buckets, &mut regexes, &ctx)?;
        if passes.iter().any(|p: &Pass| p.name == pass.name) {
            return Err(
                Error::at(format!("pass {}", pass.name), "is declared twice")
                    .in_file(&pf.path, Some(&pf.source)),
            );
        }
        passes.push(pass);
    }

    // Every keyword clause's words, now that no overlay will change them, in
    // one automaton per text they search.
    let keywords = crate::keywords::Index::build(&mut rule_sets);

    // How each acquisition family is filed, where the pack says: read by
    // nothing here, served by the ask's catalog.
    let families = crate::families::load(dir, &axes)?;

    let pack = Pack {
        keywords,
        derived,
        families,
        axes,
        levels,
        mcp,
        rule_sets,
        picks,
        ingest,
        release,
        dictionary,
        fields,
        private_coverage,
        shown,
        bids,
        passes,
        name,
        version,
        contract,
        engine,
        modality,
        dir: dir.to_path_buf(),
        buckets,
        lists,
        parsers,
        flag_names,
        flags,
        flag_order,
        regexes,
        overlay: overlay_id,
        overlay_terms,
        cases: 0,
        review,
        excludes,
        hints,
    };

    // Record 53: a session pass's siblings are seen by the fields it names.
    crate::session::check(&pack)?;
    // An axis declared the coarse form of another is folded so by the rules.
    crate::coarse::folded(&pack)?;
    Ok(pack)
}

/// A field a pack may name: one the fingerprint carries, or one the pack
/// derives for itself. A derived field sits past the end of the fingerprint's
/// own, which is how the evaluator tells them apart.
fn resolve_field(
    derived: &[Normalizer],
    ingest: &[crate::private::Ingest],
    name: &str,
) -> Option<usize> {
    if let Some(i) = derived.iter().position(|d| d.into == name) {
        return Some(crate::stack::FIELDS.len() + i);
    }
    if let Some(j) = ingest.iter().position(|i| i.name == name) {
        return Some(crate::stack::FIELDS.len() + derived.len() + j);
    }
    field_index(name)
}

/// The two private lists and the coverage statement of one `private` file
/// (Wave 4a §5.2, §5.3).
fn load_private(
    f: &File,
    dictionary: &crate::private::Dictionary,
    ingest: &mut Vec<crate::private::Ingest>,
    release: &mut Vec<crate::private::Allowed>,
    coverage: &mut Vec<String>,
    shown: &mut Vec<crate::private::Shown>,
    contract: u32,
) -> R<()> {
    let top = f.blame(yaml::obj(&f.value, "private"))?;
    let pm = f.blame(yaml::obj(yaml::get(top, "private", "private")?, "private"))?;
    if pm.contains_key("keep") {
        return Err(Error::at(
            "private.keep",
            "is `release` since Wave 4a §5.2, and `ingest` is the list the digest reads",
        )
        .in_file(&f.path, Some(&f.source)));
    }
    if let Some(c) = pm.get("coverage") {
        coverage.extend(f.blame(yaml::texts(c, "private.coverage"))?);
    }
    // One address, checked the same way for both lists.
    let address = |im: &serde_json::Map<String, Value>, at: &str| -> R<(String, u16, u8)> {
        let group = f.blame(number_16(yaml::get(im, "group", at)?, at))?;
        if group % 2 == 0 {
            return Err(Error::at(
                at,
                format!("{group:#06X} is not a private group; those are odd"),
            )
            .in_file(&f.path, Some(&f.source)));
        }
        let element = f.blame(number_16(yaml::get(im, "element", at)?, at))?;
        if element > 0xFF {
            return Err(Error::at(
                at,
                "an element is the offset within the block, so it is one byte",
            )
            .in_file(&f.path, Some(&f.source)));
        }
        let creator = f.blame(yaml::text(yaml::get(im, "creator", at)?, at))?;
        Ok((creator, group, element as u8))
    };
    if let Some(list) = pm.get("ingest") {
        let list = list.as_array().ok_or_else(|| {
            Error::at("private.ingest", "is a list").in_file(&f.path, Some(&f.source))
        })?;
        for (i, item) in list.iter().enumerate() {
            let at = format!("private.ingest[{i}]");
            let im = f.blame(yaml::obj(item, &at))?;
            let (creator, group, element) = address(im, &at)?;
            let name = f.blame(yaml::text(yaml::get(im, "name", &at)?, &at))?;
            let shaped = name.starts_with(|c: char| c.is_ascii_lowercase())
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !shaped {
                return Err(Error::at(
                    format!("{at}.name"),
                    format!(
                        "{name} is not a field name; those are lower case letters, digits and underscores"
                    ),
                )
                .in_file(&f.path, Some(&f.source)));
            }
            if field_index(&name).is_some() {
                return Err(Error::at(
                    format!("{at}.name"),
                    format!("{name} is a field of the fingerprint already"),
                )
                .in_file(&f.path, Some(&f.source)));
            }
            if ingest.iter().any(|x| x.name == name) {
                return Err(
                    Error::at(format!("{at}.name"), format!("{name} is declared twice"))
                        .in_file(&f.path, Some(&f.source)),
                );
            }
            let entry = dictionary.lookup(&creator, group, element);
            let vr = match im.get("vr") {
                Some(v) => Some(f.blame(yaml::text(v, &format!("{at}.vr")))?),
                None => entry.map(|e| e.vr.clone()).filter(|v| v != "UN"),
            };
            let kind = match im.get("kind") {
                Some(v) => Some(f.blame(yaml::text(v, &format!("{at}.kind")))?),
                None => None,
            };
            ingest.push(crate::private::Ingest {
                creator,
                group,
                element,
                name,
                vr,
                dictionary_name: entry.map(|e| e.name.clone()),
                kind,
                why: f.blame(yaml::text(yaml::get(im, "why", &at)?, &at))?,
            });
        }
    }
    if let Some(list) = pm.get("shown") {
        if contract < 8 {
            return Err(Error::at(
                "private.shown",
                format!(
                    "shown is pack contract 8's; this pack declares contract {contract}, \
                     and an engine of {contract} would show nothing"
                ),
            )
            .in_file(&f.path, Some(&f.source)));
        }
        let list = list.as_array().ok_or_else(|| {
            Error::at("private.shown", "is a list").in_file(&f.path, Some(&f.source))
        })?;
        for (i, item) in list.iter().enumerate() {
            let at = format!("private.shown[{i}]");
            let im = f.blame(yaml::obj(item, &at))?;
            let name = f.blame(yaml::text(yaml::get(im, "name", &at)?, &at))?;
            if shown.iter().any(|s| s.name == name) {
                return Err(
                    Error::at(format!("{at}.name"), format!("{name} is shown twice"))
                        .in_file(&f.path, Some(&f.source)),
                );
            }
            // `quasi` (read by 1.0.0-alpha.66 and .67 only) is withdrawn:
            // every shown element is shown at every detail (Nima's ruling,
            // 2026-10-01), and a pack that still carries the key loads and
            // its element is shown at every detail too
            shown.push(crate::private::Shown {
                name,
                why: f.blame(yaml::text(yaml::get(im, "why", &at)?, &at))?,
            });
        }
    }
    if let Some(list) = pm.get("release") {
        let list = list.as_array().ok_or_else(|| {
            Error::at("private.release", "is a list").in_file(&f.path, Some(&f.source))
        })?;
        for (i, item) in list.iter().enumerate() {
            let at = format!("private.release[{i}]");
            let im = f.blame(yaml::obj(item, &at))?;
            let (creator, group, element) = address(im, &at)?;
            release.push(crate::private::Allowed {
                creator,
                group,
                element,
                why: f.blame(yaml::text(yaml::get(im, "why", &at)?, &at))?,
            });
        }
    }
    Ok(())
}

/// The files a manifest key names, relative to the pack directory.
/// The pack's BIDS mapping (§9.2).
///
/// Every value is checked against the axis vocabularies the pack already
/// declares, so a mapping for a value no axis has is a load error rather than
/// a line nothing ever reads. That is the same rule the picks load under, and
/// it is what stops a mapping from rotting quietly when a vocabulary changes.
fn load_bids(f: &File, axes: &[Axis], into: &mut crate::bids::Mapping) -> R<()> {
    // Every value below is checked against the axis it claims to come from,
    // by **identity** and not by what a row stores: `base` stores `T2*w` and
    // its identity is `T2starw`, which is also the word BIDS uses.
    let known = |axis: &str, value: &str| -> bool {
        axes.iter()
            .find(|a| a.name == axis)
            .is_none_or(|a| a.value_index(value).is_some())
    };
    let check = |axis: &str, value: &str, at: &str| -> R<()> {
        if known(axis, value) {
            return Ok(());
        }
        Err(
            Error::at(at, format!("{value} is not a value of the {axis} axis"))
                .in_file(&f.path, Some(&f.source)),
        )
    };
    let top = f.blame(yaml::obj(&f.value, "bids"))?;
    for (key, at) in [("datatypes", "bids.datatypes")] {
        let Some(v) = top.get(key) else { continue };
        for (k, value) in f.blame(yaml::obj(v, at))? {
            check("directory_type", k, at)?;
            into.datatypes
                .insert(k.clone(), f.blame(yaml::text(value, at))?);
        }
    }
    if let Some(v) = top.get("suffix") {
        let sm = f.blame(yaml::obj(v, "bids.suffix"))?;
        for (source, into_map) in [
            ("construct", &mut into.from_construct),
            ("technique", &mut into.from_technique),
            ("modifier", &mut into.from_modifier),
            ("base", &mut into.from_base),
        ] {
            let Some(v) = sm.get(source) else { continue };
            let at = format!("bids.suffix.{source}");
            for (value, body) in f.blame(yaml::obj(v, &at))? {
                let at = format!("{at}.{value}");
                check(source, value, &at)?;
                let bm = f.blame(yaml::obj(body, &at))?;
                let mut entities = BTreeMap::new();
                if let Some(e) = bm.get("entities") {
                    let at = format!("{at}.entities");
                    for (k, ev) in f.blame(yaml::obj(e, &at))? {
                        entities.insert(k.clone(), f.blame(yaml::text(ev, &at))?);
                    }
                }
                let datatype = f.blame(yaml::text(yaml::get(bm, "datatype", &at)?, &at))?;
                let suffix = f.blame(yaml::text(yaml::get(bm, "suffix", &at)?, &at))?;
                // What every volume of an ASL image is, which the release
                // writes as its aslcontext.tsv. One of the standard's volume
                // types, and only where the suffix is `asl`: any other file
                // has no aslcontext, and a typo would write a table no
                // validator passes.
                let aslcontext = match bm.get("aslcontext") {
                    Some(v) => {
                        let at = format!("{at}.aslcontext");
                        let v = f.blame(yaml::text(v, &at))?;
                        if suffix != "asl" {
                            return Err(Error::at(
                                &at,
                                format!("aslcontext is for suffix asl, and this is {suffix}"),
                            )
                            .in_file(&f.path, Some(&f.source)));
                        }
                        if !crate::bids::ASL_VOLUME_TYPES.contains(&v.as_str()) {
                            return Err(Error::at(
                                &at,
                                format!(
                                    "{v} is not a BIDS volume type (one of {})",
                                    crate::bids::ASL_VOLUME_TYPES.join(", ")
                                ),
                            )
                            .in_file(&f.path, Some(&f.source)));
                        }
                        Some(v)
                    }
                    None => None,
                };
                into_map.insert(
                    value.clone(),
                    crate::bids::Named {
                        datatype,
                        suffix,
                        // A technique by its identity, as every other key
                        // here: a label or a misspelling would load and
                        // never match, and the stack would fall through to
                        // its base contrast without a word.
                        when_technique: match bm.get("when_technique") {
                            Some(w) => {
                                let w = f.blame(yaml::text(w, &at))?;
                                check("technique", &w, &format!("{at}.when_technique"))?;
                                Some(w)
                            }
                            None => None,
                        },
                        entities,
                        aslcontext,
                    },
                );
            }
        }
    }
    if let Some(v) = top.get("entities") {
        let em = f.blame(yaml::obj(v, "bids.entities"))?;
        for (key, axis, into_map) in [
            ("part", "construct", &mut into.part),
            ("mtransfer", "modifier", &mut into.mtransfer),
        ] {
            let Some(v) = em.get(key) else { continue };
            let at = format!("bids.entities.{key}");
            for (value, label) in f.blame(yaml::obj(v, &at))? {
                check(axis, value, &at)?;
                into_map.insert(value.clone(), f.blame(yaml::text(label, &at))?);
            }
        }
        // `rec` is the one entity two axes feed: a scanner's pipeline says it
        // in the provenance and a reformat says it in the construct, and both
        // are reconstructions of an acquisition (record 37 S6).
        if let Some(v) = em.get("reconstruction") {
            let at = "bids.entities.reconstruction";
            for (source, axis) in [("provenance", "provenance"), ("construct", "construct")] {
                let Some(v) = f.blame(yaml::obj(v, at))?.get(source) else {
                    continue;
                };
                let at = format!("{at}.{source}");
                for (value, label) in f.blame(yaml::obj(v, &at))? {
                    check(axis, value, &at)?;
                    into.reconstruction
                        .insert(value.clone(), f.blame(yaml::text(label, &at))?);
                }
            }
        }
        if let Some(v) = em.get("ceagent") {
            into.ceagent = f.blame(yaml::text(v, "bids.entities.ceagent"))?;
        }
    }
    if let Some(v) = top.get("acq") {
        let list = v.as_array().ok_or_else(|| {
            Error::at(
                "bids.acq",
                "is a list, because the order is the order the tokens are joined in",
            )
            .in_file(&f.path, Some(&f.source))
        })?;
        for (i, item) in list.iter().enumerate() {
            let at = format!("bids.acq[{i}]");
            let im = f.blame(yaml::obj(item, &at))?;
            let from = f.blame(yaml::text(yaml::get(im, "from", &at)?, &at))?;
            // The engine reads `from` against what a stack says rather than
            // against a list of axes it was written knowing, so a pack that
            // gives itself an axis can name with it. The price is that a
            // misspelled `from` would contribute nothing and say nothing, so
            // it is refused here instead (record 37 S6).
            if !axes.iter().any(|a| a.name == from) && !crate::bids::FIELDS.contains(&from.as_str())
            {
                return Err(Error::at(
                    format!("{at}.from"),
                    format!(
                        "{from} is neither an axis of this pack nor one of the stack's own \
                         fields ({})",
                        crate::bids::FIELDS.join(", ")
                    ),
                )
                .in_file(&f.path, Some(&f.source)));
            }
            let mut modes = Vec::new();
            if let Some(v) = im.get("modes") {
                let at = format!("{at}.modes");
                for mode in f.blame(yaml::texts(v, &at))? {
                    // Record 55 C4: `full` is spelled in the full naming
                    // style, `separate` only where a name conflict needs it.
                    // The earlier pair's words still load, and are never
                    // spelled.
                    if !["full", "minimal", "separate", "bids", "informative"]
                        .contains(&mode.as_str())
                    {
                        return Err(Error::at(
                            &at,
                            format!("{mode} is not a naming mode: full, minimal or separate"),
                        )
                        .in_file(&f.path, Some(&f.source)));
                    }
                    modes.push(mode);
                }
            }
            let mut tokens = BTreeMap::new();
            let at = format!("{at}.tokens");
            for (value, token) in f.blame(yaml::obj(yaml::get(im, "tokens", &at)?, &at))? {
                check(&from, value, &at)?;
                let token = f.blame(yaml::text(token, &at))?;
                // A BIDS label is `[0-9a-zA-Z+]+`, and a token that is not one
                // makes an invalid filename wherever it is used. Refused at
                // load, because the alternative is a tree that fails a
                // validator run days later.
                if !token.chars().all(|c| c.is_ascii_alphanumeric() || c == '+') {
                    return Err(Error::at(
                        format!("{at}.{value}"),
                        format!("{token} is not a BIDS label: those are [0-9a-zA-Z+]+"),
                    )
                    .in_file(&f.path, Some(&f.source)));
                }
                tokens.insert(value.clone(), token);
            }
            let own_words = match im.get("own_words") {
                Some(w) => Some(f.blame(yaml::text(w, &format!("{at}.own_words")))?),
                None => None,
            };
            into.acq.push(crate::bids::Tokens {
                from,
                modes,
                tokens,
                own_words,
            });
        }
    }
    if let Some(v) = top.get("synthetic") {
        let sm = f.blame(yaml::obj(v, "bids.synthetic"))?;
        for (key, axis, into_list) in [
            ("provenance", "provenance", &mut into.synthetic_provenance),
            ("construct", "construct", &mut into.synthetic_construct),
        ] {
            let Some(v) = sm.get(key) else { continue };
            let at = format!("bids.synthetic.{key}");
            for value in f.blame(yaml::texts(v, &at))? {
                check(axis, &value, &at)?;
                into_list.push(value);
            }
        }
    }
    // Record 55 C4 (2026-10-09): the folders of their own under `anat/`.
    if let Some(v) = top.get("folders") {
        for (name, body) in f.blame(yaml::obj(v, "bids.folders"))? {
            let at = format!("bids.folders.{name}");
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Err(
                    Error::at(&at, format!("{name} is not a folder name: [0-9a-zA-Z]+"))
                        .in_file(&f.path, Some(&f.source)),
                );
            }
            let fm = f.blame(yaml::obj(body, &at))?;
            let mut folder = crate::bids::Folder {
                name: name.clone(),
                ..Default::default()
            };
            for (key, list) in [
                ("provenance", &mut folder.provenance),
                ("technique", &mut folder.technique),
            ] {
                let Some(v) = fm.get(key) else { continue };
                let at = format!("{at}.{key}");
                for value in f.blame(yaml::texts(v, &at))? {
                    check(key, &value, &at)?;
                    list.push(value);
                }
            }
            into.folders.push(folder);
        }
    }
    if let Some(v) = top.get("derivatives") {
        let dm = f.blame(yaml::obj(v, "bids.derivatives"))?;
        if let Some(v) = dm.get("construct") {
            let at = "bids.derivatives.construct".to_string();
            for value in f.blame(yaml::texts(v, &at))? {
                check("construct", &value, &at)?;
                into.derivative_construct.push(value);
            }
        }
    }
    if let Some(v) = top.get("task") {
        for (value, body) in f.blame(yaml::obj(v, "bids.task"))? {
            let at = format!("bids.task.{value}");
            let bm = f.blame(yaml::obj(body, &at))?;
            if !value.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Err(Error::at(
                    &at,
                    "a task is a BIDS label, so it is alphanumeric with no separator",
                )
                .in_file(&f.path, Some(&f.source)));
            }
            into.task.insert(
                value.clone(),
                f.blame(yaml::text(yaml::get(bm, "why", &at)?, &at))?,
            );
        }
    }
    Ok(())
}

/// Record 48: one file of cross-axis constraints, `excludes` (hard) or
/// `hints` (soft), each a list of entries with an `id`, a `when` over axis
/// values alone, what it rules out or suggests, `why` and `sources`.
///
/// An exclusion names the values it rules out as `{axis, is}`, `{axis,
/// any: [..]}` or `{axis, family}`, the last every value of the axis whose
/// `family` is that one; all three are values of the axis, by identity, by
/// the time a campaign freezes them. A hint names one value as `suggest:
/// {axis, value}`, and may cite `counter`, the sources that show it is not
/// always so.
#[allow(clippy::too_many_arguments)]
fn load_cross(
    f: &File,
    key: &str,
    axes: &[Axis],
    derived: &[Normalizer],
    ingest: &[crate::private::Ingest],
    flag_ix: &HashMap<String, usize>,
    parsers: &[ParserDef],
    parser_ix: &HashMap<String, usize>,
    buckets: &BTreeMap<String, Vec<String>>,
    regexes: &mut Vec<Regex>,
    excludes: &mut Vec<crate::rules::Exclude>,
    hints: &mut Vec<crate::rules::Hint>,
) -> R<()> {
    let here = |e: Error| e.in_file(&f.path, Some(&f.source));
    let top = f.blame(yaml::obj(&f.value, key))?;
    for k in top.keys() {
        if k != key {
            return Err(here(Error::at(
                k,
                format!("a file of {key} holds `{key}:` and nothing else"),
            )));
        }
    }
    let axis_of = |name: &str, at: &str| -> R<usize> {
        axes.iter()
            .position(|a| a.name == name)
            .ok_or_else(|| Error::at(at, format!("no axis named {name}")))
    };
    let value_of = |ai: usize, v: &str, at: &str| -> R<usize> {
        let a = &axes[ai];
        a.value_named(v)
            .ok_or_else(|| Error::at(at, format!("{v} is not a value of the {} axis", a.name)))
    };
    let strings = |v: Option<&Value>, at: &str| -> R<Vec<String>> {
        match v {
            Some(v) => yaml::texts(v, at),
            None => Ok(Vec::new()),
        }
    };
    for (i, entry) in f
        .blame(yaml::arr(yaml::get(top, key, key)?, key))?
        .iter()
        .enumerate()
    {
        let at = format!("{key}[{i}]");
        let e = f.blame(yaml::obj(entry, &at))?;
        let id = f.blame(yaml::text(yaml::get(e, "id", &at)?, &at))?;
        let at = format!("{key}.{id}");
        if excludes.iter().any(|x| x.id == id) || hints.iter().any(|x| x.id == id) {
            return Err(here(Error::at(&at, "is declared twice")));
        }
        let allowed: &[&str] = if key == "excludes" {
            &["id", "when", "excludes", "why", "sources"]
        } else {
            &["id", "when", "suggest", "why", "sources", "counter"]
        };
        for k in e.keys() {
            if !allowed.contains(&k.as_str()) {
                return Err(here(Error::at(
                    &at,
                    format!(
                        "{k} is not a key of an entry of {key}; they are {}",
                        allowed.join(", ")
                    ),
                )));
            }
        }
        let mut sc = Scope {
            derived,
            ingest,
            axes,
            parsers,
            parser_ix,
            buckets,
            within: None,
            // a flag compiles, so the refusal below can say what is wrong
            flags: Some(flag_ix),
            regexes: &mut *regexes,
            deps: HashSet::new(),
        };
        let when = f.blame(compile(
            yaml::get(e, "when", &at).map_err(here)?,
            &format!("{at}.when"),
            &mut sc,
        ))?;
        if !when.reads_only_axes() {
            return Err(here(Error::at(
                format!("{at}.when"),
                "reads something other than axis values; a constraint between axes is about the answer, never the file",
            )));
        }
        let why = f.blame(yaml::text(yaml::get(e, "why", &at)?, &at))?;
        let sources = f.blame(strings(e.get("sources"), &format!("{at}.sources")))?;
        if key == "excludes" {
            let tat = format!("{at}.excludes");
            let t = f.blame(yaml::obj(yaml::get(e, "excludes", &at)?, &tat))?;
            let ai = f.blame(axis_of(
                &f.blame(yaml::text(yaml::get(t, "axis", &tat)?, &tat))?,
                &tat,
            ))?;
            let mut values: Vec<usize> = Vec::new();
            let mut ways = 0;
            if let Some(v) = t.get("is") {
                ways += 1;
                values.push(f.blame(value_of(ai, &f.blame(yaml::text(v, &tat))?, &tat))?);
            }
            if let Some(v) = t.get("any") {
                ways += 1;
                for x in f.blame(yaml::texts(v, &tat))? {
                    values.push(f.blame(value_of(ai, &x, &tat))?);
                }
            }
            if let Some(v) = t.get("family") {
                ways += 1;
                let fam = f.blame(yaml::text(v, &tat))?;
                values.extend(
                    axes[ai]
                        .values
                        .iter()
                        .enumerate()
                        .filter(|(_, x)| x.family.as_deref() == Some(fam.as_str()))
                        .map(|(j, _)| j),
                );
                if values.is_empty() {
                    return Err(here(Error::at(
                        &tat,
                        format!("no value of {} is of the family {fam}", axes[ai].name),
                    )));
                }
            }
            if ways != 1
                || t.keys()
                    .any(|k| !["axis", "is", "any", "family"].contains(&k.as_str()))
            {
                return Err(here(Error::at(
                    &tat,
                    "names its axis and one of is, any or family",
                )));
            }
            values.sort_unstable();
            values.dedup();
            excludes.push(crate::rules::Exclude {
                id,
                when,
                axis: ai,
                values,
                why,
                sources,
            });
        } else {
            let sat = format!("{at}.suggest");
            let t = f.blame(yaml::obj(yaml::get(e, "suggest", &at)?, &sat))?;
            let ai = f.blame(axis_of(
                &f.blame(yaml::text(yaml::get(t, "axis", &sat)?, &sat))?,
                &sat,
            ))?;
            let value = f.blame(value_of(
                ai,
                &f.blame(yaml::text(yaml::get(t, "value", &sat)?, &sat))?,
                &sat,
            ))?;
            let counter = f.blame(strings(e.get("counter"), &format!("{at}.counter")))?;
            hints.push(crate::rules::Hint {
                id,
                when,
                axis: ai,
                value,
                why,
                sources,
                counter,
            });
        }
    }
    Ok(())
}

/// `review.damaged_headers` (pack contract 11): each key checked, since a
/// threshold that names nothing would sit in the file looking like policy
/// and do nothing.
fn damaged_headers(v: &Value, derived: &[Normalizer]) -> R<DamagedHeaders> {
    let at = "review.damaged_headers";
    let mut out = DamagedHeaders::default();
    for (key, value) in yaml::obj(v, at)? {
        let here = format!("{at}.{key}");
        match key.as_str() {
            "words" => {
                let name = yaml::text(value, &here)?;
                let description = crate::stack::field_index("text_series_description");
                if !derived
                    .iter()
                    .any(|d| d.into == name && description.is_some_and(|f| d.from.contains(&f)))
                {
                    return Err(Error::at(
                        &here,
                        format!("{name} is no text this pack derives from the series description"),
                    ));
                }
                out.words = Some(name);
            }
            "nameless" | "unknown_words" | "unseen_maker" => {
                let share = yaml::number(value, &here)?;
                if !(0.0..=1.0).contains(&share) {
                    return Err(Error::at(
                        &here,
                        format!(
                            "a share from 0 to 1, which flags a dataset at or above it, not {share}"
                        ),
                    ));
                }
                match key.as_str() {
                    "nameless" => out.nameless = Some(share),
                    "unknown_words" => out.unknown_words = Some(share),
                    _ => out.unseen_maker = Some(share),
                }
            }
            "makers" => {
                out.makers = yaml::texts(value, &here)?;
                if out.makers.iter().any(|m| m.trim().is_empty()) {
                    return Err(Error::at(&here, "a maker is named, never empty"));
                }
            }
            other => {
                return Err(Error::at(
                    &here,
                    format!(
                        "damaged_headers holds words, nameless, unknown_words, unseen_maker and makers, not {other}"
                    ),
                ));
            }
        }
    }
    Ok(out)
}

fn files_of(
    m: &serde_json::Map<String, Value>,
    manifest: &File,
    dir: &Path,
    key: &str,
) -> R<Vec<File>> {
    let Some(v) = m.get(key) else {
        return Ok(Vec::new());
    };
    let names = manifest.blame(yaml::texts(v, key))?;
    names.iter().map(|n| File::read(&dir.join(n))).collect()
}

fn compile_re(pattern: &str, at: &str, f: &File) -> R<Regex> {
    Regex::new(pattern).map_err(|e| {
        Error::at(at, format!("{pattern} is not a regular expression: {e}"))
            .in_file(&f.path, Some(&f.source))
    })
}

/// Flags may name flags. Order them so every reference is already computed,
/// and refuse a cycle by name rather than by index.
fn topological(deps: &[HashSet<usize>], names: &[String]) -> R<Vec<usize>> {
    fn visit(
        i: usize,
        deps: &[HashSet<usize>],
        names: &[String],
        state: &mut [u8],
        order: &mut Vec<usize>,
    ) -> R<()> {
        match state[i] {
            2 => return Ok(()),
            1 => {
                return Err(Error::at(
                    format!("flags.{}", names[i]),
                    "depends on itself, directly or through another flag",
                ));
            }
            _ => {}
        }
        state[i] = 1;
        let mut ds: Vec<usize> = deps[i].iter().copied().collect();
        ds.sort_unstable();
        for d in ds {
            visit(d, deps, names, state, order)?;
        }
        state[i] = 2;
        order.push(i);
        Ok(())
    }
    let mut state = vec![0u8; deps.len()];
    let mut order = Vec::with_capacity(deps.len());
    for i in 0..deps.len() {
        visit(i, deps, names, &mut state, &mut order)?;
    }
    Ok(order)
}

// ---------------------------------------------------------------------------
// The compiler. `Scope` says which references are legal where.

struct Scope<'a> {
    /// The text the pack derives, which a field or text atom may name.
    derived: &'a [Normalizer],
    /// The private elements the pack ingests, fields past the derived ones.
    ingest: &'a [crate::private::Ingest],
    /// The axes declared before this point. An atom may only name one of
    /// them, which is also what guarantees it has been decided by the time
    /// this expression runs.
    axes: &'a [Axis],
    parsers: &'a [ParserDef],
    parser_ix: &'a HashMap<String, usize>,
    buckets: &'a BTreeMap<String, Vec<String>>,
    /// The parser whose own predicates a bare name refers to.
    within: Option<usize>,
    /// Flag names, when flag references are legal.
    flags: Option<&'a HashMap<String, usize>>,
    regexes: &'a mut Vec<Regex>,
    /// Every flag this expression depends on.
    deps: HashSet<usize>,
}

impl Scope<'_> {
    fn re(&mut self, pattern: &str, at: &str) -> R<usize> {
        let r = Regex::new(pattern)
            .map_err(|e| Error::at(at, format!("{pattern} is not a regular expression: {e}")))?;
        self.regexes.push(r);
        Ok(self.regexes.len() - 1)
    }

    /// A list of strings, written out or taken from an editable bucket.
    fn strings(&self, v: &Value, at: &str) -> R<Vec<String>> {
        if let Value::Object(m) = v
            && let Some(b) = m.get("bucket")
        {
            let name = yaml::text(b, at)?;
            return self.buckets.get(&name).cloned().ok_or_else(|| {
                Error::at(
                    at,
                    format!("no bucket named {name} is declared by the pack"),
                )
            });
        }
        yaml::texts(v, at)
    }
}

fn compile(v: &Value, at: &str, sc: &mut Scope) -> R<Expr> {
    match v {
        Value::Bool(b) => Ok(Expr::Lit(*b)),
        Value::String(s) => reference(s, at, sc),
        Value::Object(m) => {
            if m.len() == 1 {
                let (k, val) = m.iter().next().expect("one key");
                single_key(k, val, at, sc)
            } else {
                multi_key(m, at, sc)
            }
        }
        _ => Err(Error::at(at, "expected a condition")),
    }
}

fn reference(s: &str, at: &str, sc: &mut Scope) -> R<Expr> {
    if let Some((p, pred)) = s.split_once('.') {
        let pi = *sc
            .parser_ix
            .get(p)
            .ok_or_else(|| Error::at(at, format!("no parser named {p}")))?;
        let px = sc.parsers[pi]
            .pred_names
            .iter()
            .position(|n| n == pred)
            .ok_or_else(|| Error::at(at, format!("parser {p} has no predicate {pred}")))?;
        return Ok(Expr::Pred {
            parser: pi,
            pred: px,
        });
    }
    if let Some(within) = sc.within
        && let Some(px) = sc.parsers[within].pred_names.iter().position(|n| n == s)
    {
        return Ok(Expr::Pred {
            parser: within,
            pred: px,
        });
    }
    if let Some(flags) = sc.flags
        && let Some(fx) = flags.get(s)
    {
        sc.deps.insert(*fx);
        return Ok(Expr::Flag(*fx));
    }
    Err(Error::at(
        at,
        format!("{s} is not a predicate of a parser or a flag of this pack"),
    ))
}

/// The atoms that read whatever subject is in scope.
fn subject_atom(k: &str, val: &Value, at: &str, sc: &mut Scope) -> R<Option<Expr>> {
    let e = match k {
        "token" => Expr::Token(yaml::text(val, at)?),
        "any_token" => Expr::AnyToken(sc.strings(val, at)?),
        "all_tokens" => Expr::AllTokens(sc.strings(val, at)?),
        "substring" => Expr::Substring(yaml::text(val, at)?),
        "any_substring" => Expr::AnySubstring(sc.strings(val, at)?),
        "equals" => Expr::Equals(yaml::text(val, at)?),
        "prefix" => Expr::Prefix {
            s: yaml::text(val, at)?,
            trim_start: false,
        },
        "matches" => {
            let i = sc.re(&yaml::text(val, at)?, at)?;
            Expr::Matches(i)
        }
        "empty" => {
            if val.as_bool() == Some(true) {
                Expr::Empty
            } else {
                Expr::Not(Box::new(Expr::Empty))
            }
        }
        "tokens" => {
            let m = yaml::obj(val, at)?;
            let (op, n) = m
                .iter()
                .next()
                .ok_or_else(|| Error::at(at, "tokens needs a comparison"))?;
            let op = NumOp::parse(op)
                .ok_or_else(|| Error::at(at, format!("{op} is not a comparison")))?;
            Expr::TokenCount(op, yaml::number(n, at)? as usize)
        }
        _ => return Ok(None),
    };
    Ok(Some(e))
}

fn single_key(k: &str, val: &Value, at: &str, sc: &mut Scope) -> R<Expr> {
    let here = format!("{at}.{k}");
    if let Some(e) = subject_atom(k, val, &here, sc)? {
        return Ok(e);
    }
    Ok(match k {
        "any" => Expr::Any(list(val, &here, sc)?),
        "all" => Expr::All(list(val, &here, sc)?),
        "not" => Expr::Not(Box::new(compile(val, &here, sc)?)),
        _ => {
            let mut m = serde_json::Map::new();
            m.insert(k.to_string(), val.clone());
            return multi_key(&m, at, sc);
        }
    })
}

fn list(v: &Value, at: &str, sc: &mut Scope) -> R<Vec<Expr>> {
    yaml::arr(v, at)?
        .iter()
        .enumerate()
        .map(|(i, x)| compile(x, &format!("{at}[{i}]"), sc))
        .collect()
}

/// The shapes that carry a subject of their own.
fn multi_key(m: &serde_json::Map<String, Value>, at: &str, sc: &mut Scope) -> R<Expr> {
    if let Some(f) = m.get("field") {
        let name = yaml::text(f, at)?;
        let ix = resolve_field(sc.derived, sc.ingest, &name)
            .ok_or_else(|| Error::at(at, format!("no field named {name}")))?;
        let mut out: Vec<Expr> = Vec::new();
        for (k, v) in m {
            if k == "field" {
                continue;
            }
            let cmp = if k == "present" {
                Cmp::Present(v.as_bool().unwrap_or(true))
            } else if let Some(op) = NumOp::parse(k) {
                match v {
                    // Against another of the stack's own numbers.
                    Value::Object(mm) if mm.contains_key("field") => {
                        let other = yaml::text(&mm["field"], at)?;
                        let oi = resolve_field(sc.derived, sc.ingest, &other)
                            .ok_or_else(|| Error::at(at, format!("no field named {other}")))?;
                        Cmp::Field(op, oi)
                    }
                    Value::String(s) => {
                        if op != NumOp::Eq && op != NumOp::Ne {
                            return Err(Error::at(
                                at,
                                format!("{k} compares numbers, and {s} is a string"),
                            ));
                        }
                        Cmp::Str(op == NumOp::Eq, s.clone())
                    }
                    _ => Cmp::Num(op, yaml::number(v, at)?),
                }
            } else {
                return Err(Error::at(at, format!("{k} is not a comparison")));
            };
            out.push(Expr::Field { field: ix, cmp });
        }
        return match out.len() {
            0 => Err(Error::at(
                at,
                "a field without a comparison decides nothing",
            )),
            1 => Ok(out.pop().expect("one")),
            _ => Ok(Expr::All(out)),
        };
    }

    let text_key = if m.contains_key("text") {
        Some(("text", Case::Lower))
    } else if m.contains_key("text_raw") {
        Some(("text_raw", Case::Raw))
    } else {
        None
    };
    if let Some((key, default_case)) = text_key {
        let name = yaml::text(&m[key], at)?;
        let ix = resolve_field(sc.derived, sc.ingest, &name)
            .ok_or_else(|| Error::at(at, format!("no field named {name}")))?;
        let case = match m.get("case") {
            Some(c) => Case::parse(&yaml::text(c, at)?)
                .ok_or_else(|| Error::at(at, "case is raw, lower or upper"))?,
            None => default_case,
        };
        let trim = m
            .get("trim_start")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mut inner: Vec<Expr> = Vec::new();
        for (k, v) in m {
            if k == key || k == "case" || k == "trim_start" {
                continue;
            }
            let mut e = subject_atom(k, v, at, sc)?
                .ok_or_else(|| Error::at(at, format!("{k} is not an atom a text field takes")))?;
            if trim && let Expr::Prefix { s, .. } = e {
                e = Expr::Prefix {
                    s,
                    trim_start: true,
                };
            }
            inner.push(e);
        }
        return match inner.len() {
            0 => Err(Error::at(
                at,
                "a text field without an atom decides nothing",
            )),
            _ => Ok(Expr::Text {
                field: ix,
                case,
                inner: Box::new(if inner.len() == 1 {
                    inner.pop().expect("one")
                } else {
                    Expr::All(inner)
                }),
            }),
        };
    }

    if let Some(a) = m.get("axis") {
        let name = yaml::text(a, at)?;
        let ix = sc.axes.iter().position(|x| x.name == name).ok_or_else(|| {
            Error::at(
                at,
                format!(
                    "no axis named {name} is declared before this one; an axis atom reads what an earlier rule set decided"
                ),
            )
        })?;
        let missing_or = m.get("missing_or").is_some();
        let want = yaml::text(
            m.get("is").or_else(|| m.get("missing_or")).ok_or_else(|| {
                Error::at(at, "an axis atom needs `is`, or `missing_or` for a gap")
            })?,
            at,
        )?;
        // An axis atom may name a value by its identity, its label or what a
        // row stores, and it compares against what is stored, since that is
        // what an earlier rule set left behind. A label that differs from
        // the stored spelling (`stored:`) is read as its value, not compared
        // as text no row holds.
        let axis = &sc.axes[ix];
        let value = match axis.value_named(&want) {
            Some(i) => axis.stored(i).to_string(),
            None if axis.default.as_deref() == Some(&want) => want,
            None => {
                return Err(Error::at(
                    at,
                    format!("{want} is not a value of the {name} axis"),
                ));
            }
        };
        return Ok(if missing_or {
            Expr::AxisMissingOr { axis: ix, value }
        } else {
            Expr::Axis { axis: ix, value }
        });
    }

    // The two atoms that read the candidate a pass is judging rather than the
    // stack. A pack may write them anywhere; they are simply false wherever
    // there is no candidate, which is everywhere but a pass (§7.2).
    if let Some(f) = m.get("family") {
        return Ok(Expr::Family(yaml::text(f, at)?));
    }
    if let Some(c) = m.get("candidate_empty") {
        let want = c.as_bool().unwrap_or(true);
        return Ok(if want {
            Expr::CandidateEmpty
        } else {
            Expr::Not(Box::new(Expr::CandidateEmpty))
        });
    }

    if let Some(p) = m.get("parser") {
        let name = yaml::text(p, at)?;
        let pi = *sc
            .parser_ix
            .get(&name)
            .ok_or_else(|| Error::at(at, format!("no parser named {name}")))?;
        let mut inner: Vec<Expr> = Vec::new();
        for (k, v) in m {
            if k == "parser" {
                continue;
            }
            inner.push(
                subject_atom(k, v, at, sc)?
                    .ok_or_else(|| Error::at(at, format!("{k} is not an atom a parser takes")))?,
            );
        }
        return match inner.len() {
            0 => Err(Error::at(at, "a parser without an atom decides nothing")),
            _ => Ok(Expr::InParser {
                parser: pi,
                inner: Box::new(if inner.len() == 1 {
                    inner.pop().expect("one")
                } else {
                    Expr::All(inner)
                }),
            }),
        };
    }

    Err(Error::at(
        at,
        format!(
            "no condition has the keys {:?}",
            m.keys().collect::<Vec<_>>()
        ),
    ))
}

// ---------------------------------------------------------------------------
// Axes, and the rule sets they expand into (§6.3).

/// The confidences v0 fixes per tier, which a pack may restate.
const DEFAULT_TIERS: [(&str, f64); 7] = [
    ("stated", 0.0),
    ("exclusive", 0.95),
    ("keywords", 0.85),
    ("combination", 0.75),
    ("alternative", 0.75),
    ("physics", 0.70),
    ("default", 0.0),
];

struct AxisFile {
    axis: Axis,
    set: RuleSet,
}

/// The sentence of a rule an axis file writes compactly: the `why` of the
/// value's entry, or of a physics window, which a person reads beside the
/// value it decided. Trimmed; a blank one is none.
fn axis_why(m: &serde_json::Map<String, Value>, at: &str) -> R<Option<String>> {
    match m.get("why") {
        Some(w) => {
            let w = yaml::text(w, &format!("{at}.why"))?;
            let w = w.trim();
            Ok((!w.is_empty()).then(|| w.to_string()))
        }
        None => Ok(None),
    }
}

/// An axis file is a rule set written compactly: one rule per value, in
/// `order`, with up to three clauses in v0's order. Writing four hundred
/// keyword rules longhand would be worse than v0, which is why the dense form
/// stays and the loader expands it.
///
/// Pack contract 5: an overlay's `lists.<axis>.<value>` amends the word
/// list of any value the axis tries, and gives a value a word tier that had
/// only flags. A value nothing reaches takes no list: an overlay may not
/// make the axis try a value it did not.
#[allow(clippy::too_many_arguments)]
fn load_axis(
    f: &File,
    axis_index: usize,
    axes: &[Axis],
    derived: &[Normalizer],
    ingest: &[crate::private::Ingest],
    flag_ix: &HashMap<String, usize>,
    parsers: &[ParserDef],
    parser_ix: &HashMap<String, usize>,
    buckets: &BTreeMap<String, Vec<String>>,
    overlay: Option<&Overlay>,
    regexes: &mut Vec<Regex>,
) -> R<AxisFile> {
    let m = f.blame(yaml::obj(&f.value, "axis"))?;
    let name = f.blame(yaml::text(yaml::get(m, "axis", "axis")?, "axis"))?;
    let multi = match m.get("kind") {
        None => false,
        Some(k) => match f.blame(yaml::text(k, "kind"))?.as_str() {
            "single" => false,
            "multi" => true,
            other => {
                return Err(Error::at("kind", format!("single or multi, not {other}"))
                    .in_file(&f.path, Some(&f.source)));
            }
        },
    };
    // Wave 3 §7. An axis that says what to do with a stack rather than what it
    // is, is decided after the passes, from what they left. Saying nothing
    // means the ordinary phase, so every pack written before this reads the
    // same way.
    let phase = match m.get("phase") {
        None => AxisPhase::Class,
        Some(v) => match f.blame(yaml::text(v, "phase"))?.as_str() {
            "class" => AxisPhase::Class,
            "disposition" => AxisPhase::Disposition,
            other => {
                return Err(
                    Error::at("phase", format!("class or disposition, not {other}"))
                        .in_file(&f.path, Some(&f.source)),
                );
            }
        },
    };
    let search_field = match m.get("search") {
        Some(v) => f.blame(yaml::text(v, "search"))?,
        None => "text_all".to_string(),
    };
    let search = resolve_field(derived, ingest, &search_field).ok_or_else(|| {
        Error::at("search", format!("no field named {search_field}"))
            .in_file(&f.path, Some(&f.source))
    })?;

    let mut tiers: HashMap<String, f64> = DEFAULT_TIERS
        .iter()
        .map(|(k, v)| (k.to_string(), *v))
        .collect();
    if let Some(t) = m.get("tiers") {
        for (k, v) in f.blame(yaml::obj(t, "tiers"))? {
            if !tiers.contains_key(k) {
                return Err(Error::at(
                    format!("tiers.{k}"),
                    "no clause has that tier; they are exclusive, keywords, alternative, combination, physics and default",
                )
                .in_file(&f.path, Some(&f.source)));
            }
            tiers.insert(k.clone(), f.blame(yaml::number(v, &format!("tiers.{k}")))?);
        }
    }
    let tier_of = |t: Tier| -> f64 { tiers.get(t.name()).copied().unwrap_or(0.0) };

    // --- the vocabulary, in the order it is tried
    // An axis with no order of its own is vocabulary: a longhand rule set
    // decides it, which is what v0's base contrast needs, since its tiers are
    // tier-major and not value-major.
    let order = match m.get("order") {
        Some(o) => f.blame(yaml::texts(o, "order"))?,
        None => Vec::new(),
    };
    let values_m = f.blame(yaml::obj(yaml::get(m, "values", "axis")?, "values"))?;
    for id in &order {
        if !values_m.contains_key(id) {
            return Err(Error::at(
                "order",
                format!("{id} is in the order and not in the values"),
            )
            .in_file(&f.path, Some(&f.source)));
        }
    }
    // A value outside the order is part of the vocabulary and not part of
    // this axis's own rule set: a route sets it, and it is checked against
    // this vocabulary when the route is loaded. v0 has seven such constructs,
    // which its SWI and SyMRI branches write and its detector never tries.

    let mut vocabulary: Vec<String> = order.clone();
    for id in values_m.keys() {
        if !vocabulary.contains(id) {
            vocabulary.push(id.clone());
        }
    }
    let mut values = Vec::with_capacity(vocabulary.len());
    for id in &vocabulary {
        let at = format!("values.{id}");
        let v = f.blame(yaml::obj(&values_m[id], &at))?;
        values.push(AxisValue {
            id: id.clone(),
            group: match v.get("group") {
                Some(x) => Some(f.blame(yaml::text(x, &at))?),
                None => None,
            },
            priority: match v.get("priority") {
                Some(x) => Some(f.blame(yaml::number(x, &at))? as i64),
                None => None,
            },
            label: match v.get("label") {
                Some(l) => f.blame(yaml::text(l, &at))?,
                None => id.clone(),
            },
            stored: match v.get("stored") {
                Some(s) => Some(f.blame(yaml::text(s, &format!("{at}.stored")))?),
                None => None,
            },
            family: match v.get("family") {
                Some(x) => Some(f.blame(yaml::text(x, &at))?),
                None => None,
            },
            tried: false,
            keywords: Vec::new(),
            route_words: Vec::new(),
            bucket: None,
            detection: crate::rules::Detection::default(),
            terms: match v.get("terms") {
                Some(t) => f.blame(yaml::texts(t, &format!("{at}.terms")))?,
                None => Vec::new(),
            },
            description: match v.get("description") {
                Some(d) => Some(f.blame(yaml::text(d, &format!("{at}.description")))?),
                None => None,
            },
            aliases: match v.get("aliases") {
                Some(t) => f.blame(yaml::texts(t, &format!("{at}.aliases")))?,
                None => Vec::new(),
            },
            covers: match v.get("covers") {
                Some(t) => f.blame(yaml::texts(t, &format!("{at}.covers")))?,
                None => Vec::new(),
            },
            read_for: match v.get("read_for") {
                Some(t) => f.blame(yaml::texts(t, &format!("{at}.read_for")))?,
                None => Vec::new(),
            },
        });
    }
    // An axis may say it is the coarse form of one declared before it, and
    // each of its values which values of that axis it covers.
    let coarse_of = match m.get("coarse_of") {
        Some(c) => Some(f.blame(yaml::text(c, "coarse_of"))?),
        None => None,
    };
    crate::coarse::declared(&name, coarse_of.as_deref(), &mut values, axes)
        .map_err(|e| e.in_file(&f.path, Some(&f.source)))?;

    // The values a question counts unless it says otherwise: values of this
    // axis by any of their names, kept by identity, at least one, each once.
    let mut ask_default: Vec<String> = Vec::new();
    if let Some(d) = m.get("ask_default") {
        let refuse = |why: String| Error::at("ask_default", why).in_file(&f.path, Some(&f.source));
        for word in f.blame(yaml::texts(d, "ask_default"))? {
            let found = values
                .iter()
                .find(|v| {
                    v.id == word
                        || v.label == word
                        || v.stored.as_deref() == Some(word.as_str())
                        || v.aliases.contains(&word)
                })
                .map(|v| v.id.clone());
            let Some(id) = found else {
                return Err(refuse(format!("{word} is no value of {name}")));
            };
            if ask_default.contains(&id) {
                return Err(refuse(format!("{id} is listed twice")));
            }
            ask_default.push(id);
        }
        if ask_default.is_empty() {
            return Err(refuse(
                "names no value; a question counts at least one value of the axis, or the key \
                 is left out"
                    .to_string(),
            ));
        }
    }

    // An alias is a name a value had before, so it names that value alone:
    // never another value's identity, and never two values at once.
    for (i, v) in values.iter().enumerate() {
        for a in &v.aliases {
            if values
                .iter()
                .enumerate()
                .any(|(j, w)| w.id == *a || (j != i && w.aliases.contains(a)))
            {
                return Err(Error::at(
                    format!("values.{}.aliases", v.id),
                    format!("{a} already names another value of {name}"),
                )
                .in_file(&f.path, Some(&f.source)));
            }
        }
    }

    let default = match m.get("default") {
        Some(d) => Some(f.blame(yaml::text(d, "default"))?),
        None => None,
    };
    let default_confidence = tier_of(Tier::Default);

    let stores_label = match m.get("stores") {
        None => false,
        Some(v) => match f.blame(yaml::text(v, "stores"))?.as_str() {
            "id" => false,
            "label" => true,
            other => {
                return Err(Error::at("stores", format!("id or label, not {other}"))
                    .in_file(&f.path, Some(&f.source)));
            }
        },
    };
    // Record 55, ruling 23: a value's stored spelling, kept when its label
    // changes, is the spelling of one value alone, and only an axis that
    // stores labels has one: an axis that stores identities never moved.
    for v in &values {
        let Some(s) = &v.stored else { continue };
        if !stores_label {
            return Err(Error::at(
                format!("values.{}.stored", v.id),
                format!(
                    "{name} stores identities, so a row holds {} and nothing else",
                    v.id
                ),
            )
            .in_file(&f.path, Some(&f.source)));
        }
        if values.iter().any(|w| {
            w.id != v.id && (w.stored.as_deref().unwrap_or(&w.label) == s || w.label == *s)
        }) {
            return Err(Error::at(
                format!("values.{}.stored", v.id),
                format!("{s} already names another value of {name}"),
            )
            .in_file(&f.path, Some(&f.source)));
        }
    }

    // The resolver reads a text as the value that has it as its identity,
    // an alias, its label or its stored spelling, in that order, so a text
    // two values both have is read as one of them and the other's rows and
    // decisions would change value with a repair. Refused here, naming both.
    for (i, v) in values.iter().enumerate() {
        for w in values.iter().skip(i + 1) {
            let mine = std::iter::once(&v.id)
                .chain(&v.aliases)
                .chain(std::iter::once(&v.label))
                .chain(v.stored.iter());
            let theirs: Vec<&String> = std::iter::once(&w.id)
                .chain(&w.aliases)
                .chain(std::iter::once(&w.label))
                .chain(w.stored.iter())
                .collect();
            if let Some(shared) = mine.into_iter().find(|n| theirs.contains(n)) {
                return Err(Error::at(
                    format!("values.{}", w.id),
                    format!(
                        "{shared} is a name of both {} and {} on {name}; a name (identity, \
                         alias, label or stored spelling) belongs to one value",
                        v.id, w.id
                    ),
                )
                .in_file(&f.path, Some(&f.source)));
            }
        }
    }

    // --- one rule per value, three clauses in v0's order
    // v0 tries the priority order first and then every remaining value in
    // declaration order: the order is a partial ordering, not a filter. A
    // value no clause can reach produces no rule at all, which is what its
    // loop does when it finds nothing to check.
    // A value a physics window reaches is tried too, so an overlay may give
    // it words; the windows themselves are read below, after the vocabulary.
    let windowed: Vec<String> = m
        .get("physics")
        .and_then(Value::as_array)
        .map(|ws| {
            ws.iter()
                .filter_map(|w| w.get("value").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut rules = Vec::with_capacity(vocabulary.len());
    for id in vocabulary.iter() {
        let i = vocabulary
            .iter()
            .position(|v| v == id)
            .expect("the order is inside the vocabulary");
        let at = format!("values.{id}");
        let v = f.blame(yaml::obj(&values_m[id], &at))?;
        let mut clauses: Vec<Clause> = Vec::new();

        let detection = match v.get("detection") {
            Some(d) => f.blame(yaml::obj(d, &format!("{at}.detection")))?.clone(),
            None => serde_json::Map::new(),
        };
        if let Some(x) = detection.get("exclusive") {
            let flag = f.blame(yaml::text(x, &format!("{at}.detection.exclusive")))?;
            clauses.push(Clause::Flag {
                tier: Tier::Exclusive,
                confidence: tier_of(Tier::Exclusive),
                flag: *flag_ix.get(&flag).ok_or_else(|| {
                    Error::at(
                        format!("{at}.detection.exclusive"),
                        format!("{flag} is not a flag of this pack"),
                    )
                    .in_file(&f.path, Some(&f.source))
                })?,
                name: flag,
            });
        }
        if let Some(c) = v.get("alternative_flags") {
            let at_a = format!("{at}.alternative_flags");
            let names = f.blame(yaml::texts(c, &at_a))?;
            let mut flags = Vec::with_capacity(names.len());
            for n in &names {
                flags.push(*flag_ix.get(n).ok_or_else(|| {
                    Error::at(&at_a, format!("{n} is not a flag of this pack"))
                        .in_file(&f.path, Some(&f.source))
                })?);
            }
            if !flags.is_empty() {
                clauses.push(Clause::AnyFlag {
                    tier: Tier::Alternative,
                    confidence: tier_of(Tier::Alternative),
                    names,
                    flags,
                });
            }
        }
        // The words, as the axis file wrote them or from a bucket.
        let mut list = Vec::new();
        let mut bucket = None;
        if let Some(k) = v.get("keywords").or_else(|| detection.get("keywords")) {
            let at_k = format!("{at}.keywords");
            list = match k {
                Value::Object(mm) if mm.contains_key("bucket") => {
                    let b = f.blame(yaml::text(&mm["bucket"], &at_k))?;
                    let taken = buckets.get(&b).cloned().ok_or_else(|| {
                        Error::at(
                            &at_k,
                            format!("no bucket named {b} is declared by the pack"),
                        )
                        .in_file(&f.path, Some(&f.source))
                    })?;
                    bucket = Some(b);
                    taken
                }
                _ => f.blame(yaml::texts(k, &at_k))?,
            };
        }
        let mut combination = None;
        if let Some(c) = detection.get("combination") {
            let at_c = format!("{at}.detection.combination");
            let names = f.blame(yaml::texts(c, &at_c))?;
            let mut flags = Vec::with_capacity(names.len());
            for n in &names {
                flags.push(*flag_ix.get(n).ok_or_else(|| {
                    Error::at(&at_c, format!("{n} is not a flag of this pack"))
                        .in_file(&f.path, Some(&f.source))
                })?);
            }
            if !flags.is_empty() {
                combination = Some(Clause::Combination {
                    tier: Tier::Combination,
                    confidence: tier_of(Tier::Combination),
                    names,
                    flags,
                });
            }
        }

        // Whether the axis tries this value at all, as the pack wrote it.
        // Only then may an overlay's list amend its words, or give it a
        // word tier it did not have: the pack decides what is tried.
        let tried = !clauses.is_empty()
            || !list.is_empty()
            || combination.is_some()
            || windowed.contains(id);
        if tried
            && let Some(edit) =
                overlay.and_then(|o| o.list_edit(&name, id, &values[i].label, &values[i].aliases))
        {
            list = crate::overlay::merge(&list, edit);
        }
        if !list.is_empty() {
            clauses.push(Clause::Keywords {
                tier: Tier::Keywords,
                confidence: tier_of(Tier::Keywords),
                field: search,
                list,
                ids: Vec::new(),
                bucket,
            });
        }
        if let Some(c) = combination {
            clauses.push(c);
        }
        values[i].tried = tried;

        if clauses.is_empty() {
            // Vocabulary only: a route sets it, or it is the axis's default.
            continue;
        }

        let requires = match v.get("requires") {
            Some(r) => {
                let mut sc = Scope {
                    derived,
                    ingest,
                    axes,
                    parsers,
                    parser_ix,
                    buckets,
                    within: None,
                    flags: Some(flag_ix),
                    regexes,
                    deps: HashSet::new(),
                };
                Some(f.blame(compile(r, &format!("{at}.requires"), &mut sc))?)
            }
            None => None,
        };
        let stated = match v.get("confidence") {
            Some(c) => Some(f.blame(yaml::number(c, &format!("{at}.confidence")))?),
            None => None,
        };
        rules.push(Rule {
            id: id.clone(),
            requires,
            clauses,
            sets: vec![Sets {
                axis: axis_index,
                values: vec![SetValue {
                    value: Which::Fixed(i),
                    when: None,
                }],
            }],
            confidence: stated,
            why: f.blame(axis_why(v, &at))?,
        });
    }

    // --- physics windows: rules with a numeric clause, tried after the
    // vocabulary, so a keyword always beats a number as v0 intends
    if let Some(ph) = m.get("physics") {
        for (i, r) in f.blame(yaml::arr(ph, "physics"))?.iter().enumerate() {
            let at = format!("physics[{i}]");
            let rm = f.blame(yaml::obj(r, &at))?;
            let id = f.blame(yaml::text(yaml::get(rm, "value", &at)?, &at))?;
            let value = vocabulary.iter().position(|v| *v == id).ok_or_else(|| {
                Error::at(&at, format!("{id} is not a value of this axis"))
                    .in_file(&f.path, Some(&f.source))
            })?;
            let mut sc = Scope {
                derived,
                ingest,
                axes,
                parsers,
                parser_ix,
                buckets,
                within: None,
                flags: Some(flag_ix),
                regexes,
                deps: HashSet::new(),
            };
            let when = yaml::get(rm, "when", &at)?;
            let expr = f.blame(compile(when, &format!("{at}.when"), &mut sc))?;
            let confidence = match rm.get("confidence") {
                Some(c) => Some(f.blame(yaml::number(c, &at))?),
                None => None,
            };
            let why = f.blame(axis_why(rm, &at))?;
            // The window as written, for the packs door: the flags and the
            // physics stay the pack's, and a person reads what they are.
            values[value].detection.physics.push(crate::rules::Window {
                when: serde_json::to_string(when).unwrap_or_default(),
                confidence,
                why: why.clone(),
            });
            values[value].tried = true;
            rules.push(Rule {
                id: format!("physics:{id}"),
                requires: None,
                clauses: vec![Clause::When {
                    tier: Tier::Physics,
                    confidence: tier_of(Tier::Physics),
                    cite: format!("physics window {i}"),
                    source: "physics".into(),
                    expr,
                }],
                sets: vec![Sets {
                    axis: axis_index,
                    values: vec![SetValue {
                        value: Which::Fixed(value),
                        when: None,
                    }],
                }],
                confidence,
                why,
            });
        }
    }

    Ok(AxisFile {
        axis: Axis {
            name: name.clone(),
            phase,
            multi,
            values,
            default,
            default_confidence,
            stores_label,
            coarse_of,
            ask_default,
        },
        set: RuleSet {
            name,
            derives: Vec::new(),
            adds: Vec::new(),
            redecides: Vec::new(),
            collect: multi,
            decides: vec![axis_index],
            enter_when: None,
            rules,
            phase,
        },
    })
}

/// A group or element number, written as `0x0019` or as 25.
fn number_16(v: &Value, at: &str) -> R<u16> {
    if let Some(text) = v.as_str() {
        let text = text.trim();
        let parsed = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
            Some(hex) => u16::from_str_radix(hex, 16),
            None => text.parse(),
        };
        return parsed.map_err(|_| Error::at(at, format!("{text} is not a tag number")));
    }
    let n = yaml::number(v, at)?;
    if n < 0.0 || n > f64::from(u16::MAX) || n.fract() != 0.0 {
        return Err(Error::at(at, "is not a tag number"));
    }
    Ok(n as u16)
}

/// The semantic normalizer of §6.4, as data: twelve ordered steps, no code.
fn load_normalizer(f: &File) -> R<Normalizer> {
    let m = f.blame(yaml::obj(&f.value, "normalize"))?;
    let into = f.blame(yaml::text(
        yaml::get(m, "normalize", "normalize")?,
        "normalize",
    ))?;
    if field_index(&into).is_some() {
        return Err(Error::at(
            "normalize",
            format!("{into} is already a field of the fingerprint; a pack's derived text needs a name of its own"),
        )
        .in_file(&f.path, Some(&f.source)));
    }
    // A field is named, or written `{field: <name>, unless_manufacturer:
    // [<prefix>, ...]}` where one vendor fills it with something other than
    // the series' own (MRI pack 0.10.0: GE's exam-level ProtocolName).
    let mut from = Vec::new();
    let mut unless_manufacturer = Vec::new();
    let from_v = f.blame(yaml::get(m, "from", "normalize"))?;
    let entries: Vec<Value> = match from_v {
        Value::Array(a) => a.clone(),
        other => vec![other.clone()],
    };
    for (i, entry) in entries.iter().enumerate() {
        let at = format!("from[{i}]");
        let (n, unless) = match entry {
            Value::Object(e) => {
                for k in e.keys() {
                    if k != "field" && k != "unless_manufacturer" {
                        return Err(Error::at(
                            &at,
                            format!(
                                "{k} is not a key here; they are field and unless_manufacturer"
                            ),
                        )
                        .in_file(&f.path, Some(&f.source)));
                    }
                }
                let n = f.blame(yaml::text(yaml::get(e, "field", &at)?, &at))?;
                let unless = match e.get("unless_manufacturer") {
                    Some(u) => f
                        .blame(yaml::texts(u, &format!("{at}.unless_manufacturer")))?
                        .iter()
                        .map(|p| p.trim().to_uppercase())
                        .collect(),
                    None => Vec::new(),
                };
                (n, unless)
            }
            _ => (f.blame(yaml::text(entry, &at))?, Vec::new()),
        };
        from.push(field_index(&n).ok_or_else(|| {
            Error::at(&at, format!("no field named {n}")).in_file(&f.path, Some(&f.source))
        })?);
        unless_manufacturer.push(unless);
    }

    let one_char = |s: &str, at: &str| -> R<char> {
        let mut it = s.chars();
        match (it.next(), it.next()) {
            (Some(c), None) => Ok(c),
            _ => Err(Error::at(at, format!("{s:?} is not a single character"))),
        }
    };

    let (mut meaningful, mut to_space, mut remove) = (Vec::new(), Vec::new(), Vec::new());
    if let Some(c) = m.get("characters") {
        let c = f.blame(yaml::obj(c, "characters"))?;
        if let Some(x) = c.get("meaningful") {
            for (k, v) in f.blame(yaml::obj(x, "characters.meaningful"))? {
                meaningful.push((
                    f.blame(one_char(k, "characters.meaningful"))?,
                    f.blame(yaml::text(v, "characters.meaningful"))?,
                ));
            }
        }
        for (key, into) in [("to_space", &mut to_space), ("remove", &mut remove)] {
            if let Some(x) = c.get(key) {
                for s in f.blame(yaml::texts(x, &format!("characters.{key}")))? {
                    into.push(f.blame(one_char(&s, &format!("characters.{key}")))?);
                }
            }
        }
    }

    let token_removals = match m.get("token_removals") {
        Some(v) => f
            .blame(yaml::texts(v, "token_removals"))?
            .iter()
            .map(|t| t.to_lowercase())
            .collect(),
        None => Vec::new(),
    };
    let mut token_replacements = std::collections::BTreeMap::new();
    if let Some(v) = m.get("token_replacements") {
        for (token, canonical) in f.blame(yaml::obj(v, "token_replacements"))? {
            token_replacements.insert(
                token.to_lowercase(),
                f.blame(yaml::text(canonical, "token_replacements"))?
                    .to_lowercase(),
            );
        }
    }

    let mut conditional = Vec::new();
    if let Some(v) = m.get("conditional_replacements") {
        for (i, r) in f
            .blame(yaml::arr(v, "conditional_replacements"))?
            .iter()
            .enumerate()
        {
            let at = format!("conditional_replacements[{i}]");
            let rm = f.blame(yaml::obj(r, &at))?;
            let words = |key: &str| -> R<Vec<String>> {
                Ok(match rm.get(key) {
                    Some(x) => yaml::texts(x, &at)?
                        .iter()
                        .map(|w| w.to_lowercase())
                        .collect(),
                    None => Vec::new(),
                })
            };
            let c = Conditional {
                canonical: f
                    .blame(yaml::text(yaml::get(rm, "canonical", &at)?, &at))?
                    .to_lowercase(),
                replace: f
                    .blame(yaml::text(yaml::get(rm, "replace", &at)?, &at))?
                    .to_lowercase(),
                when_has_any: f.blame(words("when_has_any"))?,
                when_has_all: f.blame(words("when_has_all"))?,
            };
            if c.when_has_any.is_empty() && c.when_has_all.is_empty() {
                return Err(Error::at(&at, "has no condition, so it is not conditional")
                    .in_file(&f.path, Some(&f.source)));
            }
            // v0's one rule reads a token an earlier step has already
            // replaced, so it never fires. A pack that repeats the mistake is
            // refused rather than left to be discovered on a corpus.
            for w in c.when_has_any.iter().chain(c.when_has_all.iter()) {
                if let Some(to) = token_replacements.get(w) {
                    return Err(Error::at(
                        &at,
                        format!(
                            "waits for {w}, which an unconditional replacement has already turned into {to}, so it could never fire"
                        ),
                    )
                    .in_file(&f.path, Some(&f.source)));
                }
            }
            conditional.push(c);
        }
    }

    Ok(Normalizer {
        into,
        from,
        unless_manufacturer,
        raw_removals: match m.get("raw_removals") {
            Some(v) => f.blame(yaml::texts(v, "raw_removals"))?,
            None => Vec::new(),
        },
        meaningful,
        to_space,
        remove,
        token_removals,
        token_replacements,
        conditional,
    })
}

/// The keys a longhand rule may have. `requires` gates the whole rule as it
/// does a value of an axis file, which is the same rule written compactly.
const RULE_KEYS: &[&str] = &["requires", "clauses", "set", "confidence", "why"];

/// A rule set written longhand (§6.5): the routes with their own logic, and
/// the axes whose tiers are not value-major. Nothing distinguishes a route
/// from any other rule set but its `enter_when`.
#[allow(clippy::too_many_arguments)]
fn load_rule_set(
    f: &File,
    axes: &[Axis],
    derived: &[Normalizer],
    ingest: &[crate::private::Ingest],
    flag_ix: &HashMap<String, usize>,
    parsers: &[ParserDef],
    parser_ix: &HashMap<String, usize>,
    buckets: &BTreeMap<String, Vec<String>>,
    overlay: Option<&Overlay>,
    regexes: &mut Vec<Regex>,
) -> R<RuleSet> {
    let m = f.blame(yaml::obj(&f.value, "rule_set"))?;
    let name = f.blame(yaml::text(
        yaml::get(m, "rule_set", "rule_set")?,
        "rule_set",
    ))?;
    let at = format!("rule set {name}");

    let mut decides = Vec::new();
    for a in f.blame(yaml::texts(yaml::get(m, "decides", &at)?, "decides"))? {
        decides.push(axes.iter().position(|x| x.name == a).ok_or_else(|| {
            Error::at("decides", format!("no axis named {a}")).in_file(&f.path, Some(&f.source))
        })?);
    }
    // A set decides axes of one phase (§7). What a stack is and what to do
    // with it are worked out at different moments, over different material,
    // and a set that mixed them would have to run at both.
    let phase = match decides.first() {
        Some(i) => axes[*i].phase,
        None => AxisPhase::Class,
    };
    if let Some(i) = decides.iter().find(|i| axes[**i].phase != phase) {
        return Err(Error::at(
            "decides",
            format!(
                "{} is a {} axis and {} is a {} one; a rule set decides one phase",
                axes[*i].name,
                axes[*i].phase.name(),
                axes[decides[0]].name,
                phase.name()
            ),
        )
        .in_file(&f.path, Some(&f.source)));
    }
    // Axes this set contributes to rather than decides: v0's branches replace
    // the construct list and add to the modifiers.
    let mut adds = Vec::new();
    if let Some(v) = m.get("adds") {
        for a in f.blame(yaml::texts(v, "adds"))? {
            let i = axes.iter().position(|x| x.name == a).ok_or_else(|| {
                Error::at("adds", format!("no axis named {a}")).in_file(&f.path, Some(&f.source))
            })?;
            if !decides.contains(&i) {
                return Err(Error::at("adds", format!("{a} is not in `decides`"))
                    .in_file(&f.path, Some(&f.source)));
            }
            if !axes[i].multi {
                return Err(Error::at(
                    "adds",
                    format!("{a} holds one value, so there is nothing to add to"),
                )
                .in_file(&f.path, Some(&f.source)));
            }
            adds.push(i);
        }
    }
    // Axes this set may decide again (MRI pack 0.9.0): a route entered on a
    // provenance that gives the acquisition's own images the acquisition's.
    let mut redecides = Vec::new();
    if let Some(v) = m.get("redecides") {
        for a in f.blame(yaml::texts(v, "redecides"))? {
            let i = axes.iter().position(|x| x.name == a).ok_or_else(|| {
                Error::at("redecides", format!("no axis named {a}"))
                    .in_file(&f.path, Some(&f.source))
            })?;
            if !decides.contains(&i) {
                return Err(Error::at("redecides", format!("{a} is not in `decides`"))
                    .in_file(&f.path, Some(&f.source)));
            }
            if axes[i].multi {
                return Err(Error::at(
                    "redecides",
                    format!("{a} holds several values; a set adds to it or replaces it already"),
                )
                .in_file(&f.path, Some(&f.source)));
            }
            redecides.push(i);
        }
    }

    let compile_here = |body: &Value, at: &str, regexes: &mut Vec<Regex>| -> R<Expr> {
        let mut sc = Scope {
            derived,
            ingest,
            axes,
            parsers,
            parser_ix,
            buckets,
            within: None,
            flags: Some(flag_ix),
            regexes,
            deps: HashSet::new(),
        };
        compile(body, at, &mut sc)
    };

    let mut tiers: HashMap<String, f64> = DEFAULT_TIERS
        .iter()
        .map(|(k, v)| (k.to_string(), *v))
        .collect();
    if let Some(t) = m.get("tiers") {
        for (k, v) in f.blame(yaml::obj(t, "tiers"))? {
            if !tiers.contains_key(k) {
                return Err(Error::at(format!("tiers.{k}"), "no clause has that tier")
                    .in_file(&f.path, Some(&f.source)));
            }
            tiers.insert(k.clone(), f.blame(yaml::number(v, "tiers"))?);
        }
    }

    let enter_when = match m.get("enter_when") {
        Some(w) => Some(f.blame(compile_here(w, &format!("{at}.enter_when"), regexes))?),
        None => None,
    };

    // Values the set works out per stack, before its rules run.
    let mut derives: Vec<Derive> = Vec::new();
    if let Some(d) = m.get("derive") {
        for (dname, spec) in f.blame(yaml::obj(d, &format!("{at}.derive")))? {
            let dat = format!("{at}.derive.{dname}");
            let dm = f.blame(yaml::obj(spec, &dat))?;
            let axis_name = f.blame(yaml::text(yaml::get(dm, "axis", &dat)?, &dat))?;
            let ai = axes
                .iter()
                .position(|x| x.name == axis_name)
                .ok_or_else(|| {
                    Error::at(&dat, format!("no axis named {axis_name}"))
                        .in_file(&f.path, Some(&f.source))
                })?;
            let mut cases = Vec::new();
            for (i, c) in f
                .blame(yaml::arr(yaml::get(dm, "cases", &dat)?, &dat))?
                .iter()
                .enumerate()
            {
                let cat = format!("{dat}.cases[{i}]");
                let cm = f.blame(yaml::obj(c, &cat))?;
                let id = f.blame(yaml::text(yaml::get(cm, "value", &cat)?, &cat))?;
                let value = axes[ai].value_index(&id).ok_or_else(|| {
                    Error::at(&cat, format!("{id} is not a value of the {axis_name} axis"))
                        .in_file(&f.path, Some(&f.source))
                })?;
                let when = match cm.get("when") {
                    Some(w) => Some(f.blame(compile_here(w, &format!("{cat}.when"), regexes))?),
                    None => None,
                };
                cases.push(DeriveCase { when, value });
            }
            if cases.is_empty() {
                return Err(Error::at(&dat, "has no cases").in_file(&f.path, Some(&f.source)));
            }
            derives.push(Derive {
                name: dname.clone(),
                cases,
            });
        }
    }

    let order = f.blame(yaml::texts(yaml::get(m, "order", &at)?, "order"))?;
    let bodies = f.blame(yaml::obj(yaml::get(m, "rules", &at)?, &at))?;
    let mut rules = Vec::with_capacity(order.len());
    for id in &order {
        let rat = format!("{at}.rules.{id}");
        let r = f.blame(yaml::obj(
            bodies
                .get(id)
                .ok_or_else(|| Error::at("order", format!("no rule named {id}")))?,
            &rat,
        ))?;
        // A key the loader does not read is refused, not skipped: a rule
        // whose `requires` was dropped fired where its author said it must
        // not, and nothing said so (record 41).
        for k in r.keys() {
            if !RULE_KEYS.contains(&k.as_str()) {
                return Err(Error::at(
                    format!("{rat}.{k}"),
                    format!(
                        "is not a key of a rule; a rule has {}",
                        RULE_KEYS.join(", ")
                    ),
                )
                .in_file(&f.path, Some(&f.source)));
            }
        }
        let requires = match r.get("requires") {
            Some(w) => Some(f.blame(compile_here(w, &format!("{rat}.requires"), regexes))?),
            None => None,
        };

        let mut clauses = Vec::new();
        for (i, c) in f
            .blame(yaml::arr(yaml::get(r, "clauses", &rat)?, &rat))?
            .iter()
            .enumerate()
        {
            let cat = format!("{rat}.clauses[{i}]");
            let cm = f.blame(yaml::obj(c, &cat))?;
            let tier = match cm.get("tier") {
                None => Tier::Stated,
                Some(t) => match f.blame(yaml::text(t, &cat))?.as_str() {
                    "exclusive" => Tier::Exclusive,
                    "keywords" => Tier::Keywords,
                    "combination" => Tier::Combination,
                    "alternative" => Tier::Alternative,
                    "physics" => Tier::Physics,
                    "stated" => Tier::Stated,
                    other => {
                        return Err(Error::at(&cat, format!("{other} is not a tier"))
                            .in_file(&f.path, Some(&f.source)));
                    }
                },
            };
            let confidence = tiers.get(tier.name()).copied().unwrap_or(0.0);
            clauses.push(if let Some(flag) = cm.get("flag") {
                // Cites the flag, as an axis rule does.
                let name = f.blame(yaml::text(flag, &cat))?;
                Clause::Flag {
                    tier,
                    confidence,
                    flag: *flag_ix.get(&name).ok_or_else(|| {
                        Error::at(&cat, format!("{name} is not a flag of this pack"))
                            .in_file(&f.path, Some(&f.source))
                    })?,
                    name,
                }
            } else if let Some(kw) = cm.get("keywords") {
                // Cites the keyword that matched, which is what makes the
                // evidence worth reading.
                let field_name = match cm.get("field") {
                    Some(x) => f.blame(yaml::text(x, &cat))?,
                    None => "search_text".to_string(),
                };
                let field = resolve_field(derived, ingest, &field_name).ok_or_else(|| {
                    Error::at(&cat, format!("no field named {field_name}"))
                        .in_file(&f.path, Some(&f.source))
                })?;
                // Wave 4c §6.6: a keyword list may be an editable bucket,
                // so that a site adds a contrast word through an overlay
                // and a rehearsal names the stacks it would move.
                let mut bucket = None;
                let list = match kw.get("bucket") {
                    Some(b) => {
                        let name = f.blame(yaml::text(b, &format!("{cat}.bucket")))?;
                        let taken = buckets.get(&name).cloned().ok_or_else(|| {
                            Error::at(
                                format!("{cat}.bucket"),
                                format!("no bucket named {name} is declared by the pack"),
                            )
                            .in_file(&f.path, Some(&f.source))
                        })?;
                        bucket = Some(name);
                        taken
                    }
                    None => f.blame(yaml::texts(kw, &cat))?,
                };
                Clause::Keywords {
                    tier,
                    confidence,
                    field,
                    list,
                    ids: Vec::new(),
                    bucket,
                }
            } else {
                Clause::When {
                    tier,
                    confidence,
                    cite: f.blame(yaml::text(yaml::get(cm, "cite", &cat)?, &cat))?,
                    source: f.blame(yaml::text(yaml::get(cm, "source", &cat)?, &cat))?,
                    expr: f.blame(compile_here(
                        yaml::get(cm, "when", &cat)?,
                        &format!("{cat}.when"),
                        regexes,
                    ))?,
                }
            });
        }
        if clauses.is_empty() {
            return Err(Error::at(&rat, "has no clauses, so it can never fire")
                .in_file(&f.path, Some(&f.source)));
        }

        let mut sets = Vec::new();
        for (axis_name, v) in f.blame(yaml::obj(yaml::get(r, "set", &rat)?, &rat))? {
            let sat = format!("{rat}.set.{axis_name}");
            let ai = axes
                .iter()
                .position(|x| x.name == *axis_name)
                .ok_or_else(|| {
                    Error::at(&sat, format!("no axis named {axis_name}"))
                        .in_file(&f.path, Some(&f.source))
                })?;
            if !decides.contains(&ai) {
                return Err(Error::at(
                    &sat,
                    format!("this rule set does not declare {axis_name} in `decides`"),
                )
                .in_file(&f.path, Some(&f.source)));
            }
            let items = match v {
                Value::Array(a) => a.clone(),
                other => vec![other.clone()],
            };
            let mut values = Vec::with_capacity(items.len());
            for (j, item) in items.iter().enumerate() {
                let iat = format!("{sat}[{j}]");
                if let Value::Object(mm) = item
                    && let Some(from) = mm.get("from")
                {
                    let dname = f.blame(yaml::text(from, &iat))?;
                    let di = derives
                        .iter()
                        .position(|d| d.name == dname)
                        .ok_or_else(|| {
                            Error::at(&iat, format!("nothing derives {dname}"))
                                .in_file(&f.path, Some(&f.source))
                        })?;
                    values.push(SetValue {
                        value: Which::Derived(di),
                        when: match mm.get("when") {
                            Some(w) => {
                                Some(f.blame(compile_here(w, &format!("{iat}.when"), regexes))?)
                            }
                            None => None,
                        },
                    });
                    continue;
                }
                if item.is_null() {
                    values.push(SetValue {
                        value: Which::Nothing,
                        when: None,
                    });
                    continue;
                }
                let (id, when) = match item {
                    Value::Object(mm) if mm.contains_key("value") => (
                        f.blame(yaml::text(&mm["value"], &iat))?,
                        match mm.get("when") {
                            Some(w) => {
                                Some(f.blame(compile_here(w, &format!("{iat}.when"), regexes))?)
                            }
                            None => None,
                        },
                    ),
                    other => (f.blame(yaml::text(other, &iat))?, None),
                };
                // A value outside the axis's vocabulary fails the pack here,
                // which is what stops one name drifting into two.
                let value = axes[ai].value_named(&id).ok_or_else(|| {
                    Error::at(&iat, format!("{id} is not a value of the {axis_name} axis"))
                        .in_file(&f.path, Some(&f.source))
                })?;
                values.push(SetValue {
                    value: Which::Fixed(value),
                    when,
                });
            }
            sets.push(Sets { axis: ai, values });
        }
        if sets.is_empty() {
            return Err(Error::at(&rat, "sets nothing").in_file(&f.path, Some(&f.source)));
        }

        // Pack contract 5: a longhand rule's words are the list of every
        // value it sets, so an overlay's `lists.<axis>.<value>` amends them.
        if let Some(o) = overlay {
            for s in &sets {
                let axis = &axes[s.axis];
                for sv in &s.values {
                    let Which::Fixed(i) = sv.value else {
                        continue;
                    };
                    let value = &axis.values[i];
                    let Some(edit) =
                        o.list_edit(&axis.name, &value.id, &value.label, &value.aliases)
                    else {
                        continue;
                    };
                    for c in clauses.iter_mut() {
                        if let Clause::Keywords { list, .. } = c {
                            *list = crate::overlay::merge(list, edit);
                        }
                    }
                }
            }
        }

        let confidence = match r.get("confidence") {
            Some(c) => Some(f.blame(yaml::number(c, &rat))?),
            None => None,
        };
        rules.push(Rule {
            id: id.clone(),
            requires,
            clauses,
            sets,
            confidence,
            why: r.get("why").map(|w| yaml::text(w, &rat)).transpose()?,
        });
    }

    Ok(RuleSet {
        name,
        derives,
        adds,
        redecides,
        collect: m.get("collect").and_then(|c| c.as_bool()).unwrap_or(false),
        decides,
        enter_when,
        rules,
        phase,
    })
}

// ---------------------------------------------------------------------------
// Picks (§10). The engine provides the component kinds; the pack provides the
// numbers, which is v0's `main_qc_weights.yaml` in the place it belongs.

fn load_pick(f: &File, axes: &[Axis], contract: u32) -> R<crate::pick::Model> {
    use crate::pick::{
        Bonus, Borders, Component, Kind, Model, Penalty, Plain, Retake, SliceOutlier, Twin,
    };

    let m = f.blame(yaml::obj(&f.value, "pick"))?;
    let name = f.blame(yaml::text(yaml::get(m, "pick", "pick")?, "pick"))?;
    let at = format!("pick {name}");
    let here = |e: Error| e.in_file(&f.path, Some(&f.source));

    // A component names one thing, and it is either an axis of this pack or a
    // field of the fingerprint. Checked here so that a typo is a refusal with
    // a line rather than a component that quietly reads nothing.
    let known = |n: &str, at: &str| -> R<String> {
        if axes.iter().any(|a| a.name == n) || field_index(n).is_some() {
            return Ok(n.to_string());
        }
        Err(Error::at(
            at,
            format!("{n} is neither an axis of this pack nor a field of the fingerprint"),
        ))
    };
    let named = |mm: &serde_json::Map<String, Value>, key: &str, at: &str| -> R<String> {
        known(&yaml::text(yaml::get(mm, key, at)?, at)?, at)
    };
    let table = |v: &Value, at: &str| -> R<BTreeMap<String, f64>> {
        let obj = yaml::obj(v, at)?;
        let mut out = BTreeMap::new();
        for (k, n) in obj {
            out.insert(k.clone(), yaml::number(n, at)?);
        }
        Ok(out)
    };
    let per_role = |v: &Value, at: &str| -> R<BTreeMap<String, BTreeMap<String, f64>>> {
        let obj = yaml::obj(v, at)?;
        let mut out = BTreeMap::new();
        for (role, t) in obj {
            out.insert(role.clone(), table(t, at)?);
        }
        Ok(out)
    };
    let number_at = |mm: &serde_json::Map<String, Value>, key: &str, at: &str| -> R<f64> {
        yaml::number(yaml::get(mm, key, at)?, at)
    };

    // One spelling of a value in a row: a word a pick file uses for a value
    // of an axis is held in the form a row stores, as the rows a pick reads
    // are ([`crate::pick::Model::stored`]). A word that names no value of the
    // axis (`Unknown`, a number) stays as written.
    let stored_in = |of: &str, word: &str| -> String {
        axes.iter()
            .find(|a| a.name == of)
            .and_then(|a| a.stored_of(word))
            .map_or_else(|| word.to_string(), str::to_string)
    };
    // The keys of a table over the values of `of`, in the stored form. Two
    // keys that name one value are a refusal: one would silently win.
    let keyed = |of: &str, t: BTreeMap<String, f64>, at: &str| -> R<BTreeMap<String, f64>> {
        let mut out = BTreeMap::new();
        for (k, n) in t {
            let s = stored_in(of, &k);
            if out.insert(s.clone(), n).is_some() {
                return Err(Error::at(
                    at,
                    format!("two keys of this table name the value {s} of {of}"),
                ));
            }
        }
        Ok(out)
    };
    let keyed_roles = |of: &str,
                       t: BTreeMap<String, BTreeMap<String, f64>>,
                       at: &str|
     -> R<BTreeMap<String, BTreeMap<String, f64>>> {
        t.into_iter()
            .map(|(role, tab)| Ok((role, keyed(of, tab, at)?)))
            .collect()
    };

    let roles = f.blame(yaml::texts(yaml::get(m, "roles", &at)?, "roles"))?;
    // A pick names roles, and a role is a value of the `role` axis. Naming one
    // the pack has not got is a typo that would otherwise pick nothing and say
    // nothing about why.
    let role_axis = axes
        .iter()
        .position(|a| a.name == "role")
        .ok_or_else(|| here(Error::at(&at, "a pick needs a `role` axis to pick for")))?;
    for r in &roles {
        if !axes[role_axis].values.iter().any(|v| v.id == *r) {
            return Err(here(Error::at(
                format!("{at}.roles"),
                format!("{r} is not a value of the role axis"),
            )));
        }
    }

    let mut components = Vec::new();
    let list = yaml::get(m, "components", &at)?
        .as_array()
        .ok_or_else(|| here(Error::at(&at, "components is a list")))?;
    for (i, c) in list.iter().enumerate() {
        let at = format!("{at}.components[{i}]");
        let cm = f.blame(yaml::obj(c, &at))?;
        let cname = f.blame(yaml::text(yaml::get(cm, "name", &at)?, &at))?;
        let weight = f.blame(number_at(cm, "weight", &at))?;
        let kind_name = f.blame(yaml::text(yaml::get(cm, "kind", &at)?, &at))?;
        let kind = match kind_name.as_str() {
            "choice" => {
                let of = f.blame(named(cm, "of", &at))?;
                let scores = f.blame(keyed(
                    &of,
                    f.blame(table(yaml::get(cm, "scores", &at)?, &at))?,
                    &at,
                ))?;
                let missing = f.blame(number_at(cm, "missing", &at))?;
                let crowded_by = match cm.get("crowded_by") {
                    None => None,
                    Some(v) => {
                        let b = f.blame(yaml::obj(v, &at))?;
                        let value = f.blame(yaml::text(yaml::get(b, "value", &at)?, &at))?;
                        Some((stored_in(&of, &value), f.blame(number_at(b, "by", &at))?))
                    }
                };
                Kind::Choice {
                    of,
                    scores,
                    missing,
                    crowded_by,
                }
            }
            "tier" => {
                let mut bonuses = Vec::new();
                if let Some(bs) = cm.get("bonuses") {
                    for b in bs.as_array().unwrap_or(&Vec::new()) {
                        let bm = f.blame(yaml::obj(b, &at))?;
                        let needs = match bm.get("needs") {
                            None => (None, Vec::new()),
                            Some(n) => {
                                let nm = f.blame(yaml::obj(n, &at))?;
                                let nof = f.blame(named(nm, "of", &at))?;
                                let any = f
                                    .blame(yaml::texts(yaml::get(nm, "any", &at)?, &at))?
                                    .iter()
                                    .map(|w| stored_in(&nof, w))
                                    .collect();
                                (Some(nof), any)
                            }
                        };
                        let bof = f.blame(named(bm, "of", &at))?;
                        let token = f.blame(yaml::text(yaml::get(bm, "token", &at)?, &at))?;
                        bonuses.push(Bonus {
                            token: stored_in(&bof, &token),
                            of: bof,
                            amount: f.blame(number_at(bm, "amount", &at))?,
                            needs: needs.0,
                            needs_any: needs.1,
                        });
                    }
                }
                let of = f.blame(named(cm, "of", &at))?;
                Kind::Tier {
                    per_role: f.blame(keyed_roles(
                        &of,
                        f.blame(per_role(yaml::get(cm, "per_role", &at)?, &at))?,
                        &at,
                    ))?,
                    of,
                    missing: f.blame(number_at(cm, "missing", &at))?,
                    bonuses,
                }
            }
            "tokens" => {
                let of = f.blame(named(cm, "of", &at))?;
                Kind::Tokens {
                    base: f.blame(number_at(cm, "base", &at))?,
                    per_role: f.blame(keyed_roles(
                        &of,
                        f.blame(per_role(yaml::get(cm, "per_role", &at)?, &at))?,
                        &at,
                    ))?,
                    of,
                }
            }
            "percentile" => Kind::Percentile {
                of: f.blame(named(cm, "of", &at))?,
                population: f.blame(yaml::text(yaml::get(cm, "population", &at)?, &at))?,
                split_by: match cm.get("split_by") {
                    None => None,
                    Some(v) => Some(f.blame(known(&f.blame(yaml::text(v, &at))?, &at))?),
                },
                missing: f.blame(number_at(cm, "missing", &at))?,
                unknown: f.blame(number_at(cm, "unknown", &at))?,
            },
            "share" => Kind::Share {
                of: f.blame(named(cm, "of", &at))?,
                tops_out: f.blame(number_at(cm, "tops_out", &at))?,
                share_coef: f.blame(number_at(cm, "share_coef", &at))?,
                floor_coef: f.blame(number_at(cm, "floor_coef", &at))?,
                floor_value: f.blame(number_at(cm, "floor_value", &at))?,
                when_bonus: match cm.get("when_bonus") {
                    None => None,
                    Some(v) => {
                        let b = f.blame(yaml::obj(v, &at))?;
                        Some((
                            f.blame(number_at(b, "share_coef", &at))?,
                            f.blame(number_at(b, "floor_coef", &at))?,
                            f.blame(number_at(b, "floor_value", &at))?,
                        ))
                    }
                },
            },
            "present" => {
                let names = f.blame(yaml::texts(yaml::get(cm, "of", &at)?, &at))?;
                let mut of = Vec::new();
                for n in &names {
                    of.push(f.blame(known(n, &at))?);
                }
                Kind::Present {
                    of,
                    base: f.blame(number_at(cm, "base", &at))?,
                    each: f.blame(number_at(cm, "each", &at))?,
                }
            }
            other => {
                return Err(here(Error::at(
                    &at,
                    format!(
                        "{other} is not a component kind this engine provides; it has \
                         choice, tier, tokens, percentile, share and present"
                    ),
                )));
            }
        };
        components.push(Component {
            name: cname,
            weight,
            kind,
        });
    }
    // The weights are relative, so what matters is that somebody meant them.
    // A set that sums to nothing scores every candidate zero and reports every
    // pick a tie, which is a pack that does not work rather than one that
    // prefers nothing.
    let sum: f64 = components.iter().map(|c| c.weight).sum();
    if sum <= 0.0 {
        return Err(here(Error::at(&at, "the component weights sum to nothing")));
    }

    let penalty = match m.get("penalty") {
        None => None,
        Some(v) => {
            let pm = f.blame(yaml::obj(v, &at))?;
            let of = f.blame(named(pm, "of", &at))?;
            Some(Penalty {
                by_value: f.blame(keyed(
                    &of,
                    f.blame(table(yaml::get(pm, "by_value", &at)?, &at))?,
                    &at,
                ))?,
                of,
            })
        }
    };

    // Record 51 R7: a role is scored on its own numbers. A role a component
    // keeps tables per role for, and has none in, would score on the
    // component's `missing` alone, which is another role's pick with the
    // numbers taken out.
    for c in &components {
        let (per_role, what) = match &c.kind {
            Kind::Tier { per_role, .. } => (per_role, "tiers"),
            Kind::Tokens { per_role, .. } => (per_role, "modifier table"),
            _ => continue,
        };
        for r in &roles {
            if !per_role.contains_key(r) {
                return Err(here(Error::at(
                    format!("{at}.components.{}", c.name),
                    format!(
                        "the role {r} has no {what} in {}; a role is scored on its own numbers, \
                         never on another role's or on none (record 51 R7)",
                        c.name
                    ),
                )));
            }
        }
    }

    // Record 51: what a key of pack contract 7 needs, said where a pack
    // declaring less uses one, since an engine of that contract would read
    // the pack without it.
    let needs_7 = |key: &str| -> R<()> {
        if contract < 7 {
            return Err(here(Error::at(
                format!("{at}.{key}"),
                format!(
                    "{key} is pack contract 7's; this pack declares contract {contract}, \
                     and an engine of {contract} would pick without it"
                ),
            )));
        }
        Ok(())
    };

    let bm = f.blame(yaml::obj(yaml::get(m, "borders", &at)?, &at))?;
    const BORDER_KEYS: &[&str] = &[
        "runner_up_within",
        "rare_within",
        "retake",
        "unknown_dim",
        "slice_outlier",
        "pre_post_twin",
        "fallback",
        "dixon_vs_plain",
    ];
    // A border this engine does not know is refused, never skipped: a pick
    // that silently raises fewer reasons than its pack says is the failure
    // record 51 set out to end.
    for k in bm.keys() {
        if !BORDER_KEYS.contains(&k.as_str()) {
            return Err(here(Error::at(
                format!("{at}.borders.{k}"),
                format!(
                    "{k} is not a border this engine knows; it knows {}",
                    BORDER_KEYS.join(", ")
                ),
            )));
        }
        if !matches!(k.as_str(), "runner_up_within" | "rare_within") {
            needs_7(&format!("borders.{k}"))?;
        }
    }
    let fraction = |mm: &serde_json::Map<String, Value>, key: &str, at: &str| -> R<f64> {
        let n = number_at(mm, key, at)?;
        if !(0.0..=1.0).contains(&n) {
            return Err(Error::at(
                at,
                format!("{key} is a fraction from 0 to 1, not {n}"),
            ));
        }
        Ok(n)
    };
    let border_obj = |key: &str| -> R<Option<&serde_json::Map<String, Value>>> {
        match bm.get(key) {
            None => Ok(None),
            Some(v) => Ok(Some(f.blame(yaml::obj(v, &format!("{at}.borders.{key}")))?)),
        }
    };
    let populations: Vec<String> = components
        .iter()
        .filter_map(|c| match &c.kind {
            Kind::Percentile { population, .. } => Some(population.clone()),
            _ => None,
        })
        .collect();
    let borders = Borders {
        runner_up_within: f.blame(number_at(bm, "runner_up_within", &at))?,
        rare_within: match bm.get("rare_within") {
            None => None,
            Some(v) => {
                let rm = f.blame(yaml::obj(v, &at))?;
                Some((
                    f.blame(named(rm, "of", &at))?,
                    f.blame(number_at(rm, "share_below", &at))?,
                ))
            }
        },
        retake: match border_obj("retake")? {
            None => None,
            Some(rm) => {
                let bat = format!("{at}.borders.retake");
                Some(Retake {
                    of: f.blame(named(rm, "of", &bat))?,
                    partial_below: f.blame(fraction(rm, "partial_below", &bat))?,
                    partial_min_slices: f.blame(number_at(rm, "partial_min_slices", &bat))?,
                })
            }
        },
        unknown_dim: match border_obj("unknown_dim")? {
            None => None,
            Some(um) => Some(f.blame(named(um, "of", &format!("{at}.borders.unknown_dim")))?),
        },
        slice_outlier: match border_obj("slice_outlier")? {
            None => None,
            Some(om) => {
                let bat = format!("{at}.borders.slice_outlier");
                let population = f.blame(yaml::text(yaml::get(om, "population", &bat)?, &bat))?;
                if !populations.contains(&population) {
                    return Err(here(Error::at(
                        &bat,
                        format!(
                            "{population} is not a population a percentile component of this pick builds"
                        ),
                    )));
                }
                let quantile = |key: &str| -> R<f64> {
                    let q = f.blame(fraction(om, key, &bat))?;
                    if crate::pick::Percentiles::KEPT
                        .iter()
                        .all(|k| (k - q).abs() > 1e-9)
                    {
                        return Err(here(Error::at(
                            &bat,
                            format!(
                                "{key} is one of the quantiles a population keeps \
                                 (0.05, 0.25, 0.50, 0.75, 0.95), not {q}"
                            ),
                        )));
                    }
                    Ok(q)
                };
                let below = quantile("below")?;
                let above = quantile("above")?;
                Some(SliceOutlier {
                    population,
                    below,
                    above,
                })
            }
        },
        pre_post_twin: match border_obj("pre_post_twin")? {
            None => None,
            Some(tm) => {
                let bat = format!("{at}.borders.pre_post_twin");
                Some(Twin {
                    of: f.blame(named(tm, "of", &bat))?,
                    at_least: f.blame(fraction(tm, "at_least", &bat))?,
                })
            }
        },
        fallback: match border_obj("fallback")? {
            None => None,
            Some(fm) => {
                let bat = format!("{at}.borders.fallback");
                // Record 53: `is` may be a list of values, pack contract 8's.
                let is = yaml::get(fm, "is", &bat)?;
                if is.is_array() && contract < 8 {
                    return Err(here(Error::at(
                        format!("{bat}.is"),
                        format!(
                            "a list of values is pack contract 8's; this pack declares contract \
                             {contract}, and an engine of {contract} would read one value"
                        ),
                    )));
                }
                let values = f.blame(yaml::texts(is, &bat))?;
                if values.is_empty() {
                    return Err(here(Error::at(format!("{bat}.is"), "names no value")));
                }
                let of = f.blame(named(fm, "of", &bat))?;
                let values = values.iter().map(|w| stored_in(&of, w)).collect();
                Some((of, values))
            }
        },
        dixon_vs_plain: match border_obj("dixon_vs_plain")? {
            None => None,
            Some(pm) => {
                let bat = format!("{at}.borders.dixon_vs_plain");
                let of = f.blame(named(pm, "of", &bat))?;
                Some(Plain {
                    family: f.blame(yaml::text(yaml::get(pm, "family", &bat)?, &bat))?,
                    plain_without: f
                        .blame(yaml::texts(yaml::get(pm, "plain_without", &bat)?, &bat))?
                        .iter()
                        .map(|w| stored_in(&of, w))
                        .collect(),
                    of,
                    within: f.blame(fraction(pm, "within", &bat))?,
                })
            }
        },
    };

    let mut same_acquisition = Vec::new();
    for n in &f.blame(yaml::texts(yaml::get(m, "same_acquisition", &at)?, &at))? {
        same_acquisition.push(f.blame(known(n, &at)).map_err(here)?);
    }
    // A family, or since record 51 a list of them: the first whose token a
    // stack holds is the one it belongs to.
    let mut families = Vec::new();
    let entries: Vec<&Value> = match m.get("family") {
        None => Vec::new(),
        Some(Value::Array(list)) => {
            needs_7("family (a list)")?;
            list.iter().collect()
        }
        Some(v) => vec![v],
    };
    for (i, v) in entries.into_iter().enumerate() {
        let fat = format!("{at}.family[{i}]");
        let fm = f.blame(yaml::obj(v, &fat))?;
        let wm = f.blame(yaml::obj(yaml::get(fm, "when", &fat)?, &fat))?;
        let canonical = f.blame(yaml::texts(yaml::get(fm, "canonical", &fat)?, &fat))?;
        if canonical.is_empty() {
            return Err(here(Error::at(
                &fat,
                "a family needs `canonical`: which of its variants are worth keeping",
            )));
        }
        let mut ignoring = Vec::new();
        if let Some(g) = fm.get("ignoring") {
            for n in &f.blame(yaml::texts(g, &fat))? {
                ignoring.push(f.blame(known(n, &fat)).map_err(here)?);
            }
        }
        let when = (
            f.blame(named(wm, "of", &fat))?,
            f.blame(yaml::text(yaml::get(wm, "token", &fat)?, &fat))?,
        );
        let name = match fm.get("name") {
            Some(n) => {
                needs_7("family.name")?;
                f.blame(yaml::text(n, &fat))?
            }
            None => when.1.to_ascii_lowercase(),
        };
        let apart_without_canonical = match fm.get("without_canonical") {
            None => false,
            Some(w) => {
                needs_7("family.without_canonical")?;
                match f.blame(yaml::text(w, &fat))?.as_str() {
                    "drop" => false,
                    "apart" => true,
                    other => {
                        return Err(here(Error::at(
                            &fat,
                            format!("without_canonical is drop or apart, not {other}"),
                        )));
                    }
                }
            }
        };
        let retake_above = match fm.get("retake_above") {
            None => 1,
            Some(n) => {
                needs_7("family.retake_above")?;
                let n = f.blame(yaml::number(n, &fat))?;
                if n < 1.0 || n.fract() != 0.0 {
                    return Err(here(Error::at(
                        &fat,
                        format!("retake_above is a whole number of stacks, 1 or more, not {n}"),
                    )));
                }
                n as usize
            }
        };
        if families
            .iter()
            .any(|x: &crate::pick::Family| x.name == name)
        {
            return Err(here(Error::at(
                &fat,
                format!("the family {name} is declared twice"),
            )));
        }
        // One spelling of a value in a row: a token that names a value of
        // an axis is held in the form a row stores, as the rows a pick
        // reads are ([`crate::pick::Model::stored`]). The MP2RAGE family's
        // `UniformDenoised` is stored `Denoised`, and written as the
        // identity it never met a row the rules wrote.
        let over = f.blame(named(fm, "over", &fat))?;
        let as_stored = |of: &str, token: String| -> String {
            axes.iter()
                .find(|a| a.name == of)
                .and_then(|a| a.stored_of(&token))
                .map_or(token.clone(), str::to_string)
        };
        let canonical = canonical
            .into_iter()
            .map(|token| as_stored(&over, token))
            .collect();
        let when = (when.0.clone(), as_stored(&when.0, when.1));
        families.push(crate::pick::Family {
            name,
            when,
            over,
            ignoring,
            canonical,
            apart_without_canonical,
            retake_above,
        });
    }
    if let Some(p) = &borders.dixon_vs_plain
        && !families.iter().any(|x| x.name == p.family)
    {
        return Err(here(Error::at(
            format!("{at}.borders.dixon_vs_plain"),
            format!("{} is not a family this pick declares", p.family),
        )));
    }

    // Pack contract 9: which stacks of a role compete, and how a near tie is
    // decided. Refused in a pack that declares less, so an engine at 8,
    // which would pick without them, refuses the pack instead.
    let needs_9 = |key: &str| -> R<()> {
        if contract < 9 {
            return Err(here(Error::at(
                format!("{at}.{key}"),
                format!(
                    "{key} is pack contract 9's; this pack declares contract {contract}, \
                     and an engine of {contract} would pick without it"
                ),
            )));
        }
        Ok(())
    };
    let role_named = |r: &str, at: &str| -> R<String> {
        if roles.iter().any(|x| x == r) {
            return Ok(r.to_string());
        }
        Err(here(Error::at(
            at,
            format!(
                "{r} is not a role this pick picks for; it picks {}",
                roles.join(", ")
            ),
        )))
    };
    // A value as the stacks hold it: for an axis, one of its values, by its
    // identity, label or alias, as the axis stores it; for a field, as
    // written.
    let value_of = |of: &str, v: &str, at: &str| -> R<String> {
        let Some(axis) = axes.iter().find(|a| a.name == of) else {
            return Ok(v.to_string());
        };
        let i = axis.value_named(v).ok_or_else(|| {
            here(Error::at(
                at,
                format!(
                    "{v} is not a value of the axis {of}; it has {}",
                    axis.values
                        .iter()
                        .map(|x| x.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ))
        })?;
        Ok(axis.stored(i).to_string())
    };
    let values_of = |of: &str, v: &Value, at: &str| -> R<Vec<String>> {
        let list = f.blame(yaml::texts(v, at))?;
        if list.is_empty() {
            return Err(here(Error::at(at, "names no value")));
        }
        list.iter().map(|x| value_of(of, x, at)).collect()
    };
    let condition = |v: &Value, at: &str| -> R<crate::pick::Condition> {
        use crate::expr::NumOp;
        let cm = f.blame(yaml::obj(v, at))?;
        let of = f.blame(named(cm, "of", at))?;
        let said: Vec<&String> = cm.keys().filter(|k| k.as_str() != "of").collect();
        match said.as_slice() {
            [k] if k.as_str() == "any" => Ok(crate::pick::Condition::Holds {
                any: values_of(&of, &cm["any"], at)?,
                of,
            }),
            [k] if matches!(k.as_str(), "lt" | "le" | "gt" | "ge") => {
                Ok(crate::pick::Condition::Number {
                    op: NumOp::parse(k).expect("a comparison"),
                    value: f.blame(yaml::number(&cm[k.as_str()], at))?,
                    of,
                })
            }
            _ => Err(here(Error::at(
                at,
                "a condition is {of, any: [values]} or {of, lt | le | gt | ge: number}",
            ))),
        }
    };
    let mut candidates = BTreeMap::new();
    if let Some(v) = m.get("candidates") {
        needs_9("candidates")?;
        for (role, c) in f.blame(yaml::obj(v, &format!("{at}.candidates")))? {
            let cat = format!("{at}.candidates.{role}");
            let role = role_named(role, &cat)?;
            let cm = f.blame(yaml::obj(c, &cat))?;
            if let Some(k) = cm.keys().find(|k| !matches!(k.as_str(), "when" | "unless")) {
                return Err(here(Error::at(
                    &cat,
                    format!("{k} is not what a role's candidates say; they say when and unless"),
                )));
            }
            let list = |key: &str| -> R<Vec<crate::pick::Condition>> {
                match cm.get(key) {
                    None => Ok(Vec::new()),
                    Some(Value::Array(a)) => a
                        .iter()
                        .enumerate()
                        .map(|(i, x)| condition(x, &format!("{cat}.{key}[{i}]")))
                        .collect(),
                    Some(_) => Err(here(Error::at(
                        format!("{cat}.{key}"),
                        "is a list of conditions",
                    ))),
                }
            };
            let candidacy = crate::pick::Candidacy {
                when: list("when")?,
                unless: list("unless")?,
            };
            if candidacy.when.is_empty() && candidacy.unless.is_empty() {
                return Err(here(Error::at(
                    &cat,
                    "names no condition: a role every stack holding it competes for needs no entry",
                )));
            }
            candidates.insert(role, candidacy);
        }
    }
    let mut near_tie = Vec::new();
    if let Some(v) = m.get("near_tie") {
        needs_9("near_tie")?;
        let list = v
            .as_array()
            .ok_or_else(|| here(Error::at(format!("{at}.near_tie"), "is a list of steps")))?;
        if list.is_empty() {
            return Err(here(Error::at(
                format!("{at}.near_tie"),
                "names no step: a pick with no near-tie order leaves the key out",
            )));
        }
        for (i, step) in list.iter().enumerate() {
            let sat = format!("{at}.near_tie[{i}]");
            let sm = f.blame(yaml::obj(step, &sat))?;
            let of = f.blame(named(sm, "of", &sat))?;
            let mut step_roles = Vec::new();
            if let Some(r) = sm.get("roles") {
                for r in f.blame(yaml::texts(r, &sat))? {
                    step_roles.push(role_named(&r, &sat)?);
                }
            }
            let said: Vec<&String> = sm
                .keys()
                .filter(|k| !matches!(k.as_str(), "of" | "roles"))
                .collect();
            let rank = match said.as_slice() {
                [k] if k.as_str() == "prefer" => {
                    crate::pick::Rank::Prefer(values_of(&of, &sm["prefer"], &sat)?)
                }
                [k] if k.as_str() == "avoid" => {
                    crate::pick::Rank::Avoid(values_of(&of, &sm["avoid"], &sat)?)
                }
                [k] if k.as_str() == "lowest" && sm["lowest"] == Value::Bool(true) => {
                    crate::pick::Rank::Lowest
                }
                [k] if k.as_str() == "highest" && sm["highest"] == Value::Bool(true) => {
                    crate::pick::Rank::Highest
                }
                _ => {
                    return Err(here(Error::at(
                        &sat,
                        "a step is {of, prefer: [values]}, {of, avoid: [values]}, \
                         {of, lowest: true} or {of, highest: true}, with roles if it orders some",
                    )));
                }
            };
            near_tie.push(crate::pick::Order {
                of,
                roles: step_roles,
                rank,
            });
        }
    }

    Ok(Model {
        name,
        roles,
        components,
        penalty,
        borders,
        same_acquisition,
        families,
        candidates,
        near_tie,
        spellings: axes
            .iter()
            .map(|a| (a.name.clone(), a.spellings().into_iter().collect()))
            .filter(|(_, names): &(String, BTreeMap<String, String>)| !names.is_empty())
            .collect(),
        coarse: axes
            .iter()
            .filter_map(|coarse| {
                let fine = axes
                    .iter()
                    .find(|a| Some(a.name.as_str()) == coarse.coarse_of.as_deref())?;
                if coarse.multi || fine.multi {
                    return None;
                }
                let covers = coarse
                    .values
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| !v.covers.is_empty())
                    .map(|(i, v)| {
                        let words = v
                            .covers
                            .iter()
                            .filter_map(|id| fine.stored_of(id).map(str::to_string))
                            .collect();
                        (coarse.stored(i).to_string(), words)
                    })
                    .collect();
                Some(crate::pick::Coarse {
                    fine: fine.name.clone(),
                    coarse: coarse.name.clone(),
                    covers,
                })
            })
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// Passes (§7). A pass file declares a configured instance of a kind the engine
// provides. Nothing here is an algorithm; everything here is the numbers one
// runs on.

/// What a pass may name beyond the axes: record 53's session pass reads
/// flags, parsers and the ingested private elements as a rule does.
struct PassContext<'a> {
    ingest: &'a [crate::private::Ingest],
    flag_ix: &'a HashMap<String, usize>,
    parsers: &'a [ParserDef],
    parser_ix: &'a HashMap<String, usize>,
    contract: u32,
}

/// What a pass writes down about itself, the same for every kind.
fn load_emit(f: &File, m: &serde_json::Map<String, Value>, at: &str) -> R<Emit> {
    Ok(match m.get("emit") {
        None => Emit {
            evidence: true,
            review_below: 0.0,
            review_all_touched: false,
        },
        Some(e) => {
            let em = f.blame(yaml::obj(e, &format!("{at}.emit")))?;
            Emit {
                evidence: !matches!(em.get("evidence").and_then(|v| v.as_str()), Some("never")),
                review_below: match em.get("review_item_below") {
                    Some(v) => f.blame(yaml::number(v, &format!("{at}.emit.review_item_below")))?,
                    None => 0.0,
                },
                review_all_touched: em
                    .get("review_all_touched")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            }
        }
    })
}

fn load_pass(
    f: &File,
    axes: &[Axis],
    derived: &[Normalizer],
    buckets: &BTreeMap<String, Vec<String>>,
    regexes: &mut Vec<Regex>,
    ctx: &PassContext<'_>,
) -> R<Pass> {
    let m = f.blame(yaml::obj(&f.value, "pass"))?;
    let name = f.blame(yaml::text(yaml::get(m, "pass", "pass")?, "pass"))?;
    let at = format!("pass {name}");
    let kind_name = f.blame(yaml::text(yaml::get(m, "kind", &at)?, "kind"))?;
    let phase = match m.get("phase") {
        None => Phase::After,
        Some(p) => match f.blame(yaml::text(p, "phase"))?.as_str() {
            "before" => Phase::Before,
            "after" => Phase::After,
            other => {
                return Err(Error::at("phase", format!("before or after, not {other}"))
                    .in_file(&f.path, Some(&f.source)));
            }
        },
    };
    if kind_name == "session_context" {
        return load_session_pass(f, m, name, &at, phase, axes, derived, buckets, regexes, ctx);
    }

    let axis_ix = |n: &str, at: &str| -> R<usize> {
        axes.iter()
            .position(|a| a.name == n)
            .ok_or_else(|| Error::at(at, format!("no axis named {n}")))
    };
    // A pass runs where the rules have already run and only the fingerprint
    // and the decided axes are at hand, so its expressions may read those and
    // nothing else. A pack that names a flag here is refused with the line
    // rather than quietly reading false.
    let no_parsers: Vec<ParserDef> = Vec::new();
    let no_parser_ix: HashMap<String, usize> = HashMap::new();
    let mut compile_here = |body: &Value, at: &str, regexes: &mut Vec<Regex>| -> R<Expr> {
        let mut sc = Scope {
            derived,
            // A pass reads the reference corpus, which carries the
            // fingerprint's fields and none of the ingested private elements,
            // so a pass naming one is refused as no field rather than read
            // as empty.
            ingest: &[],
            axes,
            parsers: &no_parsers,
            parser_ix: &no_parser_ix,
            buckets,
            within: None,
            flags: None,
            regexes,
            deps: HashSet::new(),
        };
        compile(body, at, &mut sc)
    };

    let target = match m.get("target") {
        None => None,
        Some(t) => {
            let tm = f.blame(yaml::obj(t, &format!("{at}.target")))?;
            let w = yaml::get(tm, "when", &format!("{at}.target"))?;
            Some(f.blame(compile_here(w, &format!("{at}.target.when"), regexes))?)
        }
    };

    // --- the reference
    let r = f.blame(yaml::obj(yaml::get(m, "reference", &at)?, "reference"))?;
    let scope = f.blame(yaml::text(
        yaml::get(r, "scope", &format!("{at}.reference"))?,
        "reference.scope",
    ))?;
    let mut filter = Vec::new();
    if let Some(fl) = r.get("filter") {
        for (k, v) in f.blame(yaml::obj(fl, &format!("{at}.reference.filter")))? {
            let path = format!("{at}.reference.filter.{k}");
            let what = match axes.iter().position(|a| a.name == *k) {
                Some(i) => What::Axis(i),
                None => match resolve_field(derived, &[], k) {
                    Some(i) => What::Field(i),
                    None => {
                        return Err(Error::at(
                            path,
                            format!("{k} is neither an axis of this pack nor a field"),
                        )
                        .in_file(&f.path, Some(&f.source)));
                    }
                },
            };
            let mut cond = Cond {
                what,
                is: Vec::new(),
                not: Vec::new(),
                present: None,
            };
            match v {
                Value::Object(o) => {
                    if let Some(x) = o.get("is") {
                        cond.is = f.blame(yaml::texts(x, &path))?;
                    }
                    if let Some(x) = o.get("not") {
                        cond.not = f.blame(yaml::texts(x, &path))?;
                    }
                    if let Some(x) = o.get("present") {
                        cond.present = x.as_bool();
                    }
                }
                other => cond.is = f.blame(yaml::texts(other, &path))?,
            }
            filter.push(cond);
        }
    }
    let partition_by = match r.get("partition_by") {
        None => None,
        Some(v) => {
            let n = f.blame(yaml::text(v, &format!("{at}.reference.partition_by")))?;
            Some(f.blame(axis_ix(&n, &format!("{at}.reference.partition_by")))?)
        }
    };
    let reference = Reference {
        scope,
        filter,
        partition_by,
        fallback: matches!(r.get("fallback").and_then(|v| v.as_str()), Some("global")),
        fallback_when: match r.get("fallback_when") {
            Some(v) => f.blame(yaml::texts(v, &format!("{at}.reference.fallback_when")))?,
            None => Vec::new(),
        },
        fallback_except: match r.get("fallback_except") {
            Some(v) => f.blame(yaml::texts(v, &format!("{at}.reference.fallback_except")))?,
            None => Vec::new(),
        },
    };

    // --- what it writes down about itself
    let emit = load_emit(f, m, &at)?;

    let kind = match kind_name.as_str() {
        "nearest_neighbour_vote" => Kind::Vote(load_vote(
            f,
            m,
            &at,
            axes,
            derived,
            &mut compile_here,
            regexes,
        )?),
        other => {
            return Err(Error::at(
                "kind",
                format!(
                    "{other} is not a pass kind this engine provides; it has nearest_neighbour_vote and session_context"
                ),
            )
            .in_file(&f.path, Some(&f.source)));
        }
    };

    Ok(Pass {
        name,
        phase,
        kind,
        target,
        reference,
        emit,
    })
}

/// Record 53 S2: a `session_context` pass (`crate::session`). Its target
/// and its rules read what a rule reads (fields, flags, parsers, the
/// ingested private elements and the axes decided); a sibling's condition
/// reads the sibling's header alone, which the loader checks once the pack
/// exists ([`crate::session::check`]).
#[allow(clippy::too_many_arguments)]
fn load_session_pass(
    f: &File,
    m: &serde_json::Map<String, Value>,
    name: String,
    at: &str,
    phase: Phase,
    axes: &[Axis],
    derived: &[Normalizer],
    buckets: &BTreeMap<String, Vec<String>>,
    regexes: &mut Vec<Regex>,
    ctx: &PassContext<'_>,
) -> R<Pass> {
    let here = |e: Error| e.in_file(&f.path, Some(&f.source));
    if ctx.contract < 8 {
        return Err(here(Error::at(
            "kind",
            format!(
                "session_context is pack contract 8's; this pack declares contract {}, \
                 and an engine of {} would not know the pass",
                ctx.contract, ctx.contract
            ),
        )));
    }
    if phase != Phase::After {
        return Err(here(Error::at(
            "phase",
            "a session pass reads what the rules decided, so it runs after them",
        )));
    }
    let compile_full = |body: &Value, at: &str, regexes: &mut Vec<Regex>| -> R<Expr> {
        let mut sc = Scope {
            derived,
            ingest: ctx.ingest,
            axes,
            parsers: ctx.parsers,
            parser_ix: ctx.parser_ix,
            buckets,
            within: None,
            flags: Some(ctx.flag_ix),
            regexes,
            deps: HashSet::new(),
        };
        compile(body, at, &mut sc)
    };
    let target = match m.get("target") {
        None => None,
        Some(t) => {
            let tm = f.blame(yaml::obj(t, &format!("{at}.target")))?;
            let w = yaml::get(tm, "when", &format!("{at}.target"))?;
            Some(f.blame(compile_full(w, &format!("{at}.target.when"), regexes))?)
        }
    };

    let sat = format!("{at}.session");
    let sm = f.blame(yaml::obj(yaml::get(m, "session", at)?, &sat))?;
    let mut sibling_fields = Vec::new();
    for n in f.blame(yaml::texts(
        yaml::get(sm, "sibling_fields", &sat)?,
        &format!("{sat}.sibling_fields"),
    ))? {
        let i = resolve_field(derived, ctx.ingest, &n).ok_or_else(|| {
            here(Error::at(
                format!("{sat}.sibling_fields"),
                format!("{n} is not a field of this pack"),
            ))
        })?;
        if (crate::stack::FIELDS.len()..crate::stack::FIELDS.len() + derived.len()).contains(&i) {
            return Err(here(Error::at(
                format!("{sat}.sibling_fields"),
                format!(
                    "{n} is a text the pack derives; name the fields it is derived from, which a packet carries"
                ),
            )));
        }
        sibling_fields.push(i);
    }
    let replaces_at_most = f.blame(yaml::number(
        yaml::get(sm, "replaces_at_most", &sat)?,
        &format!("{sat}.replaces_at_most"),
    ))?;
    if !(0.0..=1.0).contains(&replaces_at_most) {
        return Err(here(Error::at(
            format!("{sat}.replaces_at_most"),
            "is a confidence, from 0 to 1",
        )));
    }

    let list = yaml::get(m, "rules", at)?
        .as_array()
        .ok_or_else(|| here(Error::at(format!("{at}.rules"), "is a list")))?;
    if list.is_empty() {
        return Err(here(Error::at(format!("{at}.rules"), "names no rule")));
    }
    let mut rules: Vec<crate::session::SessionRule> = Vec::new();
    for (i, item) in list.iter().enumerate() {
        let rat = format!("{at}.rules[{i}]");
        let rm = f.blame(yaml::obj(item, &rat))?;
        let rule = f.blame(yaml::text(yaml::get(rm, "rule", &rat)?, &rat))?;
        if rules.iter().any(|r| r.name == rule) {
            return Err(here(Error::at(&rat, format!("{rule} is declared twice"))));
        }
        let rat = format!("{at}.rules.{rule}");
        let when = match rm.get("when") {
            None => None,
            Some(w) => Some(f.blame(compile_full(w, &format!("{rat}.when"), regexes))?),
        };
        let bat = format!("{rat}.sibling");
        let bm = f.blame(yaml::obj(yaml::get(rm, "sibling", &rat)?, &bat))?;
        const SIBLING_KEYS: &[&str] = &[
            "series_number",
            "same",
            "same_frame_of_reference",
            "own_series",
            "when",
        ];
        for k in bm.keys() {
            if !SIBLING_KEYS.contains(&k.as_str()) {
                return Err(here(Error::at(
                    format!("{bat}.{k}"),
                    format!(
                        "is not a key of a sibling; those are {}",
                        SIBLING_KEYS.join(", ")
                    ),
                )));
            }
        }
        let series_number = match bm.get("series_number") {
            None => None,
            Some(v) => {
                let nat = format!("{bat}.series_number");
                let nm = f.blame(yaml::obj(v, &nat))?;
                let within = match nm.get("within") {
                    Some(w) => f.blame(yaml::number(w, &format!("{nat}.within")))?,
                    None => 0.0,
                };
                let family = match nm.get("family") {
                    None => Vec::new(),
                    Some(Value::Array(a)) => a
                        .iter()
                        .enumerate()
                        .map(|(j, x)| f.blame(yaml::number(x, &format!("{nat}.family[{j}]"))))
                        .collect::<R<Vec<f64>>>()?,
                    Some(x) => vec![f.blame(yaml::number(x, &format!("{nat}.family")))?],
                };
                if within < 0.0 || family.iter().any(|k| *k < 2.0) {
                    return Err(here(Error::at(
                        nat,
                        "within is zero or more, and a family is a number of 2 or more",
                    )));
                }
                Some(crate::session::SeriesNumber { within, family })
            }
        };
        let same = match bm.get("same") {
            None => Vec::new(),
            Some(v) => f
                .blame(yaml::texts(v, &format!("{bat}.same")))?
                .into_iter()
                .map(|n| {
                    field_index(&n).ok_or_else(|| {
                        here(Error::at(
                            format!("{bat}.same"),
                            format!("{n} is not a field of the fingerprint"),
                        ))
                    })
                })
                .collect::<R<Vec<usize>>>()?,
        };
        let flag = |k: &str| -> R<bool> {
            match bm.get(k) {
                None => Ok(false),
                Some(Value::Bool(b)) => Ok(*b),
                Some(_) => Err(here(Error::at(format!("{bat}.{k}"), "is true or false"))),
            }
        };
        let same_frame_of_reference = flag("same_frame_of_reference")?;
        let own_series = flag("own_series")?;
        let swhen = f.blame(compile_full(
            yaml::get(bm, "when", &bat)?,
            &format!("{bat}.when"),
            regexes,
        ))?;
        let mut read_axes = Vec::new();
        swhen.axes_read(&mut read_axes);
        if !read_axes.is_empty() {
            return Err(here(Error::at(
                format!("{bat}.when"),
                "reads an axis; a sibling is seen by its header alone, never by what was decided about it",
            )));
        }
        let require = match rm.get("require") {
            None => crate::session::Require::Some,
            Some(v) => match f.blame(yaml::text(v, &format!("{rat}.require")))?.as_str() {
                "some" => crate::session::Require::Some,
                "none" => crate::session::Require::None,
                other => {
                    return Err(here(Error::at(
                        format!("{rat}.require"),
                        format!("some or none, not {other}"),
                    )));
                }
            },
        };
        let mut sets = Vec::new();
        let sm = f.blame(yaml::obj(
            yaml::get(rm, "set", &rat)?,
            &format!("{rat}.set"),
        ))?;
        if sm.is_empty() {
            return Err(here(Error::at(format!("{rat}.set"), "sets no axis")));
        }
        for (axis, v) in sm {
            let sat = format!("{rat}.set.{axis}");
            let ai = axes
                .iter()
                .position(|a| a.name == *axis)
                .ok_or_else(|| here(Error::at(&sat, format!("no axis named {axis}"))))?;
            let a = &axes[ai];
            if a.phase != AxisPhase::Class {
                return Err(here(Error::at(
                    &sat,
                    format!("{axis} is decided after the passes, from what they decided"),
                )));
            }
            let ids = match v {
                Value::Null => Vec::new(),
                other => f.blame(yaml::texts(other, &sat))?,
            };
            if ids.len() > 1 && !a.multi {
                return Err(here(Error::at(&sat, format!("{axis} holds one value"))));
            }
            let mut stored = Vec::new();
            for id in ids {
                let vi = a.value_index(&id).ok_or_else(|| {
                    here(Error::at(&sat, format!("{id} is not a value of {axis}")))
                })?;
                stored.push(a.stored(vi).to_string());
            }
            sets.push((ai, stored));
        }
        let confidence = f.blame(yaml::number(
            yaml::get(rm, "confidence", &rat)?,
            &format!("{rat}.confidence"),
        ))?;
        if !(0.0..=1.0).contains(&confidence) {
            return Err(here(Error::at(
                format!("{rat}.confidence"),
                "is a confidence, from 0 to 1",
            )));
        }
        rules.push(crate::session::SessionRule {
            name: rule,
            when,
            sibling: crate::session::Sibling {
                series_number,
                same,
                same_frame_of_reference,
                own_series,
                when: swhen,
            },
            require,
            sets,
            confidence,
            why: f.blame(yaml::text(
                yaml::get(rm, "why", &rat)?,
                &format!("{rat}.why"),
            ))?,
            sources: match rm.get("sources") {
                Some(v) => f.blame(yaml::texts(v, &format!("{rat}.sources")))?,
                None => Vec::new(),
            },
        });
    }

    let scope = match m.get("reference") {
        None => "session".to_string(),
        Some(r) => {
            let rm = f.blame(yaml::obj(r, &format!("{at}.reference")))?;
            match rm.get("scope") {
                Some(v) => f.blame(yaml::text(v, &format!("{at}.reference.scope")))?,
                None => "session".to_string(),
            }
        }
    };
    Ok(Pass {
        name,
        phase,
        kind: Kind::Session(crate::session::Session {
            sibling_fields,
            replaces_at_most,
            rules,
        }),
        target,
        reference: Reference {
            scope,
            filter: Vec::new(),
            partition_by: None,
            fallback: false,
            fallback_when: Vec::new(),
            fallback_except: Vec::new(),
        },
        emit: load_emit(f, m, at)?,
    })
}

fn load_vote(
    f: &File,
    m: &serde_json::Map<String, Value>,
    at: &str,
    axes: &[Axis],
    derived: &[Normalizer],
    compile_here: &mut impl FnMut(&Value, &str, &mut Vec<Regex>) -> R<Expr>,
    regexes: &mut Vec<Regex>,
) -> R<Vote> {
    // --- the key: which fields, and how a value is binned
    let mut dims: Vec<KeyDim> = Vec::new();
    for (n, spec) in f.blame(yaml::obj(yaml::get(m, "key", at)?, "key"))? {
        let path = format!("{at}.key.{n}");
        let s = f.blame(yaml::obj(spec, &path))?;
        let field = resolve_field(derived, &[], n)
            .ok_or_else(|| Error::at(&path, format!("no field named {n}")))
            .map_err(|e| e.in_file(&f.path, Some(&f.source)))?;
        let half_even = match s.get("rounding") {
            None => false,
            Some(r) => match f.blame(yaml::text(r, &path))?.as_str() {
                "half_even" => true,
                "half_away" => false,
                other => {
                    return Err(Error::at(
                        format!("{path}.rounding"),
                        format!("half_even or half_away, not {other}"),
                    )
                    .in_file(&f.path, Some(&f.source)));
                }
            },
        };
        let zero_absent = match s.get("zero") {
            None => false,
            Some(z) => match f.blame(yaml::text(z, &path))?.as_str() {
                "absent" => true,
                "a_value" => false,
                other => {
                    return Err(Error::at(
                        format!("{path}.zero"),
                        format!("absent or a_value, not {other}"),
                    )
                    .in_file(&f.path, Some(&f.source)));
                }
            },
        };
        dims.push(KeyDim {
            name: n.clone(),
            field,
            round: s
                .get("round")
                .map(|x| f.blame(yaml::number(x, &path)))
                .transpose()?,
            ceil: s
                .get("ceil")
                .map(|x| f.blame(yaml::number(x, &path)))
                .transpose()?,
            half_even,
            zero_absent,
        });
    }
    if dims.is_empty() || dims.len() > 5 {
        return Err(Error::at(
            format!("{at}.key"),
            format!(
                "a vote is binned on one to five dimensions, not {}",
                dims.len()
            ),
        )
        .in_file(&f.path, Some(&f.source)));
    }
    let dim_ix = |n: &str, at: &str| -> R<usize> {
        dims.iter()
            .position(|d| d.name == n)
            .ok_or_else(|| Error::at(at, format!("no key dimension named {n}")))
    };

    // --- how far the search goes when the bin is empty
    let w = f.blame(yaml::obj(yaml::get(m, "widen", at)?, "widen"))?;
    let max_distance = f.blame(yaml::number(
        yaml::get(w, "max_distance", &format!("{at}.widen"))?,
        "widen.max_distance",
    ))? as i64;
    let mut pairs = Vec::new();
    if let Some(ps) = w.get("pairs") {
        for (i, pair) in f
            .blame(yaml::arr(ps, &format!("{at}.widen.pairs")))?
            .iter()
            .enumerate()
        {
            let path = format!("{at}.widen.pairs[{i}]");
            let two = f.blame(yaml::texts(pair, &path))?;
            if two.len() != 2 {
                return Err(
                    Error::at(&path, "a pair is two dimensions").in_file(&f.path, Some(&f.source))
                );
            }
            pairs.push((
                f.blame(dim_ix(&two[0], &path))?,
                f.blame(dim_ix(&two[1], &path))?,
            ));
        }
    }
    let mut relaxed = None;
    if let Some(rs) = w.get("relaxed")
        && let Some(first) = f
            .blame(yaml::arr(rs, &format!("{at}.widen.relaxed")))?
            .first()
    {
        let path = format!("{at}.widen.relaxed[0]");
        let rm = f.blame(yaml::obj(first, &path))?;
        let anchor = f.blame(yaml::text(yaml::get(rm, "requires", &path)?, &path))?;
        let vary = f.blame(yaml::obj(yaml::get(rm, "vary", &path)?, &path))?;
        let spans: Vec<(&String, f64)> = vary
            .iter()
            .map(|(k, v)| f.blame(yaml::number(v, &path)).map(|n| (k, n)))
            .collect::<R<_>>()?;
        if spans.len() != 2 || *spans[0].0 != anchor {
            return Err(
                Error::at(&path, format!("vary names two dimensions, {anchor} first"))
                    .in_file(&f.path, Some(&f.source)),
            );
        }
        relaxed = Some(Relaxed {
            requires: f.blame(dim_ix(spans[0].0, &path))?,
            requires_span: spans[0].1 as i64,
            other: f.blame(dim_ix(spans[1].0, &path))?,
            other_span: spans[1].1 as i64,
            method: match rm.get("method") {
                Some(v) => f.blame(yaml::text(v, &path))?,
                None => "expanded_relaxed".to_string(),
            },
        });
    }

    // --- what the vote is about, and when the winner is written
    let d = f.blame(yaml::obj(yaml::get(m, "decide", at)?, "decide"))?;
    let axis_ix = |n: &str, at: &str| -> R<usize> {
        axes.iter()
            .position(|a| a.name == n)
            .ok_or_else(|| Error::at(at, format!("no axis named {n}")))
    };
    let named = |key: &str| -> R<Vec<usize>> {
        let path = format!("{at}.decide.{key}");
        f.blame(yaml::texts(yaml::get(d, key, &path)?, &path))?
            .iter()
            .map(|n| f.blame(axis_ix(n, &path)))
            .collect()
    };
    let vote_on = named("vote_on")?;
    if vote_on.len() > crate::pass::MAX_VOTE_AXES {
        return Err(Error::at(
            format!("{at}.decide.vote_on"),
            format!(
                "a vote is about at most {} axes, not {}",
                crate::pass::MAX_VOTE_AXES,
                vote_on.len()
            ),
        )
        .in_file(&f.path, Some(&f.source)));
    }
    for a in &vote_on {
        if axes[*a].values.len() >= u16::MAX as usize {
            return Err(Error::at(
                format!("{at}.decide.vote_on"),
                format!("{} has too many values to vote on", axes[*a].name),
            )
            .in_file(&f.path, Some(&f.source)));
        }
    }
    let writes = named("writes")?;
    for a in &writes {
        if !vote_on.contains(a) {
            return Err(Error::at(
                format!("{at}.decide.writes"),
                format!(
                    "{} is written but not voted on; a pass writes what it decided",
                    axes[*a].name
                ),
            )
            .in_file(&f.path, Some(&f.source)));
        }
    }
    let on_tie = match d.get("on_tie") {
        None => OnTie::Nothing,
        Some(v) => match f
            .blame(yaml::text(v, &format!("{at}.decide.on_tie")))?
            .as_str()
        {
            "none" => OnTie::Nothing,
            "first_seen" => OnTie::FirstSeen,
            other => {
                return Err(Error::at(
                    format!("{at}.decide.on_tie"),
                    format!("none or first_seen, not {other}"),
                )
                .in_file(&f.path, Some(&f.source)));
            }
        },
    };
    let write_when = match d.get("write_when") {
        None => Vec::new(),
        Some(v) => {
            let wm = f.blame(yaml::obj(v, &format!("{at}.decide.write_when")))?;
            match wm.get("missing_or") {
                Some(x) => f.blame(yaml::texts(x, &format!("{at}.decide.write_when")))?,
                None => Vec::new(),
            }
        }
    };

    // --- the compatibility filter, which is what makes this kind offer a
    // second subject: its rules judge the candidate, not the stack.
    let c = f.blame(yaml::obj(
        yaml::get(m, "compatibility", at)?,
        "compatibility",
    ))?;
    let path = format!("{at}.compatibility");
    let subject = f.blame(yaml::obj(yaml::get(c, "subject", &path)?, &path))?;
    let sf = f.blame(yaml::text(
        yaml::get(subject, "text", &path)?,
        &format!("{path}.subject.text"),
    ))?;
    let subject_field = resolve_field(derived, &[], &sf)
        .ok_or_else(|| Error::at(&path, format!("no field named {sf}")))
        .map_err(|e| e.in_file(&f.path, Some(&f.source)))?;
    let subject_case = match subject.get("case") {
        None => Case::Raw,
        Some(v) => Case::parse(&f.blame(yaml::text(v, &path))?).ok_or_else(|| {
            Error::at(&path, "case is raw, lower or upper").in_file(&f.path, Some(&f.source))
        })?,
    };
    let default_family = match c.get("default_family") {
        Some(v) => f.blame(yaml::text(v, &path))?,
        None => "OTHER".to_string(),
    };
    let mut family_of = HashMap::new();
    if let Some(fo) = c.get("family_of") {
        for (k, v) in f.blame(yaml::obj(fo, &format!("{path}.family_of")))? {
            family_of.insert(k.clone(), f.blame(yaml::text(v, &path))?);
        }
    }
    let mut rules = Vec::new();
    for (i, rv) in f
        .blame(yaml::arr(
            yaml::get(c, "rules", &path)?,
            &format!("{path}.rules"),
        ))?
        .iter()
        .enumerate()
    {
        let rp = format!("{path}.rules[{i}]");
        let rm = f.blame(yaml::obj(rv, &rp))?;
        rules.push(CompatRule {
            when: compile_here(yaml::get(rm, "when", &rp)?, &format!("{rp}.when"), regexes)?,
            allow: compile_here(
                yaml::get(rm, "allow", &rp)?,
                &format!("{rp}.allow"),
                regexes,
            )?,
        });
    }

    // Which of the voted axes the filter judges. Declared, never guessed: a
    // family table names values, and two axes can both have a value called
    // SWI, so guessing picks the wrong one and every verdict after it is
    // judged against the wrong vocabulary.
    let judged = f.blame(yaml::text(
        yaml::get(c, "judges", &path)?,
        &format!("{path}.judges"),
    ))?;
    let judged_axis = f.blame(axis_ix(&judged, &format!("{path}.judges")))?;
    let compat_axis = vote_on
        .iter()
        .position(|a| *a == judged_axis)
        .ok_or_else(|| {
            Error::at(
                format!("{path}.judges"),
                format!("{judged} is not one of the axes this pass votes on"),
            )
        })
        .map_err(|e| e.in_file(&f.path, Some(&f.source)))?;

    Ok(Vote {
        dims,
        max_distance,
        pairs,
        relaxed,
        min_matches: f.blame(yaml::number(
            yaml::get(d, "min_matches", &format!("{at}.decide"))?,
            "decide.min_matches",
        ))? as usize,
        on_tie,
        vote_on,
        writes,
        write_when,
        compat: Compat {
            subject_field,
            subject_case,
            default_family,
            family_of,
            rules,
        },
        compat_axis,
    })
}
