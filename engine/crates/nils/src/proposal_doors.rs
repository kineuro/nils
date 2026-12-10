// SPDX-License-Identifier: AGPL-3.0-only

//! What models proposed, per model and axis (UX round 1, 2026-11-05).
//!
//! A model's run stages its answers at or above its threshold and leaves
//! the rest open (`nils_registry::proposals`). Review's Proposals page acts
//! on a model's proposals on one axis as two moves: commit the ones at or
//! above the threshold (the commit by filter, `POST /api/decisions/commit`
//! with the model and the axis, which re-sorts the scans it decides), and
//! make the rest a campaign for oneself.
//!
//! - **What waits** (`GET /api/review/proposals`, `nils review proposals`):
//!   per model and axis, the staged part a commit takes, what an open
//!   campaign holds, what was staged before the registry moved on, the
//!   scans below the threshold a campaign would ask and those a campaign
//!   asks already. Counts only, never a stack.
//! - **A campaign of the rest** (`POST /api/review/proposals/campaign`,
//!   `nils review proposals-campaign`): the model's open items on the axis
//!   no open campaign asks, a scan an item, asked of the axis alone; the
//!   caller its one rater, held back none (a campaign that trains or
//!   measures nothing, #569), the model's answer and probabilities
//!   suggested on each scan and authored by the model, closing into
//!   decisions in force. One transaction; the name, how many scans at most
//!   (`limit`, 500 by default) and which first (`order`: the least sure,
//!   the most sure, or a random draw by a `seed`) are the caller's (UX
//!   round 5, 2026-11-08: a campaign of 145,274 scans was one click away).
//!   The answer says how many scans were `left` out. The standing says the
//!   pace of the axis (`below.pace_s`) for the estimate.
//! - **One run, one dataset** (review round, 2026-12-10; Nima: "why dont we
//!   get them separatly under review?"): every proposals door, and the
//!   commit by filter, takes `run` (a pipeline run's id) and `dataset` (a
//!   dataset's name), alone or together, so a card holds one run's
//!   proposals and never pools them across runs. The standing lists every
//!   run that holds proposals still waiting (`by_run`, newest first, with
//!   its counts per model and axis) and every dataset they wait on
//!   (`by_dataset`), whole whatever it is narrowed to.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use nils_registry::Registry;
use nils_registry::home::Home;
use nils_registry::place::DatasetSources;
use nils_registry::proposals::{self, Order, RestCampaign, Standing, Within};
use serde_json::{Value, json};

use crate::grants::{Detail, Need};
use crate::serve::{Caller, Doors, Reply, json_body};
use crate::{Exit, fail, usage};

/// The doors, as the capabilities list them.
pub(crate) const DOORS: [&str; 2] = [
    "GET /api/review/proposals",
    "POST /api/review/proposals/campaign",
];

/// Each door's policy row, as `serve::policy` reads them.
pub(crate) const POLICY: &[(&str, bool, bool, &str, &str, &str, &str)] = &[
    (
        "GET /api/review/proposals",
        false,
        false,
        "bounded",
        "one row per model and axis, one per run and one per dataset",
        "Reading what models proposed",
        "Read what models proposed",
    ),
    (
        "POST /api/review/proposals/campaign",
        true,
        false,
        "bounded",
        "one campaign of one model's proposals on one axis, within a run or a dataset when named",
        "Making a campaign of a model's proposals",
        "Made a campaign of a model's proposals",
    ),
];

/// What each door needs, read by `serve::door` before its own table. The
/// campaign closes into decisions in force, so it is a reviewer's act as
/// well as a campaign's, as a close is.
pub(crate) fn door(method: &str, segs: &[&str]) -> Option<(Need, Detail)> {
    Some(match (method, segs) {
        ("GET", ["api", "review", "proposals"]) => (Need::One("review:see"), Detail::Plain),
        ("POST", ["api", "review", "proposals", "campaign"]) => {
            (Need::Both("campaigns:work", "review:work"), Detail::Plain)
        }
        _ => return None,
    })
}

