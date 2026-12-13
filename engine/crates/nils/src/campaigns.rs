// SPDX-License-Identifier: AGPL-3.0-only

//! Campaigns and label sets at the door and the keyboard (record 42 S5, S6
//! and S7). The mechanism is the registry's (`nils_registry::campaign`,
//! `nils_registry::labels`); what lives here is what a door and a verb add
//! to it: freezing a selection into the item list, the verified author of
//! an answer and a close, the files of a label set with their digest, and
//! the grants of R7, `campaigns:see` and `campaigns:work`, since a rater is
//! not a reviewer of the whole queue.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use nils_ask::ast::Grain;
use nils_registry::campaign::{self, Close, Given, Items, New, ReviewQuery, Role};
use nils_registry::home::Home;
use nils_registry::labels::{self, DecisionQuery, Label, LabelSet, NewSet, Of};
use nils_registry::schema::Type;
use nils_registry::{Param, Registry, Store};
use serde_json::{Value, json};

use crate::grants::{Detail, Need};
use crate::serve::{Caller, Doors, Reply, json_body};
use crate::{Exit, fail, usage};

// ------------------------------------------------------------ the doors

/// The doors this module answers, for the capabilities.
pub(crate) const DOORS: &[&str] = &[
    "GET /api/campaigns",
    "POST /api/campaigns",
    "GET /api/campaigns/{id}",
    "GET /api/campaigns/{id}/answers",
    "GET /api/campaigns/{id}/items/{item}/candidates",
    "POST /api/campaigns/{id}/claim",
    "POST /api/campaigns/{id}/assignments/{assignment}/answer",
    "POST /api/campaigns/{id}/assignments/{assignment}/release",
    "POST /api/campaigns/{id}/assignments/{assignment}/renew",
    "POST /api/campaigns/{id}/items/{item}/metric",
    "POST /api/campaigns/{id}/close",
    "POST /api/campaigns/{id}/export",
    "GET /api/label-sets",
    "POST /api/label-sets",
    "POST /api/label-sets/register",
    "GET /api/label-sets/{id}",
    "POST /api/decisions/commit",
    "GET /api/stacks/{stack}/why",
    "GET /api/stacks/{stack}/header",
    "GET /api/campaigns/{id}/items/{item}/why",
    "GET /api/campaigns/{id}/items/{item}/header",
    "POST /api/campaigns/{id}/items/{item}/derive",
    "GET /api/campaigns/{id}/combinations",
    "GET /api/campaigns/{id}/batches",
    "POST /api/campaigns/{id}/batches/{batch}/accept",
    "GET /api/campaigns/{id}/stats",
    // record 55, ruling 35 (d): a campaign's results for its maker
    "GET /api/campaigns/{id}/results",
    "GET /api/campaigns/{id}/suggestions",
    "POST /api/campaigns/{id}/suggestions",
    "GET /api/campaigns/{id}/gallery",
    "POST /api/campaigns/{id}/gallery/accept",
    "GET /api/campaigns/{id}/mine",
    "POST /api/campaigns/{id}/answers/{answer}/amend",
    // record 58 P1, amended 2026-12-12: a rater's reasons attached once
    "POST /api/campaigns/{id}/answers/{answer}/reasons",
    "POST /api/campaigns/{id}/raters",
    // 2026-11-05: the share of a batch read one by one, as `nils campaign
    // hold-back` sets it
    "POST /api/campaigns/{id}/hold-back",
    // 2026-11-06: fewer axes asked, the rest derived, as `nils campaign
    // requestion` moves them
    "POST /api/campaigns/{id}/requestion",
    "GET /api/campaigns/{id}/ab",
    "GET /api/campaigns/{id}/ab/decisions",
    "GET /api/campaigns/{id}/items/{item}/ab",
    "POST /api/campaigns/{id}/answers/{answer}/cause",
    "GET /api/campaigns/{id}/items/{item}/pair",
    "GET /api/campaigns/{id}/pair",
    "GET /api/campaigns/{id}/pair/values",
    "GET /api/campaigns/{id}/items/{item}/anchored",
    "GET /api/campaigns/{id}/anchored",
    "GET /api/campaigns/{id}/anchored/values",
    // record 55 H3, job type 3: what a check would make, and its item
    "POST /api/campaigns/preview",
    "GET /api/campaigns/{id}/items/{item}/check",
    "GET /api/certificates",
    "POST /api/certificates",
    "POST /api/certificates/{id}/unseal",
];

/// What each door needs, read by `serve::door` like every other door's.
pub(crate) fn door(method: &str, segs: &[&str]) -> Option<(Need, Detail)> {
    use Detail::Plain;
    Some(match (method, segs) {
        ("GET", ["api", "campaigns"])
        | ("GET", ["api", "campaigns", _])
        | (
            "GET",
            [
                "api",
                "campaigns",
                _,
                "answers" | "batches" | "stats" | "combinations" | "suggestions" | "gallery"
                | "mine" | "ab" | "pair" | "anchored" | "results",
            ],
        )
        | (
            "GET",
            [
                "api",
                "campaigns",
                _,
                "items",
                _,
                "candidates" | "why" | "header" | "ab" | "pair" | "anchored" | "check",
            ],
        )
        | ("GET", ["api", "campaigns", _, "ab", "decisions"])
        | ("GET", ["api", "campaigns", _, "pair" | "anchored", "values"]) => {
            (Need::One("campaigns:see"), Plain)
        }
        // record 48, the reference read by judges: the cause of an axis of
        // one's own answer on an A/B item
        ("POST", ["api", "campaigns", _, "answers", _, "cause"]) => {
            (Need::One("campaigns:work"), Plain)
        }
        // record 48: what the pack derives from a partial answer, a reading
        // that takes a body and writes nothing
        ("POST", ["api", "campaigns", _, "items", _, "derive"]) => {
            (Need::One("campaigns:see"), Plain)
        }
        // record 48: why one stack was judged so, one line per axis, is a
        // review reading, as the explanation is
        ("GET", ["api", "stacks", _, "why" | "header"]) => (Need::One("review:see"), Plain),
        ("POST", ["api", "campaigns", _, "batches", _, "accept"])
        | ("POST", ["api", "campaigns", _, "gallery", "accept"]) => {
            (Need::One("campaigns:work"), Plain)
        }
        // record 48, after the first gold campaign: a rater corrects their
        // own answer; the raters of an open campaign are its maker's to
        // change, or a reviewer's, which the door checks beside the grant
        ("POST", ["api", "campaigns", _, "answers", _, "amend" | "reasons"])
        | ("POST", ["api", "campaigns", _, "raters" | "hold-back" | "requestion"]) => {
            (Need::One("campaigns:work"), Plain)
        }
        // record 50 R3: suggestions from outside are the campaign's maker's
        // to bring, or a reviewer's
        ("POST", ["api", "campaigns", _, "suggestions"]) => (Need::One("campaigns:work"), Plain),
        // record 48 R2: a certificate and the unseal are the model
        // registry's acts
        ("GET", ["api", "certificates"]) => (Need::One("models:see"), Plain),
        ("POST", ["api", "certificates"]) | ("POST", ["api", "certificates", _, "unseal"]) => {
            (Need::One("models:work"), Plain)
        }
        // record 55 H3: a check's preview writes nothing; making a check
        // and its preview need pipelines:see beside, checked at the door
        ("POST", ["api", "campaigns"])
        | ("POST", ["api", "campaigns", "preview"])
        | ("POST", ["api", "campaigns", _, "claim" | "export"])
        | (
            "POST",
            [
                "api",
                "campaigns",
                _,
                "assignments",
                _,
                "answer" | "release" | "renew",
            ],
        )
        | ("POST", ["api", "campaigns", _, "items", _, "metric"]) => {
            (Need::One("campaigns:work"), Plain)
        }
        // closing writes decisions into the registry, which is a
        // reviewer's act as well as the campaign's
        ("POST", ["api", "campaigns", _, "close"]) => {
            (Need::Both("campaigns:work", "review:work"), Plain)
        }
        ("GET", ["api", "label-sets"]) | ("GET", ["api", "label-sets", _]) => {
            (Need::AnyOf(&["campaigns:see", "review:see"]), Plain)
        }
        ("POST", ["api", "label-sets"]) => (Need::AnyOf(&["campaigns:work", "review:work"]), Plain),
        // record 55 E6: a set made outside the engine, which a model's card
        // then names as what it was trained on
        ("POST", ["api", "label-sets", "register"]) => (Need::One("models:work"), Plain),
        ("POST", ["api", "decisions", "commit"]) => (Need::One("review:work"), Plain),
        _ => return None,
    })
}

/// The policy rows of these doors: door, writes, idempotent, cost, cap, and
/// the two labels.
pub(crate) const POLICY: &[(&str, bool, bool, &str, &str, &str, &str)] = &[
    (
        "GET /api/campaigns",
        false,
        false,
        "bounded",
        "every campaign",
        "Listing campaigns",
        "Listed campaigns",
    ),
    (
        "POST /api/campaigns",
        true,
        false,
        "bounded",
        "one campaign",
        "Making a campaign",
        "Made a campaign",
    ),
    (
        "GET /api/campaigns/{id}",
        false,
        false,
        "bounded",
        "one campaign and its items",
        "Reading a campaign",
        "Read a campaign",
    ),
    (
        "GET /api/campaigns/{id}/answers",
        false,
        false,
        "bounded",
        "every answer",
        "Reading a campaign's answers",
        "Read a campaign's answers",
    ),
    (
        "GET /api/campaigns/{id}/items/{item}/candidates",
        false,
        false,
        "bounded",
        "one session's stacks",
        "Reading a session's candidates",
        "Read a session's candidates",
    ),
    (
        "POST /api/campaigns/{id}/claim",
        true,
        false,
        "free",
        "one item",
        "Claiming an item",
        "Claimed an item",
    ),
    (
        "POST /api/campaigns/{id}/assignments/{assignment}/answer",
        true,
        false,
        "free",
        "one answer",
        "Answering",
        "Answered",
    ),
    (
        "POST /api/campaigns/{id}/assignments/{assignment}/release",
        true,
        true,
        "free",
        "one assignment",
        "Giving an item back",
        "Gave an item back",
    ),
    (
        "POST /api/campaigns/{id}/assignments/{assignment}/renew",
        true,
        false,
        "free",
        "one lease",
        "Renewing a lease",
        "Renewed a lease",
    ),
    (
        "POST /api/campaigns/{id}/items/{item}/metric",
        true,
        false,
        "free",
        "one item",
        "Posting a metric",
        "Posted a metric",
    ),
    (
        "POST /api/campaigns/{id}/close",
        true,
        false,
        "bounded",
        "one report",
        "Closing a campaign",
        "Closed a campaign",
    ),
    (
        "POST /api/campaigns/{id}/export",
        true,
        false,
        "bounded",
        "one label set",
        "Exporting a campaign's labels",
        "Exported a campaign's labels",
    ),
    (
        "GET /api/label-sets",
        false,
        false,
        "bounded",
        "every label set",
        "Listing label sets",
        "Listed label sets",
    ),
    (
        "POST /api/label-sets",
        true,
        false,
        "bounded",
        "one label set",
        "Exporting labels",
        "Exported labels",
    ),
    (
        "POST /api/label-sets/register",
        true,
        false,
        "bounded",
        "one label set",
        "Registering a label set made outside",
        "Registered a label set made outside",
    ),
    (
        "GET /api/label-sets/{id}",
        false,
        false,
        "bounded",
        "one label set with its files",
        "Reading a label set",
        "Read a label set",
    ),
    (
        "POST /api/decisions/commit",
        true,
        false,
        "bounded",
        "the decisions committed, of a run or a dataset when named",
        "Committing staged decisions",
        "Committed staged decisions",
    ),
    (
        "GET /api/stacks/{stack}/why",
        false,
        false,
        "free",
        "one line per axis",
        "Reading why a stack was judged so",
        "Read why a stack was judged so",
    ),
    (
        "GET /api/stacks/{stack}/header",
        false,
        false,
        "free",
        "one stack's header facts",
        "Reading a stack's header facts",
        "Read a stack's header facts",
    ),
    (
        "GET /api/campaigns/{id}/items/{item}/why",
        false,
        false,
        "free",
        "one line per axis",
        "Reading an item's evidence",
        "Read an item's evidence",
    ),
    (
        "GET /api/campaigns/{id}/items/{item}/header",
        false,
        false,
        "free",
        "one instance's stored header",
        "Reading an item's header",
        "Read an item's header",
    ),
    (
        "POST /api/campaigns/{id}/items/{item}/derive",
        false,
        true,
        "free",
        "one answer's derived axes",
        "Deriving axes from an answer",
        "Derived axes from an answer",
    ),
    (
        "GET /api/campaigns/{id}/combinations",
        false,
        false,
        "bounded",
        "the registry's classifications, counted once",
        "Counting the combinations of a question's axes",
        "Counted the combinations of a question's axes",
    ),
    (
        "GET /api/campaigns/{id}/batches",
        false,
        false,
        "bounded",
        "every batch of the items open to the caller",
        "Listing batches of like stacks",
        "Listed batches of like stacks",
    ),
    (
        "POST /api/campaigns/{id}/batches/{batch}/accept",
        true,
        false,
        "bounded",
        "one answer per item accepted",
        "Accepting a batch",
        "Accepted a batch",
    ),
    (
        "GET /api/campaigns/{id}/stats",
        false,
        false,
        "bounded",
        "counts and times per rater",
        "Reading how fast a campaign is read",
        "Read how fast a campaign is read",
    ),
    (
        "GET /api/campaigns/{id}/results",
        false,
        false,
        "bounded",
        "every item and answer of one campaign",
        "Reading a campaign's results",
        "Read a campaign's results",
    ),
    (
        "GET /api/campaigns/{id}/suggestions",
        false,
        false,
        "bounded",
        "every suggestion the campaign carries",
        "Reading a campaign's suggestions",
        "Read a campaign's suggestions",
    ),
    (
        "POST /api/campaigns/{id}/suggestions",
        true,
        true,
        "bounded",
        "one suggestion per item and author",
        "Bringing suggestions into a campaign",
        "Brought suggestions into a campaign",
    ),
    (
        "GET /api/campaigns/{id}/gallery",
        false,
        false,
        "bounded",
        "two hundred items",
        "Reading a gallery of items",
        "Read a gallery of items",
    ),
    (
        "POST /api/campaigns/{id}/gallery/accept",
        true,
        false,
        "bounded",
        "one answer per item accepted",
        "Accepting a gallery",
        "Accepted a gallery",
    ),
    (
        "GET /api/campaigns/{id}/mine",
        false,
        false,
        "bounded",
        "a thousand answers",
        "Reading one's own answers",
        "Read one's own answers",
    ),
    (
        "POST /api/campaigns/{id}/answers/{answer}/amend",
        true,
        false,
        "bounded",
        "one answer corrected",
        "Correcting an answer",
        "Corrected an answer",
    ),
    (
        "POST /api/campaigns/{id}/answers/{answer}/reasons",
        true,
        false,
        "free",
        "one answer's reasons",
        "Attaching reasons to an answer",
        "Attached reasons to an answer",
    ),
    (
        "POST /api/campaigns/{id}/raters",
        true,
        true,
        "bounded",
        "the raters of one campaign",
        "Changing a campaign's raters",
        "Changed a campaign's raters",
    ),
    (
        "POST /api/campaigns/{id}/hold-back",
        true,
        true,
        "free",
        "one campaign",
        "Setting how much of a batch is read one by one",
        "Set how much of a batch is read one by one",
    ),
    (
        "POST /api/campaigns/{id}/requestion",
        true,
        true,
        "bounded",
        "every item and answer of one campaign",
        "Asking fewer axes in a campaign",
        "Asked fewer axes in a campaign",
    ),
    (
        "GET /api/campaigns/{id}/ab",
        false,
        false,
        "bounded",
        "counts per axis and choice",
        "Reading how an A/B campaign goes",
        "Read how an A/B campaign goes",
    ),
    (
        "GET /api/campaigns/{id}/ab/decisions",
        false,
        false,
        "bounded",
        "one row per answer and axis",
        "Reading an A/B campaign's decisions",
        "Read an A/B campaign's decisions",
    ),
    (
        "GET /api/campaigns/{id}/items/{item}/ab",
        false,
        false,
        "free",
        "one item's candidates",
        "Reading an item's candidates",
        "Read an item's candidates",
    ),
    (
        "POST /api/campaigns/{id}/answers/{answer}/cause",
        true,
        false,
        "free",
        "one cause",
        "Giving a cause",
        "Gave a cause",
    ),
    (
        "POST /api/campaigns/preview",
        false,
        true,
        "bounded",
        "50,000 items counted",
        "Previewing a check",
        "Previewed a check",
    ),
    (
        "GET /api/campaigns/{id}/items/{item}/check",
        false,
        false,
        "bounded",
        "one item and 2,000 parts",
        "Reading a check's item",
        "Read a check's item",
    ),
    (
        "GET /api/certificates",
        false,
        false,
        "bounded",
        "every certificate",
        "Listing certificates",
        "Listed certificates",
    ),
    (
        "POST /api/certificates",
        true,
        false,
        "free",
        "one certificate",
        "Recording a certificate",
        "Recorded a certificate",
    ),
    (
        "POST /api/certificates/{id}/unseal",
        true,
        true,
        "bounded",
        "one sample unsealed",
        "Unsealing a certified sample",
        "Unsealed a certified sample",
    ),
];