/// The doors, or nothing when the path is not one of them. The grants were
/// checked by the table.
pub(crate) fn route(
    doors: &Doors,
    registry: &mut Registry,
    caller: &Caller,
    method: &str,
    segs: &[&str],
    query: &HashMap<String, String>,
    body: &str,
) -> Option<Result<Reply, Reply>> {
    Some(match (method, segs) {
        ("GET", ["api", "review", "proposals"]) => {
            let get = |k: &str| query.get(k).map(String::as_str);
            within(registry, get("run"), get("dataset"))
                .and_then(|w| standing(registry, &w))
                .map(Reply::ok)
        }
        ("POST", ["api", "review", "proposals", "campaign"]) => make(doors, registry, caller, body),
        _ => return None,
    })
}

fn proposals_err(e: proposals::Error) -> Reply {
    match e {
        proposals::Error::Store(s) => Reply::error(500, s.to_string()),
        proposals::Error::Invalid(m) => Reply::error(400, m),
        proposals::Error::Refused(m) => Reply::error(409, m),
    }
}

/// What a proposals door is narrowed to (review round, 2026-12-10): `run`,
/// a pipeline run's id, and `dataset`, a dataset as the Data page names it
/// (its name, or its id), resolved to its `source` rows as a
/// `main@dataset:` scope resolves them (`place::dataset_sources`, the rows
/// it holds most closely), the reading the standing's `by_dataset` counts
/// by. One the registry does not know is refused with words; a known one
/// that holds no proposals narrows to nothing.
pub(crate) fn within(
    registry: &mut Registry,
    run: Option<&str>,
    dataset: Option<&str>,
) -> Result<Within, Reply> {
    let run = match run.map(str::trim).filter(|r| !r.is_empty()) {
        None => None,
        Some(r) => {
            let id = r
                .parse::<i64>()
                .ok()
                .filter(|i| *i > 0)
                .ok_or_else(|| Reply::error(400, "run: a pipeline run's id, a whole number"))?;
            let store = registry.store();
            // a run is known by its row, or by the proposals it left: a
            // run another registry made and this one ingested has no row
            let known = nils_registry::pipeline::run(store, id)
                .map_err(|e| Reply::error(500, e.to_string()))?
                .is_some()
                || proposals::held(store, id).map_err(proposals_err)? > 0;
            if !known {
                return Err(Reply::error(404, format!("no pipeline run {id}")));
            }
            Some(id)
        }
    };
    let dataset = match dataset.map(str::trim).filter(|d| !d.is_empty()) {
        None => None,
        Some(name) => {
            let p = crate::scans::dataset_named(registry, name).map_err(|r| {
                if r.status == 404 {
                    Reply::error(404, format!("no dataset {name}"))
                } else {
                    r
                }
            })?;
            // its stacks as a `main@dataset:` scope reads them: the
            // `source` rows it holds most closely (none for a root)
            let held = nils_registry::place::dataset_sources(registry.store())
                .map_err(|e| Reply::error(500, e.to_string()))?
                .into_iter()
                .find(|d| d.id == p.id);
            Some(held.unwrap_or(DatasetSources {
                id: p.id,
                name: p.name.clone(),
                sources: Vec::new(),
            }))
        }
    };
    Ok(Within { run, dataset })
}

/// [`within`] from a body's `run` and `dataset`: the run a whole number or
/// its digits as text, the dataset a name.
pub(crate) fn within_body(registry: &mut Registry, doc: &Value) -> Result<Within, Reply> {
    let run = match &doc["run"] {
        Value::Null => None,
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) if s.trim().chars().all(|c| c.is_ascii_digit()) => Some(s.clone()),
        _ => {
            return Err(Reply::error(
                400,
                "run: a pipeline run's id, a whole number",
            ));
        }
    };
    let dataset = match &doc["dataset"] {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        _ => return Err(Reply::error(400, "dataset: a dataset's name")),
    };
    within(registry, run.as_deref(), dataset.as_deref())
}

/// The keyboard's [`within`], its refusals said as a usage error.
pub(crate) fn within_verb(
    registry: &mut Registry,
    run: Option<i64>,
    dataset: Option<&str>,
) -> Result<Within, Exit> {
    within(registry, run.map(|r| r.to_string()).as_deref(), dataset)
        .map_err(crate::proposal_grid::as_exit)
}

/// The standing within a filter: `{count, proposals, filter, by_run,
/// by_dataset}`. The rows count only what is within; the runs and the
/// datasets are whole whatever the filter.
fn standing(registry: &mut Registry, within: &Within) -> Result<Value, Reply> {
    let rows = proposals::standing_within(registry, within).map_err(proposals_err)?;
    let (runs, datasets) = proposals::by_run_and_dataset(registry).map_err(proposals_err)?;
    Ok(json!({
        "count": rows.len(),
        "proposals": rows.iter().map(Standing::as_json).collect::<Vec<_>>(),
        "filter": within.as_json(),
        "by_run": runs.iter().map(proposals::RunStanding::as_json).collect::<Vec<_>>(),
        "by_dataset": datasets.iter().map(proposals::DatasetStanding::as_json).collect::<Vec<_>>(),
    }))
}

/// The question a campaign of the rest asks: the axis alone, as an axes
/// question held to the served pack's legal values, deriving nothing.
fn question_of(pack: Option<&nils_pack::Pack>, axis: &str) -> Result<Value, (u16, String)> {
    let mut q = json!({"kind": "axes", "axes": [axis], "derive": []});
    crate::campaigns::complete_axes(&mut q, pack)?;
    Ok(q)
}

/// Every name a value of the axis goes by, in lower case, to its identity,
/// as a suggestion is read (`campaigns::import_suggestions`).
fn names_of(
    question: &Value,
    pack: Option<&nils_pack::Pack>,
    axis: &str,
) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    for (k, v) in crate::campaigns::value_names(pack, Some(axis)) {
        names.insert(k.to_lowercase(), v);
    }
    if let Ok(q) = nils_registry::campaign::Question::parse(question) {
        for v in crate::reader::single_vocabulary(&q, axis, pack) {
            names.insert(v.to_lowercase(), v);
        }
    }
    names
}

/// How many scans a campaign of the rest takes when the caller does not say.
pub(crate) const DEFAULT_LIMIT: i64 = 500;

/// What the caller may say of a campaign of the rest: the model, the axis,
/// the name, the limit and the order, and the run and the dataset it is
/// within. The rest is the act's own.
const NOT_THE_CALLERS: [&str; 7] = [
    "question",
    "raters",
    "hold_back",
    "suggest",
    "closes_into",
    "raters_per_item",
    "source",
];