/// The items a claim names as coming next (record 48, the post-contrast
/// reading), each with its place and the stacks a reader shows for it, so
/// the page warms their pictures while the item claimed is read: the
/// item's stack, or an anchored item's panels in their order, or a pair's
/// left then right. Nothing else of them: no role, no side, no value, and
/// a rater may open those pictures already through the campaign.
pub(crate) fn ahead_of(store: &mut Store, ahead: &[(i64, Option<i64>)]) -> Result<Value, Reply> {
    if ahead.is_empty() {
        return Ok(json!([]));
    }
    let ids = ahead
        .iter()
        .map(|(i, _)| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut position: HashMap<i64, i64> = HashMap::new();
    let sql = format!(
        "SELECT id, position FROM {} WHERE id IN ({ids})",
        store.qualified("campaign_item")
    );
    for r in store.query(&sql, &[])? {
        position.insert(r.int(0)?, r.int(1)?);
    }
    let mut shown: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let sql = format!(
        "SELECT item_id, stack_id FROM {} WHERE item_id IN ({ids}) ORDER BY item_id, panel",
        store.qualified("campaign_anchor_panel")
    );
    for r in store.query(&sql, &[])? {
        shown.entry(r.int(0)?).or_default().push(r.int(1)?);
    }
    // left sorts before right
    let sql = format!(
        "SELECT item_id, stack_id FROM {} WHERE item_id IN ({ids}) ORDER BY item_id, side",
        store.qualified("campaign_pair_side")
    );
    for r in store.query(&sql, &[])? {
        shown.entry(r.int(0)?).or_default().push(r.int(1)?);
    }
    // record 55 H3: a check's panels, the made-on scan first, and the
    // result's layer on each
    let mut layers: BTreeMap<i64, Vec<Value>> = BTreeMap::new();
    for (item, (stacks, its)) in crate::checks::ahead_stacks(store, &ids)? {
        shown.entry(item).or_default().extend(stacks);
        layers.insert(item, its);
    }
    Ok(Value::Array(
        ahead
            .iter()
            .map(|(item, stack)| {
                let stacks = match (stack, shown.get(item)) {
                    (Some(s), _) => vec![*s],
                    (None, Some(panels)) => panels.clone(),
                    (None, None) => Vec::new(),
                };
                let mut v = json!({"item": item, "position": position.get(item), "stacks": stacks});
                if let Some(l) = layers.get(item) {
                    v["layers"] = json!(l);
                }
                v
            })
            .collect(),
    ))
}

pub(crate) fn campaign_err(e: campaign::Error) -> Reply {
    match e {
        campaign::Error::Store(s) => Reply::error(500, s.to_string()),
        campaign::Error::Invalid(m) => Reply::error(400, m),
        campaign::Error::NotFound(m) => Reply::error(404, m),
        campaign::Error::Refused(m) => Reply::error(409, m),
        campaign::Error::Forbidden(m) => Reply::error(403, m),
    }
}

fn labels_err(e: labels::Error) -> Reply {
    match e {
        labels::Error::Store(s) => Reply::error(500, s.to_string()),
        labels::Error::Invalid(m) => Reply::error(400, m),
        labels::Error::NotFound(m) => Reply::error(404, m),
        labels::Error::Refused(m) => Reply::error(409, m),
    }
}

/// The author kind of the caller's verified actor, as `apply` takes it.
fn kind_of(caller: &Caller) -> &str {
    crate::serve::author_of(caller).0
}

/// The doors under `/api/campaigns` and `/api/label-sets`, or nothing when
/// the path is not one of them. The grants were checked by the table.
#[allow(clippy::too_many_arguments)]
pub(crate) fn route(
    doors: &Doors,
    registry: &mut Registry,
    ask: &mut crate::ask_doors::AskState,
    caller: &Caller,
    method: &str,
    segs: &[&str],
    query: &HashMap<String, String>,
    body: &str,
) -> Option<Result<Reply, Reply>> {
    if !matches!(
        segs,
        ["api", "campaigns", ..]
            | ["api", "label-sets", ..]
            | ["api", "decisions", "commit"]
            | ["api", "stacks", _, "why" | "header"]
            | ["api", "certificates", ..]
    ) {
        return None;
    }
    let get = method == "GET";
    let post = method == "POST";
    let principal = caller.principal.as_str();
    let now = nils_registry::time::now_iso();
    let id_of = |s: &str| -> Result<i64, Reply> {
        s.parse::<i64>()
            .map_err(|_| Reply::error(404, format!("{s} is not an id")))
    };
    Some((|| -> Result<Reply, Reply> {
        // record 48: a campaign's doors reach a campaign of the caller's own,
        // unless the caller reads every campaign; one that is not theirs is
        // answered as one that does not exist
        if let ["api", "campaigns", which, ..] = segs
            && !(post && segs.len() == 3 && *which == "preview")
            && !oversees(caller)
        {
            let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
            if !own(registry.store(), caller, &c)? {
                return Err(Reply::error(404, format!("no campaign {which}")));
            }
        }
        // pair mode and anchored reading: an item is read from its
        // pictures alone, so every door that would show a stack's file, its
        // header, the rules' values or a suggestion refuses such a campaign
        if let ["api", "campaigns", which, rest @ ..] = segs
            && crate::pair::shows_more(rest)
        {
            let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
            if nils_registry::pair::is_pair(&c) || nils_registry::anchored::is_anchored(&c) {
                return Err(crate::pair::refusal(&c));
            }
        }
        match segs {
            ["api", "campaigns"] if get => {
                let list = campaign::list(registry.store()).map_err(campaign_err)?;
                let mut out = Vec::new();
                for c in list {
                    if !oversees(caller) && !own(registry.store(), caller, &c)? {
                        continue;
                    }
                    let mut v = c.as_json();
                    v["counts"] = campaign::counts(registry.store(), c.id).map_err(campaign_err)?;
                    // record 55 D6 and D7: what its answers are for
                    v["purpose"] = json!(nils_registry::blind::purpose(registry.store(), c.id)?);
                    out.push(v);
                }
                Ok(Reply::ok(json!({"count": out.len(), "campaigns": out})))
            }
            ["api", "campaigns"] if post => {
                let doc = json_body(body)?;
                let made = create_at_door(doors, registry, ask, caller, &doc)?;
                Ok(Reply::created(made))
            }
            // record 55 H3: what a check would make, written nowhere
            ["api", "campaigns", "preview"] if post => {
                let doc = json_body(body)?;
                // record 55 H3: what a drawn source would make, its counts
                if crate::drawn::drawn_kind(&doc).is_some() {
                    return crate::drawn::door(doors, registry, ask, caller, &doc, true)
                        .map(Reply::ok);
                }
                crate::checks::preview(doors, registry, ask, caller, &doc)
            }
            ["api", "campaigns", which] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let mut v = shown(registry.store(), &c)?;
                // record 48, the reader's search: every name each asked value
                // goes by, from the served pack; generic, served blind alike
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                if let Some(vocabulary) = vocabulary_of(&c.question, pack.as_deref()) {
                    v["question"]["vocabulary"] = vocabulary;
                }
                // 7b: the other names an answer may give each value by,
                // an earlier prompt's among them, to the value
                if let (Some(pack), "axes") =
                    (pack.as_deref(), c.question["kind"].as_str().unwrap_or(""))
                {
                    let derived = strings_of(&c.question["derive"]);
                    let asked: Vec<String> = strings_of(&c.question["axes"])
                        .into_iter()
                        .filter(|a| !derived.contains(a))
                        .collect();
                    v["question"]["earlier_names"] = nils_pack::legal::earlier_names(pack, &asked);
                }
                if plain(caller) {
                    let free = c.question["kind"] == "free";
                    for it in v["items"].as_array_mut().into_iter().flatten() {
                        plain_item(it, &c.grain, free);
                    }
                }
                if !sees_all(registry.store(), caller, principal, &c)? {
                    // 2026-11-05: the maker reads who holds which open item
                    // and until when, never an answer
                    blind_view(&mut v, principal, c.owner == principal);
                }
                Ok(Reply::ok(v))
            }
            ["api", "campaigns", which, "answers"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let all = campaign::answers(registry.store(), c.id).map_err(campaign_err)?;
                let free = c.question["kind"] == "free";
                let sees_all = sees_all(registry.store(), caller, principal, &c)?;
                let list: Vec<Value> = all
                    .iter()
                    .filter(|a| sees_all || a.principal == principal)
                    .map(|a| {
                        let mut v = a.as_json();
                        axes_value(&c.question, &mut v["value"]);
                        if plain(caller) {
                            plain_answer(&mut v, free);
                        }
                        v
                    })
                    .collect();
                Ok(Reply::ok(json!({
                    "campaign": c.id, "count": list.len(), "answers": list,
                    "blind": !sees_all,
                })))
            }
            // record 45: the stacks a session item's pick is made among
            ["api", "campaigns", which, "items", item, "candidates"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let item = id_of(item)?;
                belongs(registry.store(), c.id, "campaign_item", item)?;
                let it = campaign::item(registry.store(), item)
                    .map_err(campaign_err)?
                    .ok_or_else(|| Reply::error(404, format!("no campaign item {item}")))?;
                // the day as the day, whatever time a backend reads a date with
                let day = it
                    .session_day
                    .as_deref()
                    .map(|d| d.chars().take(10).collect::<String>());
                let (Some(subject), Some(day)) = (it.subject_id, day) else {
                    return Err(Reply::error(
                        400,
                        format!(
                            "item {item} is a stack's; only an item of sessions has candidates"
                        ),
                    ));
                };
                // a session is named by its subject and its day
                caller.allowed("a campaign of sessions", Need::Any, Detail::Quasi)?;
                let role = c.question["role"].as_str().map(str::to_string);
                let mut doc =
                    candidates(registry.store(), c.id, item, subject, &day, role.as_deref())?;
                // record 48 R2: what the classifier says of a stack read
                // blind is left out
                let stacks: Vec<i64> = doc["candidates"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c["stack_id"].as_i64())
                    .collect();
                let hidden = blind_among(registry.store(), caller, &stacks)?;
                let none = hides_rules(&c);
                for cand in doc["candidates"].as_array_mut().into_iter().flatten() {
                    if none
                        || cand["stack_id"]
                            .as_i64()
                            .is_some_and(|s| hidden.contains(&s))
                    {
                        cand["axes"] = json!({});
                        cand["blind"] = json!(true);
                    }
                }
                Ok(Reply::ok(doc))
            }
            ["api", "campaigns", which, "claim"] if post => {
                let doc = json_body(body)?;
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                // a session is named by its subject and its day, which is
                // quasi-identifying, and a rater of one must see it
                if c.grain == "session" {
                    caller.allowed("a campaign of sessions", Need::Any, Detail::Quasi)?;
                }
                // record 58 P1 (spec §12.5): the rater's account name, for
                // Results and Pace
                nils_registry::names::note(registry.store(), principal, caller.account_name())?;
                let role =
                    Role::parse(doc["role"].as_str().unwrap_or("rater")).map_err(campaign_err)?;
                // record 48 R1: the most valuable item first, when asked
                let order = doc["order"]
                    .as_str()
                    .or_else(|| query.get("order").map(String::as_str))
                    .map(campaign::Order::parse)
                    .transpose()
                    .map_err(campaign_err)?
                    .unwrap_or_default();
                // record 48, after the first gold campaign: only the items
                // read one by one, held back from a batch or sealed
                let alone = match (&doc["alone"], query.get("alone").map(String::as_str)) {
                    (Value::Bool(b), _) => *b,
                    (Value::Null, Some("1" | "true")) => true,
                    (Value::Null, _) => false,
                    _ => return Err(Reply::error(400, "alone: true or false")),
                };
                // record 55, the rulings of 2026-10-12, item 6: a check's
                // items whose result was made from a stack of a sample sealed
                // now are offered to no one who does not read sealed stacks
                let withheld = crate::checks::withheld_items(
                    registry.store(),
                    crate::sealed::reads(&caller.access),
                    &c,
                )?;
                let claimed = campaign::claim_withholding(
                    registry, c.id, principal, role, order, alone, &withheld, &now,
                )
                .map_err(campaign_err)?;
                Ok(Reply::ok(match claimed {
                    Some(cl) => {
                        let mut doc = cl.as_json();
                        doc["ahead"] = ahead_of(registry.store(), &cl.ahead)?;
                        doc
                    }
                    None => json!({"assignment": null, "item": null, "why": format!(
                        "nothing in campaign {} is left for {principal} as {}", c.name, nils_registry::a_or_an(role.name())
                    )}),
                }))
            }
            ["api", "campaigns", which, "assignments", a, "answer"] if post => {
                let doc = json_body(body)?;
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let a = id_of(a)?;
                belongs(registry.store(), c.id, "campaign_assignment", a)?;
                nils_registry::names::note(registry.store(), principal, caller.account_name())?;
                // record 55, the rulings of 2026-10-12, item 6: a check's item
                // whose result is sealed now is answered by no rater who may
                // not read it, whatever lease they held before
                if nils_registry::check::is_check(&c)
                    && let Some(item) = own_item(registry.store(), c.id, a, principal)?
                {
                    crate::checks::refuse_sealed(registry.store(), caller, &c, item)?;
                }
                let form = (!doc["form"].is_null()).then(|| doc["form"].clone());
                let value = match &doc["value"] {
                    Value::Null => None,
                    Value::String(s) => Some(s.clone()),
                    // a pick's stacks may come as a list
                    Value::Array(list) => Some(
                        list.iter()
                            .map(|v| v.to_string().trim_matches('"').to_string())
                            .collect::<Vec<_>>()
                            .join(","),
                    ),
                    other => Some(other.to_string()),
                };
                // record 48: the rater's mark that the stack wants a second
                // look, a boolean when given
                let unsure = match &doc["unsure"] {
                    Value::Null => false,
                    Value::Bool(b) => *b,
                    _ => return Err(Reply::error(400, "unsure: true or false")),
                };
                let acting = crate::serve::acting_model(registry, caller)?.map(|m| m.id);
                // record 48 R1: what the engine suggested for the item, kept
                // beside the answer with the time it took; the engine's own,
                // never the caller's
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let suggested = suggested_for(registry.store(), &c, a, pack.as_deref(), &now)?;
                let (suggested, suggested_by) = match &suggested {
                    Some((v, by)) => (Some(v.as_str()), Some(by.as_str())),
                    None => (None, None),
                };
                // record 48: the axes derived from this answer through the
                // pack, the engine's own computation, kept beside it
                let derived = match value
                    .as_deref()
                    .and_then(|v| serde_json::from_str::<Value>(v).ok())
                    .filter(Value::is_object)
                {
                    Some(obj) => {
                        let q = c.question().map_err(campaign_err)?;
                        match assignment_stack(registry.store(), c.id, a)? {
                            Some(stack) => {
                                derived_for(registry.store(), pack.as_deref(), &q, stack, &obj)?
                            }
                            None => None,
                        }
                    }
                    None => None,
                };
                let answered = campaign::answer_with(
                    registry,
                    &Given {
                        assignment: a,
                        principal,
                        author_kind: kind_of(caller),
                        model: acting,
                        value: value.as_deref(),
                        form: form.as_ref(),
                        derivative_id: doc["derivative_id"].as_i64(),
                        why: doc["why"].as_str(),
                        unsure,
                        // record 58 P1, amended: the rater's reason for
                        // each axis, kept with the answer
                        reasons: Some(&doc["reasons"]).filter(|r| !r.is_null()),
                    },
                    &campaign::Timing {
                        suggested,
                        suggested_by,
                        batch: false,
                        derived: derived.as_ref(),
                    },
                    &now,
                )
                .map_err(campaign_err)?;
                Ok(Reply::ok(json!({
                    "answer": answered.answer, "item": answered.item,
                    "state": answered.state, "adjudication": answered.adjudication,
                    "derived": derived,
                })))
            }
            // record 48, after the first gold campaign: the caller's own
            // answers now, the latest first, to find one to correct
            ["api", "campaigns", which, "mine"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let q = c.question().map_err(campaign_err)?;
                let single = campaign::single_axis(&q);
                let all =
                    campaign::mine(registry.store(), c.id, principal).map_err(campaign_err)?;
                let items: BTreeMap<i64, campaign::Item> = campaign::items(registry.store(), c.id)
                    .map_err(campaign_err)?
                    .into_iter()
                    .map(|it| (it.id, it))
                    .collect();
                let stacks: Vec<i64> = all
                    .iter()
                    .filter_map(|a| items.get(&a.item_id).and_then(|it| it.stack_id))
                    .collect();
                let hidden = blind_among(registry.store(), caller, &stacks)?;
                // the value as the reader shows it: an axis's value for a
                // question of one, the joint answer for one of several
                let shown_value = |a: &campaign::Answer| -> Value {
                    match (&single, a.value.as_deref()) {
                        (_, None) => Value::Null,
                        (Some(_), Some(v)) => {
                            json!(campaign::single_value(&q, v).unwrap_or_else(|| v.to_string()))
                        }
                        (None, Some(_)) => {
                            let mut v = json!(a.value);
                            axes_value(&c.question, &mut v);
                            v
                        }
                    }
                };
                let key = |v: &Value| -> String {
                    match v {
                        Value::String(s) => s.clone(),
                        Value::Null => String::new(),
                        other => other.to_string(),
                    }
                };
                let mut values: BTreeMap<String, usize> = BTreeMap::new();
                let wanted = query.get("value").filter(|v| !v.is_empty());
                let limit = query
                    .get("limit")
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(200)
                    .clamp(1, 1000);
                let mut rows = Vec::new();
                let mut matched = 0usize;
                for a in &all {
                    let v = shown_value(a);
                    *values.entry(key(&v)).or_default() += 1;
                    if wanted.is_some_and(|w| *w != key(&v)) {
                        continue;
                    }
                    matched += 1;
                    if rows.len() >= limit {
                        continue;
                    }
                    let it = items.get(&a.item_id);
                    let stack = it.and_then(|it| it.stack_id);
                    // never what was suggested: on a stack read blind the
                    // rater sees their own answer and nothing beside it
                    rows.push(json!({
                        "answer": a.id, "item": a.item_id, "stack": stack,
                        "position": it.map(|it| it.position), "value": v,
                        "answered_at": a.answered_at, "via": a.via, "unsure": a.unsure,
                        "reasons_at": a.reasons_at,
                        "supersedes": a.supersedes_id, "role": a.role, "round": a.round,
                        "item_state": it.map(|it| it.state.clone()),
                        "thumb": stack.map(|s| format!("/api/instances/{s}/thumb")),
                        "sealed": stack.is_some_and(|s| hidden.contains(&s)),
                    }));
                }
                Ok(Reply::ok(json!({
                    "campaign": c.id, "principal": principal, "open": c.status == "open",
                    "count": rows.len(), "total": matched, "values": values, "answers": rows,
                })))
            }
            // record 48, after the first gold campaign: a rater corrects
            // their own answer while the campaign is open; the correction
            // supersedes it and the earlier is kept
            ["api", "campaigns", which, "answers", answer, "amend"] if post => {
                let doc = json_body(body)?;
                for held in ["suggested", "seconds", "derived", "supersedes", "via"] {
                    if doc.get(held).is_some() {
                        return Err(Reply::error(
                            400,
                            format!(
                                "{held} is not the caller's to say: the engine keeps the suggestion the answer was given beside, marks the correction and derives what it derives"
                            ),
                        ));
                    }
                }
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let answer = id_of(answer)?;
                belongs(registry.store(), c.id, "campaign_answer", answer)?;
                let q = c.question().map_err(campaign_err)?;
                let form = (!doc["form"].is_null()).then(|| doc["form"].clone());
                let value = match &doc["value"] {
                    Value::Null => None,
                    Value::String(s) => Some(s.clone()),
                    Value::Array(list) => Some(
                        list.iter()
                            .map(|v| v.to_string().trim_matches('"').to_string())
                            .collect::<Vec<_>>()
                            .join(","),
                    ),
                    other => Some(other.to_string()),
                };
                // a question of one axis takes the axis's value alone, as
                // the gallery's accept does
                let value = value.map(|v| {
                    let whole = serde_json::from_str::<Value>(&v)
                        .ok()
                        .is_some_and(|x| x.is_object());
                    if whole {
                        v
                    } else {
                        campaign::single_answer(&q, v.trim()).unwrap_or(v)
                    }
                });
                let unsure = match &doc["unsure"] {
                    Value::Null => false,
                    Value::Bool(b) => *b,
                    _ => return Err(Reply::error(400, "unsure: true or false")),
                };
                let acting = crate::serve::acting_model(registry, caller)?.map(|m| m.id);
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let earlier = campaign::answer_by_id(registry.store(), answer)
                    .map_err(campaign_err)?
                    .ok_or_else(|| Reply::error(404, format!("no answer {answer}")))?;
                // record 55, the rulings of 2026-10-12, item 6: nor is an
                // answer to it corrected
                if earlier.principal == principal {
                    crate::checks::refuse_sealed(registry.store(), caller, &c, earlier.item_id)?;
                }
                // the axes derived from the correction through the pack, the
                // engine's own computation, kept beside it
                let derived = match value
                    .as_deref()
                    .and_then(|v| serde_json::from_str::<Value>(v).ok())
                    .filter(Value::is_object)
                {
                    Some(obj) => match campaign::item(registry.store(), earlier.item_id)
                        .map_err(campaign_err)?
                        .and_then(|it| it.stack_id)
                    {
                        Some(stack) => {
                            derived_for(registry.store(), pack.as_deref(), &q, stack, &obj)?
                        }
                        None => None,
                    },
                    None => None,
                };
                let done = campaign::amend(
                    registry,
                    &campaign::Amend {
                        answer,
                        principal,
                        author_kind: kind_of(caller),
                        model: acting,
                        value: value.as_deref(),
                        form: form.as_ref(),
                        derivative_id: doc["derivative_id"].as_i64(),
                        why: doc["why"].as_str(),
                        unsure,
                        derived: derived.as_ref(),
                        reasons: Some(&doc["reasons"]).filter(|r| !r.is_null()),
                    },
                    &now,
                )
                .map_err(campaign_err)?;
                let mut v = done.as_json();
                v["derived"] = if done.unchanged {
                    Value::Null
                } else {
                    json!(derived)
                };
                Ok(Reply::ok(v))
            }
            // record 58 P1, amended 2026-12-12 (spec §12.7): a rater's
            // reasons attached once to their own answer, given before
            // reasons were kept with it; the value never changes here
            ["api", "campaigns", which, "answers", answer, "reasons"] if post => {
                let doc = json_body(body)?;
                if let Some(other) = doc
                    .as_object()
                    .and_then(|m| m.keys().find(|k| k.as_str() != "reasons"))
                {
                    return Err(Reply::error(
                        400,
                        format!(
                            "{other} is not taken here: this door attaches reasons alone, and an answer's value is changed by its correction (POST /api/campaigns/{{id}}/answers/{{answer}}/amend)"
                        ),
                    ));
                }
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let answer = id_of(answer)?;
                belongs(registry.store(), c.id, "campaign_answer", answer)?;
                let mut done = campaign::attach_reasons(
                    registry,
                    c.id,
                    answer,
                    principal,
                    &doc["reasons"],
                    &now,
                )
                .map_err(campaign_err)?;
                axes_value(&c.question, &mut done["value"]);
                Ok(Reply::ok(done))
            }
            // record 48, after the first gold campaign: raters added to an
            // open campaign, or taken off, by its maker or a reviewer
            ["api", "campaigns", which, "raters"] if post => {
                let doc = json_body(body)?;
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                if c.owner != principal && !caller.access.holds("review:work") {
                    return Err(Reply::error(
                        403,
                        format!(
                            "the raters of campaign {} are its maker's to change, or a holder of review:work's",
                            c.name
                        ),
                    ));
                }
                let names = |key: &str| -> Result<Vec<String>, Reply> {
                    match &doc[key] {
                        Value::Null => Ok(Vec::new()),
                        Value::String(s) => Ok(vec![s.clone()]),
                        Value::Array(list) => list
                            .iter()
                            .map(|v| {
                                v.as_str().map(str::to_string).ok_or_else(|| {
                                    Reply::error(400, format!("{key}: principals, as text"))
                                })
                            })
                            .collect(),
                        _ => Err(Reply::error(
                            400,
                            format!("{key}: a principal or a list of them"),
                        )),
                    }
                };
                let (add, remove) = (names("add")?, names("remove")?);
                let done = campaign::set_raters(registry, which, &add, &remove, principal, &now)
                    .map_err(campaign_err)?;
                Ok(Reply::ok(done.as_json()))
            }
            // 2026-11-05: the share of a batch read one by one, by its
            // maker or a reviewer, as `nils campaign hold-back` sets it;
            // none only where the campaign's purpose allows it
            ["api", "campaigns", which, "hold-back"] if post => {
                let doc = json_body(body)?;
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                if c.owner != principal && !caller.access.holds("review:work") {
                    return Err(Reply::error(
                        403,
                        format!(
                            "how much of a batch campaign {} reads one by one is its maker's to change, or a holder of review:work's",
                            c.name
                        ),
                    ));
                }
                if c.status != "open" {
                    return Err(Reply::error(
                        409,
                        format!("campaign {} is {}", c.name, c.status),
                    ));
                }
                let share = doc["share"].as_f64().ok_or_else(|| {
                    Reply::error(400, "share: the share of a batch read one by one, 0 to 1")
                })?;
                let freed = campaign::set_hold_back(registry, c.id, share).map_err(campaign_err)?;
                Ok(Reply::ok(json!({
                    "campaign": c.id, "name": c.name, "hold_back": share, "freed": freed,
                })))
            }
            // 2026-11-06: an open axes campaign moves to fewer asked axes,
            // the rest derived, by its maker or a reviewer, as `nils
            // campaign requestion` moves it; `dry_run` says what it would
            // do and writes nothing
            ["api", "campaigns", which, "requestion"] if post => {
                let doc = json_body(body)?;
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                if c.owner != principal && !caller.access.holds("review:work") {
                    return Err(Reply::error(
                        403,
                        format!(
                            "which axes campaign {} asks is its maker's to change, or a holder of review:work's",
                            c.name
                        ),
                    ));
                }
                if c.status != "open" {
                    return Err(Reply::error(
                        409,
                        format!("campaign {} is {}", c.name, c.status),
                    ));
                }
                let names = |v: &Value| -> Option<Vec<String>> {
                    v.as_array()?
                        .iter()
                        .map(|a| a.as_str().map(str::to_string))
                        .collect()
                };
                let axes = names(&doc["axes"])
                    .filter(|a| !a.is_empty())
                    .ok_or_else(|| {
                        Reply::error(
                            400,
                            "axes: the axes the rater answers now, each asked before",
                        )
                    })?;
                let derive = match &doc["derive"] {
                    Value::Null => None,
                    v => Some(
                        names(v)
                            .ok_or_else(|| Reply::error(400, "derive: a list of axis names"))?,
                    ),
                };
                let dry = match &doc["dry_run"] {
                    Value::Null => false,
                    Value::Bool(b) => *b,
                    _ => return Err(Reply::error(400, "dry_run: true or false")),
                };
                let served = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack)
                    .ok_or_else(|| {
                        Reply::error(
                            409,
                            "no pack is served here, and the axes asked and derived are held to the pack's",
                        )
                    })?;
                if let Some(v) = c.pack_version.as_deref()
                    && v != format!("{}@{}", served.name, served.version)
                {
                    return Err(Reply::error(
                        409,
                        format!(
                            "campaign {} was made under {v}, and the pack served is {}@{}; move it to the served pack first (nils campaign repack)",
                            c.name, served.name, served.version
                        ),
                    ));
                }
                let question = requestion_question(&c, &served, &axes, derive.as_deref())
                    .map_err(|(s, m)| Reply::error(s, m))?;
                let done = if dry {
                    campaign::requestion_dry(registry, which, &question, &now)
                } else {
                    campaign::requestion(registry, which, &question, principal, &now)
                }
                .map_err(campaign_err)?;
                let filled = if dry {
                    0
                } else {
                    let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                    fill_derived(registry, Some(&served), &c)?
                };
                Ok(Reply::ok(requestioned(&c.name, &done, filled, dry)))
            }
            // record 45: the rating workspace's heartbeat
            ["api", "campaigns", which, "assignments", a, "renew"] if post => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let a = id_of(a)?;
                belongs(registry.store(), c.id, "campaign_assignment", a)?;
                let done = campaign::renew(registry, a, principal, &now).map_err(campaign_err)?;
                Ok(Reply::ok(done.as_json()))
            }
            ["api", "campaigns", which, "assignments", a, "release"] if post => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let a = id_of(a)?;
                belongs(registry.store(), c.id, "campaign_assignment", a)?;
                // the campaign's owner and a holder of review:work give
                // back another's claim, audited with its holder
                let (done, free) = campaign::release_said(
                    registry,
                    a,
                    principal,
                    caller.access.holds("review:work"),
                    &now,
                )
                .map_err(campaign_err)?;
                // 2026-11-05: a lease that ran out needs no release, and
                // the answer says the item is free already
                let mut v = done.as_json();
                v["words"] = json!(released_words(&done, free));
                Ok(Reply::ok(v))
            }
            ["api", "campaigns", which, "items", item, "metric"] if post => {
                let doc = json_body(body)?;
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let item = id_of(item)?;
                belongs(registry.store(), c.id, "campaign_item", item)?;
                let value = doc["value"]
                    .as_f64()
                    .ok_or_else(|| Reply::error(400, "value: the metric, a number"))?;
                let name = doc["name"].as_str().unwrap_or("external");
                let done = campaign::post_metric(registry, item, principal, name, value, &now)
                    .map_err(campaign_err)?;
                Ok(Reply::ok(json!({
                    "item": done.item, "state": done.state, "adjudication": done.adjudication,
                })))
            }
            ["api", "campaigns", which, "close"] if post => {
                let doc = if body.trim().is_empty() {
                    json!({})
                } else {
                    json_body(body)?
                };
                let background = match &doc["background"] {
                    Value::Null => false,
                    Value::Bool(b) => *b,
                    _ => return Err(Reply::error(400, "background: true or false")),
                };
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let acting = crate::serve::acting_model(registry, caller)?.map(|m| m.id);
                let run = CloseRun {
                    campaign: c.id,
                    principal: principal.to_string(),
                    author_kind: match kind_of(caller) {
                        "agent" => "agent",
                        "model" => "model",
                        _ => "person",
                    },
                    model: acting,
                    pack_dir: doors.pack_dir.clone(),
                    pack: doors.ask_pack.clone(),
                };
                // 2026-11-05: a close runs as a job, one per campaign at a
                // time, so a page follows it and a second close is refused
                campaign::may_close(registry.store(), &c, run.author_kind).map_err(campaign_err)?;
                let job =
                    campaign::claim_close(registry.store(), &c, principal).map_err(campaign_err)?;
                close_command_line(registry.store(), job, c.id);
                if !background {
                    let (_, doc) =
                        guarded_close(registry, &run, job, &now).map_err(campaign_err)?;
                    return Ok(Reply::ok(doc));
                }
                let home = doors.home.clone();
                let spawned = std::thread::Builder::new()
                    .name("nils-campaign-close".into())
                    .spawn(move || match home.open().map(crate::spelling::attached) {
                        Ok(mut registry) => {
                            let now = nils_registry::time::now_iso();
                            let _ = guarded_close(&mut registry, &run, job, &now);
                        }
                        Err(e) => {
                            if let Ok(mut registry) = home.open() {
                                let _ = nils_registry::job::finish(
                                    registry.store(),
                                    job,
                                    nils_registry::job::State::Failed,
                                    Some(&e.to_string()),
                                );
                            }
                        }
                    });
                if let Err(e) = spawned {
                    let _ = nils_registry::job::finish(
                        registry.store(),
                        job,
                        nils_registry::job::State::Failed,
                        Some(&e.to_string()),
                    );
                    return Err(Reply::error(503, format!("the close could not start: {e}")));
                }
                Ok(Reply::accepted(json!({
                    "job": job, "campaign": c.id, "state": "running",
                })))
            }
            ["api", "campaigns", which, "export"] if post => {
                let doc = json_body(body)?;
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                // record 58 P1 (Wave 7b spec §12.6): the export for a paper
                if doc["of"].as_str() == Some("counts") {
                    return export_counts(registry, caller, &c, &doc, &now);
                }
                let of = match doc["of"].as_str().unwrap_or("outcomes") {
                    "outcomes" => Of::Outcomes,
                    "answers" => Of::Answers,
                    other => {
                        return Err(Reply::error(
                            400,
                            format!("of: outcomes, answers or counts, not {other}"),
                        ));
                    }
                };
                no_sealed_flag(&doc)?;
                // blind through the export too: every answer of an open
                // campaign is for those who read them all at the answers door
                // record 48: and so are the outcomes of an open campaign, which
                // are its raters' answers, for a caller who reads only their own
                // campaigns
                if !sees_all(registry.store(), caller, principal, &c)? {
                    return Err(Reply::error(
                        403,
                        format!(
                            "rating in {} is blind until it closes: its {} are exported by an adjudicator or a holder of review:work",
                            c.name,
                            of.name()
                        ),
                    ));
                }
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                fill_derived(registry, pack.as_deref(), &c)?;
                let rows =
                    labels::campaign_labels(registry.store(), c.id, of).map_err(labels_err)?;
                let name = doc["name"].as_str().unwrap_or(&c.name).to_string();
                let meta = SetMeta {
                    name: &name,
                    kind: of.name(),
                    what: &c.question().map_err(campaign_err)?.what(),
                    source: json!({"campaign": c.id, "name": c.name, "of": of.name(), "from": c.source}),
                    campaign_id: Some(c.id),
                    handle_id: c.handle_id,
                    created_by: principal,
                };
                let dir = export_dir(registry.store(), doc["place"].as_str(), &name)?;
                let set = write_set(registry, &dir, true, &rows, &meta)
                    .map_err(|(status, e)| Reply::error(status, e))?;
                Ok(Reply::created(set_json(&set, None)))
            }
            // record 48 R1: the evidence line of a stack, one entry per axis
            ["api", "stacks", stack, "why"] if get => {
                let stack = id_of(stack)?;
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let hidden = blind_to(registry.store(), caller, stack)?;
                let mut doc = crate::reader::why(
                    registry.store(),
                    stack,
                    pack.as_deref(),
                    !plain(caller),
                    hidden,
                )?
                .ok_or_else(|| {
                    Reply::error(404, format!("stack {stack} has not been classified"))
                })?;
                with_file(
                    registry.store(),
                    stack,
                    !plain(caller),
                    pack.as_deref(),
                    &mut doc,
                )?;
                Ok(Reply::ok(doc))
            }
            // 7b, decision 8 of 2026-10-30: the stored header facts of a stack
            // the rules read, as `nils explain <stack> --header` prints them,
            // under the explain door's grant; the same readings as the header
            // door of a campaign's item, so the same sweep applies
            ["api", "stacks", stack, "header"] if get => {
                let stack = id_of(stack)?;
                // as the explanation: a stack of a sample sealed now is told
                // to nobody but the certificate's holder
                if blind_to(registry.store(), caller, stack)? {
                    return Ok(Reply::ok(json!({
                        "stack": stack, "blind": true, "sealed": true,
                    })));
                }
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let doc = crate::file_header::facts(
                    registry.store(),
                    stack,
                    !plain(caller),
                    pack.as_deref(),
                )
                .map_err(|e| Reply::error(500, e.to_string()))?
                .ok_or_else(|| {
                    Reply::error(404, format!("stack {stack} is not in the registry"))
                })?;
                Ok(Reply::ok(doc))
            }
            ["api", "campaigns", which, "items", item, "why"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let item = id_of(item)?;
                belongs(registry.store(), c.id, "campaign_item", item)?;
                let it = campaign::item(registry.store(), item)
                    .map_err(campaign_err)?
                    .ok_or_else(|| Reply::error(404, format!("no campaign item {item}")))?;
                let stack = it.stack_id.ok_or_else(|| {
                    Reply::error(
                        400,
                        format!("item {item} is a session's; the evidence line is a stack's"),
                    )
                })?;
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let q = c.question().map_err(campaign_err)?;
                // record 48 R2: a stack of a sealed sample that an open
                // campaign asks is read blind by its raters
                let sealed = blind_to(registry.store(), caller, stack)?;
                // a campaign made to show nothing is read blind whole; one
                // that shows what was brought in hides the rules the same
                // way and keeps its suggestions; and every item of an A/B
                // campaign (record 48, the reference read by judges), whose
                // candidates are the only answers shown, and never as a
                // system's, whatever the campaign says it suggests
                let ab = nils_registry::ab::is_ab(&c);
                // record 55 D6: a campaign that trains or measures shows a
                // rater an item's suggestion only after their answer
                let first = !revealed_to(registry.store(), &c, item, principal)?;
                let blind = sealed || ab || first || c.suggest == campaign::Suggest::None;
                // record 58 P1 (Wave 7b spec §12): a verify campaign shows
                // its proposal first and alone; the rules' own values on
                // the evidence line would give a planted value away
                let purpose = nils_registry::blind::purpose(registry.store(), c.id)?;
                let verifying = nils_registry::verify::is_verify(&purpose);
                let rules_hidden = sealed || ab || first || hides_rules(&c) || verifying;
                let mut doc = crate::reader::why(
                    registry.store(),
                    stack,
                    pack.as_deref(),
                    !plain(caller),
                    rules_hidden,
                )?
                .unwrap_or_else(|| json!({"stack": stack, "axes": [], "blind": false}));
                // record 55 F5: a rater is shown what the campaign suggests
                // and no post-contrast label, which may rest on a read
                if let Some(m) = doc.as_object_mut() {
                    m.remove("contrast_label");
                }
                doc["blind"] = json!(blind);
                doc["suggest"] = json!(c.suggest.name());
                doc["purpose"] = json!(purpose);
                let suggested = if blind {
                    None
                } else {
                    proposal_shown(
                        registry.store(),
                        &c,
                        item,
                        Some(stack),
                        &q,
                        pack.as_deref(),
                        &now,
                    )?
                };
                let mut s = json!(suggested.as_ref().map(|(v, _)| v));
                axes_value(&c.question, &mut s);
                doc["item"] = json!(item);
                doc["suggested"] = s;
                doc["suggested_by"] = json!(suggested.as_ref().map(|(_, by)| by));
                // record 48, after the first real read: the file's text and
                // physics, read once, sent below as `texts` and `physics`;
                // none on a campaign made to show the pictures alone. A
                // verify reason's words are spelled from this same text.
                let file = if c.hide_header {
                    None
                } else {
                    Some(
                        crate::file_header::texts_and_physics(
                            registry.store(),
                            stack,
                            !plain(caller),
                        )
                        .map_err(|e| Reply::error(500, e.to_string()))?,
                    )
                };
                // record 58 P1 (spec §12.2): where two sources disagree on
                // an item of a verify campaign, both, unlabelled
                if verifying {
                    let sides = if blind {
                        None
                    } else {
                        ab_sides(registry.store(), &c, item, stack, &q, pack.as_deref())?
                    };
                    doc["ab"] = ab_json(&c, sides.as_ref());
                    // record 58 P1, amended 2026-12-12 (spec §12.2): the
                    // reason for each value the item shows, built from the
                    // evidence line, which is never sent, and never a rule's
                    // name; none on an item read blind
                    doc["reasons"] = if blind {
                        Value::Null
                    } else {
                        crate::verify_reasons::of_item(
                            registry.store(),
                            &crate::verify_reasons::Item {
                                campaign: &c,
                                question: &q,
                                item,
                                stack,
                                pack: pack.as_deref(),
                                quasi: !plain(caller),
                                file_hidden: c.hide_header,
                                shown: suggested.as_ref().map(|(v, _)| v.as_str()),
                                sides: sides.as_ref(),
                                texts: file.as_ref().map(|(texts, _)| texts),
                                maker: file
                                    .as_ref()
                                    .and_then(|(_, physics)| physics.get("manufacturer"))
                                    .and_then(Value::as_str)
                                    .unwrap_or_default(),
                            },
                        )?
                    };
                    // what a rater said where the rules proposed nothing:
                    // offered first among the legal values, never the
                    // proposal Enter accepts
                    doc["offered"] = if blind || !c.suggest.shows_imported() {
                        json!([])
                    } else {
                        let told =
                            nils_registry::suggestion::of_items(registry.store(), c.id, &[item])
                                .map_err(campaign_err)?
                                .remove(&item)
                                .unwrap_or_default();
                        let mut seen = std::collections::BTreeSet::new();
                        json!(
                            told.iter()
                                .filter(|t| {
                                    t.source.as_deref()
                                        == Some(nils_registry::audit_draw::RATER_SOURCE)
                                        && seen.insert(t.value.clone())
                                })
                                .map(|t| {
                                    let mut v = json!(t.value);
                                    axes_value(&c.question, &mut v);
                                    v
                                })
                                .collect::<Vec<_>>()
                        )
                    };
                }
                // record 50 R3: every outside suggestion for the item, with
                // its author and its confidences; none on a stack read blind,
                // and none in verify, where each author's value would give a
                // planted value away
                let told = if blind || verifying || !c.suggest.shows_imported() {
                    Vec::new()
                } else {
                    nils_registry::suggestion::of_items(registry.store(), c.id, &[item])
                        .map_err(campaign_err)?
                        .remove(&item)
                        .unwrap_or_default()
                };
                doc["suggestions"] = json!(
                    told.iter()
                        .map(|t| {
                            let mut v = t.as_json();
                            axes_value(&c.question, &mut v["value"]);
                            // a source's reasons are its own words, shown at
                            // detail quasi as a person's why is
                            if plain(caller)
                                && let Some(m) = v.as_object_mut()
                            {
                                m.remove("reasons");
                            }
                            v
                        })
                        .collect::<Vec<_>>()
                );
                // record 48, after the first real read: blind hides the
                // systems' answers, never the file; a campaign made to show
                // the pictures alone hides the file's text as well, and has
                // no header door
                doc["hide_header"] = json!(c.hide_header);
                match file {
                    None => hide_header(&mut doc),
                    Some(file) => {
                        put_file(registry.store(), stack, pack.as_deref(), file, &mut doc)?;
                        doc["header_door"] =
                            json!(format!("/api/campaigns/{}/items/{item}/header", c.id));
                    }
                }
                doc["worth"] = if blind || verifying {
                    Value::Null
                } else {
                    let mine = if rules_hidden {
                        None
                    } else {
                        campaign::worth(registry.store(), &[stack], &campaign::axes_of(&q))
                            .map_err(campaign_err)?
                            .remove(&stack)
                    };
                    let told =
                        nils_registry::suggestion::worth_of_items(registry.store(), c.id, &[item])?;
                    nils_registry::suggestion::merged(mine, told.get(&item))
                        .as_ref()
                        .map(campaign::Worth::as_json)
                        .unwrap_or(Value::Null)
                };
                Ok(Reply::ok(doc))
            }
            // record 48, after the first real read: the whole stored header
            // of a representative instance, less what names a person, for an
            // item of the caller's own campaign
            ["api", "campaigns", which, "items", item, "header"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let item = id_of(item)?;
                belongs(registry.store(), c.id, "campaign_item", item)?;
                if c.hide_header {
                    return Err(Reply::error(
                        409,
                        format!(
                            "campaign {} shows the pictures alone: no text of the header is served",
                            c.name
                        ),
                    ));
                }
                let stack = item_stack(registry.store(), item)?;
                let mut doc = crate::file_header::whole(registry.store(), stack, !plain(caller))
                    .map_err(|e| Reply::error(500, e.to_string()))?
                    .ok_or_else(|| {
                        Reply::error(404, format!("stack {stack} is not in the registry"))
                    })?;
                doc["item"] = json!(item);
                doc["blind"] = json!(
                    c.suggest == campaign::Suggest::None
                        || blind_to(registry.store(), caller, stack)?
                );
                // record 53 S3: the private elements the served pack shows
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let (private, withheld) =
                    crate::file_header::private_shown(registry.store(), stack, pack.as_deref())
                        .map_err(|e| Reply::error(500, e.to_string()))?;
                doc["private"] = Value::Object(private);
                doc["private_withheld"] = json!(withheld);
                // 7b: an audit's raters read the packet certificate 2's
                // check read, so the stack's fingerprint values and the
                // session's series come with the header (header text only)
                if nils_registry::blind::purpose(registry.store(), c.id)? == "audit"
                    && let Some((fingerprint, session)) =
                        crate::file_header::packet(registry.store(), stack, !plain(caller))
                            .map_err(|e| Reply::error(500, e.to_string()))?
                {
                    doc["fingerprint"] = Value::Object(fingerprint);
                    doc["session"] = json!(session);
                }
                // record 48, after the first gold campaign: a stored header
                // does not change, so the reader keeps it while it reads
                let mut r = Reply::ok(doc);
                r.headers.push((
                    "Cache-Control".to_string(),
                    "private, max-age=300".to_string(),
                ));
                Ok(r)
            }
            // record 48: the axes the pack derives from an answer, partial or
            // whole, so the reader shows them as the rater answers
            ["api", "campaigns", which, "items", item, "derive"] if post => {
                let doc = json_body(body)?;
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let item = id_of(item)?;
                belongs(registry.store(), c.id, "campaign_item", item)?;
                let stack = item_stack(registry.store(), item)?;
                let q = c.question().map_err(campaign_err)?;
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let value = match &doc["value"] {
                    Value::Object(_) => doc["value"].clone(),
                    Value::String(t) => serde_json::from_str::<Value>(t)
                        .ok()
                        .filter(Value::is_object)
                        .ok_or_else(|| {
                            Reply::error(400, "value: the answer so far, {axis: value}")
                        })?,
                    _ => return Err(Reply::error(400, "value: the answer so far, {axis: value}")),
                };
                let derived = derived_for(registry.store(), pack.as_deref(), &q, stack, &value)?
                    .ok_or_else(|| {
                        Reply::error(409, format!("campaign {} derives no axes", c.name))
                    })?;
                Ok(Reply::ok(
                    json!({"item": item, "stack": stack, "derived": derived}),
                ))
            }
            // record 48, the reader's whole-combination search: how common
            // each combination of the answered axes is across the registry,
            // never counting this campaign's stacks or a sealed one
            ["api", "campaigns", which, "combinations"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let limit = query
                    .get("limit")
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(200)
                    .clamp(1, 1000);
                let doc = crate::reader::combinations(registry.store(), &c, pack.as_deref(), limit)
                    .map_err(|(st, m)| Reply::error(st, m))?;
                Ok(Reply::ok(doc))
            }
            ["api", "campaigns", which, "batches"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                ab_one_by_one(&c)?;
                blind_one_by_one(registry.store(), &c)?;
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let found =
                    crate::reader::batches(registry.store(), &c, principal, pack.as_deref(), None)
                        .map_err(|(st, m)| Reply::error(st, m))?;
                crate::reader::remember(c.id, principal, &found);
                let sample = query
                    .get("sample")
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(5);
                Ok(Reply::ok(found.as_json(
                    &c,
                    c.question["kind"].as_str().unwrap_or_default(),
                    sample,
                )))
            }
            ["api", "campaigns", which, "batches", key, "accept"] if post => {
                let doc = json_body(body)?;
                // record 48 R1: what is held back is the campaign's, set by
                // its maker, and chosen by a seed the engine drew; never the
                // caller's to say
                for held in ["hold_back", "seed"] {
                    if doc.get(held).is_some() {
                        return Err(Reply::error(
                            400,
                            format!(
                                "{held} is not the caller's to say: the share a batch holds back is the campaign's (hold_back, set when it is made), and the engine draws the seed"
                            ),
                        ));
                    }
                }
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                blind_one_by_one(registry.store(), &c)?;
                let named: Option<Vec<i64>> = match &doc["items"] {
                    Value::Null => None,
                    Value::Array(list) => {
                        let ids: Vec<i64> = list.iter().filter_map(Value::as_i64).collect();
                        if ids.len() != list.len() {
                            return Err(Reply::error(400, "items: a list of item ids"));
                        }
                        Some(ids)
                    }
                    _ => return Err(Reply::error(400, "items: a list of item ids")),
                };
                // an item of a sealed sample is never accepted in one move
                if let Some(ids) = &named {
                    let stacks = item_stacks(registry.store(), c.id, ids)?;
                    let (sealed, _) =
                        labels::sealed_now(registry.store(), &stacks, &[]).map_err(labels_err)?;
                    if !sealed.is_empty() {
                        return Err(Reply::error(
                            409,
                            format!(
                                "{} of these items are of a sealed certification sample, and each is read alone, never accepted in a batch",
                                sealed.len()
                            ),
                        ));
                    }
                }
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let batch =
                    crate::reader::batch_now(registry.store(), &c, principal, pack.as_deref(), key)
                        .map_err(|(st, m)| Reply::error(st, m))?
                        .ok_or_else(|| {
                            Reply::error(
                                409,
                                format!("campaign {} has no batch {key} open to {principal} now; list the batches again", c.name),
                            )
                        })?;
                if let Some(x) = named.iter().flatten().find(|i| !batch.items.contains(i)) {
                    return Err(Reply::error(
                        409,
                        format!("item {x} is not in batch {key} now"),
                    ));
                }
                // the share is held back over the whole batch, whatever the
                // caller names
                let seed =
                    campaign::hold_back_seed(registry.store(), c.id).map_err(campaign_err)?;
                let held = crate::reader::held_back(&batch.items, c.hold_back, &seed);
                let held_list: Vec<i64> = held.iter().copied().collect();
                campaign::hold_back(registry.store(), c.id, &held_list).map_err(campaign_err)?;
                let chosen: Vec<i64> = named
                    .unwrap_or_else(|| batch.items.clone())
                    .into_iter()
                    .filter(|i| !held.contains(i))
                    .collect();
                // 2026-11-05: the value the batch is accepted as: the
                // suggestion, unless the person names another (a string for
                // an axis question, an object by axis for an axes question),
                // read as the assignment's answer door reads a value; the
                // suggestion is kept beside each answer, so the change counts
                let value: String = match &doc["value"] {
                    Value::Null => batch.suggested.clone(),
                    Value::String(s) => s.clone(),
                    Value::Array(list) => list
                        .iter()
                        .map(|v| v.to_string().trim_matches('"').to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                    other => other.to_string(),
                };
                let acting = crate::serve::acting_model(registry, caller)?.map(|m| m.id);
                let given = Given {
                    assignment: 0,
                    principal,
                    author_kind: kind_of(caller),
                    model: acting,
                    value: Some(&value),
                    form: None,
                    derivative_id: None,
                    why: None,
                    unsure: false,
                    reasons: None,
                };
                let done = campaign::accept_many(
                    registry,
                    c.id,
                    &chosen,
                    &given,
                    Some(&batch.suggested),
                    &now,
                )
                .map_err(campaign_err)?;
                // record 48: each accepted answer keeps what it derives
                fill_derived(registry, pack.as_deref(), &c)?;
                let accepted: Vec<Value> = done
                    .accepted
                    .iter()
                    .map(|d| json!({"item": d.item, "answer": d.answer, "state": d.state}))
                    .collect();
                let refused: Vec<Value> = done
                    .refused
                    .iter()
                    .map(|(item, why)| json!({"item": item, "why": why}))
                    .collect();
                Ok(Reply::ok(json!({
                    "campaign": c.id, "batch": key, "hold_back": c.hold_back,
                    "accepted": accepted, "held_back": held_list, "refused": refused,
                    "value": value, "suggested": batch.suggested,
                })))
            }
            // record 50 R3: suggestions from outside the engine, each with
            // its author and its confidences
            ["api", "campaigns", which, "suggestions"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let mut doc = nils_registry::suggestion::summary(registry.store(), c.id)
                    .map_err(campaign_err)?;
                doc["campaign"] = json!(c.id);
                // the rows themselves, to the campaign's maker and to those
                // who read every campaign, never of a stack read blind
                if c.owner == principal || oversees(caller) {
                    let all = nils_registry::suggestion::of_campaign(registry.store(), c.id)
                        .map_err(campaign_err)?;
                    let stacks: Vec<i64> = all.iter().filter_map(|s| s.stack_id).collect();
                    let (sealed, _) =
                        labels::sealed_now(registry.store(), &stacks, &[]).map_err(labels_err)?;
                    let limit = query
                        .get("limit")
                        .and_then(|n| n.parse::<usize>().ok())
                        .unwrap_or(1000);
                    doc["suggestions"] = json!(
                        all.iter()
                            .filter(|s| !s.stack_id.is_some_and(|k| sealed.contains(&k)))
                            .take(limit)
                            .map(nils_registry::suggestion::Suggestion::as_json)
                            .collect::<Vec<_>>()
                    );
                }
                Ok(Reply::ok(doc))
            }
            ["api", "campaigns", which, "suggestions"] if post => {
                let doc = json_body(body)?;
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                if nils_registry::ab::is_ab(&c) {
                    return Err(Reply::error(
                        409,
                        format!(
                            "campaign {} settles its voters' candidates; a suggestion from outside would be a voter shown by name",
                            c.name
                        ),
                    ));
                }
                if c.owner != principal && !oversees(caller) {
                    return Err(Reply::error(
                        403,
                        format!(
                            "suggestions are brought into campaign {} by its maker, or by a holder of review:work",
                            c.name
                        ),
                    ));
                }
                let rows: Vec<nils_registry::suggestion::Given> = match (
                    &doc["tsv"],
                    &doc["suggestions"],
                ) {
                    (Value::String(text), Value::Null) => {
                        let (rows, bad) =
                            nils_registry::suggestion::parse_tsv(text).map_err(campaign_err)?;
                        if bad > 0 && rows.is_empty() {
                            return Err(Reply::error(
                                400,
                                format!("none of the {bad} lines is a suggestion"),
                            ));
                        }
                        rows
                    }
                    (Value::Null, Value::Array(list)) => {
                        list.iter().map(given_of_json).collect::<Result<_, _>>()?
                    }
                    _ => {
                        return Err(Reply::error(
                            400,
                            "the body holds suggestions, a list of {stack | item | series, value, confidences, author}, or tsv, a file's text",
                        ));
                    }
                };
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let done = import_suggestions(
                    registry,
                    &c,
                    &rows,
                    doc["author"].as_str(),
                    doc["source"].as_str(),
                    principal,
                    pack.as_deref(),
                    doc["dry_run"].as_bool().unwrap_or(false),
                )?;
                let mut out = done.as_json();
                out["campaign"] = json!(c.id);
                out["dry_run"] = json!(doc["dry_run"].as_bool().unwrap_or(false));
                Ok(Reply::ok(out))
            }
            // record 50 R3: a page of a single-axis campaign's items, each
            // small with its suggestion, for a person to check and accept
            ["api", "campaigns", which, "gallery"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                ab_one_by_one(&c)?;
                blind_one_by_one(registry.store(), &c)?;
                let listed = c.raters();
                if !listed.is_empty() && !listed.iter().any(|p| p == principal) {
                    return Err(Reply::error(
                        403,
                        format!(
                            "campaign {} names its raters, and {principal} is not one",
                            c.name
                        ),
                    ));
                }
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                let order = query
                    .get("order")
                    .map(|o| crate::reader::GalleryOrder::parse(o))
                    .transpose()
                    .map_err(|(st, m)| Reply::error(st, m))?
                    .unwrap_or(crate::reader::GalleryOrder::Uncertain);
                let limit = query
                    .get("limit")
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(crate::reader::GALLERY_PAGE);
                let doc = crate::reader::gallery(
                    registry.store(),
                    &c,
                    principal,
                    pack.as_deref(),
                    order,
                    limit,
                )
                .map_err(|(st, m)| Reply::error(st, m))?;
                Ok(Reply::ok(doc))
            }
            ["api", "campaigns", which, "gallery", "accept"] if post => {
                let doc = json_body(body)?;
                for held in ["hold_back", "seed", "suggested", "seconds"] {
                    if doc.get(held).is_some() {
                        return Err(Reply::error(
                            400,
                            format!(
                                "{held} is not the caller's to say: the engine keeps its own suggestion beside each answer, measures the time, and holds back what the campaign's seed draws"
                            ),
                        ));
                    }
                }
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                blind_one_by_one(registry.store(), &c)?;
                let q = c.question().map_err(campaign_err)?;
                if campaign::single_axis(&q).is_none() {
                    return Err(Reply::error(
                        400,
                        format!(
                            "campaign {} asks more than one axis; a gallery is of a question with one",
                            c.name
                        ),
                    ));
                }
                let list = doc["answers"]
                    .as_array()
                    .filter(|l| !l.is_empty())
                    .ok_or_else(|| {
                        Reply::error(
                            400,
                            "answers: a list of {item, value}, the value each item is accepted as",
                        )
                    })?;
                let mut named: Vec<(i64, String)> = Vec::with_capacity(list.len());
                for a in list {
                    let (Some(item), Some(value)) = (
                        a["item"].as_i64(),
                        a["value"].as_str().filter(|v| !v.trim().is_empty()),
                    ) else {
                        return Err(Reply::error(
                            400,
                            "answers: each {item, value}, the value a word of the axis",
                        ));
                    };
                    named.push((item, value.trim().to_string()));
                }
                let ids: Vec<i64> = named.iter().map(|(i, _)| *i).collect();
                // an item of a sealed sample is never accepted in one move
                let stacks = item_stacks(registry.store(), c.id, &ids)?;
                let (sealed, _) =
                    labels::sealed_now(registry.store(), &stacks, &[]).map_err(labels_err)?;
                if !sealed.is_empty() {
                    return Err(Reply::error(
                        409,
                        format!(
                            "{} of these items are of a sealed certification sample, and each is read alone and blind, never accepted in one move",
                            sealed.len()
                        ),
                    ));
                }
                // record 48 R1: what the seed holds back is read alone
                let seed =
                    campaign::hold_back_seed(registry.store(), c.id).map_err(campaign_err)?;
                let drawn: Vec<i64> = ids
                    .iter()
                    .copied()
                    .filter(|i| campaign::drawn_back(&seed, *i, c.hold_back))
                    .collect();
                if !drawn.is_empty() {
                    return Err(Reply::error(
                        409,
                        format!(
                            "{} of these items are held back to be read alone (the campaign holds back {:.0} %), and never accepted in one move",
                            drawn.len(),
                            c.hold_back * 100.0
                        ),
                    ));
                }
                let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
                // the engine's own suggestion beside each answer, never the caller's
                let mut suggested: Vec<Option<(String, String)>> = Vec::with_capacity(named.len());
                for (item, _) in &named {
                    let it = campaign::item(registry.store(), *item)
                        .map_err(campaign_err)?
                        .filter(|it| it.campaign_id == c.id)
                        .ok_or_else(|| {
                            Reply::error(404, format!("campaign {} has no item {item}", c.name))
                        })?;
                    suggested.push(crate::reader::item_suggestion(
                        registry.store(),
                        &c,
                        it.id,
                        it.stack_id,
                        &q,
                        pack.as_deref(),
                    )?);
                }
                let answers: Vec<String> = named
                    .iter()
                    .map(|(_, v)| campaign::single_answer(&q, v).unwrap_or_else(|| v.clone()))
                    .collect();
                let seconds = crate::reader::page_seconds(c.id, principal, &ids);
                let rows: Vec<campaign::Each<'_>> = named
                    .iter()
                    .zip(&answers)
                    .zip(&suggested)
                    .map(|(((item, _), value), s)| campaign::Each {
                        item: *item,
                        value,
                        suggested: s.as_ref().map(|(v, _)| v.as_str()),
                        suggested_by: s.as_ref().map(|(_, by)| by.as_str()),
                        seconds,
                    })
                    .collect();
                let acting = crate::serve::acting_model(registry, caller)?.map(|m| m.id);
                let given = Given {
                    assignment: 0,
                    principal,
                    author_kind: kind_of(caller),
                    model: acting,
                    value: None,
                    form: None,
                    derivative_id: None,
                    why: None,
                    unsure: false,
                    reasons: None,
                };
                let done = campaign::accept_each(registry, c.id, &rows, &given, &now)
                    .map_err(campaign_err)?;
                // what the seed draws among the items still open is held
                // back now, so a claim offers it to be read alone
                let open =
                    campaign::open_for(registry.store(), &c, principal).map_err(campaign_err)?;
                let held: Vec<i64> = open
                    .iter()
                    .map(|it| it.id)
                    .filter(|i| campaign::drawn_back(&seed, *i, c.hold_back))
                    .collect();
                campaign::hold_back(registry.store(), c.id, &held).map_err(campaign_err)?;
                // record 48: each accepted answer keeps what it derives
                fill_derived(registry, pack.as_deref(), &c)?;
                let answers_now =
                    campaign::answers(registry.store(), c.id).map_err(campaign_err)?;
                let changed: BTreeMap<i64, Option<bool>> =
                    answers_now.iter().map(|a| (a.id, a.changed)).collect();
                let accepted: Vec<Value> = done
                    .accepted
                    .iter()
                    .map(|d| {
                        json!({
                            "item": d.item, "answer": d.answer, "state": d.state,
                            "changed": changed.get(&d.answer).copied().flatten(),
                        })
                    })
                    .collect();
                let refused: Vec<Value> = done
                    .refused
                    .iter()
                    .map(|(item, why)| json!({"item": item, "why": why}))
                    .collect();
                Ok(Reply::ok(json!({
                    "campaign": c.id, "accepted": accepted, "refused": refused,
                    "held_back": held.len(), "seconds": seconds,
                })))
            }
            ["api", "campaigns", which, "stats"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let mut doc = campaign::stats(registry.store(), c.id).map_err(campaign_err)?;
                // record 58 P1 (Wave 7b spec §12.5): each rater by their
                // account's name, never the sign-in subject alone
                let principals: Vec<String> = doc["raters"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|r| r["principal"].as_str().map(str::to_string))
                    .collect();
                let names = nils_registry::names::of(registry.store(), &principals)?;
                for r in doc["raters"].as_array_mut().into_iter().flatten() {
                    if let Some(p) = r["principal"].as_str().map(str::to_string) {
                        r["name"] = json!(nils_registry::names::shown(&names, &p));
                    }
                }
                // blind as the answers are: a rater reads their own row. The
                // maker who does not rate reads the progress, the counts and
                // the pace of every rater (2026-10-30, decision 3), and never
                // what the answers say.
                let all = sees_all(registry.store(), caller, principal, &c)?;
                if !all && crate::results::maker_apart(registry.store(), caller, &c)? {
                    // a tally of the verdicts and reasons of a check is the
                    // answers, counted
                    let strip = |v: &mut Value| {
                        if let Some(m) = v.as_object_mut() {
                            m.remove("verdicts");
                            m.remove("reasons");
                        }
                    };
                    for r in doc["raters"].as_array_mut().into_iter().flatten() {
                        strip(r);
                    }
                    strip(&mut doc["all"]);
                } else if !all {
                    if let Some(list) = doc["raters"].as_array_mut() {
                        list.retain(|r| r["principal"] == principal);
                    }
                    // the totals would give away the other raters' counts
                    if let Some(m) = doc.as_object_mut() {
                        m.remove("all");
                    }
                    doc["blind"] = json!(true);
                }
                Ok(Reply::ok(doc))
            }
            // record 55, ruling 35 (d): the results, for its maker and those
            // who read every answer
            ["api", "campaigns", which, "results"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                crate::results::door(registry, caller, &c)
            }
            // record 48 R2: the certificates of sealed samples
            // record 48, the reference read by judges: an A/B item's sheet,
            // a cause, and how the campaign goes
            ["api", "campaigns", which, "items", item, "ab"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let item = id_of(item)?;
                belongs(registry.store(), c.id, "campaign_item", item)?;
                crate::ab::sheet_door(registry, caller, &c, item)
            }
            ["api", "campaigns", which, "ab"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                crate::ab::summary_door(registry, caller, &c)
            }
            ["api", "campaigns", which, "ab", "decisions"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                crate::ab::decisions_door(registry, caller, &c)
            }
            // pair mode (the post-contrast study, P6): one pair's two
            // stacks, how the campaign goes, and each answer per stack
            ["api", "campaigns", which, "items", item, "pair"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let item = id_of(item)?;
                belongs(registry.store(), c.id, "campaign_item", item)?;
                crate::pair::sheet_door(registry, caller, &c, item)
            }
            ["api", "campaigns", which, "pair"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                crate::pair::summary_door(registry, caller, &c)
            }
            ["api", "campaigns", which, "pair", "values"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                crate::pair::values_door(registry, caller, &c)
            }
            // anchored reading (the post-contrast study): one item's three
            // panels, how the campaign goes, and each answer's candidate
            // record 55 H3, job type 3: a check's item, as the reader reads it
            ["api", "campaigns", which, "items", item, "check"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let item = id_of(item)?;
                belongs(registry.store(), c.id, "campaign_item", item)?;
                crate::checks::item_door(registry, caller, &c, item)
            }
            ["api", "campaigns", which, "items", item, "anchored"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let item = id_of(item)?;
                belongs(registry.store(), c.id, "campaign_item", item)?;
                crate::anchored::sheet_door(registry, caller, &c, item)
            }
            ["api", "campaigns", which, "anchored"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                crate::anchored::summary_door(registry, caller, &c)
            }
            ["api", "campaigns", which, "anchored", "values"] if get => {
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                crate::anchored::values_door(registry, caller, &c)
            }
            ["api", "campaigns", which, "answers", answer, "cause"] if post => {
                let doc = json_body(body)?;
                let c = campaign::find(registry.store(), which).map_err(campaign_err)?;
                let answer = id_of(answer)?;
                belongs(registry.store(), c.id, "campaign_answer", answer)?;
                crate::ab::cause_door(registry, caller, &c, answer, &doc, &now)
            }
            ["api", "certificates"] if get => {
                let list = labels::certificates(registry.store()).map_err(labels_err)?;
                Ok(Reply::ok(json!({
                    "count": list.len(),
                    "certificates": list
                        .iter()
                        .map(|c| {
                            let mut v = c.as_json();
                            v["words"] = json!(c.words());
                            v
                        })
                        .collect::<Vec<_>>(),
                })))
            }
            ["api", "certificates"] if post => {
                person_only(doors, caller, "recording a certificate")?;
                let doc = json_body(body)?;
                let mut ids = Vec::new();
                for m in doc["models"].as_array().into_iter().flatten() {
                    let reference = match m {
                        Value::String(s) => s.clone(),
                        Value::Number(n) => n.to_string(),
                        _ => return Err(Reply::error(400, "models: ids, digests or name@version")),
                    };
                    let found = nils_registry::model::resolve(registry.store(), &reference)?
                        .ok_or_else(|| {
                            Reply::error(404, format!("no registered model answers to {reference}"))
                        })?;
                    ids.push(found.id);
                }
                // record 55 ruling 22 (b): a certificate measures a sample
                // sealed here, or cites the graded run that measured it
                let cert = match (doc["sample"].as_str(), &doc["evidence"]) {
                    (Some(sample), Value::Null) => labels::record_certificate(
                        registry,
                        sample,
                        &ids,
                        &doc["result"],
                        principal,
                        kind_of(caller),
                    ),
                    (None, Value::Null) => {
                        return Err(Reply::error(
                            400,
                            "sample: the sealed sample it measured, as nils labels seal named it; or evidence: the graded run it cites",
                        ));
                    }
                    (None, evidence) => labels::record_cited_certificate(
                        registry,
                        &ids,
                        evidence,
                        &doc["result"],
                        principal,
                        kind_of(caller),
                    ),
                    (Some(_), _) => {
                        return Err(Reply::error(
                            400,
                            "a certificate measures a sample sealed here or cites its graded run, not both",
                        ));
                    }
                }
                .map_err(labels_err)?;
                let mut v = cert.as_json();
                v["words"] = json!(cert.words());
                Ok(Reply::created(v))
            }
            ["api", "certificates", id, "unseal"] if post => {
                person_only(doors, caller, "unsealing a certified sample")?;
                let id = id_of(id)?;
                let cert = labels::certificate(registry.store(), id)
                    .map_err(labels_err)?
                    .ok_or_else(|| Reply::error(404, format!("no certificate {id}")))?;
                let done = labels::unseal(registry, &cert.sample, id, principal, kind_of(caller))
                    .map_err(labels_err)?;
                Ok(Reply::ok(done.as_json()))
            }
            ["api", "label-sets"] if get => {
                let list = labels::list(registry.store()).map_err(labels_err)?;
                let mut out: Vec<Value> = Vec::new();
                for set in &list {
                    if !reads_set(registry.store(), caller, set)? {
                        continue;
                    }
                    let mut v = set.as_json();
                    training_now(registry.store(), set, &mut v);
                    out.push(v);
                }
                Ok(Reply::ok(json!({"count": out.len(), "label_sets": out})))
            }
            ["api", "label-sets"] if post => {
                // record 48: a set of decisions reads the review's decisions,
                // every stack's, which a rater of a campaign does not read
                if !caller.access.holds("review:see") {
                    return Err(Reply::error(
                        403,
                        format!(
                            "a label set of decisions reads the review's decisions and needs review:see; {principal} exports a campaign's labels through its export door"
                        ),
                    ));
                }
                let doc = json_body(body)?;
                no_sealed_flag(&doc)?;
                // record 48 R2: the development labels, everything usable
                // for training and nothing of a sample sealed now
                let for_training = doc["for_training"].as_bool().unwrap_or(false);
                if for_training && doc["staged"].as_bool().unwrap_or(false) {
                    return Err(Reply::error(
                        400,
                        "for_training reads the decisions in force; a staged one never trains",
                    ));
                }
                let axis = match doc["axis"].as_str() {
                    Some(a) => a.to_string(),
                    None if for_training => String::new(),
                    None => return Err(Reply::error(400, "axis: what the labels are of")),
                };
                let authors: Vec<String> = doc["authors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                let campaign_id = match doc["campaign"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| doc["campaign"].as_i64().map(|i| i.to_string()))
                {
                    Some(w) => Some(
                        campaign::find(registry.store(), &w)
                            .map_err(campaign_err)?
                            .id,
                    ),
                    None => None,
                };
                let (handle_id, stacks) = match (&doc["selection"], doc["handle"].as_i64()) {
                    (Value::String(spec), _) => {
                        let (h, keys) =
                            freeze_at_door(doors, registry, ask, caller, spec, Grain::Stack)?;
                        (
                            Some(h),
                            Some(keys.into_iter().map(|(k, _)| k).collect::<Vec<_>>()),
                        )
                    }
                    (_, Some(h)) => {
                        let keys = handle_keys(registry.store(), h, Grain::Stack)?;
                        (Some(h), Some(keys.into_iter().map(|(k, _)| k).collect()))
                    }
                    _ => (None, None),
                };
                let (rows, left_out) = if for_training {
                    labels::training_labels(
                        registry.store(),
                        (!axis.is_empty()).then_some(axis.as_str()),
                        stacks.as_deref(),
                        &authors,
                        campaign_id,
                    )
                    .map_err(labels_err)?
                } else {
                    let rows = labels::decision_labels(
                        registry.store(),
                        &DecisionQuery {
                            axis: &axis,
                            stacks: stacks.as_deref(),
                            authors: &authors,
                            campaign: campaign_id,
                            staged_too: doc["staged"].as_bool().unwrap_or(false),
                        },
                    )
                    .map_err(labels_err)?;
                    // record 48, D1 of the move: a decision on a stack of a
                    // sample sealed now is withheld from every caller but
                    // the certificate's
                    if crate::sealed::reads(&caller.access) {
                        (rows, 0)
                    } else {
                        labels::drop_sealed(registry.store(), rows).map_err(labels_err)?
                    }
                };
                let what = if axis.is_empty() {
                    "training".to_string()
                } else {
                    axis.clone()
                };
                let fallback = if for_training {
                    format!("{what}-training")
                } else {
                    what.clone()
                };
                let name = doc["name"].as_str().unwrap_or(&fallback).to_string();
                let meta = SetMeta {
                    name: &name,
                    kind: "decisions",
                    what: &what,
                    source: json!({
                        "axis": doc["axis"], "authors": authors, "campaign": campaign_id,
                        "selection": doc["selection"], "handle": handle_id,
                        "staged": doc["staged"].as_bool().unwrap_or(false),
                        "for_training": for_training, "left_out_sealed": left_out,
                    }),
                    campaign_id,
                    handle_id,
                    created_by: principal,
                };
                let dir = export_dir(registry.store(), doc["place"].as_str(), &name)?;
                let set = write_set(registry, &dir, true, &rows, &meta)
                    .map_err(|(status, e)| Reply::error(status, e))?;
                let mut v = set_json(&set, None);
                if for_training || left_out > 0 {
                    v["left_out_sealed"] = json!(left_out);
                }
                Ok(Reply::created(v))
            }
            ["api", "label-sets", "register"] if post => {
                let doc = json_body(body)?;
                no_sealed_flag(&doc)?;
                let text = |k: &str| -> Result<String, Reply> {
                    doc[k]
                        .as_str()
                        .map(str::to_string)
                        .ok_or_else(|| Reply::error(400, format!("{k}: the file's text")))
                };
                let name = doc["name"]
                    .as_str()
                    .filter(|n| !n.trim().is_empty())
                    .ok_or_else(|| Reply::error(400, "name: what the set is called"))?
                    .to_string();
                let sha256: BTreeMap<String, String> = match &doc["sha256"] {
                    Value::Object(m) => m
                        .iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                        .collect(),
                    _ => {
                        return Err(Reply::error(
                            400,
                            "sha256: the sha256 of every file of the set, by its name",
                        ));
                    }
                };
                let outside = Outside {
                    name: &name,
                    what: doc["what"].as_str(),
                    labels_tsv: &text("labels_tsv")?,
                    provenance_json: &text("provenance_json")?,
                    sha256: &sha256,
                    created_by: principal,
                };
                let dir = export_dir(registry.store(), doc["place"].as_str(), &name)?;
                let set = register_outside(registry, &dir, &outside)
                    .map_err(|(status, e)| Reply::error(status, e))?;
                Ok(Reply::created(set_json(&set, None)))
            }
            ["api", "label-sets", id] if get => {
                let id = id_of(id)?;
                let set = labels::get(registry.store(), id)
                    .map_err(labels_err)?
                    .filter(|set| reads_set(registry.store(), caller, set).unwrap_or(false))
                    .ok_or_else(|| Reply::error(404, format!("no label set {id}")))?;
                // a session's day is quasi-identifying
                if set.what.starts_with("pick:") {
                    caller.allowed("a label set of sessions", Need::Any, Detail::Quasi)?;
                }
                // a set of forms or free text carries a person's words, which
                // are read at quasi as the answers are: at plain, the set's
                // metadata and counts only
                if plain(caller) && holds_words(&set.what) {
                    return Ok(Reply::ok(set_json(&set, None)));
                }
                // a set of a campaign's answers is as blind as its answers
                // door while the campaign is open: metadata and counts only
                if (set.kind == Of::Answers.name() || set.kind == Of::Outcomes.name())
                    && let Some(cid) = set.campaign_id
                {
                    let c =
                        campaign::find(registry.store(), &cid.to_string()).map_err(campaign_err)?;
                    if !sees_all(registry.store(), caller, principal, &c)? {
                        return Ok(Reply::ok(set_json(&set, None)));
                    }
                }
                // record 48, D1 of the move: a set's labels of a stack of a
                // sample sealed now are withheld, a campaign's answers aside
                // (a person's, as blind as the answers door above)
                let answers = set.kind == Of::Answers.name() || set.kind == Of::Outcomes.name();
                let reads = answers || crate::sealed::reads(&caller.access);
                let mut withheld = 0usize;
                let outside = set.kind == labels::OUTSIDE;
                let mut tsv = |text: String| -> Result<String, Reply> {
                    if reads {
                        return Ok(text);
                    }
                    // record 55 E6: a set from outside, by DICOM identity
                    if outside {
                        let Ok((_, rows)) = labels::outside_canonical(&text) else {
                            return Ok(text);
                        };
                        let marks = labels::outside_sealed_marks(registry.store(), &rows)
                            .map_err(labels_err)?;
                        withheld = marks.iter().filter(|m| **m).count();
                        if withheld == 0 {
                            return Ok(text);
                        }
                        let mut kept = labels::OUTSIDE_COLUMNS.join("\t");
                        kept.push('\n');
                        for (r, sealed) in rows.iter().zip(marks) {
                            if !sealed {
                                kept.push_str(
                                    &[
                                        r.study.as_str(),
                                        &r.series,
                                        &r.stack_key,
                                        &r.sop,
                                        &r.what,
                                        &r.value,
                                        &r.author_kind,
                                        &r.author,
                                    ]
                                    .join("\t"),
                                );
                                kept.push('\n');
                            }
                        }
                        return Ok(kept);
                    }
                    let (kept, n) = withhold_tsv(registry.store(), &text)?;
                    withheld = n;
                    Ok(kept)
                };
                let text = set
                    .path
                    .as_deref()
                    .and_then(|p| std::fs::read_to_string(Path::new(p).join("labels.tsv")).ok())
                    .map(&mut tsv)
                    .transpose()?;
                let files = set.path.as_deref().map(|p| {
                    let dir = Path::new(p);
                    json!({
                        "labels.tsv": text,
                        "provenance.json": std::fs::read_to_string(dir.join("provenance.json"))
                            .ok()
                            .and_then(|t| serde_json::from_str::<Value>(&t).ok()),
                    })
                });
                let mut v = set_json(&set, files);
                training_now(registry.store(), &set, &mut v);
                if withheld > 0 {
                    v["withheld_sealed"] = json!(withheld);
                }
                Ok(Reply::ok(v))
            }
            ["api", "decisions", "commit"] if post => {
                let doc = json_body(body)?;
                let campaign_id = match doc["campaign"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| doc["campaign"].as_i64().map(|i| i.to_string()))
                {
                    Some(w) => Some(
                        campaign::find(registry.store(), &w)
                            .map_err(campaign_err)?
                            .id,
                    ),
                    None => None,
                };
                // record 45 E3: a value of the axis, or several joined; an
                // empty text for "no value here", and null for not asked
                let value_of = |key: &str| -> Result<Option<String>, Reply> {
                    Ok(match doc.get(key) {
                        None | Some(Value::Null) => None,
                        Some(Value::String(s)) => Some(s.clone()),
                        Some(Value::Array(list)) => Some(
                            list.iter()
                                .map(|v| {
                                    v.as_str().map(str::to_string).ok_or_else(|| {
                                        Reply::error(
                                            400,
                                            format!("{key}: a value or a list of values"),
                                        )
                                    })
                                })
                                .collect::<Result<Vec<_>, _>>()?
                                .join(","),
                        ),
                        Some(_) => {
                            return Err(Reply::error(
                                400,
                                format!("{key}: a value or a list of values"),
                            ));
                        }
                    })
                };
                let stacks = match &doc["stacks"] {
                    Value::Null => None,
                    Value::Array(list) => Some(
                        list.iter()
                            .map(|v| {
                                v.as_i64()
                                    .ok_or_else(|| Reply::error(400, "stacks: a list of stack ids"))
                            })
                            .collect::<Result<Vec<_>, _>>()?,
                    ),
                    _ => return Err(Reply::error(400, "stacks: a list of stack ids")),
                };
                let model = doc["model"]
                    .as_str()
                    .map(str::to_string)
                    .or_else(|| doc["model"].as_i64().map(|i| i.to_string()));
                let axis = doc["axis"].as_str().map(str::to_string);
                // review round, 2026-12-10: the staged items one run made,
                // the scans one dataset holds, as the proposals doors read
                // them
                let within = crate::proposal_doors::within_body(registry, &doc)?;
                let served = doors
                    .pack_dir
                    .as_ref()
                    .and_then(|dir| nils_pack::load(&dir.join(&doors.ask_pack), None).ok());
                let filter = nils_registry::review::CommitFilter {
                    min_confidence: doc["min_confidence"].as_f64(),
                    campaign: campaign_id,
                    model,
                    names: value_names(served.as_ref(), axis.as_deref()),
                    axis,
                    from: value_of("from")?,
                    to: value_of("to")?,
                    stacks,
                    run: within.run,
                    dataset: within.dataset.clone(),
                };
                let done = nils_registry::review::commit_where(
                    registry,
                    &filter,
                    doc["anyway"].as_bool().unwrap_or(false),
                    principal,
                    kind_of(caller),
                )
                .map_err(|e| match e {
                    nils_registry::review::Error::Refused(m) => Reply::error(409, m),
                    other => Reply::error(500, other.to_string()),
                })?;
                // 2026-11-05: in force means every page reads it, so the
                // scans the decisions reach are re-sorted; UX round 5: as a
                // queued job, so the door answers at once (a commit of
                // 50,006 scans held the desk's dialog for three minutes)
                let resort = crate::resort_job::queue_resort_committed(
                    registry,
                    doors.pack_dir.as_deref(),
                    principal,
                    &done.decisions,
                );
                Ok(Reply::ok(json!({
                    "committed": done.decisions, "items": done.items, "left": done.left,
                    "split": done.split, "left_out_sealed": done.left_out_sealed,
                    "left_held": done.left_held, "resort": resort,
                    "filter": within.as_json(),
                })))
            }
            _ => Err(Reply::error(
                404,
                format!("{method} /{} is not a door", segs.join("/")),
            )),
        }
    })())
}