fn make(
    doors: &Doors,
    registry: &mut Registry,
    caller: &Caller,
    body: &str,
) -> Result<Reply, Reply> {
    let doc = json_body(body)?;
    for held in NOT_THE_CALLERS {
        if doc.get(held).is_some() {
            return Err(Reply::error(
                400,
                format!(
                    "{held} is not the caller's to say: a campaign of a model's proposals asks its axis alone, has the caller as its one rater, holds back none, suggests the model's answer and closes into decisions in force; it takes model, axis and name"
                ),
            ));
        }
    }
    let model = doc["model"]
        .as_str()
        .map(str::to_string)
        .or_else(|| doc["model"].as_i64().map(|i| i.to_string()))
        .ok_or_else(|| Reply::error(400, "model: the model's id, digest or name@version"))?;
    let axis = doc["axis"]
        .as_str()
        .map(str::trim)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| Reply::error(400, "axis: the axis the model proposed on"))?;
    let name = match &doc["name"] {
        Value::Null => None,
        Value::String(s) => Some(s.as_str()),
        _ => return Err(Reply::error(400, "name: what the campaign is called")),
    };
    let limit = match &doc["limit"] {
        Value::Null => Some(DEFAULT_LIMIT),
        Value::Number(n) if n.as_i64().is_some_and(|l| l >= 1) => n.as_i64(),
        _ => {
            return Err(Reply::error(
                400,
                format!(
                    "limit: how many scans at most, a whole number of one or more ({DEFAULT_LIMIT} when left out)"
                ),
            ));
        }
    };
    let order = match &doc["order"] {
        Value::Null => Order::LeastSure,
        Value::String(o) => Order::parse(o).ok_or_else(|| {
            Reply::error(
                400,
                format!("order: which scans first, {}", proposals::ORDERS),
            )
        })?,
        _ => {
            return Err(Reply::error(
                400,
                format!("order: which scans first, {}", proposals::ORDERS),
            ));
        }
    };
    let seed = match &doc["seed"] {
        Value::Null => None,
        Value::Number(n) if n.as_u64().is_some() => n.as_u64(),
        _ => {
            return Err(Reply::error(
                400,
                "seed: a whole number, for a random order",
            ));
        }
    };
    let filter = within_body(registry, &doc)?;
    let pack = crate::reader::served_pack(doors.pack_dir.as_deref(), &doors.ask_pack);
    let question = question_of(pack.as_deref(), axis).map_err(|(s, m)| Reply::error(s, m))?;
    let names = names_of(&question, pack.as_deref(), axis);
    let pack_version = crate::campaigns::pack_version_of(doors);
    let made = proposals::campaign_of_rest_within(
        registry,
        &RestCampaign {
            model: &model,
            axis,
            name,
            owner: &caller.principal,
            question: &question,
            pack_version: pack_version.as_deref(),
            names: &names,
            limit,
            order,
            seed,
        },
        &filter,
    )
    .map_err(crate::campaigns::campaign_err)?;
    // record 58 P1 (spec §12.5): the maker's account name, for Results
    nils_registry::names::note(registry.store(), &caller.principal, caller.account_name())?;
    let mut v = made.as_json();
    v["counts"] = nils_registry::campaign::counts(registry.store(), made.campaign.id)
        .map_err(crate::campaigns::campaign_err)?;
    v["filter"] = filter.as_json();
    Ok(Reply::created(v))
}

// ------------------------------------------------------- the keyboard