/// Record 48, D1 of the move: whether the caller reads a stack blind: it is
/// of a sample sealed now, and the caller does not hold the certificate's
/// grant. Sealed means sealed on every door, for a rater, an adjudicator,
/// a reviewer and an admin alike.
/// Record 48: an A/B campaign is settled one item at a time, from its
/// candidates; no batch, no gallery.
fn ab_one_by_one(c: &campaign::Campaign) -> Result<(), Reply> {
    if nils_registry::ab::is_ab(c) {
        return Err(Reply::error(
            409,
            format!(
                "campaign {} settles candidates one item at a time: no batches, no gallery",
                c.name
            ),
        ));
    }
    Ok(())
}

/// Record 55 D6 (spec §11.4): a campaign whose answers train or measure is
/// read blind first, one item at a time; a batch or a gallery would show
/// many items' suggestions before any answer, so neither is served.
fn blind_one_by_one(store: &mut Store, c: &campaign::Campaign) -> Result<(), Reply> {
    let purpose = nils_registry::blind::purpose(store, c.id)?;
    // record 58 P1 (Wave 7b spec §12.2): a verify campaign is read one
    // stack per screen, its proposal first; a batch or a gallery would
    // show many proposals at once, planted values among them
    if nils_registry::verify::is_verify(&purpose) {
        return Err(Reply::error(
            409,
            format!(
                "campaign {} is for verify, so it is read one stack per screen with its proposal first, never in a batch or a gallery",
                c.name
            ),
        ));
    }
    if nils_registry::blind::blind_purpose(&purpose) && c.suggest != campaign::Suggest::None {
        return Err(Reply::error(
            409,
            format!(
                "campaign {} is for {purpose}, so it is read blind first: each item is answered before its suggestion shows, never in a batch or a gallery",
                c.name
            ),
        ));
    }
    Ok(())
}