/// `nils review proposals`: what models proposed that still waits, within
/// a run, a dataset or both when named, then every run it waits in.
pub(crate) fn list_verb(
    registry: &mut Registry,
    run: Option<i64>,
    dataset: Option<&str>,
    json_out: bool,
) -> Result<(), Exit> {
    let filter = within_verb(registry, run, dataset)?;
    if json_out {
        let doc = standing(registry, &filter).map_err(crate::proposal_grid::as_exit)?;
        crate::campaigns::print(&doc);
        return Ok(());
    }
    let refused = |e: proposals::Error| match e {
        proposals::Error::Store(s) => fail(s.to_string()),
        other => usage(other.to_string()),
    };
    let rows = proposals::standing_within(registry, &filter).map_err(refused)?;
    let (runs, _) = proposals::by_run_and_dataset(registry).map_err(refused)?;
    if rows.is_empty() {
        println!(
            "nothing a model proposed waits{}",
            filter.words("from", "in")
        );
    }
    for s in &rows {
        let commit = s.commits();
        let at = s
            .thresholds
            .first()
            .map(|t| format!("{t}"))
            .unwrap_or_else(|| "none".into());
        println!(
            "{} on {}   threshold {at}   commit {} scan(s){}{}   below {} scan(s){}",
            s.model.label(),
            s.axis,
            commit.stacks,
            if s.held.stacks > 0 {
                format!(", {} held by an open campaign", s.held.stacks)
            } else {
                String::new()
            },
            if s.drifted > 0 {
                format!(", {} staged before the registry moved on", s.drifted)
            } else {
                String::new()
            },
            s.below.stacks,
            if s.asked.stacks > 0 {
                format!(
                    "; {} asked by {}",
                    s.asked.stacks,
                    s.campaigns
                        .iter()
                        .map(|(_, n)| n.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            } else {
                String::new()
            },
        );
    }
    // the runs, newest first, as Review's cards are drawn
    for r in &runs {
        println!(
            "run {}{}   {} staged   {} below{}{}",
            r.run,
            r.pipeline
                .as_deref()
                .map(|p| format!(" ({p})"))
                .unwrap_or_default(),
            r.staged,
            r.below,
            if r.asked > 0 {
                format!("   {} asked", r.asked)
            } else {
                String::new()
            },
            if r.datasets.is_empty() {
                String::new()
            } else {
                format!("   in {}", r.datasets.join(", "))
            },
        );
    }
    Ok(())
}

/// `nils review proposals-campaign`: a campaign of what one model proposed
/// on one axis below its threshold, with the one at the keyboard its rater;
/// at most `limit` scans (0 for every one), in `order`, within a run, a
/// dataset or both when named.
#[allow(clippy::too_many_arguments)]
pub(crate) fn campaign_verb(
    home: &Home,
    registry: &mut Registry,
    model: &str,
    axis: &str,
    name: Option<&str>,
    limit: i64,
    order: &str,
    seed: Option<u64>,
    run: Option<i64>,
    dataset: Option<&str>,
    pack_dir: Option<PathBuf>,
    pack_name: &str,
    json_out: bool,
) -> Result<(), Exit> {
    let filter = within_verb(registry, run, dataset)?;
    let order =
        Order::parse(order).ok_or_else(|| usage(format!("--order: {}", proposals::ORDERS)))?;
    if limit < 0 {
        return Err(usage("--limit: how many scans at most, or 0 for every one"));
    }
    let limit = (limit > 0).then_some(limit);
    let pack = crate::pack_dir(home, pack_dir)
        .ok()
        .and_then(|d| nils_pack::load(&d.join(pack_name), None).ok());
    let question = question_of(pack.as_ref(), axis).map_err(|(_, m)| usage(m))?;
    let names = names_of(&question, pack.as_ref(), axis);
    let pack_version = pack.as_ref().map(|p| format!("{}@{}", p.name, p.version));
    let principal = crate::campaigns::who();
    let made = proposals::campaign_of_rest_within(
        registry,
        &RestCampaign {
            model,
            axis,
            name,
            owner: &principal,
            question: &question,
            pack_version: pack_version.as_deref(),
            names: &names,
            limit,
            order,
            seed,
        },
        &filter,
    )
    .map_err(crate::campaigns::cerr)?;
    if json_out {
        let mut v = made.as_json();
        v["counts"] = nils_registry::campaign::counts(registry.store(), made.campaign.id)
            .map_err(crate::campaigns::cerr)?;
        v["filter"] = filter.as_json();
        crate::campaigns::print(&v);
        return Ok(());
    }
    let items = nils_registry::campaign::items(registry.store(), made.campaign.id)
        .map_err(crate::campaigns::cerr)?
        .len();
    println!(
        "campaign {} {}   {items} scan(s){} from {} item(s), {} first, {} left out   rater {principal}   held back none   {} suggestion(s) by the model   closes into decision",
        made.campaign.id,
        made.campaign.name,
        filter.words("from", "in"),
        made.adopted.len(),
        match made.order {
            Order::LeastSure => "the least sure".to_string(),
            Order::MostSure => "the most sure".to_string(),
            Order::Random => format!("a random draw (seed {})", made.seed.unwrap_or(0)),
        },
        made.left,
        made.suggestions.suggestions,
    );
    Ok(())
}