/// Record 55 D6: whether a rater of a blind-first campaign is shown an
/// item's suggestion now, which is only once they answered it; the reveal
/// is kept, so an answer after it is not blind.
fn revealed_to(
    store: &mut Store,
    c: &campaign::Campaign,
    item: i64,
    principal: &str,
) -> Result<bool, Reply> {
    let purpose = nils_registry::blind::purpose(store, c.id)?;
    if !nils_registry::blind::blind_purpose(&purpose) || c.suggest == campaign::Suggest::None {
        return Ok(true);
    }
    let answered = campaign::mine(store, c.id, principal)
        .map_err(campaign_err)?
        .iter()
        .any(|a| a.item_id == item);
    if answered {
        nils_registry::blind::campaign_reveal(store, c.id, item, principal)?;
    }
    Ok(answered)
}

pub(crate) fn blind_to(store: &mut Store, caller: &Caller, stack: i64) -> Result<bool, Reply> {
    Ok(!blind_among(store, caller, &[stack])?.is_empty())
}

/// Whether a campaign's doors keep what the rules and System 1 said of its
/// stacks from everyone who reads them there: a campaign made to suggest
/// none or imported shows no rules' answer, no evidence line that would
/// reveal it and nothing filled in from it (its doors alone: a registry-wide
/// seal is a sealed sample's).
pub(crate) fn hides_rules(c: &campaign::Campaign) -> bool {
    !c.suggest.shows_rules()
}

/// Record 48, D1 of the move: the stacks of these a caller reads blind.
pub(crate) fn blind_among(
    store: &mut Store,
    caller: &Caller,
    stacks: &[i64],
) -> Result<std::collections::BTreeSet<i64>, Reply> {
    Ok(crate::sealed::withheld(store, &caller.access, stacks)?)
}

/// Record 48 R2: a certificate and the unseal are a person's acts; an
/// agent's or a model's token is refused, whatever grants it holds.
fn person_only(doors: &Doors, caller: &Caller, act: &str) -> Result<(), Reply> {
    // two people are told apart by the identity the engine verified,
    // never by a local user name
    if !doors.identity_verified() {
        return Err(Reply::error(
            403,
            format!("{act} needs a verified identity; this engine runs with --auth off"),
        ));
    }
    let kind = kind_of(caller);
    if kind != "person" {
        return Err(Reply::error(
            403,
            format!(
                "{act} is a person's act, and this caller acts as {}",
                nils_registry::a_or_an(kind)
            ),
        ));
    }
    Ok(())
}

/// Record 48 R2: whether a set trains now, under the seals in force: a set
/// written while its sample was sealed trains once a certificate unseals
/// the sample. One reading for the list door and the set's own door.
fn training_now(store: &mut Store, set: &LabelSet, v: &mut Value) {
    if set.sealed && labels::usable_for_training(store, set.id).is_ok() {
        v["training"] = json!("allowed: its sample was unsealed by a certificate (record 48 R2)");
    }
    // record 55 E6: a set from outside is read again by DICOM identity;
    // record 55 D6 and D7: a campaign's set trains only where every answer
    // was given blind and the campaign is no audit
    if (set.kind == labels::OUTSIDE || set.campaign_id.is_some())
        && let Err(e) = labels::usable_for_training(store, set.id)
    {
        v["training"] = json!(format!("refused: {e}"));
    }
}

/// Record 48, D1 of the move: a `labels.tsv` less its lines of a stack of a
/// sample sealed now, and how many went.
fn withhold_tsv(store: &mut Store, text: &str) -> Result<(String, usize), Reply> {
    let stack_of = |line: &str| line.split('\t').next().and_then(|c| c.parse::<i64>().ok());
    let stacks: Vec<i64> = text.lines().skip(1).filter_map(stack_of).collect();
    let sealed = crate::sealed::now(store, &stacks)?;
    if sealed.is_empty() {
        return Ok((text.to_string(), 0));
    }
    let mut out = String::with_capacity(text.len());
    let mut n = 0usize;
    for (i, line) in text.lines().enumerate() {
        if i > 0 && stack_of(line).is_some_and(|k| sealed.contains(&k)) {
            n += 1;
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    Ok((out, n))
}

/// Record 40 R3: whether a set is sealed is the registry's finding, from
/// the samples an operator sealed, and never the caller's to say.
fn no_sealed_flag(doc: &Value) -> Result<(), Reply> {
    if doc.get("sealed").is_some() {
        return Err(Reply::error(
            400,
            "sealed is not the caller's to say: a set is sealed when any of its items is of a sample an operator sealed (nils labels seal)",
        ));
    }
    Ok(())
}

/// Whether a set's labels may hold a person's words: a form's, a free
/// answer's, or the form beside a derivative.
fn holds_words(what: &str) -> bool {
    what == "form" || what == "free" || what.starts_with("derivative:")
}

/// Whether the caller reads at detail plain, where a campaign's doors
/// leave out what is quasi-identifying or free text.
/// Record 45: rating is blind until the campaign closes. A rater reads
/// their own answers; an adjudicator of the campaign and a holder of
/// review:work read every one, at the answers door, through an export of
/// the answers and in the label set it wrote.
pub(crate) fn sees_all(
    store: &mut Store,
    caller: &Caller,
    principal: &str,
    c: &campaign::Campaign,
) -> Result<bool, Reply> {
    Ok(c.status == "closed"
        || caller.access.holds("review:work")
        || c.adjudicators().iter().any(|p| p == principal)
        || campaign::assignments(store, c.id)
            .map_err(campaign_err)?
            .iter()
            .any(|a| a.role == "adjudicator" && a.principal.as_deref() == Some(principal)))
}

/// Record 48: whether the caller reads every campaign, as a holder of
/// review:work reads every answer. Anyone else reads the campaigns of their
/// own ([`own`]); `campaigns:see` alone does not open another's, since every
/// holder of `campaigns:work` holds it.
pub(crate) fn oversees(caller: &Caller) -> bool {
    caller.access.holds("review:work")
}

/// Record 48: whether a campaign is the caller's own: they made it, it
/// names them as a rater or an adjudicator, or they hold an assignment in
/// it. It fails closed: a campaign that names no raters is no one's but its
/// maker's, and is rated by those who read every campaign.
fn own(store: &mut Store, caller: &Caller, c: &campaign::Campaign) -> Result<bool, Reply> {
    let p = caller.principal.as_str();
    if c.owner == p || rates_in(caller, c) {
        return Ok(true);
    }
    Ok(campaign::assignments(store, c.id)
        .map_err(campaign_err)?
        .iter()
        .any(|a| a.principal.as_deref() == Some(p)))
}

/// Whether the caller is named in a campaign as a rater or an adjudicator.
/// A campaign that names no raters opens nothing through this.
pub(crate) fn rates_in(caller: &Caller, c: &campaign::Campaign) -> bool {
    let p = caller.principal.as_str();
    c.raters().iter().any(|r| r == p) || c.adjudicators().iter().any(|a| a == p)
}

/// Record 48: a campaign as a caller reads it who does not read every
/// answer: an item another person has been given keeps its state and loses
/// its outcome, agreement and metric, which are that person's; only the
/// caller's own assignments are listed, or with `leases` (the campaign's
/// maker, 2026-11-05) every one, which says who holds an item and until
/// when and never an answer; the open agreement is left out.
fn blind_view(v: &mut Value, principal: &str, leases: bool) {
    let mut others = std::collections::BTreeSet::new();
    if let Some(list) = v["assignments"].as_array_mut() {
        for a in list.iter() {
            if a["principal"].as_str() != Some(principal)
                && let Some(item) = a["item_id"].as_i64()
            {
                others.insert(item);
            }
        }
        if !leases {
            list.retain(|a| a["principal"].as_str() == Some(principal));
        }
    }
    for it in v["items"].as_array_mut().into_iter().flatten() {
        if it["id"].as_i64().is_some_and(|id| others.contains(&id))
            && let Some(m) = it.as_object_mut()
        {
            for key in ["outcome", "agreement", "metric"] {
                m.insert(key.into(), Value::Null);
            }
            m.insert("blind".into(), json!(true));
        }
    }
    if let Some(m) = v.as_object_mut() {
        m.remove("agreement");
    }
}

/// Record 48: whether the caller reads a label set: a reader of the review
/// reads every set; anyone else the sets they wrote and those of their own
/// campaigns.
fn reads_set(store: &mut Store, caller: &Caller, set: &LabelSet) -> Result<bool, Reply> {
    if caller.access.holds("review:see") || set.created_by == caller.principal {
        return Ok(true);
    }
    match set.campaign_id {
        Some(cid) => match campaign::get(store, cid).map_err(campaign_err)? {
            Some(c) => own(store, caller, &c),
            None => Ok(false),
        },
        None => Ok(false),
    }
}

/// Record 48: the open campaign through which a caller who does not hold
/// query:see may read a stack's pictures: one that names them as a rater or
/// an adjudicator and whose items hold the stack, or for a campaign of sessions, a session the
/// stack is of. None when there is no such campaign.
pub(crate) fn pictures_through(
    store: &mut Store,
    caller: &Caller,
    stack: i64,
) -> Result<Option<i64>, Reply> {
    for id in showing(store, stack)? {
        if let Some(c) = campaign::get(store, id).map_err(campaign_err)?
            && c.status == "open"
            && rates_in(caller, &c)
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// Record 55 H3 (job type 3): the open campaign a caller rates in through
/// which they read a result, its parts and, with `stack`, its layer on that
/// stack: one whose items hold the result (a check item names it, or an
/// item's inputs do) and,
/// with a stack, whose items or panels show the stack, as
/// [`pictures_through`] finds them. None when no such campaign is open.
pub(crate) fn results_through(
    store: &mut Store,
    caller: &Caller,
    derivative: i64,
    stack: Option<i64>,
) -> Result<Option<i64>, Reply> {
    let shown = match stack {
        Some(s) => Some(showing(store, s)?),
        None => None,
    };
    let sql = format!(
        "SELECT i.campaign_id, {} FROM {} i JOIN {} c ON c.id = i.campaign_id \
         WHERE c.status = 'open' AND i.input_derivative_ids IS NOT NULL",
        store.dialect().text_of_qualified(
            Some("i"),
            nils_registry::schema::table("campaign_item")
                .column("input_derivative_ids")
                .expect("input_derivative_ids"),
        ),
        store.qualified("campaign_item"),
        store.qualified("campaign"),
    );
    let mut holding: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    // a check's items name their result
    holding.extend(crate::checks::campaigns_holding(store, derivative)?);
    for r in store.query(&sql, &[])? {
        let ids: Vec<i64> = r
            .opt_text(1)?
            .and_then(|t| serde_json::from_str(t).ok())
            .unwrap_or_default();
        if ids.contains(&derivative) {
            holding.insert(r.int(0)?);
        }
    }
    for id in holding {
        if shown.as_ref().is_some_and(|s| !s.contains(&id)) {
            continue;
        }
        if let Some(c) = campaign::get(store, id).map_err(campaign_err)?
            && c.status == "open"
            && rates_in(caller, &c)
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// The open campaigns whose items or panels show a stack: an item of the
/// stack, a pair's side, an anchored panel, or a session item of the
/// stack's session.
fn showing(store: &mut Store, stack: i64) -> Result<std::collections::BTreeSet<i64>, Reply> {
    let d = store.dialect();
    let mut asked: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    let sql = format!(
        "SELECT DISTINCT i.campaign_id FROM {} i JOIN {} c ON c.id = i.campaign_id \
         WHERE c.status = 'open' AND i.stack_id = {}",
        store.qualified("campaign_item"),
        store.qualified("campaign"),
        d.param(1, Type::Int)
    );
    for r in store.query(&sql, &[Param::Int(stack)])? {
        asked.insert(r.int(0)?);
    }
    // pair mode: an item of a pair campaign names neither of its stacks;
    // they are kept by side
    asked.extend(crate::pair::campaigns_showing(store, stack)?);
    // anchored reading: nor does an item of an anchored campaign; its
    // panels do
    asked.extend(crate::anchored::campaigns_showing(store, stack)?);
    // record 55 H3: nor does a check's; its panels do, and "+ scan" opens
    // the other scans of the made-on scan's frame
    asked.extend(crate::checks::campaigns_showing(store, stack)?);
    // the sessions the stack is of, each its subject and its day
    let sql = format!(
        "SELECT DISTINCT sc.subject_id, {} FROM {} k JOIN {} r ON r.id = k.series_id \
         JOIN {} cs ON cs.study_id = r.study_id JOIN {} sc ON sc.id = cs.session_id \
         WHERE k.id = {}",
        d.text_of_qualified(
            Some("sc"),
            nils_registry::schema::table("session_cache")
                .column("first")
                .expect("first"),
        ),
        store.qualified("stack"),
        store.qualified("series"),
        store.qualified("session_cache_study"),
        store.qualified("session_cache"),
        d.param(1, Type::Int),
    );
    let day = |t: &str| t.chars().take(10).collect::<String>();
    let mut sessions: Vec<(i64, String)> = Vec::new();
    for r in store.query(&sql, &[Param::Int(stack)])? {
        if let Some(first) = r.opt_text(1)? {
            sessions.push((r.int(0)?, day(first)));
        }
    }
    for (subject, first) in sessions {
        let sql = format!(
            "SELECT i.campaign_id, {} FROM {} i JOIN {} c ON c.id = i.campaign_id \
             WHERE c.status = 'open' AND i.subject_id = {}",
            d.text_of_qualified(
                Some("i"),
                nils_registry::schema::table("campaign_item")
                    .column("session_day")
                    .expect("session_day"),
            ),
            store.qualified("campaign_item"),
            store.qualified("campaign"),
            d.param(1, Type::Int)
        );
        for r in store.query(&sql, &[Param::Int(subject)])? {
            if r.opt_text(1)?.is_some_and(|t| day(t) == first) {
                asked.insert(r.int(0)?);
            }
        }
    }
    Ok(asked)
}

pub(crate) fn plain(caller: &Caller) -> bool {
    caller.access.detail < Detail::Quasi
}

/// An item at detail plain: a session is named by its subject and the day
/// it opened, which are quasi-identifying, so a session's item keeps its id
/// and position and loses both, with the key that spells them; a form or a
/// free text the item came to is left out, as the answers' are.
pub(crate) fn plain_item(v: &mut Value, grain: &str, free: bool) {
    let Some(m) = v.as_object_mut() else {
        return;
    };
    if grain == "session" {
        m.remove("subject_id");
        m.remove("session_day");
        m.remove("key");
    }
    if let Some(Value::Object(o)) = m.get_mut("outcome") {
        o.remove("form");
        if free {
            o.remove("value");
        }
    }
}

/// An answer at detail plain: no why, no form, no actor detail, and no
/// value where the value is free text.
pub(crate) fn plain_answer(v: &mut Value, free: bool) {
    let Some(m) = v.as_object_mut() else {
        return;
    };
    // record 58 P1, amended: a rater's reasons are their own words, as
    // their why is
    for field in ["why", "form", "actor_detail", "reasons"] {
        m.remove(field);
    }
    if free {
        m.remove("value");
    }
}

/// Whether a row of a campaign's table belongs to the campaign the path
/// names, so that one campaign's path never reaches another's rows.
pub(crate) fn belongs(store: &mut Store, campaign: i64, t: &str, id: i64) -> Result<(), Reply> {
    let d = store.dialect();
    let sql = format!(
        "SELECT campaign_id FROM {} WHERE id = {}",
        store.qualified(t),
        d.param(1, Type::Int)
    );
    match store.query_opt(&sql, &[Param::Int(id)])? {
        Some(r) if r.int(0)? == campaign => Ok(()),
        _ => Err(Reply::error(
            404,
            format!("campaign {campaign} has no {id} of that kind"),
        )),
    }
}

/// The stacks of some items of a campaign.
fn item_stacks(store: &mut Store, campaign: i64, items: &[i64]) -> Result<Vec<i64>, Reply> {
    let mut out = Vec::new();
    for chunk in items.chunks(500) {
        let ids = chunk
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT stack_id FROM {} WHERE campaign_id = {} AND id IN ({ids}) AND stack_id IS NOT NULL",
            store.qualified("campaign_item"),
            store.dialect().param(1, Type::Int)
        );
        for r in store.query(&sql, &[Param::Int(campaign)])? {
            out.push(r.int(0)?);
        }
    }
    Ok(out)
}

/// Record 50 R3: one suggestion as a door's body gives it:
/// `{stack | item | series, value, confidences, author}`.
fn given_of_json(v: &Value) -> Result<nils_registry::suggestion::Given, Reply> {
    let bad = || {
        Reply::error(
            400,
            "suggestions: each {stack | item | series, value, confidences: {value: p}, author, reasons: {axis: text}}",
        )
    };
    let mut confidences = BTreeMap::new();
    match &v["confidences"] {
        Value::Null => {}
        Value::Object(m) => {
            for (k, p) in m {
                confidences.insert(k.clone(), p.as_f64().ok_or_else(bad)?);
            }
        }
        _ => return Err(bad()),
    }
    let g = nils_registry::suggestion::Given {
        item: v["item"].as_i64(),
        stack: v["stack"].as_i64().or_else(|| v["stack_id"].as_i64()),
        series: v["series"].as_str().map(str::to_string),
        value: v["value"].as_str().map(str::to_string),
        confidences,
        author: v["author"].as_str().map(str::to_string),
        // record 58 P1, amended 2026-12-12: the source's reason for each
        // axis, held to the question by the import
        reasons: match &v["reasons"] {
            Value::Null => None,
            r @ Value::Object(_) => Some(r.clone()),
            _ => return Err(bad()),
        },
    };
    if (g.item.is_none() && g.stack.is_none() && g.series.is_none())
        || (g.value.is_none() && g.confidences.is_empty())
    {
        return Err(bad());
    }
    Ok(g)
}

/// Record 50 R3: bring suggestions into a campaign, each value and class
/// read in any name the served pack gives it, in any case.
#[allow(clippy::too_many_arguments)]
pub(crate) fn import_suggestions(
    registry: &mut Registry,
    c: &campaign::Campaign,
    rows: &[nils_registry::suggestion::Given],
    author: Option<&str>,
    source: Option<&str>,
    who: &str,
    pack: Option<&nils_pack::Pack>,
    dry_run: bool,
) -> Result<nils_registry::suggestion::Imported, Reply> {
    let q = c.question().map_err(campaign_err)?;
    let mut names: BTreeMap<String, String> = BTreeMap::new();
    if let Some(axis) = campaign::single_axis(&q) {
        for (k, v) in value_names(pack, Some(&axis)) {
            names.insert(k.to_lowercase(), v);
        }
        for v in crate::reader::single_vocabulary(&q, &axis, pack) {
            names.insert(v.to_lowercase(), v);
        }
    }
    nils_registry::suggestion::import(
        registry,
        &nils_registry::suggestion::Import {
            campaign: c.id,
            rows,
            author,
            source,
            who,
            names: &names,
            dry_run,
        },
        &nils_registry::time::now_iso(),
    )
    .map_err(campaign_err)
}

/// Record 48 R1: what the engine suggests for the item an assignment
/// leased, for the answer to keep beside it, with who suggested it (record
/// 50 R3).
fn suggested_for(
    store: &mut Store,
    c: &campaign::Campaign,
    assignment: i64,
    pack: Option<&nils_pack::Pack>,
    now: &str,
) -> Result<Option<(String, String)>, Reply> {
    let Ok(q) = c.question() else {
        return Ok(None);
    };
    if !matches!(
        q,
        campaign::Question::Axis { .. } | campaign::Question::Axes { .. }
    ) || nils_registry::ab::is_ab(c)
    {
        return Ok(None);
    }
    let sql = format!(
        "SELECT i.id, i.stack_id FROM {} a JOIN {} i ON i.id = a.item_id WHERE a.id = {}",
        store.qualified("campaign_assignment"),
        store.qualified("campaign_item"),
        store.dialect().param(1, Type::Int)
    );
    let Some(r) = store.query_opt(&sql, &[Param::Int(assignment)])? else {
        return Ok(None);
    };
    let (item, stack) = (r.int(0)?, r.opt_int(1)?);
    proposal_shown(store, c, item, stack, &q, pack, now)
}

/// Record 58 P1 (Wave 7b spec §12.3): the proposal an item shows, with who
/// made it. In a verify campaign a planted item's planted axis says the
/// wrong value in place of the proposal's ([`nils_registry::verify::shown`]),
/// fixed the first time it is served and kept beside the answer as what
/// was shown; any other campaign's proposal is as the reader finds it. A
/// plant never lands on an axis whose value the pack's default gave on the
/// item's stack (amended 2026-12-12), found by the test the item's reasons
/// mark the default by ([`crate::verify_reasons::by_default`]).
pub(crate) fn proposal_shown(
    store: &mut Store,
    c: &campaign::Campaign,
    item: i64,
    stack: Option<i64>,
    q: &campaign::Question,
    pack: Option<&nils_pack::Pack>,
    now: &str,
) -> Result<Option<(String, String)>, Reply> {
    let Some((value, by)) = crate::reader::item_suggestion(store, c, item, stack, q, pack)? else {
        return Ok(None);
    };
    if !nils_registry::verify::is_verify(&nils_registry::blind::purpose(store, c.id)?) {
        return Ok(Some((value, by)));
    }
    // the stack's axes the default gave, read only for a plant still to be
    // fixed: a plant fixed is kept as written, and an item not planted
    // shows its proposal as it is
    let to_fix = nils_registry::verify::planted_item(store, c.id, item)?
        .is_some_and(|p| p.served_at.is_none());
    let by_default = match stack {
        Some(s) if to_fix => crate::verify_reasons::by_default(store, s, pack)?,
        _ => BTreeSet::new(),
    };
    let shown = nils_registry::verify::shown(store, c, item, &value, &by_default, now)
        .map_err(campaign_err)?;
    Ok(Some((shown, by)))
}

/// One side of an A/B item of a verify campaign: its proposal, as an
/// answer to the question keeps it, and the suggestions brought in that
/// said it, the latest first (none for the rules' and System 1's).
pub(crate) type Side = (String, Vec<nils_registry::suggestion::Suggestion>);

/// Record 58 P1 (Wave 7b spec §12.2): where two sources disagree on an
/// item of a verify campaign, both proposals as A and B, unlabelled, in an
/// order the campaign's seed draws per item; none where the sources agree,
/// one source alone spoke, or the item is planted, which shows its planted
/// proposal alone. The sources of an imported campaign are its imports'
/// authors (the latest first); of a rules campaign, the pack's rules and
/// System 1. Each side keeps the suggestions that said it, which is where
/// its reason is found (record 58 P1, amended 2026-12-12).
pub(crate) fn ab_sides(
    store: &mut Store,
    c: &campaign::Campaign,
    item: i64,
    stack: i64,
    q: &campaign::Question,
    pack: Option<&nils_pack::Pack>,
) -> Result<Option<[Side; 2]>, Reply> {
    if nils_registry::verify::planted_item(store, c.id, item)?.is_some() {
        return Ok(None);
    }
    let said: Vec<Side> = if c.suggest.shows_imported() {
        let mut out: Vec<Side> = Vec::new();
        for s in nils_registry::suggestion::of_items(store, c.id, &[item])
            .map_err(campaign_err)?
            .remove(&item)
            .unwrap_or_default()
        {
            match out.iter_mut().find(|(v, _)| *v == s.value) {
                Some((_, by)) => by.push(s),
                None => out.push((s.value.clone(), vec![s])),
            }
        }
        out
    } else {
        crate::reader::sources(store, stack, q, pack)?
            .into_iter()
            .map(|(v, _)| (v, Vec::new()))
            .collect()
    };
    if said.len() < 2 {
        return Ok(None);
    }
    let seed = nils_registry::verify::planting(store, c.id)?
        .map(|p| p.seed)
        .unwrap_or_default();
    let mut said = said.into_iter();
    let (Some(a), Some(b)) = (said.next(), said.next()) else {
        return Ok(None);
    };
    Ok(Some(
        if nils_registry::verify::coin(&seed, &format!("ab:{item}")) {
            [b, a]
        } else {
            [a, b]
        },
    ))
}

/// The A and B of [`ab_sides`] as the item's reading says them: each an
/// answer's value, an axes question's as an object; null where there are
/// none.
fn ab_json(c: &campaign::Campaign, sides: Option<&[Side; 2]>) -> Value {
    match sides {
        None => Value::Null,
        Some(pair) => json!(
            pair.iter()
                .map(|(v, _)| {
                    let mut x = json!(v);
                    axes_value(&c.question, &mut x);
                    x
                })
                .collect::<Vec<_>>()
        ),
    }
}

/// Record 45: an axes answer is kept as one text, and read as the object
/// it is.
pub(crate) fn axes_value(question: &Value, value: &mut Value) {
    if question["kind"] == "axes"
        && let Some(text) = value.as_str()
        && let Ok(v) = serde_json::from_str::<Value>(text)
        && v.is_object()
    {
        *value = v;
    }
}

pub(crate) fn shown(store: &mut Store, c: &campaign::Campaign) -> Result<Value, Reply> {
    let mut v = c.as_json();
    // record 55 D6 and D7: what its answers are for
    let purpose = nils_registry::blind::purpose(store, c.id)?;
    // 2026-11-05: whether its maker may set the share a batch holds back to
    // none, which a curation pass of one's own may and a study may not
    v["hold_back_none"] = json!(campaign::hold_back_allowed(0.0, &purpose));
    v["purpose"] = json!(purpose);
    // 2026-11-05: the close it runs or ran as a job, which a page follows
    v["close_job"] = campaign::close_job(store, c.id)
        .map_err(campaign_err)?
        .map_or(Value::Null, |j| campaign::close_job_json(&j));
    // record 58 P1 (Wave 7b spec §12.7): how a verify campaign plants, the
    // share, the count and whether the list is opened; the seed and the
    // list once it is. Null on any other campaign.
    v["planted"] = json!(nils_registry::verify::summary(store, c.id)?);
    v["counts"] = campaign::counts(store, c.id).map_err(campaign_err)?;
    v["items"] = json!(
        campaign::items(store, c.id)
            .map_err(campaign_err)?
            .iter()
            .map(|it| {
                let mut j = it.as_json();
                axes_value(&c.question, &mut j["outcome"]["value"]);
                j
            })
            .collect::<Vec<_>>()
    );
    v["assignments"] = json!(
        campaign::assignments(store, c.id)
            .map_err(campaign_err)?
            .iter()
            .map(campaign::Assignment::as_json)
            .collect::<Vec<_>>()
    );
    if c.status == "open" {
        v["agreement"] = campaign::agreement(store, c.id).map_err(campaign_err)?;
    }
    // after type 3's pipe test: a closed check holding an item its close
    // refused, whose question is open, is closed again by a person
    v["close_again"] = json!(campaign::closes_again(store, c).map_err(campaign_err)?);
    Ok(v)
}

fn set_json(set: &LabelSet, files: Option<Value>) -> Value {
    let mut v = set.as_json();
    if let Some(f) = files {
        v["files"] = f;
    }
    v
}

// ------------------------------------------------ freezing a selection

/// The keys a handle named, each with its subject.
type Keys = Vec<(i64, Option<i64>)>;

/// The document that freezes a saved selection into a list of stacks or
/// sessions: the selection as its opening set and, when its grain is wider,
/// the stacks or sessions under it, at record level so that the handle
/// keeps the keys.
pub(crate) fn freeze_document(
    name: &str,
    version: u64,
    grain: Grain,
    want: Grain,
) -> Result<Value, String> {
    let from = format!("selection:{name}@{version}");
    let mut sets = serde_json::Map::new();
    sets.insert("start".into(), json!({"grain": grain.name(), "from": from}));
    let out = if grain == want {
        "start"
    } else {
        let under = matches!(
            (grain, want),
            (Grain::Subject | Grain::Session, Grain::Stack) | (Grain::Subject, Grain::Session)
        );
        if !under {
            return Err(format!(
                "selection {name}@{version} is a {} set, and a campaign of {}s cannot be made from it",
                grain.name(),
                want.name()
            ));
        }
        sets.insert("items".into(), json!({"grain": want.name(), "of": "start"}));
        "items"
    };
    Ok(json!({"ast_version": 1, "sets": sets, "out": {"set": out, "level": "record"}}))
}

/// A selection as `name@version`, or its current version.
fn selection_spec(spec: &str) -> (&str, Option<u64>) {
    let spec = spec.strip_prefix("selection:").unwrap_or(spec);
    match spec.rsplit_once('@') {
        Some((n, v)) => (n, v.parse::<u64>().ok()),
        None => (spec, None),
    }
}

/// The keys of a handle, each with its subject; refused unless the handle
/// is of the grain wanted and still keeps its rows.
pub(crate) fn handle_keys(
    store: &mut Store,
    handle: i64,
    want: Grain,
) -> Result<Vec<(i64, Option<i64>)>, Reply> {
    let h = nils_ask::handle::get(store, handle)?
        .ok_or_else(|| Reply::error(404, format!("no handle {handle}")))?;
    if h.grain != want {
        return Err(Reply::error(
            400,
            format!(
                "handle {handle} is a {} set; this wants {}s",
                h.grain.name(),
                want.name()
            ),
        ));
    }
    if !h.has_rows() || h.withdrawn_at.is_some() || h.truncated {
        return Err(Reply::error(
            409,
            format!("handle {handle} keeps no complete list of keys; run its question again"),
        ));
    }
    Ok(nils_ask::handle::keys(store, handle)?)
}

/// Run the freezing document of a selection through the ask door itself,
/// under the caller's own grants, and read the keys of the handle it left.
pub(crate) fn freeze_at_door(
    doors: &Doors,
    registry: &mut Registry,
    ask: &mut crate::ask_doors::AskState,
    caller: &Caller,
    spec: &str,
    want: Grain,
) -> Result<(i64, Keys), Reply> {
    let (name, version) = selection_spec(spec);
    let saved = nils_ask::selection::get(registry.store(), name, version)
        .map_err(|e| Reply::error(500, e.to_string()))?
        .ok_or_else(|| Reply::error(404, format!("no selection {spec}")))?;
    let grain = saved
        .ask
        .sets
        .get(&saved.ask.out.set)
        .map(|s| s.grain)
        .unwrap_or(Grain::Subject);
    let doc =
        freeze_document(name, saved.version, grain, want).map_err(|m| Reply::error(400, m))?;
    // record 48, D1 of the move: a frozen selection is a list of keys, the
    // files' identities, read by the campaign, the seal or the label set it
    // is frozen for, never shown; the stacks of a sample sealed now are in
    // it, which is how a sealed sample becomes a reading campaign. Its
    // handle records that it read them, so no other scope opens it.
    let keys = caller.reading_sealed();
    let reply = crate::serve::ask_call(
        doors,
        registry,
        ask,
        &keys,
        "POST",
        "/api/ask/run",
        &HashMap::new(),
        &json!({"document": doc, "fresh": true}).to_string(),
    );
    if reply.status != 200 {
        return Err(reply);
    }
    let handle = reply.body["handle"]
        .as_i64()
        .ok_or_else(|| Reply::error(500, "the ask door answered no handle"))?;
    let keys = handle_keys(registry.store(), handle, want)?;
    Ok((handle, keys))
}

/// Sessions as the pick question names them: the subject and the day the
/// session opened, from the session cache the keys name, read five hundred
/// at a time, in the keys' order.
fn sessions_of(
    store: &mut Store,
    keys: &[(i64, Option<i64>)],
) -> Result<Vec<(i64, String)>, Reply> {
    let d = store.dialect();
    let t = nils_registry::schema::table("session_cache");
    let ids: Vec<i64> = keys.iter().map(|(k, _)| *k).collect();
    let mut found: HashMap<i64, (i64, String)> = HashMap::new();
    for chunk in ids.chunks(500) {
        let list = chunk
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, subject_id, {} FROM {} WHERE id IN ({list})",
            d.text_of(t.column("first").expect("first")),
            store.qualified("session_cache"),
        );
        for r in store.query(&sql, &[])? {
            found.insert(r.int(0)?, (r.int(1)?, r.text(2)?.to_string()));
        }
    }
    ids.iter()
        .map(|k| {
            found.get(k).cloned().ok_or_else(|| {
                Reply::error(
                    409,
                    format!("session {k} is not in the cache; rebuild the sessions"),
                )
            })
        })
        .collect()
}

/// The content hash of a handle.
pub(crate) fn content_hash(store: &mut Store, handle: i64) -> Result<Option<String>, Reply> {
    Ok(nils_ask::handle::get(store, handle)?.and_then(|h| h.content_hash))
}

pub(crate) fn pack_version_of(doors: &Doors) -> Option<String> {
    let dir = doors.pack_dir.as_ref()?;
    let pack = nils_pack::load(&dir.join(&doors.ask_pack), None).ok()?;
    Some(format!("{}@{}", pack.name, pack.version))
}

pub(crate) fn strings_of(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// Record 48 R1: the share of a batch a campaign holds back, as its maker
/// gives it; the engine's least when none is.
fn hold_back_of(v: &Value) -> Result<Option<f64>, Reply> {
    match v {
        Value::Null => Ok(None),
        v => v.as_f64().map(Some).ok_or_else(|| {
            Reply::error(
                400,
                format!(
                    "hold_back: the share of a batch read alone, from {} to 1",
                    campaign::HOLD_BACK_MIN
                ),
            )
        }),
    }
}

/// What a campaign shows beside each item as the answer suggested, as its
/// maker says it; nothing when not said.
fn suggest_of(v: &Value) -> Result<Option<campaign::Suggest>, Reply> {
    match v {
        Value::Null => Ok(None),
        Value::String(t) => campaign::Suggest::parse(t).map(Some).map_err(campaign_err),
        _ => Err(Reply::error(400, "suggest: none, rules or imported")),
    }
}

/// Whether the reader shows the pictures alone, as its maker says it; the
/// header is shown when not said.
fn hide_header_of(v: &Value) -> Result<bool, Reply> {
    match v {
        Value::Null => Ok(false),
        Value::Bool(b) => Ok(*b),
        _ => Err(Reply::error(400, "hide_header: true or false")),
    }
}

fn inputs_of(v: &Value) -> BTreeMap<String, Vec<i64>> {
    v.as_object()
        .map(|m| {
            m.iter()
                .map(|(k, ids)| {
                    (
                        k.clone(),
                        ids.as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_i64)
                            .collect(),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn create_at_door(
    doors: &Doors,
    registry: &mut Registry,
    ask: &mut crate::ask_doors::AskState,
    caller: &Caller,
    doc: &Value,
) -> Result<Value, Reply> {
    // record 55 H3: a check is made from results, not from stacks
    if doc["question"]["kind"] == "check" {
        return crate::checks::create(doors, registry, ask, caller, doc);
    }
    // and a pair, an anchored or an A/B campaign from the stacks of saved
    // selections, drawn at the door (nothing typed by hand)
    if crate::drawn::drawn_kind(doc).is_some() {
        return crate::drawn::door(doors, registry, ask, caller, doc, false);
    }
    let name = doc["name"]
        .as_str()
        .ok_or_else(|| Reply::error(400, "name: what the campaign is called"))?;
    // an axis question that lists no values takes the served pack's
    let mut question = doc["question"].clone();
    if question["kind"] == "axis"
        && question["values"].is_null()
        && let (Some(dir), Some(axis)) = (&doors.pack_dir, question["axis"].as_str())
        && let Ok(pack) = nils_pack::load(&dir.join(&doors.ask_pack), None)
        && let Some(a) = pack.axes.iter().find(|a| a.name == axis)
    {
        question["values"] = json!(a.values.iter().map(|v| v.id.clone()).collect::<Vec<_>>());
    }
    let served = doors
        .pack_dir
        .as_ref()
        .and_then(|dir| nils_pack::load(&dir.join(&doors.ask_pack), None).ok());
    complete_axes(&mut question, served.as_ref()).map_err(|(s, m)| Reply::error(s, m))?;
    let question = &question;
    let q = campaign::Question::parse(question).map_err(campaign_err)?;
    let want = if matches!(q, campaign::Question::Pick { .. }) {
        Grain::Session
    } else {
        Grain::Stack
    };
    let source = &doc["source"];
    let (items, handle_id) = if let Some(spec) = source["selection"].as_str() {
        let (h, keys) = freeze_at_door(doors, registry, ask, caller, spec, want)?;
        (items_of(registry.store(), want, &keys)?, Some(h))
    } else if let Some(h) = source["handle"].as_i64() {
        // record 48: a handle is the ask's result, read by those who read
        // the ask, so a rater cannot name stacks into a campaign of theirs
        caller.allowed(
            "a campaign over a handle",
            Need::One("query:see"),
            Detail::Plain,
        )?;
        let keys = handle_keys(registry.store(), h, want)?;
        (items_of(registry.store(), want, &keys)?, Some(h))
    } else if source["review"].is_object() {
        // and the open review items are the review's to read
        caller.allowed(
            "a campaign over review items",
            Need::One("review:see"),
            Detail::Plain,
        )?;
        let r = &source["review"];
        let found = campaign::review_items(
            registry.store(),
            &ReviewQuery {
                kind: r["kind"].as_str().map(str::to_string),
                kind_prefix: r["kind_prefix"].as_str().map(str::to_string),
                job_id: r["job_id"].as_i64(),
                limit: r["limit"].as_u64().map(|n| n as usize),
            },
        )
        .map_err(campaign_err)?;
        (Items::Review(found), None)
    } else {
        return Err(Reply::error(
            400,
            "source: {selection: name@v}, {handle: id}, {review: {kind | kind_prefix, job_id?, limit?}}, {pair: ...}, {anchored: ...} or {ab: ...}",
        ));
    };
    let hash = match handle_id {
        Some(h) => content_hash(registry.store(), h)?,
        None => None,
    };
    let purpose = doc["purpose"].as_str().unwrap_or("decide");
    if !nils_registry::blind::PURPOSES.contains(&purpose) {
        return Err(Reply::error(
            400,
            format!(
                "purpose: {}, not {purpose}",
                nils_registry::blind::PURPOSES.join(", ")
            ),
        ));
    }
    // an audit reads blind and closes into nothing: its answers measure the
    // accepted error and never become a decision or a label
    if purpose == "audit"
        && (doc["closes_into"].as_str().unwrap_or("none") != "none"
            || suggest_of(&doc["suggest"])?.is_some_and(|s| s != campaign::Suggest::None))
    {
        return Err(Reply::error(
            400,
            "an audit campaign suggests none and closes into none: its reads are blind and never train",
        ));
    }
    // record 58 P1 (Wave 7b spec §12): a verify campaign shows its proposal
    // first, so it suggests rules or imported and asks an axis or an axes
    // question; planted values are its alone
    let verifying = nils_registry::verify::is_verify(purpose);
    if verifying {
        if !matches!(
            q,
            campaign::Question::Axis { .. } | campaign::Question::Axes { .. }
        ) {
            return Err(Reply::error(
                400,
                "a verify campaign asks an axis or an axes question, whose proposal it shows first",
            ));
        }
        if !suggest_of(&doc["suggest"])?.is_some_and(|s| s != campaign::Suggest::None) {
            return Err(Reply::error(
                400,
                "a verify campaign shows its proposal first: suggest rules or imported",
            ));
        }
    } else if !doc["planted"].is_null() {
        return Err(Reply::error(
            400,
            "planted: only a verify campaign plants values",
        ));
    }
    let planting = if verifying {
        Some(nils_registry::verify::Planting::parse(&doc["planted"]).map_err(campaign_err)?)
    } else {
        None
    };
    let pack_version = pack_version_of(doors);
    let adjudication = if doc["adjudication"].is_null() {
        json!({})
    } else {
        doc["adjudication"].clone()
    };
    let made = campaign::create(
        registry,
        &New {
            name,
            owner: &caller.principal,
            question,
            source: source.clone(),
            items,
            handle_id,
            content_hash: hash.as_deref(),
            pack_version: pack_version.as_deref(),
            raters_per_item: doc["raters_per_item"].as_i64().unwrap_or(1),
            raters: strings_of(&doc["raters"]),
            adjudicators: strings_of(&doc["adjudicators"]),
            adjudication: &adjudication,
            closes_into: doc["closes_into"].as_str().unwrap_or("none"),
            lease_seconds: doc["lease_seconds"].as_i64().unwrap_or(3600),
            inputs: inputs_of(&doc["inputs"]),
            hold_back: hold_back_of(&doc["hold_back"])?,
            suggest: suggest_of(&doc["suggest"])?,
            hide_header: hide_header_of(&doc["hide_header"])?,
        },
    )
    .map_err(campaign_err)?;
    // record 55 D6 and D7: what its answers are for, said once when it is
    // made: a read that trains or measures is blind first, an audit's
    // answers never train
    if purpose != "decide" {
        nils_registry::blind::set_purpose(registry.store(), made.id, purpose)
            .map_err(|e| Reply::error(500, e))?;
    }
    // record 58 P1 (Wave 7b spec §12.3): the planted items are drawn now,
    // from the seed; their wrong values are fixed as each is first served
    if let Some(p) = &planting {
        nils_registry::verify::plant(registry.store(), made.id, p).map_err(campaign_err)?;
    }
    // record 58 P1 (spec §12.5): the maker's account name, for Results
    nils_registry::names::note(registry.store(), &caller.principal, caller.account_name())?;
    let mut v = shown(registry.store(), &made)?;
    v["pictures"] = pictures_of(registry.store(), &made)?;
    Ok(v)
}

/// Record 45 E3: every name a value of an axis goes by (its identity, its
/// label, the form the classifier stores) to its identity, so a commit by
/// filter compares values as the pack means them.
pub(crate) fn value_names(
    pack: Option<&nils_pack::Pack>,
    axis: Option<&str>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let (Some(pack), Some(axis)) = (pack, axis) else {
        return out;
    };
    if let Some(a) = pack.axes.iter().find(|a| a.name == axis) {
        for (i, v) in a.values.iter().enumerate() {
            out.insert(v.label.clone(), v.id.clone());
            out.insert(a.stored(i).to_string(), v.id.clone());
            out.insert(v.id.clone(), v.id.clone());
            // an identity the value had before a rename reads as it
            for a in &v.aliases {
                out.insert(a.clone(), v.id.clone());
            }
        }
    }
    out
}

/// Record 45 E4: an axes question as a campaign keeps it, the served pack's
/// legal combinations frozen into it (`nils_pack::legal`), so an answer is
/// held to the pack the campaign was made under. The constraints are never
/// the caller's to say, and without a pack no axes question is made.
pub(crate) fn complete_axes(
    question: &mut Value,
    pack: Option<&nils_pack::Pack>,
) -> Result<(), (u16, String)> {
    if question.get("vocabulary").is_some() {
        return Err((
            400,
            "vocabulary is not the caller's to say: the engine serves the pack's names for each value with the question".into(),
        ));
    }
    if question["kind"] != "axes" {
        return Ok(());
    }
    if question.get("constraints").is_some() {
        return Err((
            400,
            "constraints are not the caller's to say: the engine freezes the served pack's legal combinations into an axes question".into(),
        ));
    }
    let pack = pack.ok_or((
        409,
        "an axes question is held to the pack's legal combinations, and no pack is served here"
            .to_string(),
    ))?;
    let axes = strings_of(&question["axes"]);
    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(m) = question["values"].as_object() {
        for (axis, list) in m {
            values.insert(axis.clone(), strings_of(list));
        }
    } else if !question["values"].is_null() {
        return Err((400, "values: {axis: [values]}".into()));
    }
    let c = nils_pack::legal::constraints(pack, &axes, &values).map_err(|e| (400, e))?;
    question["values"] = c["values"].clone();
    question["constraints"] = c;
    // record 48, after the first real read: the axes the pack computes from
    // the answer, named by the caller and checked, or found in the pack
    // when not named; `derive: []` derives nothing
    let derive = match &question["derive"] {
        Value::Null => nils_pack::derive::infer(pack, &axes).map_err(|e| (400, e))?,
        Value::Array(_) => strings_of(&question["derive"]),
        _ => return Err((400, "derive: a list of axis names".into())),
    };
    nils_pack::derive::check(pack, &axes, &derive).map_err(|e| (400, e))?;
    question["derive"] = json!(derive);
    Ok(())
}

/// Record 48, the reader's search: the names each value the question asks
/// goes by in the served pack (`nils_pack::legal::vocabulary`), for an axis
/// or an axes question; the axes it derives are never rows and get none.
/// Nothing without a served pack.
fn vocabulary_of(question: &Value, pack: Option<&nils_pack::Pack>) -> Option<Value> {
    let pack = pack?;
    let words = |v: &Value| strings_of(v);
    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let all = |axis: &str| -> Vec<String> {
        pack.axes
            .iter()
            .find(|a| a.name == axis)
            .map(|a| a.values.iter().map(|v| v.id.clone()).collect())
            .unwrap_or_default()
    };
    match question["kind"].as_str() {
        Some("axis") => {
            let axis = question["axis"].as_str()?;
            let listed = words(&question["values"]);
            values.insert(
                axis.to_string(),
                if listed.is_empty() { all(axis) } else { listed },
            );
        }
        Some("axes") => {
            let derived = words(&question["derive"]);
            for axis in words(&question["axes"]) {
                if derived.contains(&axis) {
                    continue;
                }
                let listed = words(&question["values"][axis.as_str()]);
                let listed = if listed.is_empty() {
                    all(&axis)
                } else {
                    listed
                };
                values.insert(axis, listed);
            }
        }
        _ => return None,
    }
    Some(nils_pack::legal::vocabulary(pack, &values))
}

/// Record 48, after the first real read: the file's own text and physics
/// beside a reader's document, blind or not. These are what a radiologist
/// reads, never anything a system said of the stack.
///
/// Record 53 S3: and `private`, the private elements the served pack shows,
/// by name, with `private_withheld`, how many were held back because their
/// value was shaped like an identifier.
fn with_file(
    store: &mut Store,
    stack: i64,
    quasi: bool,
    pack: Option<&nils_pack::Pack>,
    doc: &mut Value,
) -> Result<(), Reply> {
    let file = crate::file_header::texts_and_physics(store, stack, quasi)
        .map_err(|e| Reply::error(500, e.to_string()))?;
    put_file(store, stack, pack, file, doc)
}

/// [`with_file`], with the text and physics already read: a campaign item's
/// reading reads them once, and a verify reason's words are spelled from
/// the same text the reading sends.
fn put_file(
    store: &mut Store,
    stack: i64,
    pack: Option<&nils_pack::Pack>,
    (texts, physics): crate::file_header::TextsAndPhysics,
    doc: &mut Value,
) -> Result<(), Reply> {
    doc["texts"] = Value::Object(texts);
    doc["physics"] = Value::Object(physics);
    let (private, withheld) = crate::file_header::private_shown(store, stack, pack)
        .map_err(|e| Reply::error(500, e.to_string()))?;
    doc["private"] = Value::Object(private);
    doc["private_withheld"] = json!(withheld);
    Ok(())
}

/// A reading of a campaign that shows the pictures alone: every text of the
/// file's header out of it, the raw values a blind reader is shown
/// included, so what is left is the stack, its pictures and what the
/// campaign says of itself.
fn hide_header(doc: &mut Value) {
    if let Some(m) = doc.as_object_mut() {
        for k in [
            "header",
            "texts",
            "physics",
            "private",
            "private_withheld",
            "fields",
            "header_door",
        ] {
            m.remove(k);
        }
    }
}

/// The stack an item of stacks stands on.
fn item_stack(store: &mut Store, item: i64) -> Result<i64, Reply> {
    campaign::item(store, item)
        .map_err(campaign_err)?
        .ok_or_else(|| Reply::error(404, format!("no campaign item {item}")))?
        .stack_id
        .ok_or_else(|| {
            Reply::error(
                400,
                format!("item {item} is a session's; only a stack's axes are derived"),
            )
        })
}

/// The item of an assignment of a campaign, where the assignment is the
/// principal's own.
fn own_item(
    store: &mut Store,
    campaign: i64,
    assignment: i64,
    principal: &str,
) -> Result<Option<i64>, Reply> {
    let d = store.dialect();
    let sql = format!(
        "SELECT item_id FROM {} WHERE id = {} AND campaign_id = {} AND principal = {}",
        store.qualified("campaign_assignment"),
        d.param(1, Type::Int),
        d.param(2, Type::Int),
        d.param(3, Type::Text)
    );
    Ok(store
        .query_opt(
            &sql,
            &[
                Param::Int(assignment),
                Param::Int(campaign),
                Param::from(principal),
            ],
        )?
        .and_then(|r| r.int(0).ok()))
}

/// The stack the item of an assignment stands on, where it is a stack's.
fn assignment_stack(
    store: &mut Store,
    campaign: i64,
    assignment: i64,
) -> Result<Option<i64>, Reply> {
    let d = store.dialect();
    let sql = format!(
        "SELECT i.stack_id FROM {} a JOIN {} i ON i.id = a.item_id WHERE a.id = {} AND a.campaign_id = {}",
        store.qualified("campaign_assignment"),
        store.qualified("campaign_item"),
        d.param(1, Type::Int),
        d.param(2, Type::Int)
    );
    Ok(store
        .query_opt(&sql, &[Param::Int(assignment), Param::Int(campaign)])
        .map_err(|e| Reply::error(500, e.to_string()))?
        .and_then(|r| r.opt_int(0).ok().flatten()))
}

/// Record 48: the axes an axes question derives, computed for one stack
/// from an answer (whole or partial, `{axis: value | [values] | null |
/// "cant_tell"}`) through the served pack's own rules. None where the
/// question derives nothing or no pack is served; an asked axis the answer
/// does not name is taken as can't tell. Each derived axis comes back as
/// a value, a list for a multi-valued axis, null for none, or `cant_tell`
/// where an asked axis it reads was answered so.
fn derived_for(
    store: &mut Store,
    pack: Option<&nils_pack::Pack>,
    q: &campaign::Question,
    stack: i64,
    answer: &Value,
) -> Result<Option<Value>, Reply> {
    let campaign::Question::Axes { axes, derive, .. } = q else {
        return Ok(None);
    };
    let Some(pack) = pack else {
        return Ok(None);
    };
    if derive.is_empty() {
        return Ok(None);
    }
    let Some((s, private)) = nils_classify::classify::stack_of(store, pack, stack)
        .map_err(|e| Reply::error(500, e.to_string()))?
    else {
        return Err(Reply::error(
            409,
            format!("stack {stack} has no fingerprint, so nothing is derived for it"),
        ));
    };
    Ok(Some(derive_answer(pack, &s, private, axes, derive, answer)))
}

/// Record 48: the derived axes of one stack from an answer (whole or
/// partial, `{axis: value | [values] | null | "cant_tell"}`) through the
/// pack's own rules, given the stack as the pack sees it. A value may be
/// named by its identity, its label or what a row stores; an asked axis the
/// answer does not name is taken as can't tell. Each derived axis comes back
/// as a value, a list for a multi-valued axis, null for none, or `cant_tell`
/// where an asked axis it reads was answered so. The reader's live line and
/// `nils pack derive` both come through here, so the two cannot differ.
pub(crate) fn derive_answer(
    pack: &nils_pack::Pack,
    stack: &nils_pack::Stack,
    private: Vec<String>,
    axes: &[String],
    derive: &[String],
    answer: &Value,
) -> Value {
    let mut given: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
    for axis in axes {
        let names = value_names(Some(pack), Some(axis));
        let one = |v: &str| names.get(v).cloned().unwrap_or_else(|| v.to_string());
        let read = match &answer[axis] {
            Value::Null if answer.get(axis).is_some() => Some(Vec::new()),
            // can't tell, and not asked of a localizer: no value read
            Value::String(t) if t == campaign::CANT_TELL || t == campaign::NOT_ASKED => None,
            Value::String(t) if t.trim().is_empty() => Some(Vec::new()),
            Value::String(t) => Some(vec![one(t.trim())]),
            Value::Array(list) => {
                let w: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
                if w.contains(&campaign::CANT_TELL) || w.contains(&campaign::NOT_ASKED) {
                    None
                } else {
                    Some(w.into_iter().map(one).collect())
                }
            }
            _ => None,
        };
        given.insert(axis.clone(), read);
    }
    let got = nils_pack::derive::derive(pack, stack, private, axes, derive, &given);
    let mut out = serde_json::Map::new();
    for d in derive {
        let multi = pack
            .axis_index(d)
            .map(|i| pack.axes[i].multi)
            .unwrap_or(false);
        let v = match got.get(d) {
            Some(None) => json!(campaign::CANT_TELL),
            Some(Some(vals)) if multi => json!(vals),
            Some(Some(vals)) => match vals.as_slice() {
                [] => Value::Null,
                [one] => json!(one),
                many => json!(many),
            },
            None => Value::Null,
        };
        out.insert(d.clone(), v);
    }
    Value::Object(out)
}

/// The question an open axes campaign moves to when `axes` are asked now,
/// for `nils campaign requestion` and its door alike: the values its maker
/// chose stay on the axes still asked, and the axes derived are `derive`
/// where named. Where not (2026-11-06): every other axis of the pack where
/// the axes asked cover it ([`complete_axes`]), else the axes the campaign
/// asked or derived before that the pack derives from those asked now, so
/// a campaign that asked the body part and the body region, moved to the
/// body part alone, derives the region.
pub(crate) fn requestion_question(
    c: &campaign::Campaign,
    served: &nils_pack::Pack,
    axes: &[String],
    derive: Option<&[String]>,
) -> Result<Value, (u16, String)> {
    let mut values = serde_json::Map::new();
    for a in axes {
        if let Some(v) = c.question["values"].get(a) {
            values.insert(a.clone(), v.clone());
        }
    }
    let mut question = json!({"kind": "axes", "axes": axes, "values": values});
    match derive {
        Some(d) => question["derive"] = json!(d),
        None => {
            let whole = nils_pack::derive::infer(served, axes).map_err(|e| (400, e))?;
            if whole.is_empty() {
                let before: Vec<String> = strings_of(&c.question["axes"])
                    .into_iter()
                    .chain(strings_of(&c.question["derive"]))
                    .filter(|a| !axes.contains(a))
                    .collect();
                let kept =
                    nils_pack::derive::reachable(served, axes, &before).map_err(|e| (400, e))?;
                question["derive"] = json!(kept);
            }
        }
    }
    complete_axes(&mut question, Some(served))?;
    Ok(question)
}

/// What a requestion did, or would do, as its door and `--json` say it.
fn requestioned(name: &str, done: &campaign::Requestioned, filled: usize, dry_run: bool) -> Value {
    json!({
        "campaign": done.campaign, "name": name,
        "asked_before": done.asked_before, "asked": done.asked,
        "derive": done.derive, "answers_kept": done.answers,
        "answers_derived": filled, "dry_run": dry_run,
    })
}

/// Record 48: every kept answer of an axes campaign that derives axes and
/// has none kept yet (given to a batch, or before a requestion) gets what
/// it derives, from its own value, through the served pack. What an answer
/// derived once is never changed.
fn fill_derived(
    registry: &mut Registry,
    pack: Option<&nils_pack::Pack>,
    c: &campaign::Campaign,
) -> Result<usize, Reply> {
    let q = c.question().map_err(campaign_err)?;
    let campaign::Question::Axes {
        axes,
        constraints,
        derive,
    } = &q
    else {
        return Ok(0);
    };
    if derive.is_empty() || pack.is_none() {
        return Ok(0);
    }
    let items: BTreeMap<i64, Option<i64>> = campaign::items(registry.store(), c.id)
        .map_err(campaign_err)?
        .into_iter()
        .map(|i| (i.id, i.stack_id))
        .collect();
    let mut n = 0;
    for a in campaign::answers(registry.store(), c.id).map_err(campaign_err)? {
        if a.derived.is_some() {
            continue;
        }
        let (Some(v), Some(Some(stack))) = (a.value.as_deref(), items.get(&a.item_id)) else {
            continue;
        };
        let Ok(joint) = campaign::stored_joint_of(axes, constraints, v) else {
            continue;
        };
        let obj: serde_json::Map<String, Value> = joint
            .iter()
            .map(|(k, vals)| (k.clone(), json!(vals)))
            .collect();
        if let Some(d) = derived_for(registry.store(), pack, &q, *stack, &Value::Object(obj))?
            && campaign::set_derived(registry.store(), a.id, &d).map_err(campaign_err)?
        {
            n += 1;
        }
    }
    Ok(n)
}

/// The question `nils campaign repack` moves a campaign to: the axes it
/// asks and derives as they stand, frozen under the served pack, with the
/// pack's aliases of the asked axes (`{axis: {old identity: identity}}`)
/// so an answer given under an old name still reads. With `keep` the
/// values the campaign asked for stay, each under its identity now; one
/// the served pack no longer knows is left out and named in the second
/// value, `{axis: [values]}`.
fn repack_question(
    c: &campaign::Campaign,
    pack: &nils_pack::Pack,
    keep: bool,
) -> Result<(Value, Value), Exit> {
    let campaign::Question::Axes {
        axes,
        constraints,
        derive,
    } = c.question().map_err(cerr)?
    else {
        return Err(fail(format!(
            "campaign {} does not ask axes; only an axes question freezes a pack's constraints",
            c.name
        )));
    };
    let mut question = json!({"kind": "axes", "axes": axes, "derive": derive});
    let mut unknown = serde_json::Map::new();
    if keep {
        let mut values = serde_json::Map::new();
        for a in &axes {
            let Some(axis) = pack.axis_index(a).map(|i| &pack.axes[i]) else {
                continue;
            };
            let mut now: Vec<String> = Vec::new();
            let mut lost: Vec<String> = Vec::new();
            for v in strings_of(&constraints["values"][a.as_str()]) {
                match axis.value_index(&v) {
                    Some(i) if !now.contains(&axis.values[i].id) => {
                        now.push(axis.values[i].id.clone())
                    }
                    Some(_) => {}
                    None => lost.push(v),
                }
            }
            values.insert(a.clone(), json!(now));
            if !lost.is_empty() {
                unknown.insert(a.clone(), json!(lost));
            }
        }
        question["values"] = Value::Object(values);
    }
    complete_axes(&mut question, Some(pack)).map_err(|(_, m)| usage(m))?;
    let mut aliases = serde_json::Map::new();
    for a in &axes {
        let Some(axis) = pack.axis_index(a).map(|i| &pack.axes[i]) else {
            continue;
        };
        let map: serde_json::Map<String, Value> = axis
            .values
            .iter()
            .flat_map(|v| v.aliases.iter().map(move |x| (x.clone(), json!(v.id))))
            .collect();
        if !map.is_empty() {
            aliases.insert(a.clone(), Value::Object(map));
        }
    }
    if !aliases.is_empty() {
        question["constraints"]["aliases"] = Value::Object(aliases);
    }
    Ok((question, Value::Object(unknown)))
}

/// The kept answers whose derived axes, kept as recorded, the served
/// pack's rules would derive otherwise now: `{answer, item, axis,
/// recorded, now}` each. Nothing is written; a stack without a
/// fingerprint is passed over.
fn derived_differences(
    registry: &mut Registry,
    pack: &nils_pack::Pack,
    c: &campaign::Campaign,
    q: &campaign::Question,
) -> Result<Vec<Value>, Reply> {
    let campaign::Question::Axes {
        axes,
        constraints,
        derive,
    } = q
    else {
        return Ok(Vec::new());
    };
    if derive.is_empty() {
        return Ok(Vec::new());
    }
    let items: BTreeMap<i64, Option<i64>> = campaign::items(registry.store(), c.id)
        .map_err(campaign_err)?
        .into_iter()
        .map(|i| (i.id, i.stack_id))
        .collect();
    let mut out = Vec::new();
    for a in campaign::answers(registry.store(), c.id).map_err(campaign_err)? {
        let (Some(recorded), Some(v), Some(Some(stack))) = (
            a.derived.as_ref(),
            a.value.as_deref(),
            items.get(&a.item_id),
        ) else {
            continue;
        };
        let Ok(joint) = campaign::stored_joint_of(axes, constraints, v) else {
            continue;
        };
        let obj: serde_json::Map<String, Value> = joint
            .iter()
            .map(|(k, vals)| (k.clone(), json!(vals)))
            .collect();
        let Ok(Some(now)) =
            derived_for(registry.store(), Some(pack), q, *stack, &Value::Object(obj))
        else {
            continue;
        };
        for d in derive {
            if recorded.get(d) != now.get(d) {
                out.push(json!({
                    "answer": a.id, "item": a.item_id, "axis": d,
                    "recorded": recorded.get(d), "now": now.get(d),
                }));
            }
        }
    }
    Ok(out)
}

/// The stacks a campaign's items stand on: an item's stack, a session's
/// stacks, or the members of an adopted group.
fn campaign_stacks(store: &mut Store, c: &campaign::Campaign) -> Result<Vec<i64>, Reply> {
    // pair mode: a pair's items name no stack; its sides do
    if nils_registry::pair::is_pair(c) {
        return Ok(nils_registry::pair::stacks_of(store, c.id)?);
    }
    // anchored reading: nor do an anchored campaign's; its panels do
    if nils_registry::anchored::is_anchored(c) {
        return Ok(nils_registry::anchored::stacks_of(store, c.id)?);
    }
    // record 55 H3: nor do a check's; its panels do
    if nils_registry::check::is_check(c) {
        return Ok(nils_registry::check::stacks_of(store, c.id)?);
    }
    let mut out = Vec::new();
    for it in campaign::items(store, c.id).map_err(campaign_err)? {
        if let Some(s) = it.stack_id {
            out.push(s);
        } else if let (Some(subject), Some(day)) = (it.subject_id, it.session_day.as_deref()) {
            out.extend(session_stacks(store, subject, day)?);
        } else {
            for m in nils_registry::review::members(store, it.review_item_id)
                .map_err(|e| Reply::error(500, e.to_string()))?
            {
                out.push(m.stack_id);
            }
        }
    }
    Ok(out)
}

/// The stacks of one session: its studies' series' stacks.
fn session_stacks(store: &mut Store, subject: i64, day: &str) -> Result<Vec<i64>, Reply> {
    let d = store.dialect();
    let sql = format!(
        "SELECT DISTINCT k.id FROM {} k JOIN {} r ON r.id = k.series_id \
         JOIN {} cs ON cs.study_id = r.study_id JOIN {} sc ON sc.id = cs.session_id \
         WHERE sc.subject_id = {} AND {} = {} ORDER BY k.id",
        store.qualified("stack"),
        store.qualified("series"),
        store.qualified("session_cache_study"),
        store.qualified("session_cache"),
        d.param(1, Type::Int),
        d.text_of(
            nils_registry::schema::table("session_cache")
                .column("first")
                .expect("first"),
        ),
        d.param(2, Type::Text),
    );
    Ok(store
        .query(&sql, &[Param::Int(subject), Param::from(day)])?
        .iter()
        .map(|r| r.int(0))
        .collect::<Result<_, _>>()?)
}

/// Record 45: what a pick question is answered among, for one session
/// item: each of the session's stacks with what the classifier says of it,
/// and the picks standing for the role on the occasion (a run's, with its
/// scores, and a person's), each naming its stacks. Pack words and ids,
/// never a value of a person.
fn candidates(
    store: &mut Store,
    campaign: i64,
    item: i64,
    subject: i64,
    day: &str,
    role: Option<&str>,
) -> Result<Value, Reply> {
    let stacks = session_stacks(store, subject, day)?;
    let d = store.dialect();
    let mut axes: BTreeMap<i64, serde_json::Map<String, Value>> = BTreeMap::new();
    let mut series: BTreeMap<i64, i64> = BTreeMap::new();
    for chunk in stacks.chunks(500) {
        let list = chunk
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT stack_id, axis, value FROM {} WHERE stack_id IN ({list}) ORDER BY stack_id, axis, value",
            store.qualified("classification_axis")
        );
        for r in store.query(&sql, &[])? {
            let entry = axes.entry(r.int(0)?).or_default();
            let values = entry
                .entry(r.text(1)?.to_string())
                .or_insert_with(|| json!([]));
            if let (Some(v), Some(list)) = (r.opt_text(2)?, values.as_array_mut()) {
                list.push(json!(v));
            }
        }
        let sql = format!(
            "SELECT id, series_id FROM {} WHERE id IN ({list})",
            store.qualified("stack")
        );
        for r in store.query(&sql, &[])? {
            series.insert(r.int(0)?, r.int(1)?);
        }
    }
    let mut picks = Vec::new();
    let mut picked: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    if let Some(role) = role {
        let t = nils_registry::schema::table("pick");
        let sql = format!(
            "SELECT id, author_kind, actor, score, margin, borders, {}, model FROM {} \
             WHERE role = {} AND subject_id = {} AND {} = {} AND withdrawn_at IS NULL \
               AND rules_scope_kind IS NULL ORDER BY id",
            d.text_of(t.column("considered").expect("considered")),
            store.qualified("pick"),
            d.param(1, Type::Text),
            d.param(2, Type::Int),
            d.text_of(t.column("session_day").expect("session_day")),
            d.param(3, Type::Text),
        );
        let rows = store.query(
            &sql,
            &[Param::from(role), Param::Int(subject), Param::from(day)],
        )?;
        for r in &rows {
            let id = r.int(0)?;
            let sql = format!(
                "SELECT stack_id FROM {} WHERE pick_id = {} ORDER BY stack_id",
                store.qualified("pick_stack"),
                d.param(1, Type::Int)
            );
            let its: Vec<i64> = store
                .query(&sql, &[Param::Int(id)])?
                .iter()
                .map(|x| x.int(0))
                .collect::<Result<_, _>>()?;
            for s in &its {
                picked.entry(*s).or_default().push(id);
            }
            picks.push(json!({
                "id": id, "author_kind": r.text(1)?, "actor": r.text(2)?,
                "score": r.opt_double(3)?, "margin": r.opt_double(4)?,
                "borders": r
                    .opt_text(5)?
                    .filter(|b| !b.is_empty())
                    .map(|b| b.split(',').map(str::to_string).collect::<Vec<_>>())
                    .unwrap_or_default(),
                "considered": r.opt_text(6)?.and_then(|t| serde_json::from_str::<Value>(t).ok()),
                "model": r.text(7)?, "stacks": its,
            }));
        }
    }
    let list: Vec<Value> = stacks
        .iter()
        .map(|s| {
            json!({
                "stack_id": s,
                "series_id": series.get(s),
                "axes": axes.remove(s).map(Value::Object).unwrap_or_else(|| json!({})),
                "picked_by": picked.get(s).cloned().unwrap_or_default(),
            })
        })
        .collect();
    Ok(json!({
        "campaign": campaign, "item": item, "subject_id": subject, "session_day": day,
        "role": role, "count": list.len(), "candidates": list, "picks": picks,
    }))
}

/// Record 45 E1 and R3: how many of a campaign's stacks have their picture,
/// and the job that builds the rest where the campaign pins a handle.
pub(crate) fn pictures_of(store: &mut Store, c: &campaign::Campaign) -> Result<Value, Reply> {
    let stacks = campaign_stacks(store, c)?;
    let mut v = crate::pyramid::pictures(store, &stacks);
    if v["missing"].as_u64().unwrap_or(0) > 0
        && let Some(h) = c.handle_id
    {
        v["build"] = json!(["pyramid", "build", "--handle", h.to_string()]);
    }
    Ok(v)
}

pub(crate) fn items_of(
    store: &mut Store,
    want: Grain,
    keys: &[(i64, Option<i64>)],
) -> Result<Items, Reply> {
    Ok(match want {
        Grain::Session => Items::Sessions(sessions_of(store, keys)?),
        _ => Items::Stacks(keys.iter().map(|(k, _)| *k).collect()),
    })
}

// ------------------------------------------------------------ the files

/// What a set is, beside its rows.
pub(crate) struct SetMeta<'a> {
    pub(crate) name: &'a str,
    pub(crate) kind: &'a str,
    pub(crate) what: &'a str,
    pub(crate) source: Value,
    pub(crate) campaign_id: Option<i64>,
    pub(crate) handle_id: Option<i64>,
    pub(crate) created_by: &'a str,
}

pub(crate) fn sha256(bytes: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

/// The sha256 of a file, hex, read in pieces.
fn sha256_of_file(path: &Path) -> Result<String, Exit> {
    use std::io::Read;
    let mut file =
        std::fs::File::open(path).map_err(|e| usage(format!("{}: {e}", path.display())))?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| fail(format!("{}: {e}", path.display())))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(hex::encode(ctx.finish().as_ref()))
}

/// Where a door writes a set: under `labels/<name>` in the export place it
/// names, or in the one export place there is.
/// Record 58 P1 (Wave 7b spec §12.6): the export for a paper, `of: counts`.
/// Writes `counts.json` into `counts/<name>/v<N>` of the export place:
/// counts (items by state, answers by rater as `rater N`, planted, caught,
/// unsure), the catch against its bar, the agreement, and digests (the
/// frame's sha256, the handle's content hash where the campaign pins one,
/// else of its items' keys; and the planted list's). No header text, no
/// path and no subject code is in the file; the raters are numbered in the
/// order they first answered, never named. Blind as the other exports: an
/// open campaign's counts are exported by an adjudicator of it or a holder
/// of review:work.
fn export_counts(
    registry: &mut Registry,
    caller: &Caller,
    c: &campaign::Campaign,
    doc: &Value,
    now: &str,
) -> Result<Reply, Reply> {
    let principal = caller.principal.as_str();
    no_sealed_flag(doc)?;
    if !sees_all(registry.store(), caller, principal, c)? {
        return Err(Reply::error(
            403,
            format!(
                "rating in {} is blind until it closes: its counts are exported by an adjudicator or a holder of review:work",
                c.name
            ),
        ));
    }
    let q = c.question().map_err(campaign_err)?;
    let store = registry.store();
    let purpose = nils_registry::blind::purpose(store, c.id)?;
    let items = campaign::items(store, c.id).map_err(campaign_err)?;
    let counts = campaign::counts(store, c.id).map_err(campaign_err)?;
    let agreement = campaign::agreement(store, c.id).map_err(campaign_err)?;
    let answers = campaign::current_answers(store, c.id).map_err(campaign_err)?;
    // the raters as "rater N", in the order they first answered
    let mut alias: BTreeMap<String, String> = BTreeMap::new();
    let mut per_rater: Vec<(String, usize)> = Vec::new();
    for a in answers.iter().filter(|a| a.role == "rater") {
        let n = match alias.get(&a.principal) {
            Some(n) => n.clone(),
            None => {
                let n = format!("rater {}", alias.len() + 1);
                alias.insert(a.principal.clone(), n.clone());
                per_rater.push((n.clone(), 0));
                n
            }
        };
        if let Some(row) = per_rater.iter_mut().find(|(r, _)| *r == n) {
            row.1 += 1;
        }
    }
    let frame = match &c.content_hash {
        Some(h) => json!({"sha256": h, "of": "the handle's content"}),
        None => json!({
            "sha256": sha256(items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>().join("\n").as_bytes()),
            "of": "the items' keys",
        }),
    };
    let planted_rows = nils_registry::verify::planted(store, c.id)?;
    let catch = if nils_registry::verify::is_verify(&purpose) {
        let mut found = nils_registry::verify::catch(store, c).map_err(campaign_err)?;
        for r in found["per_rater"].as_array_mut().into_iter().flatten() {
            if let Some(p) = r["rater"].as_str().map(str::to_string) {
                r["rater"] = json!(alias.get(&p).cloned().unwrap_or_else(|| "rater".into()));
            }
        }
        found
    } else {
        Value::Null
    };
    let document = json!({
        "of": "counts",
        "campaign": {
            "id": c.id, "name": c.name, "status": c.status, "purpose": purpose,
            "question": {"kind": c.question["kind"], "axes": campaign::axes_of(&q)},
            "suggest": c.suggest.name(), "pack_version": c.pack_version,
            "raters_per_item": c.raters_per_item, "closes_into": c.closes_into,
            "created_at": c.created_at, "closed_at": c.closed_at,
        },
        "counts": {
            "items": items.len(),
            "items_by_state": counts["items"],
            "answers": answers.iter().filter(|a| a.role == "rater").count(),
            "adjudications": answers.iter().filter(|a| a.role == "adjudicator").count(),
            "answers_by_rater": per_rater.iter().map(|(r, n)| json!({"rater": r, "answers": n})).collect::<Vec<_>>(),
            "unsure": agreement["unsure"],
            "planted": planted_rows.len(),
            "planted_shown": planted_rows.iter().filter(|r| r.fixed()).count(),
            "caught": catch["caught"],
        },
        "catch": catch,
        "agreement": agreement,
        "digests": {
            "frame": frame,
            "planted": {"sha256": nils_registry::verify::list_digest(&planted_rows), "of": "the planted list"},
        },
        "exported_at": now,
        "engine": env!("CARGO_PKG_VERSION"),
    });
    let name = doc["name"].as_str().unwrap_or(&c.name).to_string();
    let base = export_dir_in(registry.store(), doc["place"].as_str(), "counts", &name)?;
    let e500 = |e: std::io::Error, p: &Path| Reply::error(500, format!("{}: {e}", p.display()));
    let mut version = 1;
    while base.join(format!("v{version}")).exists() {
        version += 1;
    }
    let dir = base.join(format!("v{version}"));
    std::fs::create_dir_all(&dir).map_err(|e| e500(e, &dir))?;
    let text = serde_json::to_string_pretty(&document).unwrap_or_default() + "\n";
    let file = dir.join("counts.json");
    std::fs::write(&file, &text).map_err(|e| e500(e, &file))?;
    Ok(Reply::created(json!({
        "of": "counts", "campaign": c.id, "name": name, "version": version,
        "path": dir.display().to_string(),
        "files": {"counts.json": sha256(text.as_bytes())},
        "counts": document,
    })))
}

fn export_dir(store: &mut Store, place: Option<&str>, name: &str) -> Result<PathBuf, Reply> {
    export_dir_in(store, place, "labels", name)
}

/// The directory a campaign's export of `folder` (labels, counts) goes to
/// under the export place `place` names, or the one there is.
fn export_dir_in(
    store: &mut Store,
    place: Option<&str>,
    folder: &str,
    name: &str,
) -> Result<PathBuf, Reply> {
    use nils_registry::place::{self, Role as PlaceRole};
    let chosen = match place {
        Some(n) => {
            let p = place::by_name(store, n)
                .map_err(|e| Reply::error(500, e.to_string()))?
                .filter(|p| p.retired_at.is_none())
                .ok_or_else(|| Reply::error(404, format!("no place in force is named {n}")))?;
            if p.role != PlaceRole::Export {
                return Err(Reply::error(400, format!("{n} is not an export place")));
            }
            p
        }
        None => {
            let mut export: Vec<_> = place::active(store)
                .map_err(|e| Reply::error(500, e.to_string()))?
                .into_iter()
                .filter(|p| p.role == PlaceRole::Export)
                .collect();
            match export.len() {
                1 => export.remove(0),
                0 => {
                    return Err(Reply::error(
                        409,
                        "no export place is declared, so labels have nowhere to go; `nils place add` declares one",
                    ));
                }
                _ => {
                    return Err(Reply::error(
                        400,
                        "place: which export place, since there are several",
                    ));
                }
            }
        }
    };
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    Ok(PathBuf::from(chosen.path).join(folder).join(safe))
}

/// Write `labels.tsv` and `provenance.json` into a directory and record
/// the set. The digest is the sha256 of `labels.tsv`, which the canonical
/// order makes the same for the same labels. The set is sealed when any of
/// its items is of a sealed sample (record 40 R3).
///
/// A set under a name taken is the name's next version, and never writes
/// over an earlier set's files: a door writes each version into `v<N>`
/// under the name's directory (`versioned`), and a directory that holds a
/// set already is refused. `labels.tsv` is written under a name of its own
/// and put in place only once the set is recorded, so the files a set's
/// row names are the ones its digest was taken of.
pub(crate) fn write_set(
    registry: &mut Registry,
    dir: &Path,
    versioned: bool,
    rows: &[Label],
    meta: &SetMeta<'_>,
) -> Result<LabelSet, (u16, String)> {
    let e500 = |e: String| (500, e);
    let text = labels::tsv(rows);
    let digest = sha256(text.as_bytes());
    let sealed = labels::sealed_among(registry.store(), rows).map_err(|e| e500(e.to_string()))?;
    let version =
        labels::next_version(registry.store(), meta.name).map_err(|e| e500(e.to_string()))?;
    let dir = if versioned {
        dir.join(format!("v{version}"))
    } else {
        dir.to_path_buf()
    };
    let dir = dir.as_path();
    for held in ["labels.tsv", "provenance.json"] {
        if dir.join(held).exists() {
            return Err((
                409,
                format!(
                    "{} holds a label set already, and a set never writes over another's files; write it into a directory of its own",
                    dir.display()
                ),
            ));
        }
    }
    std::fs::create_dir_all(dir).map_err(|e| e500(format!("{}: {e}", dir.display())))?;
    let (handle_hash, scheme_digest, pack_version) = match meta.handle_id {
        Some(h) => {
            match nils_ask::handle::get(registry.store(), h).map_err(|e| e500(e.to_string()))? {
                Some(h) => (h.content_hash, h.scheme_digest, h.pack_version),
                None => (None, None, None),
            }
        }
        None => (None, None, None),
    };
    let place =
        nils_registry::place::holding(registry.store(), nils_registry::place::Role::Export, dir)
            .map_err(|e| e500(e.to_string()))?;
    let partial = dir.join(format!(
        ".labels.tsv.{}.{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&partial, &text).map_err(|e| e500(format!("{}: {e}", dir.display())))?;
    let recorded = labels::record(
        registry,
        &NewSet {
            name: meta.name,
            version,
            kind: meta.kind,
            what: meta.what,
            source: meta.source.clone(),
            campaign_id: meta.campaign_id,
            handle_id: meta.handle_id,
            pack_version: pack_version.as_deref(),
            scheme_digest: scheme_digest.as_deref(),
            sealed,
            rows: rows.len() as i64,
            digest: &digest,
            place_id: place.as_ref().map(|p| p.id),
            path: Some(&dir.display().to_string()),
            created_by: meta.created_by,
        },
    );
    let set = match recorded {
        Ok(set) => set,
        Err(e) => {
            std::fs::remove_file(&partial).ok();
            return Err(e500(e.to_string()));
        }
    };
    std::fs::rename(&partial, dir.join("labels.tsv"))
        .map_err(|e| e500(format!("{}: {e}", dir.display())))?;
    let provenance = json!({
        "label_set": set.id,
        "name": set.name,
        "version": set.version,
        "kind": set.kind,
        "what": set.what,
        "source": set.source,
        "campaign": set.campaign_id,
        "handle": {"id": set.handle_id, "content_hash": handle_hash},
        "epoch": set.epoch,
        "pack_version": set.pack_version,
        "scheme_digest": set.scheme_digest,
        "sealed": set.sealed,
        "training": set.as_json()["training"],
        "rows": set.rows,
        "columns": labels::COLUMNS,
        "digest": {"sha256": set.digest, "of": "labels.tsv"},
        "created_by": set.created_by,
        "created_at": set.created_at,
        "engine": env!("CARGO_PKG_VERSION"),
    });
    std::fs::write(
        dir.join("provenance.json"),
        serde_json::to_string_pretty(&provenance).unwrap_or_default() + "\n",
    )
    .map_err(|e| e500(format!("{}: {e}", dir.display())))?;
    Ok(set)
}

/// A label set made outside the engine, as it is registered (record 55
/// E6): its `labels.tsv` and `provenance.json` as given, and the sha256 of
/// every file of the set by its name.
pub(crate) struct Outside<'a> {
    pub(crate) name: &'a str,
    /// What was labelled; where none is given, the one `what` of its rows.
    pub(crate) what: Option<&'a str>,
    pub(crate) labels_tsv: &'a str,
    pub(crate) provenance_json: &'a str,
    pub(crate) sha256: &'a BTreeMap<String, String>,
    pub(crate) created_by: &'a str,
}

/// Register a label set made outside the engine (record 55 E6, spec
/// 10.3): the sha256 given of `labels.tsv` and `provenance.json` must be
/// theirs, every file named by a plain name and a digest; its rows, keyed
/// by DICOM identity, are read and put in canonical order, and its digest
/// is that of the canonical `labels.tsv`; a set any row of which is of a
/// sample sealed now, by DICOM identity, is refused (409). Written like a
/// door's set, into `v<N>` under the name's directory (`labels.tsv`
/// canonical, `provenance.json` as given, `SHA256SUMS` of the files given),
/// and recorded as kind `outside`.
pub(crate) fn register_outside(
    registry: &mut Registry,
    dir: &Path,
    o: &Outside<'_>,
) -> Result<LabelSet, (u16, String)> {
    let e400 = |e: String| (400, e);
    let e500 = |e: String| (500, e);
    let hex_of = |v: &str| v.strip_prefix("sha256:").unwrap_or(v).to_string();
    for (file, digest) in o.sha256 {
        let plain = !file.is_empty()
            && !file.starts_with('.')
            && file
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        if !plain {
            return Err(e400(format!(
                "{file:?} is not a file of the set: a plain name, no folder"
            )));
        }
        let hex = hex_of(digest);
        if hex.len() != 64
            || !hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(e400(format!(
                "the sha256 of {file} is 64 lowercase hex digits, not {digest:?}"
            )));
        }
    }
    for (file, bytes) in [
        ("labels.tsv", o.labels_tsv.as_bytes()),
        ("provenance.json", o.provenance_json.as_bytes()),
    ] {
        let Some(said) = o.sha256.get(file) else {
            return Err(e400(format!(
                "sha256 names every file of the set, {file} among them"
            )));
        };
        let got = sha256(bytes);
        if hex_of(said) != got {
            return Err(e400(format!(
                "{file} hashes to sha256:{got}, not the {said} given: not the file the set names"
            )));
        }
    }
    let provenance: Value = serde_json::from_str(o.provenance_json)
        .map_err(|e| e400(format!("provenance.json is not JSON: {e}")))?;
    if !provenance.as_object().is_some_and(|m| !m.is_empty()) {
        return Err(e400(
            "provenance.json says where the labels came from: a JSON object, not empty".into(),
        ));
    }
    let (canonical, rows) =
        labels::outside_canonical(o.labels_tsv).map_err(|e| e400(e.to_string()))?;
    let whats: BTreeSet<&str> = rows.iter().map(|r| r.what.as_str()).collect();
    let what = match o.what {
        Some(w) if !w.trim().is_empty() => {
            if let Some(other) = whats.iter().find(|x| **x != w) {
                return Err(e400(format!("the set is of {w}, and a row labels {other}")));
            }
            w.to_string()
        }
        _ => whats.iter().copied().collect::<Vec<_>>().join(","),
    };
    let over = labels::outside_sealed(registry.store(), &rows).map_err(|e| e500(e.to_string()))?;
    if over > 0 {
        return Err((
            409,
            format!(
                "{over} of the set's {} rows are of a sample sealed now, by DICOM identity (study, series, stack key or SOP Instance UID), and a set holding an item of a sealed certification sample is never registered for training (records 40 R3 and 55 E6)",
                rows.len()
            ),
        ));
    }
    let digest = labels::outside_digest(&canonical);
    let hex = hex_of(&digest);
    let version =
        labels::next_version(registry.store(), o.name).map_err(|e| e500(e.to_string()))?;
    let dir = dir.join(format!("v{version}"));
    for held in ["labels.tsv", "provenance.json", "SHA256SUMS"] {
        if dir.join(held).exists() {
            return Err((
                409,
                format!(
                    "{} holds a label set already, and a set never writes over another's files",
                    dir.display()
                ),
            ));
        }
    }
    std::fs::create_dir_all(&dir).map_err(|e| e500(format!("{}: {e}", dir.display())))?;
    let place =
        nils_registry::place::holding(registry.store(), nils_registry::place::Role::Export, &dir)
            .map_err(|e| e500(e.to_string()))?;
    let sums: String = o
        .sha256
        .iter()
        .map(|(f, d)| format!("{}  {f}\n", hex_of(d)))
        .collect();
    let partial = dir.join(format!(".labels.tsv.{}", std::process::id()));
    std::fs::write(&partial, &canonical).map_err(|e| e500(format!("{}: {e}", dir.display())))?;
    let recorded = labels::record(
        registry,
        &NewSet {
            name: o.name,
            version,
            kind: labels::OUTSIDE,
            what: &what,
            source: json!({
                "provenance": provenance,
                "sha256": o.sha256,
                "given_canonical": o.labels_tsv == canonical,
                "columns": labels::OUTSIDE_COLUMNS,
                "keyed_by": "DICOM identity",
            }),
            campaign_id: None,
            handle_id: None,
            pack_version: None,
            scheme_digest: None,
            sealed: false,
            rows: rows.len() as i64,
            digest: &hex,
            place_id: place.as_ref().map(|p| p.id),
            path: Some(&dir.display().to_string()),
            created_by: o.created_by,
        },
    );
    let set = match recorded {
        Ok(set) => set,
        Err(e) => {
            std::fs::remove_file(&partial).ok();
            return Err(e500(e.to_string()));
        }
    };
    std::fs::rename(&partial, dir.join("labels.tsv"))
        .map_err(|e| e500(format!("{}: {e}", dir.display())))?;
    std::fs::write(dir.join("provenance.json"), o.provenance_json)
        .map_err(|e| e500(format!("{}: {e}", dir.display())))?;
    std::fs::write(dir.join("SHA256SUMS"), sums)
        .map_err(|e| e500(format!("{}: {e}", dir.display())))?;
    Ok(set)
}

// ------------------------------------------------------------ the verbs

/// `nils campaign`: one question asked of a frozen list of items, answered
/// by raters under leases and closed through the one write path (record 42).
#[derive(Debug, Subcommand)]
pub(crate) enum CampaignCommand {
    /// Make a campaign from a frozen selection, a handle, or open review items
    Create(Box<CreateArgs>),
    /// Make an A/B campaign (record 48, the reference read by judges): the
    /// voters' readings of every stack of a selection (raters' JSON files,
    /// the rules), an item where they differ on an asked axis, and a
    /// pre-registered seeded audit of the stacks they agree on. The person
    /// who settles an item sees each axis's candidates as letters with a
    /// reason, never which voter gave which
    Ab(Box<crate::ab::AbArgs>),
    /// Every decision of an A/B campaign as JSON: the candidates, what was
    /// chosen, the cause and the seconds, with the voters once the campaign
    /// is closed
    AbExport {
        /// The campaign, by name or id
        campaign: String,
        /// Write it to this file rather than print it
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// The summary alone: counts per axis, choice and cause
        #[arg(long)]
        summary: bool,
    },
    /// Make a pair campaign (the post-contrast study, P6): each item two
    /// stacks of one session, shown side by side, left and right drawn from
    /// the seed, with no time, name or header; the answer says the left is
    /// post, the right is post, both pre, both post, or can't tell, and
    /// resolves into the post-contrast value of each stack
    Pair(Box<crate::pair::PairArgs>),
    /// Every answer of a pair campaign resolved per stack, as JSON
    PairExport {
        /// The campaign, by name or id
        campaign: String,
        /// Write it to this file rather than print it
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// Make an anchored campaign (the post-contrast study): each item a
    /// candidate stack beside a pre and a post anchor of the same subject,
    /// in panels whose order the seed draws, with no time, name or header;
    /// the answer says the candidate looks like the pre, like the post, or
    /// can't tell, and resolves into the candidate's post-contrast value
    Anchored(Box<crate::anchored::AnchoredArgs>),
    /// Every answer of an anchored campaign resolved for its candidate, as
    /// JSON
    AnchoredExport {
        /// The campaign, by name or id
        campaign: String,
        /// Write it to this file rather than print it
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// Every campaign, newest first
    List {
        #[arg(long)]
        json: bool,
    },
    /// One campaign: its question, its items and where each stands
    Show {
        /// The campaign, by name or id
        campaign: String,
        /// Every answer as well
        #[arg(long)]
        answers: bool,
        #[arg(long)]
        json: bool,
    },
    /// Claim the next item under a lease: as a rater, or with
    /// --adjudicator the next item waiting for an adjudicator
    Claim {
        campaign: String,
        #[arg(long)]
        adjudicator: bool,
        /// The order a rater's items come in: by position, or by value, the
        /// items where the systems or the rules disagree first, then the
        /// least confident (record 48)
        #[arg(long, default_value = "position", value_name = "position|value")]
        order: String,
        #[arg(long)]
        json: bool,
    },
    /// How fast the campaign is read: per rater, the answers, the median
    /// seconds from claim to answer, and the share of suggestions changed
    Stats {
        campaign: String,
        #[arg(long)]
        json: bool,
    },
    /// Bring answers suggested from outside the engine into an open axis
    /// or axes campaign (record 50): v0's committed labels, or a model's
    /// proposals with a confidence per class. A person accepts or corrects
    /// each; a suggestion is never an answer, and a stack of a sealed
    /// sample takes none
    Suggest {
        /// The campaign, by name or id
        campaign: String,
        /// A tab-separated file whose first line names its columns:
        /// stack_id, item or SeriesInstanceUID; value; author; and a
        /// p:<value> column per class for the confidences
        #[arg(long, value_name = "TSV")]
        file: PathBuf,
        /// Who suggested the rows that name no author: v0-model, v0-person,
        /// a model id
        #[arg(long, value_name = "WHO")]
        author: Option<String>,
        /// What the suggestions came from; the file's name when not given
        #[arg(long, value_name = "TEXT")]
        source: Option<String>,
        /// Where the pack is, to read values by any name they go by
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        #[arg(long, default_value = "mri")]
        pack: String,
        /// Count what would be brought in, and write nothing
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Answer a claimed item; an answer is never a decision
    Answer {
        /// The assignment a claim gave
        assignment: i64,
        /// The value: an axis value, a pick's stack ids (12,14), a text, or for an axes question the joint answer as JSON ({"base": "T1w", "modifier": ["FatSat"]}), where any axis may be "cant_tell" when the data give no clue
        #[arg(long, value_name = "VALUE")]
        value: Option<String>,
        /// The form, as JSON
        #[arg(long, value_name = "JSON")]
        form: Option<String>,
        /// The derivative the answer's file was registered as
        #[arg(long, value_name = "ID")]
        derivative: Option<i64>,
        #[arg(long, value_name = "TEXT")]
        why: Option<String>,
        /// Mark the stack unsure: answered, and a second look wanted
        #[arg(long)]
        unsure: bool,
    },
    /// Add raters to an open campaign that names its raters, or take them
    /// off (record 48). A rater taken off keeps every answer given and gives
    /// back a live claim. Blindness and the split that reads each stack
    /// once are the operator's: a rater added who already answered one of
    /// the campaign's stacks in another campaign is warned of
    Raters {
        /// The campaign, by name or id
        campaign: String,
        /// A principal to add; repeat for more
        #[arg(long, value_name = "PRINCIPAL")]
        add: Vec<String>,
        /// A principal to take off; repeat for more
        #[arg(long, value_name = "PRINCIPAL")]
        remove: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Give a claimed item back unanswered: your own, or as the operator
    /// any rater's, which the audit records with its holder. A lease that
    /// ran out is ended as expired
    Release { assignment: i64 },
    /// Post an external metric for an item whose raters all answered (a
    /// Dice over their masks); below the campaign's threshold the item goes
    /// to an adjudicator
    Metric {
        item: i64,
        #[arg(long, default_value = "dice")]
        name: String,
        #[arg(long)]
        value: f64,
    },
    /// Close the campaign: every settled item into one decision, a pick, or
    /// nothing, as the campaign says; every answer stays
    Close {
        campaign: String,
        /// Where the pack a pick campaign's picks are written under is
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        /// The pack a pick campaign's picks are written under
        #[arg(long, default_value = "mri")]
        pack: String,
        #[arg(long)]
        json: bool,
    },
    /// Set an open campaign's hold-back share (2026-11-05): from 0.1 to 1,
    /// or 0 for none on a campaign that trains or measures nothing, so a
    /// curation pass of one's own accepts a batch or a gallery whole; where
    /// it becomes none, the items held back and still open go back to the
    /// batches and the gallery
    HoldBack {
        /// The campaign, by name or id
        campaign: String,
        /// The share, 0.1 to 1, or 0 for none
        share: f64,
        #[arg(long)]
        json: bool,
    },
    /// Move an open axes campaign to fewer asked axes, the rest derived
    /// from each answer through the pack's rules (record 48). Its items and
    /// every answer are kept; an answer given before is read on the axes
    /// asked now and derives the rest
    Requestion {
        /// The campaign, by name or id
        campaign: String,
        /// The axes the rater answers now, each asked before
        #[arg(long, value_name = "AXES", value_delimiter = ',', required = true)]
        axes: Vec<String>,
        /// The axes derived from the answer. When not given: every other
        /// axis of the pack where the axes asked cover it, else the axes
        /// the campaign asked or derived before that the pack derives from
        /// those asked now
        #[arg(long, value_name = "AXES", value_delimiter = ',')]
        derive: Option<Vec<String>>,
        /// Where the pack is
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        /// The pack the campaign was made under
        #[arg(long, default_value = "mri")]
        pack: String,
        /// Say what it would do and write nothing
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Move an open axes campaign's frozen question to the served pack's
    /// version: its constraints are frozen again from the served pack, the
    /// asked and derived axes stay, and its items and every answer are kept
    /// as given. A kept answer the new constraints would refuse is reported
    /// and its item marked for a second look; a value the pack renamed is
    /// read through its alias; a value the pack dropped refuses the repack
    Repack {
        /// The campaign, by name or id
        campaign: String,
        /// Keep the values the campaign asked for (renamed ones under their
        /// new identity) rather than every value the served pack has
        #[arg(long)]
        keep_values: bool,
        /// Where the pack is
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        /// The pack; the one the campaign was made under when not given
        #[arg(long)]
        pack: Option<String>,
        /// Say what would change and write nothing
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// Write the campaign's labels: labels.tsv and provenance.json
    Export {
        campaign: String,
        /// The directory, under an export place
        #[arg(long, value_name = "DIR")]
        to: PathBuf,
        /// One row per answer rather than per settled item
        #[arg(long)]
        answers: bool,
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct CreateArgs {
    /// The campaign's name
    name: String,
    /// The question as JSON: {"kind": "axis", "axis": "body_part"} and the
    /// other five kinds (axes, pick, form, derivative, free)
    #[arg(long, value_name = "JSON", conflicts_with_all = ["axis", "axes", "pick_role"])]
    question: Option<String>,
    /// An axis question: which value of this axis
    #[arg(long, value_name = "AXIS", conflicts_with = "axes")]
    axis: Option<String>,
    /// An axes question (record 45): these axes of each stack at once, as
    /// names joined by commas, held to the pack's legal combinations
    #[arg(long, value_name = "AXES", value_delimiter = ',')]
    axes: Option<Vec<String>>,
    /// The values an axis answer may take; the pack's when not given
    #[arg(long = "value", value_name = "VALUE")]
    values: Vec<String>,
    /// A pick question: which stacks stand for this role in each session
    #[arg(long, value_name = "ROLE")]
    pick_role: Option<String>,
    /// The items: a saved selection, frozen now
    #[arg(long, value_name = "selection:NAME@V")]
    select: Option<String>,
    /// The items: the keys of a handle
    #[arg(long, value_name = "ID")]
    handle: Option<i64>,
    /// The items: the open review items of this kind
    #[arg(long, value_name = "KIND")]
    review_kind: Option<String>,
    /// The items: the open review items whose kind starts so (body_part:)
    #[arg(long, value_name = "PREFIX")]
    review_prefix: Option<String>,
    /// At most this many review items
    #[arg(long, value_name = "N")]
    limit: Option<usize>,
    #[arg(long, default_value_t = 1, value_name = "N")]
    raters_per_item: i64,
    /// Who may rate; anyone with campaigns:work when none is named
    #[arg(long = "rater", value_name = "PRINCIPAL")]
    raters: Vec<String>,
    /// Who may adjudicate; anyone with campaigns:work when none is named
    #[arg(long = "adjudicator", value_name = "PRINCIPAL")]
    adjudicators: Vec<String>,
    #[arg(long, default_value = "disagree", value_name = "disagree|always|never")]
    adjudicate: String,
    #[arg(long, default_value = "exact", value_name = "exact|kappa|external")]
    metric: String,
    /// The external metric's threshold
    #[arg(long, value_name = "T")]
    threshold: Option<f64>,
    #[arg(long, default_value = "none", value_name = "decision|stage|pick|none")]
    closes_into: String,
    #[arg(long, default_value_t = 3600, value_name = "SECONDS")]
    lease_seconds: i64,
    /// The share of each batch accepted in one move that is held back to
    /// be read alone, from 0.1 to 1 (record 48), or 0 for none on a
    /// campaign that trains or measures nothing (2026-11-05)
    #[arg(long, value_name = "SHARE")]
    hold_back: Option<f64>,
    /// What the reader shows beside each item as the answer suggested:
    /// none (the default: nothing is suggested, filled in or batched),
    /// rules (the pack's rules and System 1, with batches of like stacks)
    /// or imported (only what `campaign suggest` brings in)
    #[arg(long, default_value = "none", value_name = "none|rules|imported")]
    suggest: String,
    /// Show the raters the pictures alone, with no text of the file's
    /// header beside them, as pair mode does: for an axis or an axes
    /// question that suggests none
    #[arg(long)]
    hide_header: bool,
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    #[arg(long, default_value = "mri")]
    pack: String,
    #[arg(long)]
    json: bool,
}

/// `nils labels`: decisions as labelled data with their provenance.
#[derive(Debug, Subcommand)]
pub(crate) enum LabelsCommand {
    /// Write the decisions in force on one axis as labels.tsv and
    /// provenance.json, with a digest over the labels
    Export(Box<ExportArgs>),
    /// Register a label set made outside the engine (record 55 E6): a
    /// folder of labels.tsv (rows keyed by DICOM identity), provenance.json
    /// and SHA256SUMS naming every file of the set
    Register {
        /// The folder
        dir: PathBuf,
        /// What the set is called; the folder's name when not given
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// What was labelled; the rows' when not given
        #[arg(long, value_name = "WHAT")]
        what: Option<String>,
        /// The export place it is written into; the one there is when not given
        #[arg(long, value_name = "PLACE")]
        place: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Every label set, newest first
    List {
        #[arg(long)]
        json: bool,
    },
    /// One label set
    Show {
        id: i64,
        #[arg(long)]
        json: bool,
    },
    /// Seal a sample drawn for certification, before anyone looks: its
    /// stacks are kept as sealed, and a label set holding any of them is
    /// not training data (record 40 R3) until the certificate the sample
    /// was drawn for is recorded and the sample unsealed by it (record 48)
    Seal {
        /// The sample: a saved selection, frozen now into its stacks
        #[arg(long, value_name = "selection:NAME@V", conflicts_with = "handle")]
        select: Option<String>,
        /// The sample: the stacks of a handle
        #[arg(long, value_name = "ID")]
        handle: Option<i64>,
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        #[arg(long, default_value = "mri")]
        pack: String,
        #[arg(long)]
        json: bool,
    },
    /// Refused at the keyboard: a certificate is recorded at the engine's
    /// door, POST /api/certificates, by a person's token (record 48)
    Certificate {
        /// The sealed sample, as seal named it: selection:NAME@V or handle:ID
        #[arg(long, value_name = "SAMPLE")]
        sample: String,
        /// A model it certified, by id, digest or name@version
        #[arg(long = "model", value_name = "MODEL", required = true)]
        models: Vec<String>,
        /// The result, a JSON file
        #[arg(long, value_name = "FILE")]
        result: PathBuf,
        #[arg(long)]
        json: bool,
    },
    /// Every certificate, newest first
    Certificates {
        #[arg(long)]
        json: bool,
    },
    /// Refused at the keyboard: a certified sample is unsealed at the
    /// engine's door, POST /api/certificates/{id}/unseal, by another
    /// person's token than the one who recorded the certificate (record 48)
    Unseal {
        /// The sample, or a label set's id
        which: String,
        #[arg(long, value_name = "ID")]
        certificate: i64,
        #[arg(long)]
        json: bool,
    },
    /// Import v0's human labels of one axis from a TSV of
    /// SeriesInstanceUID, value and date, as person decisions marked
    /// imported:v0 with their date (record 42 R5)
    ImportV0 {
        /// The TSV
        #[arg(long, value_name = "FILE")]
        tsv: PathBuf,
        #[arg(long, default_value = "body_part", value_name = "AXIS")]
        axis: String,
        /// The values an imported label may take; the pack's when not given
        #[arg(long = "value", value_name = "VALUE")]
        values: Vec<String>,
        #[arg(long, value_name = "DIR")]
        pack_dir: Option<PathBuf>,
        #[arg(long, default_value = "mri")]
        pack: String,
        /// Count what it would do, and write nothing
        #[arg(long)]
        dry_run: bool,
        /// Also write the imported labels as a set into this directory
        #[arg(long, value_name = "DIR")]
        to: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct ExportArgs {
    /// The axis; with --for-training and no axis, every axis with a decision
    #[arg(long, value_name = "AXIS", required_unless_present = "for_training")]
    axis: Option<String>,
    /// The development labels a training tool reads (record 48): the
    /// decisions in force by a person (unless --author says otherwise),
    /// leaving out every item of a sample sealed now
    #[arg(long)]
    for_training: bool,
    /// Only the stacks of a saved selection, frozen now and pinned
    #[arg(long, value_name = "selection:NAME@V", conflicts_with = "handle")]
    select: Option<String>,
    /// Only the stacks of a handle, which the set pins
    #[arg(long, value_name = "ID")]
    handle: Option<i64>,
    /// Only decisions in force by these kinds of author
    #[arg(long = "author", value_name = "person|agent|model")]
    authors: Vec<String>,
    /// Only decisions a campaign's close wrote
    #[arg(long, value_name = "CAMPAIGN")]
    campaign: Option<String>,
    /// Staged decisions too, which are not in force
    #[arg(long)]
    staged: bool,
    /// The directory, under an export place
    #[arg(long, value_name = "DIR")]
    to: PathBuf,
    #[arg(long, value_name = "NAME")]
    name: Option<String>,
    #[arg(long, value_name = "DIR")]
    pack_dir: Option<PathBuf>,
    #[arg(long, default_value = "mri")]
    pack: String,
    #[arg(long)]
    json: bool,
}

pub(crate) fn who() -> String {
    std::env::var("NILS_PRINCIPAL")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(crate::actor)
}

/// Who answers or closes at the keyboard, read as the other verbs read it
/// (`review commit`, `review withdraw`): an agent or a model where a worker
/// says so in `NILS_ACTOR`, else a person. A model names the registered
/// model it is. Record 42 R6 then holds what they answer to staging, as it
/// does at the door (wave 43's proof: the keyboard recorded every answer
/// as a person's).
fn keyboard_author(registry: &mut Registry) -> Result<(&'static str, Option<i64>), Exit> {
    let kind = crate::actor_kind();
    if kind != "model" {
        return Ok((kind, None));
    }
    let actor = nils_registry::actor::current();
    let reference = match &actor["model"] {
        Value::String(s) if !s.trim().is_empty() => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => {
            return Err(usage(
                "a model acting names the registered model in NILS_ACTOR: {\"kind\": \"model\", \"model\": <id, sha256 digest or name@version>}",
            ));
        }
    };
    let m = nils_registry::model::resolve(registry.store(), &reference)?.ok_or_else(|| {
        usage(format!(
            "no registered model answers to {reference}; nils model list"
        ))
    })?;
    Ok(("model", Some(m.id)))
}

pub(crate) fn cerr(e: campaign::Error) -> Exit {
    match e {
        campaign::Error::Store(s) => fail(s.to_string()),
        other => usage(other.to_string()),
    }
}

fn lerr(e: labels::Error) -> Exit {
    match e {
        labels::Error::Store(s) => fail(s.to_string()),
        other => usage(other.to_string()),
    }
}

pub(crate) fn rerr(r: Reply) -> Exit {
    let m = r.body["error"].as_str().unwrap_or("refused").to_string();
    if r.status >= 500 { fail(m) } else { usage(m) }
}

pub(crate) fn print(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn require_export(registry: &mut Registry, dir: &Path) -> Result<(), Exit> {
    crate::places::require(registry.store(), nils_registry::place::Role::Export, dir)
        .map(|_| ())
        .map_err(|r| fail(r.message))
}

/// What a release did, in words (2026-11-05): an assignment whose lease
/// ran out, or that was given back before, needs no release, and is said
/// to be free already rather than refused.
fn released_words(a: &campaign::Assignment, free: bool) -> String {
    let id = a.id;
    match (a.state.as_str(), free) {
        ("expired", true) => format!(
            "assignment {id} is free already: its lease ran out{}, so there is nothing to give back",
            a.lease_until
                .as_deref()
                .map(|u| format!(" at {u}"))
                .unwrap_or_default()
        ),
        ("expired", false) => {
            format!("assignment {id}'s lease had run out; it is ended, and its item is free")
        }
        ("released", true) => format!(
            "assignment {id} is free already: it was given back{}",
            a.ended_at
                .as_deref()
                .map(|u| format!(" at {u}"))
                .unwrap_or_default()
        ),
        ("released", false) => format!("gave back assignment {id}"),
        (other, _) => format!("assignment {id} is {other}"),
    }
}

/// What a close is asked to do, door or keyboard, owned so that a door's
/// close runs on a thread of its own (2026-11-05).
struct CloseRun {
    campaign: i64,
    principal: String,
    author_kind: &'static str,
    model: Option<i64>,
    pack_dir: Option<PathBuf>,
    pack: String,
}

/// Run a close claimed as `job`: the close itself, the T1 anchor a settled
/// read of post-contrast makes (record 55 F5) and the re-sort of the scans
/// it decided; what it wrote is the job's result, and a close that fails
/// fails its job with why. Answers the close and its document.
fn run_close(
    registry: &mut Registry,
    run: &CloseRun,
    job: i64,
    now: &str,
) -> Result<(campaign::Closed, Value), campaign::Error> {
    let pack = run
        .pack_dir
        .as_ref()
        .and_then(|dir| nils_pack::load(&dir.join(&run.pack), None).ok());
    let for_label = pack.clone();
    let picks = pick_writer(pack);
    let closed = campaign::close(
        registry,
        &Close {
            campaign: run.campaign,
            who: &run.principal,
            author_kind: run.author_kind,
            model: run.model,
            picks: Some(&picks),
            sealed: Some(&crate::checks::sealed_results),
        },
        now,
    );
    let closed = match closed {
        Ok(c) => c,
        Err(e) => {
            let _ = nils_registry::job::finish(
                registry.store(),
                job,
                nils_registry::job::State::Failed,
                Some(&e.to_string()),
            );
            return Err(e);
        }
    };
    let mut doc = closed.as_json();
    if let Some(label) =
        crate::contrast::after_decisions(registry.store(), for_label.as_ref(), &closed.decisions)
    {
        doc["contrast_label"] = label;
    }
    // 2026-11-05: in force means every page reads it, so the scans the
    // close decided are re-sorted at once, as a commit's are
    doc["resort"] = crate::review_questions::resort_committed(
        registry,
        run.pack_dir.as_deref(),
        &run.principal,
        &closed.decisions,
    );
    let _ = nils_registry::job::set_result(registry.store(), job, &doc);
    let _ =
        nils_registry::job::finish(registry.store(), job, nils_registry::job::State::Done, None);
    // 2026-12-10: and the main scans of the subjects it sorted are picked
    // again, as after a re-sort job (a body part a close decided may move a
    // scan off the brain)
    if doc["resort"]["state"] == "done" {
        let mut words = vec!["campaign".to_string(), "close".to_string()];
        if let Some(dir) = &run.pack_dir {
            words.extend(["--pack-dir".to_string(), dir.display().to_string()]);
        }
        if let Some(step) =
            crate::pick_after::resort_step(registry.store(), job, Some(&doc), &words, &[])
            && nils_registry::job::enqueue(
                registry.store(),
                &step,
                Some(&crate::pick_after::resort_name(job)),
                Some(&run.principal),
            )
            .is_ok()
        {
            crate::worker::wake();
        }
    }
    Ok((closed, doc))
}

/// [`run_close`], with its job failed rather than left running where the
/// close panics: a door's close runs inside the server, whose process
/// lives on, and a job left running there would refuse every later close
/// of the campaign until the engine restarts.
fn guarded_close(
    registry: &mut Registry,
    run: &CloseRun,
    job: i64,
    now: &str,
) -> Result<(campaign::Closed, Value), campaign::Error> {
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_close(registry, run, job, now)
    }));
    match done {
        Ok(out) => out,
        Err(_) => {
            let why = "the close stopped on an internal error; run it again";
            let _ = nils_registry::job::finish(
                registry.store(),
                job,
                nils_registry::job::State::Failed,
                Some(why),
            );
            Err(campaign::Error::Refused(why.to_string()))
        }
    }
}

/// A close a door claimed runs inside the server, whose own command line
/// is not the close's: the job keeps the close's, so `nils jobs resume`
/// runs the close again and a card reads what it is.
fn close_command_line(store: &mut Store, job: i64, campaign: i64) {
    let own: Vec<String> = std::env::args().collect();
    let mut argv: Vec<String> = own.iter().take(1).cloned().collect();
    match own.get(1).map(String::as_str) {
        Some("--registry") if own.len() > 2 => argv.extend(own[1..3].iter().cloned()),
        Some(w) if w.starts_with("--registry=") => argv.push(w.to_string()),
        _ => {}
    }
    let words: Vec<String> = vec!["campaign".into(), "close".into(), campaign.to_string()];
    argv.extend(words.iter().cloned());
    let _ = nils_registry::job::set_arg(store, job, "argv", json!(argv));
    let _ = nils_registry::job::set_arg(store, job, "queued", json!(words));
}

/// Record 42 S3's person-pick writer, through which a pick campaign closes:
/// the pick the served pack declares for the role, on the occasion the item
/// names under the campaign's scheme, left standing by a pick run, naming
/// its campaign. Without a pack a pick cannot be written, and each item
/// says so.
fn pick_writer(
    pack: Option<nils_pack::Pack>,
) -> impl Fn(&mut Registry, &campaign::PickAsk<'_>) -> Result<i64, String> {
    move |registry, ask| {
        let Some(pack) = &pack else {
            return Err("no pack is served, and a pick is the pack's".into());
        };
        let scheme = match ask.scheme {
            "default" | "day" => nils_registry::session::Scheme::default(),
            name => crate::stored_scheme(registry, name).map_err(|e| e.message)?,
        };
        nils_classify::picking::set_person(
            registry,
            pack,
            &scheme,
            &nils_classify::picking::PersonPick {
                role: ask.role,
                stacks: ask.stacks,
                model: None,
                why: ask.why,
                actor: ask.who,
                campaign: Some(ask.campaign),
                occasion: Some((ask.subject_id, ask.session_day)),
                scope: None,
                made_in: None,
            },
        )
        .map(|picked| picked.id)
        .map_err(|e| e.to_string())
    }
}

/// The values an axis takes in the pack, for an axis question or an import
/// that names none.
fn pack_values(home: &Home, dir: Option<PathBuf>, pack: &str, axis: &str) -> Vec<String> {
    let Ok(dir) = crate::pack_dir(home, dir) else {
        return Vec::new();
    };
    let Ok(p) = nils_pack::load(&dir.join(pack), None) else {
        return Vec::new();
    };
    p.axes
        .iter()
        .find(|a| a.name == axis)
        .map(|a| a.values.iter().map(|v| v.id.clone()).collect())
        .unwrap_or_default()
}

pub(crate) fn campaign_command(home: &Home, cmd: CampaignCommand) -> Result<(), Exit> {
    let now = nils_registry::time::now_iso();
    match cmd {
        CampaignCommand::Create(args) => create_verb(home, *args),
        CampaignCommand::Ab(args) => crate::ab::make(home, *args),
        CampaignCommand::AbExport {
            campaign: which,
            out,
            summary,
        } => crate::ab::export(home, &which, out.as_deref(), summary),
        CampaignCommand::Pair(args) => crate::pair::make(home, *args),
        CampaignCommand::PairExport {
            campaign: which,
            out,
        } => crate::pair::export(home, &which, out.as_deref()),
        CampaignCommand::Anchored(args) => crate::anchored::make(home, *args),
        CampaignCommand::AnchoredExport {
            campaign: which,
            out,
        } => crate::anchored::export(home, &which, out.as_deref()),
        CampaignCommand::List { json } => {
            let mut registry = crate::open(home)?;
            let list = campaign::list(registry.store()).map_err(cerr)?;
            if json {
                let mut out = Vec::new();
                for c in &list {
                    let mut v = c.as_json();
                    v["counts"] = campaign::counts(registry.store(), c.id).map_err(cerr)?;
                    out.push(v);
                }
                print(&json!(out));
                return Ok(());
            }
            if list.is_empty() {
                println!("no campaigns");
            }
            for c in &list {
                let counts = campaign::counts(registry.store(), c.id).map_err(cerr)?;
                let total: i64 = counts["items"]
                    .as_object()
                    .map(|m| m.values().filter_map(Value::as_i64).sum())
                    .unwrap_or(0);
                println!(
                    "  {:>4}  {:<24} {:<7} {:<10} {:>5} item(s)  {} answer(s)  closes into {}",
                    c.id,
                    c.name,
                    c.status,
                    c.question["kind"].as_str().unwrap_or(""),
                    total,
                    counts["answers"],
                    c.closes_into
                );
            }
            Ok(())
        }
        CampaignCommand::Show {
            campaign: which,
            answers,
            json,
        } => {
            let mut registry = crate::open(home)?;
            let c = campaign::find(registry.store(), &which).map_err(cerr)?;
            let mut doc = shown(registry.store(), &c).map_err(rerr)?;
            if answers {
                doc["answers"] = json!(
                    campaign::answers(registry.store(), c.id)
                        .map_err(cerr)?
                        .iter()
                        .map(campaign::Answer::as_json)
                        .collect::<Vec<_>>()
                );
            }
            if json {
                print(&doc);
                return Ok(());
            }
            println!(
                "campaign {} {}   {}   {} rater(s) per item   closes into {}",
                c.id, c.name, c.status, c.raters_per_item, c.closes_into
            );
            println!("  question   {}", c.question);
            println!("  source     {}", c.source);
            println!("  adjudicate {}", c.adjudication);
            println!("  items      {}", doc["counts"]["items"]);
            println!("  leases     {}", doc["counts"]["assignments"]);
            println!("  answers    {}", doc["counts"]["answers"]);
            println!("  agreement  {}", doc["agreement"]);
            Ok(())
        }
        CampaignCommand::Suggest {
            campaign: which,
            file,
            author,
            source,
            pack_dir,
            pack,
            dry_run,
            json,
        } => {
            let mut registry = crate::open(home)?;
            let text = std::fs::read_to_string(&file)
                .map_err(|e| usage(format!("{}: {e}", file.display())))?;
            let (rows, bad) = nils_registry::suggestion::parse_tsv(&text).map_err(cerr)?;
            let served = crate::pack_dir(home, pack_dir)
                .ok()
                .and_then(|d| nils_pack::load(&d.join(&pack), None).ok());
            let c = campaign::find(registry.store(), &which).map_err(cerr)?;
            let source =
                source.or_else(|| file.file_name().map(|n| n.to_string_lossy().into_owned()));
            let done = import_suggestions(
                &mut registry,
                &c,
                &rows,
                author.as_deref(),
                source.as_deref(),
                &who(),
                served.as_ref(),
                dry_run,
            )
            .map_err(rerr)?;
            let mut out = done.as_json();
            out["campaign"] = json!(c.id);
            out["bad_lines"] = json!(bad);
            out["dry_run"] = json!(dry_run);
            if json {
                print(&out);
                return Ok(());
            }
            println!(
                "{} {} suggestion(s) for campaign {} from {} row(s){}",
                if dry_run { "would bring" } else { "brought" },
                done.suggestions,
                c.name,
                done.rows,
                if done.replaced > 0 {
                    format!(", {} replacing the same author's", done.replaced)
                } else {
                    String::new()
                }
            );
            for (a, n) in &done.authors {
                println!("  {a:<24} {n}");
            }
            for (what, n) in [
                ("named nothing the campaign asks", done.unmatched),
                ("of a sealed sample, left out (read blind)", done.sealed),
                (
                    "with a value or class the question does not take",
                    done.refused_values,
                ),
                ("with no author (give --author)", done.no_author),
                ("lines not a suggestion", bad),
            ] {
                if n > 0 {
                    println!("  {n} {what}");
                }
            }
            Ok(())
        }
        CampaignCommand::Stats {
            campaign: which,
            json,
        } => {
            let mut registry = crate::open(home)?;
            let c = campaign::find(registry.store(), &which).map_err(cerr)?;
            let doc = campaign::stats(registry.store(), c.id).map_err(cerr)?;
            if json {
                print(&doc);
                return Ok(());
            }
            let line = |who: &str, v: &Value| {
                let secs = |k: &str| {
                    v[k].as_f64()
                        .map(|s| format!("{s:.1} s"))
                        .unwrap_or_else(|| "-".into())
                };
                println!(
                    "  {:<24} {:>5} answer(s)  {:>5} read  {:>5} batched  median {}  p90 {}  changed {} of {}",
                    who,
                    v["answers"],
                    v["read"],
                    v["batched"],
                    secs("median_seconds"),
                    secs("p90_seconds"),
                    v["changed"],
                    v["suggested"]
                );
            };
            println!("campaign {} {}", c.id, c.name);
            for r in doc["raters"].as_array().into_iter().flatten() {
                line(r["principal"].as_str().unwrap_or_default(), r);
            }
            line("all", &doc["all"]);
            Ok(())
        }
        CampaignCommand::Claim {
            campaign: which,
            adjudicator,
            order,
            json,
        } => {
            let mut registry = crate::open(home)?;
            let c = campaign::find(registry.store(), &which).map_err(cerr)?;
            let role = if adjudicator {
                Role::Adjudicator
            } else {
                Role::Rater
            };
            let principal = who();
            let order = campaign::Order::parse(&order).map_err(cerr)?;
            // record 55, the rulings of 2026-10-12, item 6: the keyboard is
            // offered no check's item whose result is sealed now, unless
            // --unsealed-access says why
            let withheld = crate::checks::withheld_items(
                registry.store(),
                crate::sealed::keyboard_reads(),
                &c,
            )
            .map_err(rerr)?;
            let claimed = campaign::claim_withholding(
                &mut registry,
                c.id,
                &principal,
                role,
                order,
                false,
                &withheld,
                &now,
            )
            .map_err(cerr)?;
            match claimed {
                Some(cl) if json => print(&cl.as_json()),
                Some(cl) => println!(
                    "assignment {}   item {} ({})   {} round {}   until {}",
                    cl.assignment.id,
                    cl.item.id,
                    cl.item.key,
                    cl.assignment.role,
                    cl.assignment.round,
                    cl.assignment.lease_until.as_deref().unwrap_or("-")
                ),
                None => println!("nothing in campaign {} is left for {principal}", c.name),
            }
            Ok(())
        }
        CampaignCommand::Answer {
            assignment,
            value,
            form,
            derivative,
            why,
            unsure,
        } => {
            let mut registry = crate::open(home)?;
            let form: Option<Value> = form
                .map(|f| serde_json::from_str(&f).map_err(|e| usage(format!("--form: {e}"))))
                .transpose()?;
            let principal = who();
            let (author_kind, model) = keyboard_author(&mut registry)?;
            // record 48 R1: the suggestion kept beside the answer, under the
            // pack the campaign was made with where it is found here
            let sql = format!(
                "SELECT campaign_id FROM {} WHERE id = {}",
                registry.store().qualified("campaign_assignment"),
                registry.store().dialect().param(1, Type::Int)
            );
            let campaign_of: Option<i64> = registry
                .store()
                .query_opt(&sql, &[Param::Int(assignment)])
                .map_err(|e| fail(e.to_string()))?
                .and_then(|r| r.int(0).ok());
            let suggested = match campaign_of {
                Some(cid) => {
                    let c = campaign::find(registry.store(), &cid.to_string()).map_err(cerr)?;
                    // record 55, the rulings of 2026-10-12, item 6: nor does
                    // the keyboard answer a check's item whose result is
                    // sealed now, unless --unsealed-access says why
                    if nils_registry::check::is_check(&c)
                        && !crate::sealed::keyboard_reads()
                        && let Some(item) = own_item(registry.store(), c.id, assignment, &principal)
                            .map_err(rerr)?
                        && crate::checks::withheld_items(registry.store(), false, &c)
                            .map_err(rerr)?
                            .contains(&item)
                    {
                        return Err(fail(format!(
                            "item {item} of check {}: its result was made from a stack of a sample sealed for certification, and a check never holds a sealed scan's result (record 55); pass --unsealed-access REASON to answer it, which is audited",
                            c.name
                        )));
                    }
                    let name = c
                        .pack_version
                        .as_deref()
                        .and_then(|v| v.split('@').next())
                        .unwrap_or("mri")
                        .to_string();
                    let pack = crate::pack_dir(home, None)
                        .ok()
                        .and_then(|d| crate::reader::served_pack(Some(&d), &name));
                    let suggested = suggested_for(
                        registry.store(),
                        &c,
                        assignment,
                        pack.as_deref(),
                        &nils_registry::time::now_iso(),
                    )
                    .map_err(rerr)?;
                    // record 48: what the answer derives, under the pack the
                    // campaign was made under
                    let pack = pack.filter(|p| {
                        c.pack_version.as_deref()
                            == Some(format!("{}@{}", p.name, p.version).as_str())
                    });
                    let obj = value
                        .as_deref()
                        .and_then(|v| serde_json::from_str::<Value>(v).ok())
                        .filter(Value::is_object);
                    let derived = match (
                        obj,
                        assignment_stack(registry.store(), c.id, assignment).map_err(rerr)?,
                    ) {
                        (Some(obj), Some(stack)) => {
                            let q = c.question().map_err(cerr)?;
                            derived_for(registry.store(), pack.as_deref(), &q, stack, &obj)
                                .map_err(rerr)?
                        }
                        _ => None,
                    };
                    (suggested, derived)
                }
                None => (None, None),
            };
            let (suggested, derived) = suggested;
            let done = campaign::answer_with(
                &mut registry,
                &Given {
                    assignment,
                    principal: &principal,
                    author_kind,
                    model,
                    value: value.as_deref(),
                    form: form.as_ref(),
                    derivative_id: derivative,
                    why: why.as_deref(),
                    unsure,
                    reasons: None,
                },
                &campaign::Timing {
                    suggested: suggested.as_ref().map(|(v, _)| v.as_str()),
                    suggested_by: suggested.as_ref().map(|(_, by)| by.as_str()),
                    batch: false,
                    derived: derived.as_ref(),
                },
                &now,
            )
            .map_err(cerr)?;
            println!(
                "answer {}   item {} is {}{}",
                done.answer,
                done.item,
                done.state,
                done.adjudication
                    .map(|a| format!("; adjudication offered as assignment {a}"))
                    .unwrap_or_default()
            );
            Ok(())
        }
        CampaignCommand::Raters {
            campaign: which,
            add,
            remove,
            json,
        } => {
            let mut registry = crate::open(home)?;
            let done = campaign::set_raters(&mut registry, &which, &add, &remove, &who(), &now)
                .map_err(cerr)?;
            if json {
                print(&done.as_json());
                return Ok(());
            }
            println!(
                "campaign {} is rated by {}{}{}",
                which,
                done.raters.join(", "),
                if done.added.is_empty() {
                    String::new()
                } else {
                    format!("; added {}", done.added.join(", "))
                },
                if done.removed.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; took off {} ({} claim(s) given back)",
                        done.removed.join(", "),
                        done.released
                    )
                },
            );
            for w in &done.warnings {
                eprintln!("warning: {}", w["why"].as_str().unwrap_or_default());
            }
            Ok(())
        }
        CampaignCommand::Release { assignment } => {
            let mut registry = crate::open(home)?;
            // the operator at the keyboard holds the registry itself, so
            // gives back any claim; the audit names the holder
            let (a, free) = campaign::release_said(&mut registry, assignment, &who(), true, &now)
                .map_err(cerr)?;
            println!("{}", released_words(&a, free));
            Ok(())
        }
        CampaignCommand::Metric { item, name, value } => {
            let mut registry = crate::open(home)?;
            let done = campaign::post_metric(&mut registry, item, &who(), &name, value, &now)
                .map_err(cerr)?;
            println!("item {} is {}", done.item, done.state);
            Ok(())
        }
        CampaignCommand::Close {
            campaign: which,
            pack_dir,
            pack,
            json,
        } => {
            let mut registry = crate::open(home)?;
            let c = campaign::find(registry.store(), &which).map_err(cerr)?;
            let principal = who();
            let (author_kind, model) = keyboard_author(&mut registry)?;
            let run = CloseRun {
                campaign: c.id,
                principal: principal.clone(),
                author_kind,
                model,
                pack_dir: crate::pack_dir(home, pack_dir).ok(),
                pack,
            };
            // 2026-11-05: the close runs as a job, as a door's does, so a
            // second close of the same campaign is refused while it runs
            campaign::may_close(registry.store(), &c, author_kind).map_err(cerr)?;
            let job = campaign::claim_close(registry.store(), &c, &principal).map_err(cerr)?;
            let (closed, doc) = guarded_close(&mut registry, &run, job, &now).map_err(cerr)?;
            if json {
                print(&doc);
                return Ok(());
            }
            println!(
                "re-sort: {}",
                doc["resort"]["words"].as_str().unwrap_or("not run")
            );
            println!(
                "closed campaign {}: {} item(s) resolved, {} left; {} decision(s){}, {} pick(s)",
                c.name,
                closed.resolved,
                closed.unresolved,
                closed.decisions.len(),
                if closed.staged { " staged" } else { "" },
                closed.picks.len()
            );
            for (item, why) in &closed.refused {
                println!("  item {item}: {why}");
            }
            for (item, why) in &closed.skipped {
                println!("  item {item} skipped: {why}");
            }
            if closed.left_out_sealed > 0 {
                println!(
                    "  {} item(s) left out: sealed for certification",
                    closed.left_out_sealed
                );
            }
            // record 58 P1: a verify campaign's close never writes a planted
            // value the reader accepted
            if let Some(n) = closed.planted_skipped.filter(|n| *n > 0) {
                println!("  {n} planted value(s) the reader accepted left out of the decisions");
            }
            println!("  agreement {}", closed.agreement);
            Ok(())
        }
        CampaignCommand::HoldBack {
            campaign: which,
            share,
            json,
        } => {
            let mut registry = crate::open(home)?;
            let c = campaign::find(registry.store(), &which).map_err(cerr)?;
            let freed = campaign::set_hold_back(&mut registry, c.id, share).map_err(cerr)?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({"campaign": c.id, "name": c.name, "hold_back": share, "freed": freed})
                );
            } else {
                println!(
                    "campaign {} holds back {} of each batch{}",
                    c.name,
                    if share == 0.0 {
                        "none".to_string()
                    } else {
                        format!("{share}")
                    },
                    if freed > 0 {
                        format!(
                            "; {freed} item(s) held back went back to the batches and the gallery"
                        )
                    } else {
                        String::new()
                    }
                );
            }
            Ok(())
        }
        CampaignCommand::Requestion {
            campaign: which,
            axes,
            derive,
            pack_dir,
            pack,
            dry_run,
            json,
        } => {
            let mut registry = crate::open(home)?;
            let served = crate::pack_dir(home, pack_dir)
                .ok()
                .and_then(|d| nils_pack::load(&d.join(&pack), None).ok())
                .ok_or_else(|| {
                    usage(format!(
                        "the {pack} pack is not found; name it with --pack-dir"
                    ))
                })?;
            let c = campaign::find(registry.store(), &which).map_err(cerr)?;
            if let Some(v) = c.pack_version.as_deref()
                && v != format!("{}@{}", served.name, served.version)
            {
                return Err(fail(format!(
                    "campaign {} was made under {v}, and the pack found is {}@{}; requestion it under the pack it was made under",
                    c.name, served.name, served.version
                )));
            }
            let question = requestion_question(&c, &served, &axes, derive.as_deref())
                .map_err(|(_, m)| usage(m))?;
            let (done, filled) = if dry_run {
                let done = campaign::requestion_dry(&mut registry, &which, &question, &now)
                    .map_err(cerr)?;
                (done, 0)
            } else {
                let done = campaign::requestion(&mut registry, &which, &question, &who(), &now)
                    .map_err(cerr)?;
                let c = campaign::find(registry.store(), &which).map_err(cerr)?;
                let filled = fill_derived(&mut registry, Some(&served), &c).map_err(rerr)?;
                (done, filled)
            };
            if json {
                print(&requestioned(&c.name, &done, filled, dry_run));
            } else {
                println!(
                    "campaign {} {} {} and derive{} {}; {} answer(s) kept, read on the axes asked{}",
                    c.name,
                    if dry_run { "would ask" } else { "asks" },
                    done.asked.join(", "),
                    if dry_run { "" } else { "s" },
                    if done.derive.is_empty() {
                        "nothing".to_string()
                    } else {
                        done.derive.join(", ")
                    },
                    done.answers,
                    if dry_run {
                        "; nothing written".to_string()
                    } else {
                        format!(", {filled} derived now")
                    }
                );
            }
            Ok(())
        }
        CampaignCommand::Repack {
            campaign: which,
            keep_values,
            pack_dir,
            pack,
            dry_run,
            json,
        } => {
            let mut registry = crate::open(home)?;
            let c = campaign::find(registry.store(), &which).map_err(cerr)?;
            let pack = pack.unwrap_or_else(|| {
                c.pack_version
                    .as_deref()
                    .and_then(|v| v.split('@').next())
                    .unwrap_or("mri")
                    .to_string()
            });
            let served = crate::pack_dir(home, pack_dir)
                .ok()
                .and_then(|d| nils_pack::load(&d.join(&pack), None).ok())
                .ok_or_else(|| {
                    usage(format!(
                        "the {pack} pack is not found; name it with --pack-dir"
                    ))
                })?;
            let (question, report) = repack_question(&c, &served, keep_values)?;
            let to = format!("{}@{}", served.name, served.version);
            let done = campaign::repack(
                &mut registry,
                &which,
                &campaign::Repack {
                    question: &question,
                    pack_version: &to,
                    dry_run,
                },
                &who(),
                &now,
            )
            .map_err(cerr)?;
            let c = campaign::find(registry.store(), &which).map_err(cerr)?;
            // what each kept answer derived stays as recorded; where the
            // served pack's rules derive otherwise now, the report says so
            let q = campaign::Question::parse(&question).map_err(cerr)?;
            let differ = derived_differences(&mut registry, &served, &c, &q).map_err(rerr)?;
            let filled = if dry_run {
                0
            } else {
                fill_derived(&mut registry, Some(&served), &c).map_err(rerr)?
            };
            let mut out = done.as_json();
            out["derived_differ"] = json!(differ);
            out["answers_derived"] = json!(filled);
            out["values_unknown"] = report;
            if json {
                print(&out);
                return Ok(());
            }
            println!(
                "campaign {}{} from {} to {}: {} answer(s) kept as given, {} read through an alias, {} the pack now refuses (marked for a second look), {} derived otherwise now (kept as recorded){}",
                c.name,
                if dry_run { " would move" } else { " moved" },
                done.from.as_deref().unwrap_or("no pack"),
                done.to,
                done.answers,
                done.aliased.len(),
                done.now_refused.len(),
                differ.len(),
                if dry_run {
                    String::new()
                } else {
                    format!(", {filled} derived now")
                }
            );
            for (axis, v) in &done.values_added {
                println!("  {axis} takes {} now", v.join(", "));
            }
            for (axis, v) in &done.values_dropped {
                println!("  {axis} no longer takes {}", v.join(", "));
            }
            for x in &done.now_refused {
                println!(
                    "  answer {} (item {}): {}",
                    x["answer"],
                    x["item"],
                    x["why"].as_str().unwrap_or("")
                );
            }
            for x in &done.unreadable {
                println!(
                    "  answer {} (item {}) does not read: {}",
                    x["answer"],
                    x["item"],
                    x["why"].as_str().unwrap_or("")
                );
            }
            if done.leased > 0 {
                println!("  {} item(s) leased; a repack waits for them", done.leased);
            }
            Ok(())
        }
        CampaignCommand::Export {
            campaign: which,
            to,
            answers,
            name,
            json,
        } => {
            let mut registry = crate::open(home)?;
            require_export(&mut registry, &to)?;
            let c = campaign::find(registry.store(), &which).map_err(cerr)?;
            // record 48: answers without what they derive get it, under the
            // pack the campaign was made under only
            let pack_name = c
                .pack_version
                .as_deref()
                .and_then(|v| v.split('@').next())
                .unwrap_or("mri")
                .to_string();
            let served = crate::pack_dir(home, None)
                .ok()
                .and_then(|d| nils_pack::load(&d.join(&pack_name), None).ok())
                .filter(|p| {
                    c.pack_version.as_deref() == Some(format!("{}@{}", p.name, p.version).as_str())
                });
            fill_derived(&mut registry, served.as_ref(), &c).map_err(rerr)?;
            let of = if answers { Of::Answers } else { Of::Outcomes };
            let rows = labels::campaign_labels(registry.store(), c.id, of).map_err(lerr)?;
            let name = name.unwrap_or_else(|| c.name.clone());
            let what = c.question().map_err(cerr)?.what();
            let principal = who();
            let set = write_set(
                &mut registry,
                &to,
                false,
                &rows,
                &SetMeta {
                    name: &name,
                    kind: of.name(),
                    what: &what,
                    source: json!({"campaign": c.id, "name": c.name, "of": of.name(), "from": c.source}),
                    campaign_id: Some(c.id),
                    handle_id: c.handle_id,
                    created_by: &principal,
                },
            )
            .map_err(|(_, e)| fail(e))?;
            report_set(&set, json);
            Ok(())
        }
    }
}

fn report_set(set: &LabelSet, json: bool) {
    if json {
        print(&set.as_json());
    } else {
        println!(
            "label set {} {}   {} row(s)   sha256 {}{}",
            set.id,
            set.name,
            set.rows,
            set.digest,
            if set.sealed {
                "   sealed: never training data"
            } else {
                ""
            }
        );
        if let Some(p) = &set.path {
            println!("  into {p}");
        }
    }
}

fn create_verb(home: &Home, a: CreateArgs) -> Result<(), Exit> {
    let question: Value = match (&a.question, &a.axis, &a.pick_role) {
        (Some(q), _, _) => {
            serde_json::from_str(q).map_err(|e| usage(format!("--question: {e}")))?
        }
        (None, None, None) if a.axes.is_some() => {
            json!({"kind": "axes", "axes": a.axes})
        }
        (None, Some(axis), _) => {
            let values = if a.values.is_empty() {
                pack_values(home, a.pack_dir.clone(), &a.pack, axis)
            } else {
                a.values.clone()
            };
            json!({"kind": "axis", "axis": axis, "values": values})
        }
        (None, None, Some(role)) => json!({"kind": "pick", "role": role}),
        _ => {
            return Err(usage(
                "the question: --axis AXIS, --axes A,B, --pick-role ROLE or --question JSON",
            ));
        }
    };
    let mut question = question;
    let served = crate::pack_dir(home, a.pack_dir.clone())
        .ok()
        .and_then(|d| nils_pack::load(&d.join(&a.pack), None).ok());
    complete_axes(&mut question, served.as_ref()).map_err(|(_, m)| usage(m))?;
    let q = campaign::Question::parse(&question).map_err(cerr)?;
    let want = if matches!(q, campaign::Question::Pick { .. }) {
        Grain::Session
    } else {
        Grain::Stack
    };
    let mut adjudication = json!({"when": a.adjudicate, "metric": a.metric});
    if let Some(t) = a.threshold {
        adjudication["threshold"] = json!(t);
    }
    let (handle, source) = match (&a.select, a.handle) {
        (Some(spec), _) => {
            let h =
                crate::ask_cli::freeze_selection(home, spec, want, a.pack_dir.clone(), &a.pack)?;
            (Some(h), json!({"selection": spec, "handle": h}))
        }
        (None, Some(h)) => (Some(h), json!({"handle": h})),
        (None, None) => (None, Value::Null),
    };
    let mut registry = crate::open(home)?;
    let (items, source) = match handle {
        Some(h) => {
            let keys = handle_keys(registry.store(), h, want).map_err(rerr)?;
            (
                items_of(registry.store(), want, &keys).map_err(rerr)?,
                source,
            )
        }
        None => {
            let query = ReviewQuery {
                kind: a.review_kind.clone(),
                kind_prefix: a.review_prefix.clone(),
                job_id: None,
                limit: a.limit,
            };
            let found = campaign::review_items(registry.store(), &query).map_err(cerr)?;
            (Items::Review(found), json!({"review": query.to_json()}))
        }
    };
    let hash = match handle {
        Some(h) => content_hash(registry.store(), h).map_err(rerr)?,
        None => None,
    };
    let pack_version = crate::pack_dir(home, a.pack_dir.clone())
        .ok()
        .and_then(|d| nils_pack::load(&d.join(&a.pack), None).ok())
        .map(|p| format!("{}@{}", p.name, p.version));
    let principal = who();
    let made = campaign::create(
        &mut registry,
        &New {
            name: &a.name,
            owner: &principal,
            question: &question,
            source,
            items,
            handle_id: handle,
            content_hash: hash.as_deref(),
            pack_version: pack_version.as_deref(),
            raters_per_item: a.raters_per_item,
            raters: a.raters.clone(),
            adjudicators: a.adjudicators.clone(),
            adjudication: &adjudication,
            closes_into: &a.closes_into,
            lease_seconds: a.lease_seconds,
            inputs: BTreeMap::new(),
            hold_back: a.hold_back,
            suggest: Some(campaign::Suggest::parse(&a.suggest).map_err(cerr)?),
            hide_header: a.hide_header,
        },
    )
    .map_err(cerr)?;
    let pictures = pictures_of(registry.store(), &made).map_err(rerr)?;
    if a.json {
        let mut v = shown(registry.store(), &made).map_err(rerr)?;
        v["pictures"] = pictures;
        print(&v);
    } else {
        let n = campaign::items(registry.store(), made.id)
            .map_err(cerr)?
            .len();
        println!(
            "campaign {} {}   {} item(s)   {} question   closes into {}   suggests {}   pictures {} of {}",
            made.id,
            made.name,
            n,
            q.kind(),
            made.closes_into,
            made.suggest.name(),
            pictures["have"],
            pictures["stacks"]
        );
    }
    Ok(())
}

pub(crate) fn labels_command(home: &Home, cmd: LabelsCommand) -> Result<(), Exit> {
    match cmd {
        LabelsCommand::Register {
            dir,
            name,
            what,
            place,
            json,
        } => {
            let read = |f: &str| {
                std::fs::read(dir.join(f))
                    .map_err(|e| usage(format!("{}: {e}", dir.join(f).display())))
            };
            let sums = String::from_utf8(read("SHA256SUMS")?)
                .map_err(|_| usage("SHA256SUMS is not text"))?;
            let mut sha256: BTreeMap<String, String> = BTreeMap::new();
            for line in sums.lines().filter(|l| !l.trim().is_empty()) {
                let Some((hex, file)) = line.split_once(char::is_whitespace) else {
                    return Err(usage(format!(
                        "SHA256SUMS: {line:?} is not <sha256>  <file>"
                    )));
                };
                let file = file.trim_start().trim_start_matches('*').to_string();
                // every file the sums name is the file in the folder
                let got = sha256_of_file(&dir.join(&file))?;
                if got != hex {
                    return Err(usage(format!(
                        "{file} hashes to {got}, and SHA256SUMS says {hex}"
                    )));
                }
                sha256.insert(file, hex.to_string());
            }
            let labels_tsv = String::from_utf8(read("labels.tsv")?)
                .map_err(|_| usage("labels.tsv is not text"))?;
            let provenance_json = String::from_utf8(read("provenance.json")?)
                .map_err(|_| usage("provenance.json is not text"))?;
            let name = name.unwrap_or_else(|| {
                dir.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()
            });
            let who = who();
            let outside = Outside {
                name: &name,
                what: what.as_deref(),
                labels_tsv: &labels_tsv,
                provenance_json: &provenance_json,
                sha256: &sha256,
                created_by: &who,
            };
            let mut registry = crate::open(home)?;
            let target = export_dir(registry.store(), place.as_deref(), &name).map_err(|r| {
                usage(
                    r.body["error"]
                        .as_str()
                        .unwrap_or("no export place")
                        .to_string(),
                )
            })?;
            let set = register_outside(&mut registry, &target, &outside)
                .map_err(|(status, e)| if status >= 500 { fail(e) } else { usage(e) })?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&set.as_json()).unwrap_or_default()
                );
            } else {
                println!(
                    "registered label set {} {} v{}: {} rows of {}, sha256:{}, at {}",
                    set.id,
                    set.name,
                    set.version,
                    set.rows,
                    set.what,
                    set.digest,
                    set.path.as_deref().unwrap_or("")
                );
            }
            Ok(())
        }
        LabelsCommand::Export(a) => {
            let a = *a;
            for k in &a.authors {
                if !["person", "agent", "model"].contains(&k.as_str()) {
                    return Err(usage(format!("--author {k}: person, agent or model")));
                }
            }
            let handle = match (&a.select, a.handle) {
                (Some(spec), _) => Some(crate::ask_cli::freeze_selection(
                    home,
                    spec,
                    Grain::Stack,
                    a.pack_dir.clone(),
                    &a.pack,
                )?),
                (None, h) => h,
            };
            let mut registry = crate::open(home)?;
            require_export(&mut registry, &a.to)?;
            let stacks: Option<Vec<i64>> = match handle {
                Some(h) => Some(
                    handle_keys(registry.store(), h, Grain::Stack)
                        .map_err(rerr)?
                        .into_iter()
                        .map(|(k, _)| k)
                        .collect(),
                ),
                None => None,
            };
            let campaign_id = match &a.campaign {
                Some(w) => Some(campaign::find(registry.store(), w).map_err(cerr)?.id),
                None => None,
            };
            let (rows, left_out) = if a.for_training {
                if a.staged {
                    return Err(usage(
                        "--for-training reads the decisions in force; a staged one never trains",
                    ));
                }
                labels::training_labels(
                    registry.store(),
                    a.axis.as_deref(),
                    stacks.as_deref(),
                    &a.authors,
                    campaign_id,
                )
                .map_err(lerr)?
            } else {
                let axis = a.axis.as_deref().unwrap_or_default();
                let rows = labels::decision_labels(
                    registry.store(),
                    &DecisionQuery {
                        axis,
                        stacks: stacks.as_deref(),
                        authors: &a.authors,
                        campaign: campaign_id,
                        staged_too: a.staged,
                    },
                )
                .map_err(lerr)?;
                // record 48, D1 of the move: a decision on a stack of a
                // sample sealed now is left out without --unsealed-access
                if crate::sealed::keyboard_reads() {
                    (rows, 0)
                } else {
                    labels::drop_sealed(registry.store(), rows).map_err(lerr)?
                }
            };
            let what = match (&a.axis, a.for_training) {
                (Some(axis), _) => axis.clone(),
                (None, _) => "training".to_string(),
            };
            let name = a.name.clone().unwrap_or_else(|| {
                if a.for_training {
                    format!("{what}-training")
                } else {
                    what.clone()
                }
            });
            let principal = who();
            let set = write_set(
                &mut registry,
                &a.to,
                false,
                &rows,
                &SetMeta {
                    name: &name,
                    kind: "decisions",
                    what: &what,
                    source: json!({
                        "axis": a.axis, "authors": a.authors, "campaign": campaign_id,
                        "selection": a.select, "handle": handle, "staged": a.staged,
                        "for_training": a.for_training, "left_out_sealed": left_out,
                    }),
                    campaign_id,
                    handle_id: handle,
                    created_by: &principal,
                },
            )
            .map_err(|(_, e)| fail(e))?;
            report_set(&set, a.json);
            if (a.for_training || left_out > 0) && !a.json {
                println!("   left out {left_out} label(s) of a sample sealed now");
            }
            Ok(())
        }
        // record 48 R2: two people are told apart by the identity the
        // engine verified at its door, never by a local user name
        LabelsCommand::Certificate { .. } => Err(usage(
            "a certificate is recorded at the engine's door by a person's token, POST /api/certificates, so the two people of a certificate are told apart by a verified identity; one that cites its graded run is recorded there too, or with nils model certify --server",
        )),
        LabelsCommand::Certificates { json } => {
            let mut registry = crate::open(home)?;
            let list = labels::certificates(registry.store()).map_err(lerr)?;
            if json {
                print(&json!(
                    list.iter()
                        .map(labels::Certificate::as_json)
                        .collect::<Vec<_>>()
                ));
                return Ok(());
            }
            if list.is_empty() {
                println!("no certificates");
            }
            for c in &list {
                let models = c
                    .model_ids
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(",");
                // record 55 ruling 22 (b): one that cites its graded run
                // holds no sample here
                if c.cites_evidence() {
                    println!(
                        "  {:>4}  {:<28} model(s) {:<10} cites its graded run  {}",
                        c.id, c.sample, models, c.created_at
                    );
                    println!("        {}", c.words());
                    continue;
                }
                let (sealed, unsealed) =
                    labels::sample_counts(registry.store(), &c.sample).map_err(lerr)?;
                println!(
                    "  {:>4}  {:<28} model(s) {:<10} {} sealed, {} unsealed  {}",
                    c.id, c.sample, models, sealed, unsealed, c.created_at
                );
            }
            Ok(())
        }
        LabelsCommand::Unseal { .. } => Err(usage(
            "a certified sample is unsealed at the engine's door by another person's token, POST /api/certificates/{id}/unseal, never at the keyboard",
        )),
        LabelsCommand::Seal {
            select,
            handle,
            pack_dir,
            pack,
            json,
        } => {
            let (handle, sample) = match (&select, handle) {
                (Some(spec), _) => {
                    // A sample is as large as its design draws, not as an
                    // answer holds: a seal covers every stack of it or
                    // fails, never the first 5,000 (certificate 2 drew
                    // 6,245).
                    let h = crate::ask_cli::freeze(
                        home,
                        spec,
                        Grain::Stack,
                        pack_dir,
                        &pack,
                        crate::ask_cli::Freeze::Whole,
                    )?
                    .handle;
                    let (name, version) = selection_spec(spec);
                    let mut registry = crate::open(home)?;
                    let version = match version {
                        Some(v) => v,
                        None => nils_ask::selection::get(registry.store(), name, None)
                            .map_err(|e| fail(e.to_string()))?
                            .map(|v| v.version)
                            .ok_or_else(|| usage(format!("no selection {spec}")))?,
                    };
                    (h, format!("selection:{name}@{version}"))
                }
                (None, Some(h)) => (h, format!("handle:{h}")),
                (None, None) => {
                    return Err(usage(
                        "the sample: --select selection:NAME@V or --handle ID",
                    ));
                }
            };
            let mut registry = crate::open(home)?;
            let stacks: Vec<i64> = handle_keys(registry.store(), handle, Grain::Stack)
                .map_err(rerr)?
                .into_iter()
                .map(|(k, _)| k)
                .collect();
            let done = labels::seal(&mut registry, &sample, Some(handle), &stacks, &who())
                .map_err(lerr)?;
            if json {
                print(&done.as_json());
            } else {
                println!(
                    "sealed {}: {} stack(s), {} sealed already; a label set holding any of them is never training data",
                    done.sample, done.stacks, done.already
                );
            }
            Ok(())
        }
        LabelsCommand::List { json } => {
            let mut registry = crate::open(home)?;
            let list = labels::list(registry.store()).map_err(lerr)?;
            if json {
                print(&json!(
                    list.iter().map(LabelSet::as_json).collect::<Vec<_>>()
                ));
                return Ok(());
            }
            if list.is_empty() {
                println!("no label sets");
            }
            for s in &list {
                println!(
                    "  {:>4}  {:<24} {:<10} {:<16} {:>7} row(s)  {}{}",
                    s.id,
                    s.name,
                    s.kind,
                    s.what,
                    s.rows,
                    &s.digest[..s.digest.len().min(16)],
                    if s.sealed { "  sealed" } else { "" }
                );
            }
            Ok(())
        }
        LabelsCommand::Show { id, json } => {
            let mut registry = crate::open(home)?;
            let set = labels::get(registry.store(), id)
                .map_err(lerr)?
                .ok_or_else(|| usage(format!("no label set {id}")))?;
            if json {
                print(&set.as_json());
            } else {
                report_set(&set, false);
                println!("  source   {}", set.source);
                println!(
                    "  training {}",
                    set.as_json()["training"].as_str().unwrap_or("")
                );
            }
            Ok(())
        }
        LabelsCommand::ImportV0 {
            tsv,
            axis,
            values,
            pack_dir,
            pack,
            dry_run,
            to,
            json,
        } => {
            let text = std::fs::read_to_string(&tsv)
                .map_err(|e| usage(format!("{}: {e}", tsv.display())))?;
            let (parsed, bad) = labels::parse_v0(&text);
            let allowed = if values.is_empty() {
                pack_values(home, pack_dir, &pack, &axis)
            } else {
                values
            };
            let mut registry = crate::open(home)?;
            if let Some(dir) = &to {
                require_export(&mut registry, dir)?;
            }
            let principal = who();
            let done =
                labels::import_v0(&mut registry, &parsed, &axis, &allowed, &principal, dry_run)
                    .map_err(lerr)?;
            let mut doc = done.as_json();
            doc["unreadable_lines"] = json!(bad);
            doc["dry_run"] = json!(dry_run);
            if let (Some(dir), false) = (&to, dry_run) {
                let rows = labels::imported_labels(registry.store(), &axis).map_err(lerr)?;
                let set = write_set(
                    &mut registry,
                    dir,
                    false,
                    &rows,
                    &SetMeta {
                        name: &format!("v0-{axis}"),
                        kind: "imported",
                        what: &axis,
                        source: json!({"imported": "v0", "file_sha256": sha256(text.as_bytes()), "counts": done.as_json()}),
                        campaign_id: None,
                        handle_id: None,
                        created_by: &principal,
                    },
                )
                .map_err(|(_, e)| fail(e))?;
                doc["label_set"] = set.as_json();
            }
            if json {
                print(&doc);
                return Ok(());
            }
            // counts only: never a UID
            println!(
                "nils labels import-v0   {} label(s){}   {} series matched, {} not in this registry   {} stack(s)",
                done.labels,
                if dry_run { " (dry run)" } else { "" },
                done.series_matched,
                done.series_unmatched,
                done.stacks
            );
            println!(
                "  {} decision(s) written, {} already imported, {} held by a person's decision, {} value(s) refused, {} date(s) unreadable, {} line(s) unreadable",
                done.decisions.len(),
                done.already,
                done.held,
                done.refused_values,
                done.bad_dates,
                bad
            );
            if let Some(s) = doc.get("label_set") {
                println!(
                    "  label set {} sha256 {}",
                    s["id"],
                    s["digest"].as_str().unwrap_or("")
                );
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Record 42 at detail plain: a session's item loses its subject, its
    /// day and the key that spells them; an answer its why, form and actor
    /// detail, and a free answer its text.
    #[test]
    fn plain_detail_leaves_out_the_session_and_the_free_text() {
        let mut item = json!({
            "id": 3, "position": 0, "subject_id": 7, "session_day": "2024-05-06",
            "key": "session:7:2024-05-06", "outcome": {"value": "12,14", "form": {"a": 1}},
        });
        plain_item(&mut item, "session", false);
        assert_eq!(
            item,
            json!({"id": 3, "position": 0, "outcome": {"value": "12,14"}})
        );
        let mut stack =
            json!({"id": 4, "stack_id": 9, "key": "stack:9", "outcome": {"value": "a note"}});
        plain_item(&mut stack, "stack", true);
        assert_eq!(
            stack,
            json!({"id": 4, "stack_id": 9, "key": "stack:9", "outcome": {}})
        );
        let mut answer = json!({
            "id": 1, "value": "a note", "why": "because", "form": {"a": 1},
            "actor_detail": {"kind": "agent"}, "principal": "anna@lab",
        });
        plain_answer(&mut answer, true);
        assert_eq!(answer, json!({"id": 1, "principal": "anna@lab"}));
    }
}
